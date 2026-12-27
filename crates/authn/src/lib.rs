//! 认证域（组织基座 Task 4.1 用户全局化）：本地账号 argon2id 登录 + JWT 短时效
//! access + refresh 轮换（无黑名单，撤销即行状态）。用户跨租户全局唯一
//! （`uq_users_username`）；停用（`disabled_at` 非空）即 401。
//! refresh token 存库 sha256 摘要（api_tokens 表复用，设计 §2.2）。
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, IntoActiveModel, PaginatorTrait,
    QueryFilter, QuerySelect, Set,
};
use sha2::{Digest, Sha256};
use util::crypto::jwt::Claims;
use util::{AppError, AppResult};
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

/// 认证主体（全局化）：用户身份 + 平台管理员位；租户/团队归属经 authz 判定链
/// 解析（组织基座 Task 4.3 上下文提取器消费）。
#[derive(Debug, Clone)]
pub struct AuthPrincipal {
    pub user_id: Uuid,
    pub is_platform_admin: bool,
}

#[derive(Debug, Clone)]
pub struct JwtSession {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: &'static str,
    pub expires_in: i64,
}

/// 账号字段修改（平台管理域 Task 4.4 PATCH /api/accounts/{id} 消费；None = 不改）。
#[derive(Debug, Clone, Default)]
pub struct AccountPatch {
    pub display_name: Option<String>,
    pub password: Option<String>,
    pub platform_admin: Option<bool>,
    pub disabled: Option<bool>,
}

pub struct AuthService {
    db: db_core::Database,
    issuer: util::crypto::jwt::JwtIssuer,
    /// 配对码等待表（进程内内存态：一次性、5 分钟时效；solo 单节点成立）
    pairing_slots: std::sync::Mutex<std::collections::HashMap<String, PairingSlot>>,
    /// 批量会话硬删的 native 派生行清理钩子（A2）：由 server-core 在 native 内核
    /// 开启时注入；`None`（默认）= 批删行为与 main 完全一致。
    batch_purge: std::sync::RwLock<Option<std::sync::Arc<dyn db_core::SessionBatchPurgeListener>>>,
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
    pub fn new(db: db_core::Database, issuer: util::crypto::jwt::JwtIssuer) -> Self {
        Self {
            db,
            issuer,
            pairing_slots: std::sync::Mutex::new(std::collections::HashMap::new()),
            batch_purge: std::sync::RwLock::new(None),
        }
    }

    /// 注入/移除批量会话硬删清理钩子（幂等；native 内核关闭时调 `None`）。
    pub fn set_session_batch_purge_listener(
        &self,
        listener: Option<std::sync::Arc<dyn db_core::SessionBatchPurgeListener>>,
    ) {
        *self
            .batch_purge
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = listener;
    }

    fn batch_purge_listener(
        &self,
    ) -> Option<std::sync::Arc<dyn db_core::SessionBatchPurgeListener>> {
        self.batch_purge
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 本地账号登录（用户全局化：username 全局唯一，不再按租户过滤）；失败统一
    /// 文案防探测（http-api 认证端点将此路径错误包装为 2003 分段）。
    /// 软删机制退役（2026-12-20 硬删裁定）：行存在即可登，停用由 disabled_at 表达。
    pub async fn login(&self, username: &str, password: &str) -> AppResult<JwtSession> {
        let user = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::Username.eq(username))
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        // 用户不存在：对哑哈希跑一次等价 Argon2 校验再返回，与密码错误路径耗时对齐（防用户名枚举）
        let Some(user) = user else {
            let _ = util::crypto::password::verify_password(DUMMY_HASH, password);
            return Err(AppError::Invalid("用户名或密码错误".into()));
        };
        // 密码不匹配 / 哈希格式异常：同一文案、同一错误形态（防用户名探测）
        if !util::crypto::password::verify_password(&user.password_hash, password).unwrap_or(false)
        {
            return Err(AppError::Invalid("用户名或密码错误".into()));
        }
        self.issue_for_user(user.id).await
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
        self.issue_for_user(row.user_id).await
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

    /// 校验 access JWT 并回查用户（停用即时失效——停用即 401）。
    pub async fn verify_access(&self, token: &str) -> AppResult<AuthPrincipal> {
        let claims = self.issuer.verify(token)?;
        if claims.token_type != "access" {
            return Err(AppError::Unauthenticated);
        }
        let user_id = Uuid::parse_str(&claims.sub).map_err(|_| AppError::Unauthenticated)?;
        let user = db_entities::users::Entity::find_by_id(user_id)
            .filter(db_entities::users::Column::DisabledAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::Unauthenticated)?;
        Ok(AuthPrincipal {
            user_id,
            is_platform_admin: user.is_platform_admin,
        })
    }

    /// 为既有用户签发令牌对（管理面建号直登 / 桌面配对绑定 / 账号管理共用）。
    pub async fn issue_for_user(&self, user_id: Uuid) -> AppResult<JwtSession> {
        self.issue_pair(user_id).await
    }

    /// 消费配对码（一次性：存在/未过期/未用校验 → 锁内标 used）。绑定与签发由
    /// 调用方接续（first_active_user + issue_for_user；Task 4.5 桌面配对语义）。
    pub async fn consume_pairing_code(&self, code: &str) -> AppResult<()> {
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
        Ok(())
    }

    /// 首个活跃用户（停用排除——桌面配对与 bootstrap 判定"系统是否已初始化"）。
    pub async fn first_active_user(&self) -> AppResult<Option<Uuid>> {
        let user = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::DisabledAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(user.map(|u| u.id))
    }

    /// 按用户名找活跃用户（管理面建号查重 / bootstrap 幂等判定）。
    pub async fn find_active_by_username(&self, username: &str) -> AppResult<Option<Uuid>> {
        let user = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::Username.eq(username))
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(user.map(|u| u.id))
    }

