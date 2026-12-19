//! admin-cli 业务库：bootstrap 幂等引导 / 迁移 / 用户管理 / MCP 配置导入（现场加密直写 DB，
//! 不依赖服务在线，§1.2 bins 条目）/ key-rotate / backup 操作指引。
/// 集群诊断与成员运维子命令（挂 lib 供集成测试与 bin 共用；输出豁免见模块内说明）。
pub mod cluster_cmd;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set, TransactionTrait,
};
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

/// 组织管理服务（CLI 现场构造：判定缓存进程内即弃——CLI 无在线判定）。
pub fn org_service(db: &db_core::Database) -> authz::TenantTeamService {
    let cache = std::sync::Arc::new(kv_memory::MemoryCache::<String, String>::new(1024));
    authz::TenantTeamService::new(
        db.clone(),
        std::sync::Arc::new(authz::GrantsBook::new(db.clone(), cache)),
    )
}

/// 首次部署引导（幂等可重入，§5.3）：首租户（内置角色播种）+ perm_items 种子（只补
/// 缺失的码）+ 首管理员（argon2id）并设为租户管理员与默认团队的团队管理员。
pub async fn run_bootstrap(
    db: &db_core::Database,
    username: &str,
    password: &str,
) -> AppResult<BootstrapReport> {
    if username.is_empty() || password.len() < 8 {
        return Err(AppError::Invalid("用户名非空且口令至少 8 位".into()));
    }
    let org = org_service(db);
    // 首管理员（幂等的关键判别）：已有任何未删平台管理员即跳过建号（②③ 段只补
    // 角色/种子）；全新库走 ⑤ 单事务原子引导（plan Task 4.5：auth.create_account_on
    // + init_tenant_on 同事务，无半初始化中间态）。
    let existing_admin = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::IsPlatformAdmin.eq(true))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .one(db.conn())
        .await
        .map_err(db_err)?;
    if let Some(u) = existing_admin {
        // 幂等：租户（含内置角色）补齐 + perm_items 种子照跑（均幂等）
        let tenant_id = db_entities::tenants::Entity::find()
            .one(db.conn())
            .await
            .map_err(db_err)?
            .map(|t| t.id);
        if let Some(tid) = tenant_id {
            org.ensure_tenant_roles(tid).await?;
        }
        authz::perms::seed_perm_items(db.conn()).await?;
        return Ok(BootstrapReport {
            tenant_id: tenant_id.unwrap_or_default(),
            admin_user_id: u.id,
            created: false,
        });
    }
    // ① perm_items 种子（幂等；事务外——全局目录与引导原子性解耦）
    authz::perms::seed_perm_items(db.conn()).await?;
    // ② 全新库单事务原子引导：create_account_on（平台管理员）+ init_tenant_on
    //    （default 租户 + 内置角色播种 + 默认团队 + 管理员双级成员，plan Task 4.5）
    let key: std::sync::Arc<dyn util_crypto::KeyProvider> =
        std::sync::Arc::new(util_crypto::EnvKeyProvider);
    let auth = authn::AuthService::new(
        db.clone(),
        util_crypto::jwt::JwtIssuer::new(&key.master_key()?),
    );
    let txn = db.conn().begin().await.map_err(db_err)?;
    let result = async {
        let user_id = auth
            .create_account_on(&txn, username, password, Some(username), true)
            .await?;
        let tenant = org
            .init_tenant_on(&txn, "default", Some((user_id, user_id)))
            .await?;
        Ok((user_id, tenant.id))
    }
    .await;
    let (user_id, tenant_id) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = txn.rollback().await;
            return Err(e);
        }
    };
    txn.commit().await.map_err(db_err)?;
    Ok(BootstrapReport {
        tenant_id,
        admin_user_id: user_id,
        created: true,
    })
}

pub async fn run_migrate(db: &db_core::Database) -> AppResult<()> {
    db_migration::migrate(db).await
}

// ---- 用户管理 ----

