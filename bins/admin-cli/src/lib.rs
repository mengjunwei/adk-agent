//! admin-cli 业务库：bootstrap 幂等引导 / 迁移 / 用户管理 / MCP 配置导入（现场加密直写 DB，
//! 不依赖服务在线，§1.2 bins 条目）/ key-rotate / backup 操作指引。
/// 集群诊断与成员运维子命令（挂 lib 供集成测试与 bin 共用；输出豁免见模块内说明）。
pub mod cluster_cmd;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use std::collections::HashMap;
use std::path::Path;
use util::{AppError, AppResult};
use uuid::Uuid;

/// DbErr → AppError 统一映射（域 crate 同款惯例；db-core 不提供 map_db_err）。
fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// 按配置 [database] 段直连业务库（由 main 在 tokio runtime 内调用）。
pub async fn open_db_async(cfg: &config::AppConfig) -> AppResult<db_core::Database> {
    let section = cfg
        .database
        .clone()
        .ok_or_else(|| AppError::Invalid("配置缺 [database] 段".into()))?;
    db_core::Database::connect(&section).await
}

#[derive(Debug, Clone)]
pub struct BootstrapReport {
    pub tenant_id: Uuid,
    pub admin_user_id: Uuid,
    pub created: bool,
}

/// 首次部署引导（幂等可重入，§5.3）：
/// 首租户 + 首管理员（argon2id）+ perm_items 种子（全量、不改既有行）+ 超管角色绑定。
pub async fn run_bootstrap(
    db: &db_core::Database,
    username: &str,
    password: &str,
) -> AppResult<BootstrapReport> {
    if username.is_empty() || password.len() < 8 {
        return Err(AppError::Invalid("用户名非空且口令至少 8 位".into()));
    }
    // ① 首租户（存在即复用——幂等语义的关键：不产生第二租户）
    let existing_tenant = db_entities::tenants::Entity::find()
        .one(db.conn())
        .await
        .map_err(db_err)?;
    let tenant_id = match existing_tenant {
        Some(t) => t.id,
        None => {
            let id = Uuid::now_v7();
            db_entities::tenants::ActiveModel {
                id: Set(id),
                name: Set("default".into()),
                brand_ref: Set(None),
                created_at: Set(chrono::Utc::now()),
            }
            .insert(db.conn())
            .await
            .map_err(db_err)?;
            id
        }
    };
    // ② perm_items 种子：缺失才插入（版本升级追加不改既有行，§5.3）；
    //    V1 权限码扁平（无父子），parent_id 统一 None。
    for code in authz::perms::ALL {
        let exists = db_entities::perm_items::Entity::find()
            .filter(db_entities::perm_items::Column::Code.eq(*code))
            .one(db.conn())
            .await
            .map_err(db_err)?;
        if exists.is_none() {
            db_entities::perm_items::ActiveModel {
                id: Set(Uuid::now_v7()),
                code: Set((*code).to_string()),
                parent_id: Set(None),
            }
            .insert(db.conn())
            .await
            .map_err(db_err)?;
        }
    }
    // ③ 首管理员（已有任何未删管理员即幂等跳过）+ 超管角色 + 绑定
    let existing_admin = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::IsAdmin.eq(true))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .one(db.conn())
        .await
        .map_err(db_err)?;
    match existing_admin {
        Some(u) => Ok(BootstrapReport {
            tenant_id,
            admin_user_id: u.id,
            created: false,
        }),
        None => {
            let hash = util_crypto::password::hash_password(password)?;
            let user_id = Uuid::now_v7();
            db_entities::users::ActiveModel {
                id: Set(user_id),
                tenant_id: Set(tenant_id),
                username: Set(Some(username.into())),
                deleted_username: Set(None),
                password_hash: Set(hash),
                display_name: Set(username.into()),
                is_admin: Set(true),
                created_at: Set(chrono::Utc::now()),
                deleted_at: Set(None),
            }
            .insert(db.conn())
            .await
            .map_err(db_err)?;
            // 超管角色：全权限码 + 绑定
            let role_id = Uuid::now_v7();
            db_entities::roles::ActiveModel {
                id: Set(role_id),
                tenant_id: Set(tenant_id),
                code: Set("superadmin".into()),
            }
            .insert(db.conn())
            .await
            .map_err(db_err)?;
            for code in authz::perms::ALL {
                db_entities::role_permissions::ActiveModel {
                    role_id: Set(role_id),
                    perm_code: Set((*code).to_string()),
                }
                .insert(db.conn())
                .await
                .map_err(db_err)?;
            }
            db_entities::user_roles::ActiveModel {
                user_id: Set(user_id),
                role_id: Set(role_id),
            }
            .insert(db.conn())
            .await
            .map_err(db_err)?;
            Ok(BootstrapReport {
                tenant_id,
                admin_user_id: user_id,
                created: true,
            })
        }
    }
}

