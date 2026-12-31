//! SeaORM 连接工厂 / 读写双池（设计 §1.2；TenantScope 查询网关由 Task 3 实现）。
//! 分层：本 crate 只依赖 L0（util/config）与 SeaORM，禁止依赖 db-entities 及任何上层。
pub mod dialect;
pub mod purge;
pub mod tenant;

pub use dialect::{ctx_origin_filter_sql, ctx_origin_not_subagent, json_path_text, json_text_like};
pub use purge::{BatchPurgeFuture, SessionBatchPurgeListener};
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

    /// 关闭底层连接池（供测试/显式生命周期收尾后删除临时 SQLite 文件；克隆句柄共享同一池）。
    pub async fn close(&self) {
        let _ = self.write.close_by_ref().await;
        let _ = self.read.close_by_ref().await;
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
        let dsn = format!("sqlite:///{path}?mode=rwc");
        // 测试形态专用：双池各自 **max=1**（生产池 4/8 的池内轮转在 WAL 下存在
        // 「写连接 Ok 返回、他连接读快照滞后」的可见性窗口——shell_standing/
        // 快照测试偶发「落库成功但读 0」实证）。测试夹具无并发吞吐诉求，
        // 单连接=确定性写读，根治该家族偶发；生产池裁定不动。
        let mut opts = sea_orm::ConnectOptions::new(dsn);
        opts.max_connections(1).min_connections(1);
        let write = SeaDatabase::connect(opts.clone())
            .await
            .map_err(|e| AppError::Database(format!("数据库连接失败（sqlite）：{e}")))?;
        // 读池=写池 Clone（共享同一连接集——双连接集在 WAL 下存在跨连接快照
        // 滞后窗口：写池 INSERT 提交后读池偶发读不到，正是 shell_standing/快照
        // 两族偶发的机制。测试无并发读写吞吐诉求，共享连接集=确定性写读）
        let read = write.clone();
        apply_sqlite_pragmas(&write).await?;
        apply_sqlite_pragmas(&read).await?;
        Ok(Self { write, read })
    }
}

/// 编译期 feature 门控的后端解析：未编译进二进制的后端一律 Invalid。
/// MySQL 支持已下线（owner 2026-12-31 裁定）：`mysql` 显式拒绝并给出明确文案，
/// 仅保留 sqlite / postgres 两方言。
fn parse_backend(s: &str) -> AppResult<DatabaseBackend> {
    match s {
        "sqlite" if cfg!(feature = "sqlite") => Ok(DatabaseBackend::Sqlite),
        "postgres" if cfg!(feature = "postgres") => Ok(DatabaseBackend::Postgres),
        "mysql" => Err(AppError::Invalid(
            "数据库后端 mysql 已下线（仅支持 sqlite/postgres）".into(),
        )),
        other => Err(AppError::Invalid(format!(
            "数据库后端 {other} 不可用（feature 未编译入本二进制）"
        ))),
    }
}

/// DSN 规范化：SQLite 空 dsn 取默认文件名（solo 零配置）；PG 必须显式 DSN。
fn normalize_dsn(backend: DatabaseBackend, dsn: &str) -> AppResult<String> {
    match backend {
        DatabaseBackend::Sqlite => {
            if dsn.is_empty() {
                Ok("sqlite://adk-agent.db?mode=rwc".into()) // 桌面内嵌由装配层传数据目录完整 DSN
            } else {
                Ok(dsn.to_string())
            }
        }
        DatabaseBackend::Postgres => {
            if dsn.is_empty() {
                Err(AppError::Invalid("postgres 后端必须配置非空 dsn".into()))
            } else {
                Ok(dsn.to_string())
            }
        }
        // MySQL 支持已下线（parse_backend 已拒绝）；其余未知后端 fail-fast
        _ => unreachable!("MySQL 支持已下线（仅支持 sqlite/postgres）"),
    }
}

/// 按角色建池。SQLite WAL 标准多连接形态（写 4 / 读 8）；PG 写 8 / 读 8。
///
/// SQLite 池参数依据（池饥饿事故复盘，2026-12-07）：
/// - 原写池 max=1（"WAL 单写者"过度保守）是单点放大器——唯一连接被任何慢事件
///   （磁盘忙/checkpoint/借出挂起）占住时，全库写冻结，acquire 排队 5~27s 直至
///   30s 超时以 session.backend_error 击落 run（server.log 00:45/00:51/02:09 三例）。
///   WAL 本身允许多写连接，写写竞争由 busy_timeout 串行化兜底；ordinal 续号的
///   同会话并发由租约挡（transcript.append 并发约定），跨会话写互不冲突。
/// - 读池 4→8：回放/列表/SSE 消费的并发余量。
/// - acquire_timeout 显式 10s（sqlx 默认 30s）：排队即故障信号，快速失败交上层
///   报错重试，不把用户 run 拖满 30s。
async fn connect_pool(
    backend: DatabaseBackend,
    dsn: &str,
    role: PoolRole,
) -> AppResult<DatabaseConnection> {
    let max = match (backend, role) {
        (DatabaseBackend::Sqlite, PoolRole::Write) => 4,
        (DatabaseBackend::Sqlite, PoolRole::Read) => 8,
        _ => 8,
    };
    SeaDatabase::connect(pool_options(dsn, max))
        .await
        .map_err(|e| AppError::Database(format!("数据库连接失败（{backend:?}）：{e}")))
}