    /// 调用方事务内建号（argon2id 哈希；平台管理面 / bootstrap 首管共用）。
    /// # Errors
    /// username 重复（全局唯一键）或哈希失败透出 `AppError`。
    pub async fn create_account_on<C: ConnectionTrait>(
        &self,
        conn: &C,
        username: &str,
        password: &str,
        display_name: Option<&str>,
        is_platform_admin: bool,
    ) -> AppResult<Uuid> {
        let hash = util::crypto::password::hash_password(password)?;
        let user_id = Uuid::now_v7();
        let row = db_entities::users::ActiveModel {
            id: Set(user_id),
            username: Set(Some(username.to_string())),
            password_hash: Set(hash),
            display_name: Set(display_name
                .map(str::to_string)
                .unwrap_or_else(|| username.to_string())),
            is_platform_admin: Set(is_platform_admin),
            created_at: Set(now_utc()),
            disabled_at: Set(None),
        };
        row.insert(conn).await.map_err(db_err)?;
        Ok(user_id)
    }

    /// 账号列表（username/display_name 子串模糊；平台账号管理页）。
    pub async fn list_accounts(
        &self,
        q: Option<&str>,
        limit: u64,
    ) -> AppResult<Vec<db_entities::users::Model>> {
        let mut query = db_entities::users::Entity::find().limit(limit);
        if let Some(q) = q.map(str::trim).filter(|s| !s.is_empty()) {
            // OR 语义（W-NEW-11/12 收口）：username 或 displayName 任一 contains
            // 即命中（原 AND：长关键词含于 username 但非 displayName 子串时恒空
            // ——候选源「搜不到全局新账号」的产品根因）
            query = query.filter(
                sea_orm::Condition::any()
                    .add(db_entities::users::Column::Username.contains(q))
                    .add(db_entities::users::Column::DisplayName.contains(q)),
            );
        }
        query.all(self.db.conn()).await.map_err(db_err)
    }

