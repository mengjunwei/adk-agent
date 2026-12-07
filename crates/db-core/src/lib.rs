//! SeaORM 连接工厂 / 读写双池（设计 §1.2；TenantScope 查询网关由 Task 3 实现）。
//! 分层：本 crate 只依赖 L0（util/config）与 SeaORM，禁止依赖 db-entities 及任何上层。
pub mod tenant;

pub use tenant::{TenantScope, TenantScoped};

use sea_orm::{
    ConnectOptions, ConnectionTrait, Database as SeaDatabase, DatabaseBackend, DatabaseConnection,
    Statement,
};
use util::{AppError, AppResult};

/// 数据库门面：读写双池（SQLite 写池=1，见 `PoolRole`）。
///
/// - `conn()` 返回写连接：事务与全部写入走此池；
/// - `read_conn()` 返回读连接：列表/回放等只读路径；
///   L2 读写分离上线后由副本 DSN 装配（接口不变，设计 §2.4）。
#[derive(Clone, Debug)]
pub struct Database {
    write: DatabaseConnection,
    read: DatabaseConnection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PoolRole {
    Write,
    Read,
}

impl Database {
    /// 连接工厂：按 `cfg.backend` 选择后端（编译期 feature 门控）。
    ///
    /// SQLite：写池 max=1（WAL 单写者，设计风险表）、busy_timeout、journal_mode=WAL、
    /// foreign_keys=ON；读池独立连接（WAL 下多读者并发合法）。
    pub async fn connect(cfg: &config::DatabaseSection) -> AppResult<Self> {
        let backend = parse_backend(&cfg.backend)?;
        let dsn = normalize_dsn(backend, &cfg.dsn)?;
        let write = connect_pool(backend, &dsn, PoolRole::Write).await?;
        let read = connect_pool(backend, &dsn, PoolRole::Read).await?;
        if backend == DatabaseBackend::Sqlite {
            apply_sqlite_pragmas(&write).await?;
            // 读池同刷（流程测试修正）：busy_timeout/foreign_keys 是连接级参数——
            // 读池连接此前无 busy_timeout 兜底，checkpoint 等窗口期读竞争直接报锁
            apply_sqlite_pragmas(&read).await?;
        }
        Ok(Self { write, read })
    }

    /// 写连接（事务与写入路径）。
    pub fn conn(&self) -> &DatabaseConnection {
        &self.write
    }

    /// 读连接（只读路径；读写分离预留）。
    pub fn read_conn(&self) -> &DatabaseConnection {
        &self.read
    }

    /// 后端方言探测。
    pub fn backend(&self) -> DatabaseBackend {
        self.write.get_database_backend()
    }
}

/// test-support 夹具：临时文件 SQLite（读写双池共享同一文件，WAL 开启）。
/// 文件名用 UUIDv7 防并行测试互踩；测试进程退出后残留文件由 CI 临时目录清理。
#[cfg(feature = "test-support")]
impl Database {
    pub async fn test_sqlite() -> AppResult<Self> {
        let file =
            std::env::temp_dir().join(format!("adk-test-{}.db", uuid::Uuid::now_v7().simple()));
        // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠并以 sqlite:/// 引导绝对路径
        let path = file.to_string_lossy().replace('\\', "/");
        let cfg = config::DatabaseSection {
            backend: "sqlite".into(),
            dsn: format!("sqlite:///{path}?mode=rwc"),
        };
        Self::connect(&cfg).await
    }
}

/// 编译期 feature 门控的后端解析：未编译进二进制的后端一律 Invalid。
fn parse_backend(s: &str) -> AppResult<DatabaseBackend> {
    match s {
        "sqlite" if cfg!(feature = "sqlite") => Ok(DatabaseBackend::Sqlite),
        "mysql" if cfg!(feature = "mysql") => Ok(DatabaseBackend::MySql),
        "postgres" if cfg!(feature = "postgres") => Ok(DatabaseBackend::Postgres),
        other => Err(AppError::Invalid(format!(
            "数据库后端 {other} 不可用（feature 未编译入本二进制）"
        ))),
    }
}

/// DSN 规范化：SQLite 空 dsn 取默认文件名（solo 零配置）；MySQL/PG 必须显式 DSN。
fn normalize_dsn(backend: DatabaseBackend, dsn: &str) -> AppResult<String> {
    match backend {
        DatabaseBackend::Sqlite => {
            if dsn.is_empty() {
                Ok("sqlite://adk-agent.db?mode=rwc".into()) // 桌面内嵌由装配层传数据目录完整 DSN
            } else {
                Ok(dsn.to_string())
            }
        }
        _ => {
            if dsn.is_empty() {
                Err(AppError::Invalid(
                    "mysql/postgres 后端必须配置非空 dsn".into(),
                ))
            } else {
                Ok(dsn.to_string())
            }
        }
    }
}

/// 按角色建池。SQLite 写池=1；其余后端写池 8 / 读池 8（可按部署调参，写此为 V1 基线）。
async fn connect_pool(
    backend: DatabaseBackend,
    dsn: &str,
    role: PoolRole,
) -> AppResult<DatabaseConnection> {
    let max = match (backend, role) {
        (DatabaseBackend::Sqlite, PoolRole::Write) => 1, // WAL 单写者：写池=1（设计风险表）
        (DatabaseBackend::Sqlite, PoolRole::Read) => 4,
        _ => 8,
    };
    let mut opts = ConnectOptions::new(dsn.to_string());
    opts.max_connections(max)
        .min_connections(1)
        .sqlx_logging(false);
    SeaDatabase::connect(opts)
        .await
        .map_err(|e| AppError::Database(format!("数据库连接失败（{backend:?}）：{e}")))
}

/// 显式落实 SQLite 关键 PRAGMA（sqlx 默认已较保守，此处双保险并文档化）：
/// WAL 持久化进文件头（一次设置全库生效）；busy_timeout/foreign_keys 为连接级，
/// sqlx 连接选项默认同样开启，兜底再执行一遍防配置漂移。
async fn apply_sqlite_pragmas(write: &DatabaseConnection) -> AppResult<()> {
    for sql in [
        "PRAGMA journal_mode=WAL;",
        "PRAGMA synchronous=NORMAL;",
        "PRAGMA busy_timeout=5000;",
        "PRAGMA foreign_keys=ON;",
    ] {
        write
            .execute_raw(Statement::from_string(DatabaseBackend::Sqlite, sql))
            .await
            .map_err(|e| AppError::Database(format!("PRAGMA 执行失败（{sql}）：{e}")))?;
    }
    Ok(())
}