/// 池连接参数构造（`connect_pool` 的纯函数化拆分——sqlx 慢查询可观测配置面）：
/// - 普通语句日志静音（`sqlx_logging(true)` + level=Off——sqlx 0.9 语句日志直连
///   tracing，true 才不触发 `disable_statement_logging` 连锁关停慢语句通道）；
/// - 慢语句 >500ms 以 WARN 落日志（sqlx stmt_slow——比常规 1s 档更灵敏，池批裁定），
///   与池慢获取告警（sqlx 池 acquire 超时 warn）互补定位长持连接的持有者；
/// - acquire_timeout 10s（排队即故障信号，快速失败交上层）。
///
/// 配置面守卫测试（本文件 `pool_options_keep_slow_query_observability`）断言产物，
/// 防后续改动静默关停可观测通道。
fn pool_options(dsn: &str, max: u32) -> ConnectOptions {
    let mut opts = ConnectOptions::new(dsn.to_string());
    opts.max_connections(max)
        .min_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .sqlx_logging(true)
        .sqlx_logging_level(log::LevelFilter::Off)
        .sqlx_slow_statements_logging_settings(
            log::LevelFilter::Warn,
            std::time::Duration::from_millis(500),
        );
    opts
}

impl Database {
    /// 池健康哨兵（排障仪器，装配层启动）：每 60s 双池各执行一条轻查询并计时——
    /// 超 2s 打 WARN 带池名。池慢获取告警（sqlx）不带池标识，本哨兵在下次故障
    /// 发生时直接指认哪个池在饿，持有者线索与 [`PoolProbe`] 互相印证。
    pub fn spawn_pool_sentinels(&self) {
        for (role, conn) in [("write", &self.write), ("read", &self.read)] {
            let conn = conn.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await; // 首个 tick 立即到，跳过
                loop {
                    tick.tick().await;
                    let started = std::time::Instant::now();
                    let stmt = Statement::from_string(conn.get_database_backend(), "SELECT 1");
                    let probe = conn.query_one_raw(stmt).await;
                    let ms = started.elapsed().as_millis() as u64;
                    match probe {
                        Ok(_) if ms > 2000 => {
                            tracing::warn!(
                                pool = role,
                                elapsed_ms = ms,
                                "db 池哨兵探针慢（连接获取/执行超 2s）"
                            );
                        }
                        Err(e) => {
                            tracing::warn!(pool = role, error = %e, "db 池哨兵探针失败");
                        }
                        _ => {}
                    }
                }
            });
        }
    }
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

/// 连接池消费点计时探针（排障仪器）：构造即计时、Drop 落 info 日志——
/// 函数内任意提前返回（`?`）均会触发 Drop，天然覆盖全部出口。
/// 池慢获取（acquired_after_secs）发生时，时间窗内活跃的探针即持有者。
pub struct PoolProbe {
    op: &'static str,
    started: std::time::Instant,
}

impl PoolProbe {
    pub fn new(op: &'static str) -> Self {
        Self {
            op,
            started: std::time::Instant::now(),
        }
    }
}

impl Drop for PoolProbe {
    fn drop(&mut self) {
        let ms = self.started.elapsed().as_millis() as u64;
        if ms >= 200 {
            tracing::info!(op = self.op, elapsed_ms = ms, "db 消费点慢窗口");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 池可观测配置面守卫（防漂移）：sqlx 慢语句 WARN 通道（>500ms）与快速失败
    /// acquire_timeout（10s）不得被后续改动静默关停——池饥饿事故复盘（2026-12-07）
    /// 的排障仪器面。sqlx 0.9 语句日志直连 tracing（logger.rs `private_tracing_
    /// dynamic_event!`），`sqlx_logging(true)` 是慢语句通道的前置开关（false 会连
    /// 锁 `disable_statement_logging`），普通语句 level=Off 防 INFO 刷屏。
    #[test]
    fn pool_options_keep_slow_query_observability() {
        let opts = pool_options("sqlite://guard.db?mode=rwc", 4);
        assert_eq!(opts.get_max_connections(), Some(4), "写池容量（池批裁定）");
        assert_eq!(opts.get_min_connections(), Some(1));
        assert_eq!(
            opts.get_acquire_timeout(),
            Some(std::time::Duration::from_secs(10)),
            "acquire_timeout 10s 快速失败档"
        );
        assert!(opts.get_sqlx_logging(), "false 会连锁关停慢语句通道");
        assert_eq!(
            opts.get_sqlx_logging_level(),
            log::LevelFilter::Off,
            "普通语句日志静音"
        );
        let (level, threshold) = opts.get_sqlx_slow_statements_logging_settings();
        assert_eq!(level, log::LevelFilter::Warn, "慢语句 WARN 档");
        assert_eq!(
            threshold,
            std::time::Duration::from_millis(500),
            "慢语句阈值 500ms（比 1s 常规档更灵敏）"
        );
    }
}