pub async fn run_migrate(db: &db_core::Database) -> AppResult<()> {
    db_migration::migrate(db).await
}

// ---- 用户管理 ----

/// 新建普通用户（argon2id；不与本租户既有 username 冲突校验由 UNIQUE(tenant_id, username)
/// 兜底——撞名报 DB_CONSTRAINT）。
pub async fn user_add(
    db: &db_core::Database,
    tenant_id: Uuid,
    username: &str,
    password: &str,
    display: &str,
) -> AppResult<Uuid> {
    let hash = util_crypto::password::hash_password(password)?;
    let id = Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant_id),
        username: Set(Some(username.into())),
        deleted_username: Set(None),
        password_hash: Set(hash),
        display_name: Set(display.into()),
        is_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(db_err)?;
    Ok(id)
}

/// 返回可打印行（username/display/is_admin）。
pub async fn user_list(db: &db_core::Database, tenant_id: Uuid) -> AppResult<Vec<String>> {
    let rows = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(tenant_id))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .all(db.conn())
        .await
        .map_err(db_err)?;
    Ok(rows
        .into_iter()
        .map(|u| {
            format!(
                "{}\t{}\tadmin={}",
                u.username.unwrap_or_default(),
                u.display_name,
                u.is_admin
            )
        })
        .collect())
}

/// enable=false 走软删（username 迁 deleted_username 置 NULL，规范 12）。
pub async fn user_set_enabled(
    db: &db_core::Database,
    tenant_id: Uuid,
    username: &str,
    enable: bool,
) -> AppResult<()> {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(tenant_id))
        .filter(db_entities::users::Column::Username.eq(username))
        .one(db.conn())
        .await
        .map_err(db_err)?
        .ok_or(AppError::NotFound)?;
    // 预取软删双列原值再改（ActiveValue::take 需 &mut，链式临时值写法编译不过）
    let (username_v, deleted_username_v) = (m.username.clone(), m.deleted_username.clone());
    let mut am = m.into_active_model();
    if enable {
        am.deleted_at = Set(None);
        am.username = Set(username_v.or(deleted_username_v));
        am.deleted_username = Set(None);
    } else {
        am.deleted_username = Set(deleted_username_v.or(username_v));
        am.username = Set(None);
        am.deleted_at = Set(Some(chrono::Utc::now()));
    }
    am.update(db.conn()).await.map_err(db_err)?;
    Ok(())
}

pub async fn user_passwd(
    db: &db_core::Database,
    tenant_id: Uuid,
    username: &str,
    password: &str,
) -> AppResult<()> {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(tenant_id))
        .filter(db_entities::users::Column::Username.eq(username))
        .one(db.conn())
        .await
        .map_err(db_err)?
        .ok_or(AppError::NotFound)?;
    let mut am = m.into_active_model();
    am.password_hash = Set(util_crypto::password::hash_password(password)?);
    am.update(db.conn()).await.map_err(db_err)?;
    Ok(())
}

// ---- MCP 导入（JSON/TOML 双格式；直写 DB + KeyProvider 现场加密，§4.1 MCP 行）----
//
// 文件格式（与 mcp import 兼容，密钥字段明文仅在导入瞬间存在内存）：
//   JSON: [{"slug":"fetch","transport":1,"command":"npx","args":[...],
//           "env":{"K":"V"},"base_url":null,"headers":{},"enabled":true}, ...]
//   TOML: [[servers]] 同字段

#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpImportItem {
    pub slug: String,
    pub transport: i16,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 导入文件（按扩展名 .json/.toml 分派）；返回导入条数。upsert 语义天然幂等。
