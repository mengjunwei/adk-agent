//! admin-cli 入口：bootstrap / migrate / user / mcp / key-rotate / backup / cluster。
#![allow(clippy::print_stdout, clippy::print_stderr)] // bin 豁免输出（lib crate 无 print 限制）
use clap::{Parser, Subcommand};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use util::{AppError, AppResult};
use uuid::Uuid;

#[derive(Parser, Debug)]
struct Cli {
    /// 配置文件路径（定位数据库；集群库同样经配置 DSN 直连）
    #[arg(long)]
    config: Option<String>,
    /// 在线模式增强：目标服务端 base-url；存在时 mcp 子命令先 GET /api/health
    /// 校验能力清单再提示（提示性，不阻断直写——直写模式不依赖服务在线，§1.2）
    #[arg(long)]
    server: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 首次部署引导（幂等可重入）
    Bootstrap {
        #[arg(long)]
        username: String,
        #[arg(long)]
        password: String,
    },
    /// 执行数据库迁移
    Migrate,
    /// 用户管理
    User {
        #[command(subcommand)]
        action: UserAction,
    },
    /// MCP server 配置管理（直写 DB，不依赖服务在线）
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// 密钥轮换（旧密钥解密 → 新密钥重加密）
    KeyRotate {
        #[arg(long)]
        new_key: String,
    },
    /// 备份操作指引（V1 不实现触发本体）
    Backup,
    /// 集群成员表运维（status/join/leave，直读/直写共享 DB nodes 表；P5 起
    /// raft/gossip 退役，成员表即集群事实源）
    Cluster(admin_cli::cluster_cmd::ClusterCli),
}

#[derive(Subcommand, Debug)]
enum UserAction {
    Add {
        #[arg(long)]
        username: String,
        #[arg(long)]
        password: String,
        #[arg(long, default_value = "")]
        display: String,
    },
    List,
    Passwd {
        #[arg(long)]
        username: String,
        #[arg(long)]
        password: String,
    },
    Enable {
        #[arg(long)]
        username: String,
    },
    Disable {
        #[arg(long)]
        username: String,
    },
}

#[derive(Subcommand, Debug)]
enum McpAction {
    Add {
        #[arg(long)]
        slug: String,
        #[arg(long)]
        transport: i16,
        #[arg(long)]
        command: Option<String>,
        #[arg(long)]
        arg: Vec<String>,
        #[arg(long)]
        env: Vec<String>, // KEY=VALUE 可多次
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        header: Vec<String>, // KEY=VALUE 可多次
    },
    List,
    Patch {
        #[arg(long)]
        slug: String,
        #[arg(long)]
        command: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        enable: Option<bool>,
    },
    Enable {
        #[arg(long)]
        slug: String,
        #[arg(long)]
        on: bool,
    },
    Probe {
        #[arg(long)]
        slug: String,
    },
    /// 从 JSON/TOML 文件批量导入（格式见 admin_cli::McpImportItem 文档）；
    /// A1 起归属团队（--team <uuid>，plan Task 4.5）
    Import {
        #[arg(long)]
        path: String,
        #[arg(long)]
        team: Uuid,
    },
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let rt = tokio::runtime::Runtime::new()
        .ok()
        .unwrap_or_else(|| panic!("tokio runtime 创建失败"));
    match rt.block_on(run(cli)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            let env = util::ErrorEnvelope::from(e);
            eprintln!("执行失败：[{}] {}", env.code, env.message);
            std::process::ExitCode::FAILURE
        }
    }
}

