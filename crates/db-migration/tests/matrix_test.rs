//! PG 迁移矩阵（设计 §2.1 规范 11；MySQL 支持已下线，原三库矩阵收窄为 PG 容器段 +
//! 本地 SQLite 段）。本地：ADK_TEST_PG_DSN 未设置时跳过。
//! CI：db-matrix job 的 postgres 容器注入 DSN（固定测试库 adk_test，由 job 一次性创建）。
use db_migration::{Migrator, migrate};
use sea_orm_migration::MigratorTrait;

fn dsn(env: &str) -> Option<String> {
    std::env::var(env).ok().filter(|s| !s.is_empty())
}

async fn roundtrip(cfg: config::DatabaseSection) {
    let Ok(db) = db_core::Database::connect(&cfg).await else {
        panic!("矩阵库连接失败");
    };
    let Ok(()) = migrate(&db).await else {
        panic!("矩阵库迁移失败")
    };
    // 抽查分区表存在（PG：pg_partitioned_table）
    let ok = db_migration::verify_partitioned_tables(&db).await.is_ok();
    assert!(
        ok,
        "session_events/audit_logs 在 cluster 后端必须是分区表（规范 10）"
    );
    let down = Migrator::down(db.conn(), None).await.map(|_| ()).is_ok();
    assert!(down, "矩阵库 down 可执行");
}

#[tokio::test]
async fn postgres_migration_roundtrip() {
    if let Some(dsn) = dsn("ADK_TEST_PG_DSN") {
        roundtrip(config::DatabaseSection {
            backend: "postgres".into(),
            dsn,
        })
        .await;
    }
}