/// 新建普通用户（全局语义——username 全局唯一，撞名报 DB_CONSTRAINT）并加入
/// 首租户（基础角色 `tenant_member`；CLI 无租户上下文，归属 tenants 首行）。
pub async fn user_add(
    db: &db_core::Database,
    username: &str,
    password: &str,
    display: &str,
) -> AppResult<Uuid> {
    let hash = util_crypto::password::hash_password(password)?;
    let id = Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: Set(id),
        username: Set(Some(username.into())),
        deleted_username: Set(None),
        password_hash: Set(hash),
        display_name: Set(display.into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(db_err)?;
    // QA-DEF-P3-RBAC 一步化邀请：建号即加入首租户默认团队（派生模型——租户
    // 归属从团队归属派生；CLI 无操作人上下文，创建人记为新用户自己）
    let tenant_id = first_tenant_id(db).await?;
    let team = org_service(db).default_team_of(tenant_id).await?;
    let role = org_service(db)
        .list_roles(tenant_id, None)
        .await?
        .into_iter()
        .find(|r| r.code == authz::perms::TEAM_MEMBER)
        .unwrap_or_else(|| panic!("内置角色 team_member 应已播种"))
        .id;
    org_service(db).add_team_member(team, id, role, id).await?;
    Ok(id)
}

/// tenants 首行（CLI 场景单租户语义的归属兜底）。
async fn first_tenant_id(db: &db_core::Database) -> AppResult<Uuid> {
    db_entities::tenants::Entity::find()
        .one(db.conn())
        .await
        .map_err(db_err)?
        .map(|t| t.id)
        .ok_or_else(|| AppError::Invalid("库中无租户（先 bootstrap）".into()))
}

/// 返回可打印行（username/display/platform_admin；全局语义）。
pub async fn user_list(db: &db_core::Database) -> AppResult<Vec<String>> {
    let rows = db_entities::users::Entity::find()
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
                u.is_platform_admin
            )
        })
        .collect())
}

/// enable=false 走软删（username 迁 deleted_username 置 NULL，规范 12），并先清除该用户
/// 的全部成员关系（它若是某租户最后一个租户管理员会被拒）。
pub async fn user_set_enabled(
    db: &db_core::Database,
    username: &str,
    enable: bool,
) -> AppResult<()> {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq(username))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .one(db.conn())
        .await
        .map_err(db_err)?
        .ok_or(AppError::NotFound)?;
    if !enable {
        org_service(db).remove_user_everywhere(m.id).await?;
    }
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

pub async fn user_passwd(db: &db_core::Database, username: &str, password: &str) -> AppResult<()> {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq(username))
        .filter(db_entities::users::Column::DeletedAt.is_null())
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
    /// 显示名（导入 JSON 未带时回退 slug——存量导出文件兼容；serde default 空串）
    #[serde(default)]
    pub display_name: String,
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
/// 按 `--team <uuid>` 导入：MCP servers 归属团队（A1 起 team_id 必填）——
/// 团队行反查租户归属；owner 取团队创建人（CLI 无操作人上下文）。
pub async fn mcp_import(db: &db_core::Database, team_id: Uuid, path: &str) -> AppResult<usize> {
    let team = db_entities::teams::Entity::find_by_id(team_id)
        .one(db.conn())
        .await
        .map_err(db_err)?
        .ok_or_else(|| AppError::Invalid(format!("团队不存在：{team_id}")))?;
    let tenant_id = team.tenant_id;
    let owner = team.created_by;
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
    // 归属租户的默认团队，属主取团队创建人（CLI 无操作人上下文；`--team` 随
    // 团队参数上线后由调用方指定）
    // team_id/owner 已由团队行反查（--team 参数化）
    let mut n = 0;
    for item in items {
        svc.upsert(
            tenant_id,
            team_id,
            owner,
            mcp_admin::McpServerInput {
                slug: item.slug.clone(),
                // 导入 JSON 未带 display_name 时回退 slug（存量导出文件兼容）
                display_name: {
                    let dn = item.display_name.trim().to_string();
                    if dn.is_empty() { item.slug.clone() } else { dn }
                },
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