fn parse_kv(pairs: &[String]) -> std::collections::HashMap<String, String> {
    pairs
        .iter()
        .filter_map(|p| {
            p.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// §1.3 admin-cli 行：mcp 子命令在线模式能力校验。`--server` 缺省（V1 主路径）按
/// 直写 DB 执行并打印提示；存在时先 GET /api/health 校验能力清单再提示——校验为
/// 提示性（服务不可达/能力缺失均不阻断，直写模式本不依赖服务在线）。
async fn check_server_capability(server: Option<&str>) {
    let Some(url) = server else {
        println!("未指定 --server，按直写 DB 模式执行");
        return;
    };
    #[derive(serde::Deserialize)]
    struct HealthDto {
        capabilities: Vec<String>,
    }
    let endpoint = format!("{}/api/health", url.trim_end_matches('/'));
    match reqwest::get(&endpoint).await {
        Ok(resp) => match resp.json::<HealthDto>().await {
            Ok(h) if h.capabilities.iter().any(|c| c == "mcp") => {
                println!("目标服务能力校验通过（capabilities={:?}）", h.capabilities);
            }
            Ok(h) => println!(
                "警告：目标服务能力清单不含 mcp（capabilities={:?}），直写配置可能不生效",
                h.capabilities
            ),
            Err(e) => println!("警告：health 响应解析失败（{e}），仍按直写执行"),
        },
        Err(e) => println!("警告：目标服务不可达（{e}），仍按直写执行"),
    }
}

async fn run(cli: Cli) -> AppResult<()> {
    // P5 起全部子命令（含 cluster）都走直写 DB 分派——cluster 成员表即共享 DB
    // nodes 表，与 bootstrap/migrate/user 等同一开库路径
    run_direct(cli).await
}

/// 直写 DB 子命令分派（bootstrap/migrate/user/mcp/key-rotate/backup/cluster；先按配置开库）。
async fn run_direct(cli: Cli) -> AppResult<()> {
    let cfg = config::load(cli.config.as_deref())?;
    cfg.validate()?;
    let db = admin_cli::open_db_async(&cfg).await?;
    match cli.cmd {
        Cmd::Cluster(cluster) => cluster.command.run(&db).await?,
        Cmd::Bootstrap { username, password } => {
            let r = admin_cli::run_bootstrap(&db, &username, &password).await?;
            println!(
                "bootstrap 完成：tenant={} admin={} created={}",
                r.tenant_id, r.admin_user_id, r.created
            );
        }
        Cmd::Migrate => {
            admin_cli::run_migrate(&db).await?;
            println!("迁移完成（恒建全表，feature 不裁 schema）");
        }
        Cmd::User { action } => match action {
            UserAction::Add {
                username,
                password,
                display,
            } => {
                let id = admin_cli::user_add(&db, &username, &password, &display).await?;
                println!("用户已创建：{id}");
            }
            UserAction::List => {
                for line in admin_cli::user_list(&db).await? {
                    println!("{line}");
                }
            }
            UserAction::Passwd { username, password } => {
                admin_cli::user_passwd(&db, &username, &password).await?;
                println!("口令已更新");
            }
            UserAction::Enable { username } => {
                admin_cli::user_set_enabled(&db, &username, true).await?;
                println!("用户已启用");
            }
            UserAction::Disable { username } => {
                admin_cli::user_set_enabled(&db, &username, false).await?;
                println!("用户已停用（disabled_at 置值，可经 Enable 恢复）");
            }
        },
        Cmd::Mcp { action } => {
            check_server_capability(cli.server.as_deref()).await;
            match action {
                McpAction::Add {
                    slug,
                    transport,
                    command,
                    arg,
                    env,
                    base_url,
                    header,
                } => {
                    let tenant = first_tenant(&db).await?;
                    let key = std::sync::Arc::new(util::crypto::EnvKeyProvider);
                    let bus = bus::EventBus::new(std::sync::Arc::new(
                        kv_core::memory::MemoryPubSub::new(64),
                    ));
                    let svc = mcp::admin::McpAdminService::new(db.clone(), None, bus, key);
                    // 归属租户的默认团队，属主取团队创建人（mcp import 同口径）
                    let org = admin_cli::org_service(&db);
                    let team = org.default_team(tenant).await?;
                    svc.upsert(
                        tenant,
                        team.id,
                        team.created_by,
                        mcp::admin::McpServerInput {
                            display_name: slug.clone(),
                            slug,
                            transport,
                            command,
                            args: arg,
                            env: parse_kv(&env),
                            base_url,
                            headers: parse_kv(&header),
                            enabled: true,
                        },
                    )
                    .await?;
                    println!("mcp server 已写入（env/headers 已现场加密）");
                }
                McpAction::List => {
                    let tenant = first_tenant(&db).await?;
                    let key = std::sync::Arc::new(util::crypto::EnvKeyProvider);
                    let bus = bus::EventBus::new(std::sync::Arc::new(
                        kv_core::memory::MemoryPubSub::new(64),
                    ));
                    let svc = mcp::admin::McpAdminService::new(db.clone(), None, bus, key);
                    for s in svc.list(tenant).await? {
                        println!(
                            "{}\ttransport={}\tenabled={}\tenv_mask={:?}",
                            s.slug, s.transport, s.enabled, s.env_mask
                        );
                    }
                }
                McpAction::Patch {
                    slug,
                    command,
                    base_url,
                    enable,
                } => {
                    let tenant = first_tenant(&db).await?;
                    let id = mcp_id_by_slug(&db, tenant, &slug).await?;
                    let key = std::sync::Arc::new(util::crypto::EnvKeyProvider);
                    let bus = bus::EventBus::new(std::sync::Arc::new(
                        kv_core::memory::MemoryPubSub::new(64),
                    ));
                    let svc = mcp::admin::McpAdminService::new(db.clone(), None, bus, key); // 直写模式不做运行时探测
                    svc.patch(
                        tenant,
                        id,
                        mcp::admin::McpServerPatch {
                            // CLI patch 无 display_name 参数：不触碰该列
                            display_name: None,
                            command,
                            args: None,
                            env: None,
                            base_url,
                            headers: None,
                            enabled: enable,
                        },
                    )
                    .await?;
                    println!("已更新（失效广播已发出）");
                }
                McpAction::Enable { slug, on } => {
                    let tenant = first_tenant(&db).await?;
                    let id = mcp_id_by_slug(&db, tenant, &slug).await?;
                    let key = std::sync::Arc::new(util::crypto::EnvKeyProvider);
                    let bus = bus::EventBus::new(std::sync::Arc::new(
                        kv_core::memory::MemoryPubSub::new(64),
                    ));
                    let svc = mcp::admin::McpAdminService::new(db.clone(), None, bus, key);
                    svc.set_enabled(tenant, id, on).await?;
                    println!("enabled={on}");
                }
                McpAction::Probe { slug } => {
                    let tenant = first_tenant(&db).await?;
                    let id = mcp_id_by_slug(&db, tenant, &slug).await?;
                    let runtime = std::sync::Arc::new(mcp::admin::KernelMcpRuntime); // probe 经内核 build_toolset + probe
                    let key = std::sync::Arc::new(util::crypto::EnvKeyProvider);
                    let bus = bus::EventBus::new(std::sync::Arc::new(
                        kv_core::memory::MemoryPubSub::new(64),
                    ));
                    let svc = mcp::admin::McpAdminService::new(db.clone(), Some(runtime), bus, key);
                    let report = svc.probe(tenant, id).await?;
                    println!(
                        "ok={} message={} models={:?}",
                        report.ok, report.message, report.models
                    );
                }
                McpAction::Import { path, team } => {
                    let n = admin_cli::mcp_import(&db, team, &path).await?;
                    println!("已导入 {n} 条到团队 {team}（upsert 幂等）");
                }
            }
        }
        Cmd::KeyRotate { new_key } => {
            use util::crypto::KeyProvider;
            let old = util::crypto::EnvKeyProvider.master_key()?;
            let new = hex::decode(&new_key)
                .map_err(|e| AppError::Invalid(format!("new_key 非法 hex：{e}")))?;
            let new: [u8; 32] = new.try_into().map_err(|v: Vec<u8>| {
                AppError::Invalid(format!("需要 32 字节，实际 {}", v.len()))
            })?;
            let r = admin_cli::key_rotate(&db, &old, &new).await?;
            println!(
                "轮换完成：providers={} mcp_envs={} mcp_headers={}",
                r.providers, r.mcp_envs, r.mcp_headers
            );
            println!("后续步骤：更新 ADK_MASTER_KEY 环境变量为 new_key 后重启服务。");
        }
        Cmd::Backup => {
            println!("{}", admin_cli::backup_guide());
        }
    }
    Ok(())
}

async fn first_tenant(db: &db_core::Database) -> AppResult<uuid::Uuid> {
    let t = db_entities::tenants::Entity::find()
        .one(db.conn())
        .await
        .map_err(db_err)?;
    t.map(|t| t.id)
        .ok_or_else(|| AppError::Invalid("系统未初始化：先执行 bootstrap".into()))
}

async fn mcp_id_by_slug(
    db: &db_core::Database,
    tenant: uuid::Uuid,
    slug: &str,
) -> AppResult<uuid::Uuid> {
    let m = db_entities::mcp_servers::Entity::find()
        .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant))
        .filter(db_entities::mcp_servers::Column::Slug.eq(slug))
        .one(db.conn())
        .await
        .map_err(db_err)?;
    m.map(|m| m.id).ok_or(AppError::NotFound)
}

/// DbErr → AppError 统一映射（域 crate 同款惯例；db-core 不提供 map_db_err）。
fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}
