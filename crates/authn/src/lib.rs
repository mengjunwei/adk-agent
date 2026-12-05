//! 认证域：本地账号 argon2id 登录 + JWT 短时效 access + refresh 轮换（无黑名单，撤销即行状态）。
//! refresh token 存库 sha256 摘要（api_tokens 表复用，设计 §2.2）。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use util_crypto::jwt::Claims;
use uuid::Uuid;

pub const ACCESS_TTL_SECS: i64 = 15 * 60; // access 15 分钟
pub const REFRESH_TTL_SECS: i64 = 7 * 24 * 3600; // refresh 7 天
pub const PAIRING_TTL_SECS: u64 = 5 * 60; // 配对码 5 分钟时效（wire PairingCode.expires_in_secs 为 u64）
const TOKEN_NAME_REFRESH: &str = "refresh";

/// 时序对齐哑哈希：一次真实生成的合法 Argon2id PHC 串，其口令不可能匹配任何登录输入。
/// 用户不存在分支对其执行一次完整 verify_password，与命中用户后的 Argon2 校验耗时对齐，
/// 消除"用户名是否存在"的响应时间侧信道（防用户名枚举）。
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$B4gFl6OrtYTMkUGFylGZKg$tlYj8fGFxi+YG1U5sDwyzsFcfi8pWOGqSAKx3YKe+ZU";

/// api_tokens.expires_at/revoked_at 的列类型（timestamp with time zone）。
type DbTime = sea_orm::entity::prelude::DateTimeUtc;

#[derive(Debug, Clone)]
pub struct AuthPrincipal {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    pub is_admin: bool,
}

#[derive(Debug, Clone)]
pub struct JwtSession {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: &'static str,
    pub expires_in: i64,
}

pub struct AuthService {
    db: db_core::Database,
    issuer: util_crypto::jwt::JwtIssuer,
    /// 配对码等待表（进程内内存态：一次性、5 分钟时效；solo 单节点成立）
    pairing_slots: std::sync::Mutex<std::collections::HashMap<String, PairingSlot>>,
}

struct PairingSlot {
    expires_at: i64,
    used: bool,
}

