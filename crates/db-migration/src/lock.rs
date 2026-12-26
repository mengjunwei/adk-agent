//! 迁移并发串行化：PG 会话级 `pg_advisory_lock` RAII 锁 + 统一「先取锁→跑迁移→
//! 无论成败都解锁」包裹（QA P1 A1 已 CONFIRMED 的空库多进程同时首启
//! `seaql_migrations` 建表竞态修法；SQLite 单写者 + busy_timeout 已覆盖并发首启，
//! 零改动）。
//!
//! 锁语义要点（选「会话级锁 + 专用物理连接」而非 `pg_advisory_xact_lock` 外层事务）：
//! - PG advisory lock 是**数据库级互斥键**：同键 `pg_advisory_lock` 在任何会话上
//!   互斥。迁移语句本身跑在池内其他连接/其他事务（`Migrator::up` 逐迁移
//!   `db.begin()`）也没关系——所有进程都遵守「先取同键锁再迁移」即整体串行。
//! - 任务点名的风险：`pg_advisory_xact_lock` 必须由**外层事务**包住 `Migrator::up`
//!   才成立，而 SeaORM 的 `Migrator::up` 内部自己开事务、逐迁移取池连接，外层
//!   事务锁不住全部迁移语句（另起连接 → 锁不到）。故改用会话级锁 + 同一物理
//!   连接持锁覆盖整个 `migrate()` 窗口。
//! - RAII：`acquire` 在专用连接上 `pg_advisory_lock` 并 `close_on_drop()`；正常
//!   路径显式 `pg_advisory_unlock` 后归还连接；解锁失败/迁移 panic 或 future 被
//!   取消（未走显式解锁）时 Drop 关闭**物理连接**——PG 会话结束自动释放该会话
//!   持有的 advisory lock，绝不把带锁连接留回池（那会让池内连接永久持有锁）。

use std::future::Future;

use util::{AppError, AppResult};

/// PG 固定 advisory lock 键：只覆盖本 crate 的 SeaORM 迁移链（业务表迁移）。
/// 与框架 `PostgresRunStore`/`PostgresApprovalStore` 迁移自带锁键（`729_417_365_001`，
/// 见 `native_kernel/stores.rs` `STEER_PG_MIGRATION_LOCK` 同族）刻意不同——
/// 两把锁保护不同表组，互不干扰也不重复串行。
#[cfg(feature = "postgres")]
pub const PG_MIGRATION_SESSION_LOCK: i64 = 729_417_365_777;

/// 取锁/解锁动作抽象：生产实现 [`PgMigrationLock`]，单测用替身断言顺序、
/// 互斥与失败分支（真 PG 并发首启效果由 WSL 三节点 A1 空库冷启实测）。
#[async_trait::async_trait]
pub trait MigrationLock: Send {
    /// 取锁（幂等：已持锁时 no-op）。
    async fn acquire(&mut self) -> AppResult<()>;
    /// 显式解锁（幂等可重入：内部持 `Option`，二次调用无副作用）。
    async fn unlock(&mut self) -> AppResult<()>;
}

/// PG 迁移专用物理连接上的会话级 advisory lock。
///
/// `new` 只记后端，不碰连接；`acquire` 才取连接并加锁（便于包裹函数统一编排
/// 「acquire → body → unlock」，也是单测可替换的边界）。
pub struct PgMigrationLock {
    /// 目标库是否 PG 后端（编译期无关，运行期判定）。
    postgres_backend: bool,
    #[cfg(feature = "postgres")]
    pool: Option<sqlx::PgPool>,
    #[cfg(feature = "postgres")]
    conn: Option<sqlx::pool::PoolConnection<sqlx::Postgres>>,
}