    /// 修改账号字段（display_name / password / platform_admin / disabled）；
    /// 停用立即生效（verify_access 回查排除），改密后旧 refresh 不撤（轮换语义）。
    /// # Errors
    /// 用户不存在 `NotFound`；哈希失败透出。
    pub async fn update_account(&self, user_id: Uuid, patch: AccountPatch) -> AppResult<()> {
        let user = db_entities::users::Entity::find_by_id(user_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let mut am = user.into_active_model();
        if let Some(display_name) = patch.display_name {
            am.display_name = Set(display_name);
        }
        if let Some(password) = patch.password {
            am.password_hash = Set(util::crypto::password::hash_password(&password)?);
        }
        if let Some(platform_admin) = patch.platform_admin {
            am.is_platform_admin = Set(platform_admin);
        }
        if let Some(disabled) = patch.disabled {
            am.disabled_at = Set(if disabled { Some(now_utc()) } else { None });
        }
        am.update(self.db.conn()).await.map_err(db_err)?;
        Ok(())
    }

    /// 删除账号（2026-12-20 owner 裁定：硬删，软删机制退役）。行级删除 + 派生数据
    /// 级联清理：① 无 FK 的会话旁表（events/租约/审批等待/投递/子代理派生）先清；
    /// ② fork 自引用 Restrict 切割（他人/本人 fork 指向本账号会话的指针置空——
    /// 溯源让位于删除可行性）；③ 授权关系行（created_by Restrict + subject 面）撤销；
    /// ④ 用户行删除——FK 级联收尾：sessions(owner Cascade→goals Cascade)、
    /// api_tokens、user_identities、approval_rules、attachments(owner)、
    /// team_members(user Cascade)。调用方（路由）须先行 `remove_user_everywhere`
    /// 并失效判定缓存（先提交后失效惯例）。blob 类外置物（附件/事件 blob）由
    /// storage GC 异步回收。audit_logs 有意保留（append-only 审计历史）。
    /// # Errors
    /// 用户不存在 `NotFound`；级联链外键异常透出 `Database`。
    pub async fn delete_account(&self, user_id: Uuid) -> AppResult<()> {
        use sea_orm::{ConnectionTrait, TransactionTrait};
        db_entities::users::Entity::find_by_id(user_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        // A2：批删前收集本账号将删会话（跨租户）交 native 清理桥——`delete_account`
        // 走 raw SQL 批量 `DELETE FROM sessions`，不触发 `SessionPurgeListener`，
        // 不接桥会留 native 派生表孤儿行。钩子 Err 即中止（业务侧未删、可重试）。
        let doomed = self.account_session_ids(user_id).await?;
        if let Some(l) = self.batch_purge_listener() {
            l.before_batch_purge(&doomed).await?;
        }
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            // UUID 以绑定参数下发（SQLite uuid 列为 16 字节 blob，文本字面量比较恒不命中）。
            // 占位符经 db-core::dialect::build_stmt 按方言下发（NEW-2 同族收口：裸 `?`
            // 经 from_sql_and_values 原样进 PG → syntax error；`{0}` 复用标记三方言
            // 等价——PG `$1` 复用 / SQLite `?1` 复用 / MySQL `?` 展开重复登记）
            let backend = txn.get_database_backend();
            let u = sea_orm::Value::Uuid(Some(user_id));
            async fn exec<C: ConnectionTrait>(
                txn: &C,
                backend: sea_orm::DatabaseBackend,
                sql: &str,
                user: &sea_orm::Value,
            ) -> Result<(), AppError> {
                txn.execute_raw(db_core::dialect::build_stmt(
                    backend,
                    sql,
                    std::slice::from_ref(user),
                ))
                .await
                .map(|_| ())
                .map_err(db_err)
            }
            // ① 会话旁表（FK 豁免②/无 FK 表——不级联，显式先清）
            exec(
                &txn,
                backend,
                "DELETE FROM session_events WHERE session_id IN (SELECT id FROM sessions WHERE owner_user_id = {0})",
                &u,
            )
            .await?;
            // P4 起 session_assignments 停写（表保留只读供回滚）——本 DELETE 保留
            // 用于清理历史遗留行（无新写入依赖）
            exec(
                &txn,
                backend,
                "DELETE FROM session_assignments WHERE session_id IN (SELECT id FROM sessions WHERE owner_user_id = {0})",
                &u,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM approval_pending WHERE owner_user_id = {0} OR session_id IN (SELECT id FROM sessions WHERE owner_user_id = {0})",
                &u,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM pending_injections WHERE session_id IN (SELECT id FROM sessions WHERE owner_user_id = {0})",
                &u,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM subagent_launches WHERE parent_session_id IN (SELECT id FROM sessions WHERE owner_user_id = {0})",
                &u,
            )
            .await?;
            // ② fork 指针切割（fk_sessions_fork_src Restrict：会话级联删除前无引用）
            exec(
                &txn,
                backend,
                "UPDATE sessions SET fork_session_id = NULL WHERE fork_session_id IN (SELECT id FROM sessions WHERE owner_user_id = {0})",
                &u,
            )
            .await?;
            // ③ 授权关系：本账号创建的（fk_grants_creator Restrict）与指向本账号的
            exec(
                &txn,
                backend,
                "DELETE FROM grants WHERE created_by = {0} OR subject_id = {0}",
                &u,
            )
            .await?;
            // ④ 用户行：FK 级联收尾（sessions/api_tokens/user_identities/
            // approval_rules/attachments/team_members）
            exec(&txn, backend, "DELETE FROM users WHERE id = {0}", &u).await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => txn.commit().await.map_err(db_err)?,
            Err(e) => {
                txn.rollback().await.ok();
                return Err(e);
            }
        }
        // A2：批删提交后物理清理 native 派生行（会话行已物理删除）。失败仅告警
        // ——不回滚已提交的删除，残留行由 native GC / 对账兜底。
        if let Some(l) = self.batch_purge_listener()
            && let Err(e) = l.after_batch_purge(&doomed).await
        {
            tracing::warn!(
                user_id = %user_id,
                error = %e,
                "账号批删 native 后置派生清理告警（业务删除已提交）"
            );
        }
        Ok(())
    }

    /// 批删将物理删除的会话清单 `(tenant_id, session_id)`（A2 清理桥入参；
    /// `delete_account` 的会话可跨租户，故带租户维）。
    async fn account_session_ids(&self, user_id: Uuid) -> AppResult<Vec<(Uuid, Uuid)>> {
        let rows = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::OwnerUserId.eq(user_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|m| (m.tenant_id, m.id))
            .collect::<Vec<_>>())
    }

    /// 平台管理员计数（最后一个平台管理员保护，Task 4.4/4.5 消费）。
    pub async fn platform_admin_count(&self) -> AppResult<u64> {
        let count = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::IsPlatformAdmin.eq(true))
            .count(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(count)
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
}

#[cfg(feature = "oidc")]
pub mod oidc;
