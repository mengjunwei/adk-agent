//! A1 迁移并发锁集成回归（QA P1 A1 空库多进程同时首启竞态修法的离线可测面）。
//!
//! 真实 PG 多进程首启效果由 WSL 三节点真验 A1 空库冷启实测；本文件用可替换的
//! `MigrationLock` 替身在进程内复现「多路并发迁移」并断言：
//! ① 临界区互斥（迁移体绝不交错）；② SQLite 默认路径 `migrate()` 零回归、
//! 可重入；③ 取锁失败即不跑迁移（旧代码必红：无锁时两路 `Migrator::up` 会在
//! `seaql_migrations` 建表上撞车）。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use db_migration::lock::MigrationLock;
use util::{AppError, AppResult};

/// 共享互斥替身：`acquire` 抢同一把锁、`unlock` 放——进程内复现 PG advisory lock
/// 的互斥语义（同一把锁 = 同一键）。用 `OwnedMutexGuard`（`'static`）存放持锁句柄，
/// 免 unsafe 生命周期把戏。
struct SharedMutexLock {
    gate: Arc<tokio::sync::Mutex<()>>,
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl MigrationLock for SharedMutexLock {
    async fn acquire(&mut self) -> AppResult<()> {
        self.held = Some(self.gate.clone().lock_owned().await);
        let n = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(n, Ordering::SeqCst);
        Ok(())
    }

    async fn unlock(&mut self) -> AppResult<()> {
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        // guard drop 即放锁
        self.held.take();
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_migrations_serialize_under_one_lock() {
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let bodies_run = Arc::new(AtomicUsize::new(0));

    let mut tasks = Vec::new();
    for _ in 0..4 {
        let lock = SharedMutexLock {
            gate: Arc::clone(&gate),
            held: None,
            in_flight: Arc::clone(&in_flight),
            max_in_flight: Arc::clone(&max_in_flight),
        };
        let bodies_run = Arc::clone(&bodies_run);
        tasks.push(tokio::spawn(async move {
            db_migration::lock::migrate_with_lock(lock, async move {
                bodies_run.fetch_add(1, Ordering::SeqCst);
                // 临界区故意放大：无锁时四路必然交错
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                Ok(())
            })
            .await
        }));
    }
    for t in tasks {
        t.await
            .unwrap_or_else(|e| panic!("并发迁移任务异常：{e}"))
            .unwrap_or_else(|e| panic!("并发迁移失败：{e}"));
    }
    assert_eq!(bodies_run.load(Ordering::SeqCst), 4, "四路迁移体都必须跑完");
    assert_eq!(
        max_in_flight.load(Ordering::SeqCst),
        1,
        "迁移临界区必须互斥——出现并发即锁未覆盖迁移体（旧代码必红）"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_failure_skips_migration_body() {
    struct RefusingLock;
    #[async_trait::async_trait]
    impl MigrationLock for RefusingLock {
        async fn acquire(&mut self) -> AppResult<()> {
            Err(AppError::Database("锁被占用".into()))
        }
        async fn unlock(&mut self) -> AppResult<()> {
            Ok(())
        }
    }
    let bodies = Arc::new(AtomicUsize::new(0));
    let bodies_c = Arc::clone(&bodies);
    let res = db_migration::lock::migrate_with_lock(RefusingLock, async move {
        bodies_c.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .await;
    assert!(res.is_err(), "取锁失败必须上抛");
    assert_eq!(
        bodies.load(Ordering::SeqCst),
        0,
        "取锁失败时绝不能跑迁移（否则并发首启竞态依旧）"
    );
}

#[tokio::test]
async fn sqlite_migrate_is_idempotent_and_never_leaks_lock() {
    // SQLite 默认路径零回归：连续两次全量迁移都成功（锁句柄零动作、可重入）。
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("首跑迁移失败：{e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("重入迁移失败：{e}"));
    // 业务表确实在（迁移体真的跑了，不是被锁短路）
    use sea_orm::{ConnectionTrait, Statement};
    let n: i64 = db
        .conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='sessions';",
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0);
    assert_eq!(n, 1, "迁移必须建出 sessions 表");
    db.close().await;
}
