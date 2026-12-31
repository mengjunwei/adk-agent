//! DF-2 迁移测试（SQLite 常跑面）：board 订阅目标列 `target` 文本型。
//!
//! 缺陷：`m20251206_000002_board` 原按 uuid 列型建 `board_subscriptions.target` /
//! `board_subscription_opt_outs.target`，而频道类目标（target_kind=0）运行时是
//! 频道名文本、线程目标（target_kind=1）是 root 帖 UUID 文本——PG 写面必败
//! （`column "target" is of type uuid but expression is of type text`；notify 查询
//! `operator does not exist: uuid = text`）。SQLite 动态类型把单测瞒过。
//!
//! 本文件锁：① 新装路径 DDL 目标列为文本型（与 board_channels.name 同型）；
//! ② 频道名文本 + 线程 UUID 文本在订阅/退订两表可写可按文本等值检索；
//! ③ 追加迁移 m20261231_000002 `down` 单步可回滚（no-op）且 `up` 重放幂等；
//! ④ PG/MySQL 修正语句的字面形态（纯函数出口与迁移体同源；真库矩阵见 matrix_test）。
use db_migration::{Migrator, migrate};
use sea_orm::{ConnectionTrait, Statement};
use sea_orm_migration::MigratorTrait;

async fn count(db: &db_core::Database, sql: &str) -> i64 {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            sql.to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("查询失败 {sql}: {e}"))
        .unwrap_or_else(|| panic!("查询无结果 {sql}"))
        .try_get_by_index::<i64>(0)
        .unwrap_or_else(|e| panic!("取值失败 {sql}: {e}"))
}

async fn table_sql(db: &db_core::Database, table: &str) -> String {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!("SELECT sql FROM sqlite_master WHERE type='table' AND name='{table}';"),
        ))
        .await
        .unwrap_or_else(|e| panic!("读 {table} DDL 失败: {e}"))
        .unwrap_or_else(|| panic!("{table} 表不存在"))
        .try_get_by_index::<String>(0)
        .unwrap_or_else(|e| panic!("读 {table} DDL 取值失败: {e}"))
}

#[tokio::test]
async fn sqlite_schema_target_is_text_and_text_roundtrips() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    for table in db_migration::m20261231_000002_board_target_text::TARGET_TABLES {
        let ddl = table_sql(&db, table).await;
        assert!(
            ddl.contains("target VARCHAR(64) NOT NULL"),
            "{table}.target 新装 DDL 须为文本型 VARCHAR(64)（与 board_channels.name 同型）：{ddl}"
        );
    }
    // 文本域写入 + 等值检索：频道名（非 UUID）与线程 root UUID 文本两态
    let board_id = uuid::Uuid::now_v7();
    let channel = format!("df2-chan-{}", uuid::Uuid::now_v7().simple());
    let root = uuid::Uuid::now_v7().to_string();
    let sql = format!(
        "INSERT INTO board_subscriptions (board_id, target_kind, target, agent, created_at) VALUES \
         ('{board_id}', 0, '{channel}', 'agent-a', '2026-12-31T00:00:00Z'), \
         ('{board_id}', 0, '{channel}', 'agent-b', '2026-12-31T00:00:00Z'), \
         ('{board_id}', 1, '{root}', 'agent-a', '2026-12-31T00:00:00Z');"
    );
    db.conn()
        .execute_unprepared(&sql)
        .await
        .unwrap_or_else(|e| panic!("写订阅文本目标失败: {e}"));
    let hit = count(
        &db,
        &format!("SELECT COUNT(*) FROM board_subscriptions WHERE target = '{channel}'"),
    )
    .await;
    assert_eq!(hit, 2, "频道名文本等值检索应命中 2 行");
    let hit_root = count(
        &db,
        &format!("SELECT COUNT(*) FROM board_subscriptions WHERE target = '{root}'"),
    )
    .await;
    assert_eq!(hit_root, 1, "线程 UUID 文本等值检索应命中 1 行");
    let sql_opt = format!(
        "INSERT INTO board_subscription_opt_outs (board_id, target_kind, target, agent, created_at) \
         VALUES ('{board_id}', 0, '{channel}', 'agent-a', '2026-12-31T00:00:00Z');"
    );
    db.conn()
        .execute_unprepared(&sql_opt)
        .await
        .unwrap_or_else(|e| panic!("写退订文本目标失败: {e}"));
    let opt_hit = count(
        &db,
        &format!("SELECT COUNT(*) FROM board_subscription_opt_outs WHERE target = '{channel}'"),
    )
    .await;
    assert_eq!(opt_hit, 1, "退订表频道名文本等值检索应命中 1 行");
}

#[tokio::test]
async fn appended_migration_down_up_roundtrip() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let total = Migrator::migrations().len();
    assert_eq!(total, 23, "迁移链 23 层（追加 board_target_text）");
    // 仅回滚追加迁移 itself（down(1)=回退末层 m23，no-op：列型不回退，表数据不丢）
    Migrator::down(db.conn(), Some(1))
        .await
        .unwrap_or_else(|e| panic!("回滚末层失败: {e:?}"));
    for table in db_migration::m20261231_000002_board_target_text::TARGET_TABLES {
        assert_eq!(
            count(
                &db,
                &format!(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{table}'"
                )
            )
            .await,
            1,
            "board_target_text down 后 {table} 仍须在位（no-op 回滚）"
        );
    }
    // 重放 up：幂等（SQLite 空操作）
    migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("重放 up 失败: {e}"));
    let applied = Migrator::get_applied_migrations(db.conn())
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    assert_eq!(applied, 23, "重放后已应用迁移数应回到 23");
}

#[test]
fn dialect_upgrade_statements_shape() {
    use db_migration::m20261231_000002_board_target_text::{TARGET_TABLES, upgrade_statements};
    use sea_orm::DatabaseBackend;
    assert_eq!(
        TARGET_TABLES,
        ["board_subscriptions", "board_subscription_opt_outs"]
    );
    for table in TARGET_TABLES {
        // PG：uuid → VARCHAR(64) 显式 ::text 转换
        assert_eq!(
            upgrade_statements(DatabaseBackend::Postgres, table),
            vec![format!(
                "ALTER TABLE {table} ALTER COLUMN target TYPE VARCHAR(64) USING target::text"
            )],
            "PG 存量修正语句须为 ALTER COLUMN TYPE ... USING target::text"
        );
        // MySQL：VARBINARY 扩宽 → 存量行归一化（kind=1 16 字节 UUID / kind=0 去补零）→ VARCHAR(64)
        let my = upgrade_statements(DatabaseBackend::MySql, table);
        assert_eq!(my.len(), 3, "MySQL 存量修正三步");
        assert!(my[0].contains("MODIFY COLUMN target VARBINARY(64) NOT NULL"));
        assert!(my[1].contains("WHEN target_kind = 1 AND OCTET_LENGTH(target) = 16"));
        assert!(my[1].contains("CONVERT(TRIM(TRAILING 0x00 FROM target) USING utf8mb4)"));
        assert!(my[2].contains("MODIFY COLUMN target VARCHAR(64) NOT NULL"));
        // SQLite：动态类型，空操作
        assert!(
            upgrade_statements(DatabaseBackend::Sqlite, table).is_empty(),
            "SQLite 列型动态亲和无需重建"
        );
    }
}
