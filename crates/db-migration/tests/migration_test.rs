//! 迁移 SQLite 全量测试（三库矩阵的本地段；MySQL/PG 见 matrix_test）。
use db_migration::{Migrator, migrate};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};
use sea_orm_migration::MigratorTrait;

async fn table_count(db: &DatabaseConnection, name: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{name}';");
    db.query_one_raw(Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        sql,
    ))
    .await
    .ok()
    .flatten()
    .and_then(|r| r.try_get_by_index::<i64>(0).ok())
    .unwrap_or(0)
}

#[tokio::test]
async fn up_creates_all_tables_on_sqlite() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    for t in [
        "sessions",
        "session_events",
        "tenants",
        "users",
        "user_identities",
        "api_tokens",
        "org_units",
        "org_unit_members",
        "roles",
        "role_permissions",
        "user_roles",
        "perm_items",
        "grants",
        "llm_providers",
        "llm_models",
        "mcp_servers",
        "approval_rules",
        "shell_rules",
        "attachments",
        "audit_logs",
        "nodes",
        "session_assignments",
        "leases",
    ] {
        assert_eq!(
            table_count(db.conn(), t).await,
            1,
            "表 {t} 必须存在（恒建全表，设计 §1.3 连带行为矩阵）"
        );
    }
}

#[tokio::test]
async fn migrate_is_idempotent() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    assert!(migrate(&db).await.is_ok());
    assert!(
        migrate(&db).await.is_ok(),
        "重复迁移必须幂等（sea-orm-migration 版本表跳过）"
    );
}

#[tokio::test]
async fn applied_migration_version_recorded() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    let applied = Migrator::get_applied_migrations(db.conn())
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    assert_eq!(applied, 1, "恰好一个已应用版本（m20250101_000001_init）");
}

#[tokio::test]
async fn down_drops_core_tables() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    let ok = Migrator::down(db.conn(), None).await.map(|_| ()).is_ok();
    assert!(ok, "down 必须可执行（回滚脚本与 up 同步维护）");
    assert_eq!(table_count(db.conn(), "sessions").await, 0);
    assert_eq!(table_count(db.conn(), "session_events").await, 0);
}