impl PgMigrationLock {
    /// 按 `db` 后端构造：非 PG 为零动作句柄，PG 记写池（同一池 = 与 `Migrator::up`
    /// 同一数据库，advisory lock 作用域才覆盖迁移目标库）。
    pub fn new(db: &db_core::Database) -> Self {
        let postgres_backend = db.backend() == sea_orm::DatabaseBackend::Postgres;
        #[cfg(feature = "postgres")]
        {
            let pool = if postgres_backend {
                Some(db.conn().get_postgres_connection_pool().clone())
            } else {
                None
            };
            Self {
                postgres_backend,
                pool,
                conn: None,
            }
        }
        #[cfg(not(feature = "postgres"))]
        {
            Self { postgres_backend }
        }
    }
}

#[async_trait::async_trait]
impl MigrationLock for PgMigrationLock {
    async fn acquire(&mut self) -> AppResult<()> {
        #[cfg(feature = "postgres")]
        {
            if self.conn.is_some() {
                return Ok(()); // 已持锁：幂等
            }
            if !self.postgres_backend {
                return Ok(()); // 非 PG 后端：零动作
            }
            let Some(pool) = self.pool.clone() else {
                return Ok(()); // 双保险（new 保证非 PG 时 pool=None）
            };
            let mut conn = pool
                .acquire()
                .await
                .map_err(|e| AppError::Database(format!("PG 迁移锁取连接失败：{e}")))?;
            // Drop 兜底：未显式解锁即关闭物理连接（会话结束自动释放 advisory lock）。
            conn.close_on_drop();
            sqlx::query("SELECT pg_advisory_lock($1)")
                .bind(PG_MIGRATION_SESSION_LOCK)
                .execute(&mut *conn)
                .await
                .map_err(|e| AppError::Database(format!("pg_advisory_lock 失败：{e}")))?;
            self.conn = Some(conn);
            Ok(())
        }
        #[cfg(not(feature = "postgres"))]
        {
            if self.postgres_backend {
                // postgres feature 未编译却装配到 PG 后端（装配面误配）：fail-closed，
                // 不静默无锁迁移（那正是空库首启竞态）。
                return Err(AppError::Database(
                    "PG 迁移需要 db-migration 的 postgres feature".into(),
                ));
            }
            Ok(()) // SQLite/MySQL：零动作
        }
    }

    async fn unlock(&mut self) -> AppResult<()> {
        #[cfg(feature = "postgres")]
        {
            let Some(mut conn) = self.conn.take() else {
                return Ok(()); // 未持锁/已解锁：幂等
            };
            let res = sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(PG_MIGRATION_SESSION_LOCK)
                .execute(&mut *conn)
                .await;
            match res {
                Ok(_) => Ok(()),
                Err(e) => {
                    // 解锁语句失败：关物理连接兜底（绝不把带锁连接留回池）。
                    let _ = conn.close().await;
                    Err(AppError::Database(format!("pg_advisory_unlock 失败：{e}")))
                }
            }
        }
        #[cfg(not(feature = "postgres"))]
        {
            Ok(())
        }
    }
}

