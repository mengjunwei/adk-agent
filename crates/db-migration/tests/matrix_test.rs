//! MySQL/PG 迁移矩阵（设计 §2.1 规范 11：CI 三库矩阵；DDL 先 MySQL 实测）。
//! 本地：ADK_TEST_MYSQL_DSN / ADK_TEST_PG_DSN 未设置时跳过。
//! CI：Task 12 的 services 容器注入 DSN（CI job 使用固定测试库 adk_test，由 job 一次性创建）。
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
    // 抽查分区表存在（MySQL：information_schema.partitions；PG：pg_partitioned_table）
    let ok = db_migration::verify_partitioned_tables(&db).await.is_ok();
    assert!(
        ok,
        "session_events/audit_logs 在 cluster 后端必须是分区表（规范 10）"
    );
    let down = Migrator::down(db.conn(), None).await.map(|_| ()).is_ok();
    assert!(down, "矩阵库 down 可执行");
}

#[tokio::test]
async fn mysql_migration_roundtrip() {
    if let Some(dsn) = dsn("ADK_TEST_MYSQL_DSN") {
        roundtrip(config::DatabaseSection {
            backend: "mysql".into(),
            dsn,
        })
        .await;
    }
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