pub async fn mcp_import(db: &db_core::Database, tenant_id: Uuid, path: &str) -> AppResult<usize> {
    let raw = std::fs::read_to_string(Path::new(path))
        .map_err(|e| AppError::Invalid(format!("读取导入文件失败 {path}：{e}")))?;
    let items: Vec<McpImportItem> = if path.ends_with(".toml") {
        #[derive(serde::Deserialize)]
        struct File {
            servers: Vec<McpImportItem>,
        }
        let f: File =
            toml::from_str(&raw).map_err(|e| AppError::Invalid(format!("TOML 解析失败：{e}")))?;
        f.servers
    } else {
        serde_json::from_str(&raw).map_err(|e| AppError::Invalid(format!("JSON 解析失败：{e}")))?
    };
    if items.is_empty() {
        return Err(AppError::Invalid("导入文件为空".into()));
    }
    let key: std::sync::Arc<dyn util_crypto::KeyProvider> =
        std::sync::Arc::new(util_crypto::EnvKeyProvider);
    let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64))); // CLI 场景广播无订阅者，仅满足构造
    let svc = mcp_admin::McpAdminService::new(db.clone(), None, bus, key);
    let mut n = 0;
    for item in items {
        svc.upsert(
            tenant_id,
            mcp_admin::McpServerInput {
                slug: item.slug,
                transport: item.transport,
                command: item.command,
                args: item.args,
                env: item.env,
                base_url: item.base_url,
                headers: item.headers,
                enabled: item.enabled.unwrap_or(true),
            },
        )
        .await?;
        n += 1;
    }
    Ok(n)
}

// ---- key-rotate（新密钥写入 + 旧密钥解密重加密迁移，§6.1）----

#[derive(Debug, Clone)]
pub struct RotateReport {
    pub providers: usize,
    pub mcp_envs: usize,
    pub mcp_headers: usize,
}

/// 密钥轮换：以 old_key 解密、new_key 重加密 llm_providers.api_key_enc 与
/// mcp_servers.env_enc/headers_enc（AAD 保持行绑定不变）。
pub async fn key_rotate(
    db: &db_core::Database,
    old_key: &[u8; 32],
    new_key: &[u8; 32],
) -> AppResult<RotateReport> {
    let mut report = RotateReport {
        providers: 0,
        mcp_envs: 0,
        mcp_headers: 0,
    };
    let providers = db_entities::llm_providers::Entity::find()
        .all(db.conn())
        .await
        .map_err(db_err)?;
    for m in providers {
        if let Some(enc) = m.api_key_enc.clone() {
            let aad = format!("llm_providers:{}:{}", m.tenant_id, m.id);
            let plain = util_crypto::envelope::open(old_key, &enc, aad.as_bytes())?;
            let re = util_crypto::envelope::seal(new_key, &plain, aad.as_bytes())?;
            let mut am = m.into_active_model();
            am.api_key_enc = Set(Some(re));
            am.update(db.conn()).await.map_err(db_err)?;
            report.providers += 1;
        }
    }
    let servers = db_entities::mcp_servers::Entity::find()
        .all(db.conn())
        .await
        .map_err(db_err)?;
    for m in servers {
        let aad = format!("mcp_servers:{}:{}", m.tenant_id, m.slug);
        // 先克隆原值再 into_active_model（ActiveValue 借用与 Set 交错编译不过）
        let env_enc = m.env_enc.clone();
        let headers_enc = m.headers_enc.clone();
        let mut am = m.into_active_model();
        if let Some(enc) = env_enc {
            let plain = util_crypto::envelope::open(old_key, &enc, aad.as_bytes())?;
            am.env_enc = Set(Some(util_crypto::envelope::seal(
                new_key,
                &plain,
                aad.as_bytes(),
            )?));
            report.mcp_envs += 1;
        }
        if let Some(enc) = headers_enc {
            let plain = util_crypto::envelope::open(old_key, &enc, aad.as_bytes())?;
            am.headers_enc = Set(Some(util_crypto::envelope::seal(
                new_key,
                &plain,
                aad.as_bytes(),
            )?));
            report.mcp_headers += 1;
        }
        am.update(db.conn()).await.map_err(db_err)?;
    }
    Ok(report)
}

/// backup 子命令输出（V1 不实现触发本体，输出操作指引——指令钦定的豁免项）。
pub fn backup_guide() -> String {
    [
        "备份与恢复操作指引（V1 手工基线，§5.4）：",
        "  业务 DB：SQLite 执行 `sqlite3 <db> \".backup backup.db\"`；MySQL 用 mysqldump --single-transaction；PG 用 pg_basebackup。每日全量 + WAL/归档日志。",
        "  对象存储：开启版本化桶或每日同步第二桶（含 audit 归档对象 archive/sessions/）。",
        "  节点 Raft 状态：定义为可丢弃重建（从集群快照 + 共享 DB 恢复，步骤见运维手册）。",
        "  恢复演练：restore-verify 将在新版本提供自动化校验；V1 以手工抽样回放验证 digest 为准。",
    ]
    .join("\n")
}