fn now_utc() -> DbTime {
    chrono::Utc::now()
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// refresh token 的库内形态：sha256 原始 32 字节摘要（api_tokens.token_hash 为 binary(32) UNIQUE）。
fn sha256_digest(s: &str) -> Vec<u8> {
    Sha256::digest(s.as_bytes()).to_vec()
}

/// 高熵 refresh token：两次 UUIDv7 的 256 位摘要（随机段 ≈148bit + 时间戳，熵满足会话令牌要求）。
fn new_refresh_secret() -> String {
    let mut d = Sha256::new();
    d.update(Uuid::now_v7().as_bytes());
    d.update(Uuid::now_v7().as_bytes());
    hex_of(&d.finalize())
}

/// 配对短码：UUIDv7 摘要映射的 8 位十进制（可读短码；5 分钟窗口 + 单次有效收敛爆破面）。
fn new_pairing_code() -> String {
    let d = Sha256::digest(Uuid::now_v7().as_bytes());
    d.iter()
        .take(4)
        .map(|b| format!("{:03}", (u32::from(*b) % 100) * 10))
        .collect::<String>()
        .chars()
        .take(8)
        .collect()
}

impl AuthService {
    pub fn new(db: db_core::Database, issuer: util_crypto::jwt::JwtIssuer) -> Self {
        Self {
            db,
            issuer,
            pairing_slots: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// 本地账号登录：argon2id 校验 users 表；失败统一文案防探测
    /// （http-api 认证端点将此路径错误包装为 2003 分段，见计划 4 Task 7 auth_error_response）。
    pub async fn login(
        &self,
        tenant_id: Uuid,
        username: &str,
        password: &str,
    ) -> AppResult<JwtSession> {
        let user = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::TenantId.eq(tenant_id))
            .filter(db_entities::users::Column::Username.eq(username))
            .filter(db_entities::users::Column::DeletedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        // 用户不存在：对哑哈希跑一次等价 Argon2 校验再返回，与密码错误路径耗时对齐（防用户名枚举）
        let Some(user) = user else {
            let _ = util_crypto::password::verify_password(DUMMY_HASH, password);
            return Err(AppError::Invalid("用户名或密码错误".into()));
        };
        // 密码不匹配 / 哈希格式异常：同一文案、同一错误形态（防用户名探测）
        if !util_crypto::password::verify_password(&user.password_hash, password).unwrap_or(false) {
            return Err(AppError::Invalid("用户名或密码错误".into()));
        }
        self.issue_pair(user.id).await
    }

    /// refresh 轮换：CAS 撤销旧行（revoked_at 原子置值，并发重放仅一方成功）→ 签发新对。
    pub async fn refresh(&self, refresh_token: &str) -> AppResult<JwtSession> {
        let row = db_entities::api_tokens::Entity::find()
            .filter(db_entities::api_tokens::Column::TokenHash.eq(sha256_digest(refresh_token)))
            .filter(db_entities::api_tokens::Column::Name.eq(TOKEN_NAME_REFRESH))
            .filter(db_entities::api_tokens::Column::RevokedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Err(AppError::Invalid("refresh 无效".into()));
        };
        if row.expires_at.is_some_and(|exp| exp <= now_utc()) {
            return Err(AppError::Unauthenticated);
        }
        // 原子轮换：条件更新（仍要求未撤销）影响 0 行 = 并发重放被拒
        let res = db_entities::api_tokens::Entity::update_many()
            .col_expr(
                db_entities::api_tokens::Column::RevokedAt,
                sea_orm::sea_query::Expr::value(now_utc()),
            )
            .filter(db_entities::api_tokens::Column::Id.eq(row.id))
            .filter(db_entities::api_tokens::Column::RevokedAt.is_null())
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            return Err(AppError::Invalid("refresh 无效".into()));
        }
        self.issue_pair(row.user_id).await
    }

    /// 撤销 refresh（幂等：不存在/已撤销均视为已登出）。
    pub async fn logout(&self, refresh_token: &str) -> AppResult<()> {
        let row = db_entities::api_tokens::Entity::find()
            .filter(db_entities::api_tokens::Column::TokenHash.eq(sha256_digest(refresh_token)))
            .filter(db_entities::api_tokens::Column::Name.eq(TOKEN_NAME_REFRESH))
            .filter(db_entities::api_tokens::Column::RevokedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        if let Some(row) = row {
            let mut revoked = row.into_active_model();
            revoked.revoked_at = Set(Some(now_utc()));
            revoked.update(self.db.conn()).await.map_err(db_err)?;
        }
        Ok(())
    }

    /// 校验 access JWT 并回查用户（用户被软删即时失效）。
    pub async fn verify_access(&self, token: &str) -> AppResult<AuthPrincipal> {
        let claims = self.issuer.verify(token)?;
        if claims.token_type != "access" {
            return Err(AppError::Unauthenticated);
        }
        let user_id = Uuid::parse_str(&claims.sub).map_err(|_| AppError::Unauthenticated)?;
        let user = db_entities::users::Entity::find_by_id(user_id)
            .filter(db_entities::users::Column::DeletedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::Unauthenticated)?;
        Ok(AuthPrincipal {
            user_id,
            tenant_id: user.tenant_id,
            is_admin: user.is_admin,
        })
    }

    async fn issue_pair(&self, user_id: Uuid) -> AppResult<JwtSession> {
        let unix = now_utc().timestamp();
        let access_claims = Claims {
            sub: user_id.to_string(),
            exp: unix + ACCESS_TTL_SECS,
            iat: unix,
            jti: Uuid::now_v7().to_string(),
            token_type: "access".into(),
        };
        let refresh = new_refresh_secret();
        let row = db_entities::api_tokens::ActiveModel {
            id: Set(Uuid::now_v7()),
            user_id: Set(user_id),
            name: Set(TOKEN_NAME_REFRESH.into()),
            token_hash: Set(sha256_digest(&refresh)),
            last_used_at: Set(None),
            expires_at: Set(Some(
                now_utc() + chrono::Duration::seconds(REFRESH_TTL_SECS),
            )),
            revoked_at: Set(None),
        };
        row.insert(self.db.conn()).await.map_err(db_err)?;
        let access_token = self.issuer.issue(&access_claims)?;
        Ok(JwtSession {
            access_token,
            refresh_token: refresh,
            token_type: "Bearer",
            expires_in: ACCESS_TTL_SECS,
        })
    }

    /// 桌面配对码（§4.3 单用户配对）：一次性、5 分钟时效（PAIRING_TTL_SECS）。
    pub async fn pairing_code(&self) -> AppResult<wire::dto::PairingCode> {
        let mut slots = self
            .pairing_slots
            .lock()
            .map_err(|_| AppError::Internal("配对表锁中毒".into()))?;
        slots.retain(|_, s| s.expires_at > now_utc().timestamp()); // 顺手清过期条目（进程内内存态卫生）
        let code = new_pairing_code();
        slots.insert(
            code.clone(),
            PairingSlot {
                expires_at: now_utc().timestamp() + PAIRING_TTL_SECS as i64,
                used: false,
            },
        );
        Ok(wire::dto::PairingCode {
            code,
            expires_in_secs: PAIRING_TTL_SECS,
        })
    }

    /// 配对登录：校验码（存在/未过期/未用）→ 一次性消费 → 首次自动创建/绑定本机单用户 → 签发令牌对。
    pub async fn pairing_login(&self, code: &str) -> AppResult<JwtSession> {
        {
            let mut slots = self
                .pairing_slots
                .lock()
                .map_err(|_| AppError::Internal("配对表锁中毒".into()))?;
            let ok = slots
                .get(code)
                .is_some_and(|s| !s.used && s.expires_at > now_utc().timestamp());
            if !ok {
                return Err(AppError::Unauthenticated);
            }
            if let Some(s) = slots.get_mut(code) {
                s.used = true; // 一次性消费（锁内完成，防并发同码双登）
            }
        }
        let user = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::DeletedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        if let Some(u) = user {
            return self.issue_pair(u.id).await; // 绑定既有本机单用户
        }
        // 系统为空（桌面零配置首启）：自动创建首租户 + 本机单用户（管理员，后续可改）
        let tenant_id = match db_entities::tenants::Entity::find()
            .one(self.db.conn())
            .await
            .map_err(db_err)?
        {
            Some(t) => t.id,
            None => {
                let id = Uuid::now_v7();
                db_entities::tenants::ActiveModel {
                    id: Set(id),
                    name: Set("local".into()),
                    brand_ref: Set(None),
                    created_at: Set(now_utc()),
                }
                .insert(self.db.conn())
                .await
                .map_err(db_err)?;
                id
            }
        };
        let user_id = Uuid::now_v7();
        let hash = util_crypto::password::hash_password(&new_refresh_secret())?;
        db_entities::users::ActiveModel {
            id: Set(user_id),
            tenant_id: Set(tenant_id),
            username: Set(Some("local-user".into())),
            deleted_username: Set(None),
            password_hash: Set(hash),
            display_name: Set("本机用户".into()),
            is_admin: Set(true),
            created_at: Set(now_utc()),
            deleted_at: Set(None),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        self.issue_pair(user_id).await
    }
}

#[cfg(feature = "oidc")]
pub mod oidc;