/// 「acquire → 跑迁移体 → 无论成败都 unlock」的统一包裹（单测直接驱动本函数断言
/// 顺序、互斥与失败分支；`migrate()` 与测试共用同一编排）。
pub async fn migrate_with_lock<L, Fut>(mut lock: L, body: Fut) -> AppResult<()>
where
    L: MigrationLock,
    Fut: Future<Output = AppResult<()>>,
{
    lock.acquire().await?;
    let result = body.await;
    if let Err(e) = lock.unlock().await {
        // 解锁失败不覆盖迁移结果（连接关闭兜底已释放会话锁）：留痕即可。
        tracing::warn!(error = %e, "迁移 advisory unlock 失败（物理连接关闭兜底释放）");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct CallLog {
        order: Vec<&'static str>,
    }

    /// 记录型替身：`acquire`/`unlock` 各记一笔，可注入解锁失败。
    struct FakeLock {
        log: Arc<Mutex<CallLog>>,
        fail_unlock: bool,
    }

    #[async_trait::async_trait]
    impl MigrationLock for FakeLock {
        async fn acquire(&mut self) -> AppResult<()> {
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .order
                .push("acquire");
            Ok(())
        }
        async fn unlock(&mut self) -> AppResult<()> {
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .order
                .push("unlock");
            if self.fail_unlock {
                return Err(AppError::Database("mock unlock 失败".into()));
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn lock_covers_body_and_unlocks_after_success() {
        let log = Arc::new(Mutex::new(CallLog::default()));
        let lock = FakeLock {
            log: Arc::clone(&log),
            fail_unlock: false,
        };
        let body_log = Arc::clone(&log);
        let res = migrate_with_lock(lock, async move {
            body_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .order
                .push("body");
            Ok(())
        })
        .await;
        assert!(res.is_ok(), "成功路径不得上抛：{res:?}");
        let g = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            g.order,
            vec!["acquire", "body", "unlock"],
            "锁必须覆盖迁移体且在其后解锁"
        );
    }

    #[tokio::test]
    async fn still_unlocks_when_body_fails() {
        let log = Arc::new(Mutex::new(CallLog::default()));
        let lock = FakeLock {
            log: Arc::clone(&log),
            fail_unlock: false,
        };
        let res = migrate_with_lock(lock, async {
            Err(AppError::Database("迁移体失败".into()))
        })
        .await;
        assert!(res.is_err(), "迁移体失败必须原样上抛");
        let g = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            g.order,
            vec!["acquire", "unlock"],
            "失败路径同样必须解锁（不泄漏锁）"
        );
    }

    #[tokio::test]
    async fn unlock_failure_does_not_mask_body_error() {
        let log = Arc::new(Mutex::new(CallLog::default()));
        let lock = FakeLock {
            log: Arc::clone(&log),
            fail_unlock: true,
        };
        let res = migrate_with_lock(lock, async {
            Err(AppError::Database("迁移体失败".into()))
        })
        .await;
        let err = match res {
            Err(e) => e,
            Ok(()) => panic!("解锁失败也不得把迁移体错误吞成成功"),
        };
        assert!(
            matches!(err, AppError::Database(ref m) if m.contains("迁移体失败")),
            "解锁失败不得覆盖迁移体错误：{err:?}"
        );
    }

    /// 反向断言（旧代码必红）：`migrate_with_lock` 不得绕过锁直接跑 body。
    #[tokio::test]
    async fn body_never_runs_without_acquire() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        struct NoAcquire;
        #[async_trait::async_trait]
        impl MigrationLock for NoAcquire {
            async fn acquire(&mut self) -> AppResult<()> {
                Err(AppError::Database("锁不可得".into()))
            }
            async fn unlock(&mut self) -> AppResult<()> {
                Ok(())
            }
        }
        let res = migrate_with_lock(NoAcquire, async {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert!(res.is_err(), "acquire 失败必须上抛");
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            0,
            "取锁失败时迁移体绝不能执行（否则并发首启竞态依旧）"
        );
    }

    #[tokio::test]
    async fn pg_lock_key_is_stable_and_distinct_from_frame_migration_lock() {
        #[cfg(feature = "postgres")]
        {
            assert_eq!(PG_MIGRATION_SESSION_LOCK, 729_417_365_777);
            // 与框架 run/approval/steer 迁移锁键不同键空间（互不串行）。
            assert_ne!(PG_MIGRATION_SESSION_LOCK, 729_417_365_001);
        }
    }

    #[tokio::test]
    async fn sqlite_backend_lock_is_noop_and_idempotent() {
        // SQLite 分支零动作：acquire/unlock 幂等无副作用，行为与 main 一致。
        let Ok(db) = db_core::Database::test_sqlite().await else {
            panic!("夹具失败")
        };
        let mut lock = PgMigrationLock::new(&db);
        lock.acquire()
            .await
            .unwrap_or_else(|e| panic!("acquire: {e}"));
        lock.acquire()
            .await
            .unwrap_or_else(|e| panic!("acquire2: {e}"));
        lock.unlock()
            .await
            .unwrap_or_else(|e| panic!("unlock: {e}"));
        lock.unlock()
            .await
            .unwrap_or_else(|e| panic!("unlock2: {e}"));
        db.close().await;
    }
}
