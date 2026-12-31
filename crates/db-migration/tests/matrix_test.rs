//! MySQL/PG 迁移矩阵（设计 §2.1 规范 11：CI 三库矩阵；DDL 先 MySQL 实测）。
//! 本地：ADK_TEST_MYSQL_DSN / ADK_TEST_PG_DSN 未设置时跳过。
//! CI：Task 12 的 services 容器注入 DSN（CI job 使用固定测试库 adk_test，由 job 一次性创建）。
//!
//! DF-2 回归面（QA P2-D F15）：board 订阅 target 列文本型——新装路径列型断言 +
//! 频道名/线程 UUID 文本写入与等值检索往返；down 后在隔离表上手工复刻旧 schema
//! （PG uuid / MySQL BINARY(16)）验证追加迁移 m20261231_000002_board_target_text
//! 的存量 ALTER 路径（含 MySQL 存量行归一化）。
use db_migration::{Migrator, migrate};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, QueryFilter, Set,
    Statement,
};
use sea_orm_migration::MigratorTrait;
use uuid::Uuid;

fn dsn(env: &str) -> Option<String> {
    std::env::var(env).ok().filter(|s| !s.is_empty())
}

/// 读某表 target 列型（统一渲染 `类型(长度)` 便于断言）。
async fn target_column_type(db: &db_core::Database, table: &str) -> String {
    let backend = db.backend();
    let sql = match backend {
        DatabaseBackend::Postgres => format!(
            "SELECT data_type || '(' || character_maximum_length || ')' \
             FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = '{table}' \
             AND column_name = 'target'"
        ),
        DatabaseBackend::MySql => format!(
            "SELECT CONCAT(DATA_TYPE, '(', CHARACTER_MAXIMUM_LENGTH, ')') \
             FROM information_schema.columns \
             WHERE table_schema = DATABASE() AND table_name = '{table}' \
             AND column_name = 'target'"
        ),
        _ => unreachable!("矩阵测试仅 PG/MySQL"),
    };
    let row = db
        .conn()
        .query_one_raw(Statement::from_string(backend, sql))
        .await
        .unwrap_or_else(|e| panic!("{table}.target 列型查询失败: {e}"))
        .unwrap_or_else(|| panic!("{table}.target 列不存在"));
    row.try_get_by_index::<String>(0)
        .unwrap_or_else(|e| panic!("{table}.target 列型取值失败: {e}"))
}

/// 期望的文本列型渲染（与 board_channels.name 同型 VARCHAR(64)）。
fn expected_target_type(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Postgres => "character varying(64)",
        DatabaseBackend::MySql => "varchar(64)",
        _ => unreachable!("矩阵测试仅 PG/MySQL"),
    }
}

/// 新装路径断言：migrate 全链后 target 为文本型；频道名（kind=0）与线程 root
/// UUID 文本（kind=1）在订阅/退订两表均可写入并按文本等值检索（DF-2 修复前
/// PG 写入即 `column "target" is of type uuid but expression is of type text`，
/// 等值检索 `operator does not exist: uuid = text`；MySQL BINARY(16) 同败）。
async fn assert_target_text_fresh(db: &db_core::Database) {
    let backend = db.backend();
    for table in db_migration::m20261231_000002_board_target_text::TARGET_TABLES {
        assert_eq!(
            target_column_type(db, table).await,
            expected_target_type(backend),
            "{table}.target 须为文本型（DF-2）"
        );
    }
    use db_entities::board::{board_subscription_opt_outs, board_subscriptions};
    let board_id = Uuid::now_v7();
    db_entities::board::boards::ActiveModel {
        board_id: Set(board_id),
        tenant_id: Set(Uuid::now_v7()),
        user_id: Set(Uuid::now_v7()),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 boards 失败: {e}"));
    let channel = format!("df2-chan-{}", Uuid::now_v7().simple());
    let root = Uuid::now_v7().to_string();
    let now = chrono::Utc::now();
    for (kind, target) in [(0i16, channel.clone()), (1i16, root.clone())] {
        board_subscriptions::ActiveModel {
            board_id: Set(board_id),
            target_kind: Set(kind),
            target: Set(target.clone()),
            agent: Set("df2-agent".into()),
            created_at: Set(now),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 board_subscriptions(kind={kind}) 失败: {e}"));
        board_subscription_opt_outs::ActiveModel {
            board_id: Set(board_id),
            target_kind: Set(kind),
            target: Set(target.clone()),
            agent: Set("df2-agent".into()),
            created_at: Set(now),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 board_subscription_opt_outs(kind={kind}) 失败: {e}"));
    }
    for (kind, target) in [(0i16, channel.clone()), (1i16, root.clone())] {
        let subs = board_subscriptions::Entity::find()
            .filter(board_subscriptions::Column::BoardId.eq(board_id))
            .filter(board_subscriptions::Column::TargetKind.eq(kind))
            .filter(board_subscriptions::Column::Target.eq(&target))
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("按文本检索 board_subscriptions 失败: {e}"));
        assert_eq!(subs.len(), 1, "订阅表 kind={kind} 文本等值检索应命中 1 行");
        let outs = board_subscription_opt_outs::Entity::find()
            .filter(board_subscription_opt_outs::Column::BoardId.eq(board_id))
            .filter(board_subscription_opt_outs::Column::TargetKind.eq(kind))
            .filter(board_subscription_opt_outs::Column::Target.eq(&target))
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("按文本检索 board_subscription_opt_outs 失败: {e}"));
        assert_eq!(outs.len(), 1, "退订表 kind={kind} 文本等值检索应命中 1 行");
    }
}

/// 存量表 ALTER 路径断言（down 后表已清空，手工复刻旧 schema 后执行迁移本体
/// `upgrade_statements`）：旧数据转换 + 文本写入/检索闭合 + 列型终态。
async fn assert_target_text_legacy_upgrade(db: &db_core::Database) {
    let backend = db.backend();
    let root_uuid = Uuid::now_v7();
    let root_hex = root_uuid.simple().to_string();
    let legacy_padded_chan_hex = "6c65676163796368616e000000000000"; // "legacychan" + 6×0x00
    let channel = format!("df2-chan-{}", Uuid::now_v7().simple());
    for table in db_migration::m20261231_000002_board_target_text::TARGET_TABLES {
        // 旧 schema（DF-2 修正前 m20251206_000002 的字面 DDL）
        let old_ddl = match backend {
            DatabaseBackend::Postgres => format!(
                "CREATE TABLE {table} (\
                 board_id uuid NOT NULL, \
                 target_kind SMALLINT NOT NULL CHECK (target_kind IN (0, 1)), \
                 target uuid NOT NULL, \
                 agent VARCHAR(64) NOT NULL, \
                 created_at timestamptz NOT NULL, \
                 PRIMARY KEY (board_id, target_kind, target, agent))"
            ),
            DatabaseBackend::MySql => format!(
                "CREATE TABLE {table} (\
                 board_id BINARY(16) NOT NULL, \
                 target_kind SMALLINT NOT NULL CHECK (target_kind IN (0, 1)), \
                 target BINARY(16) NOT NULL, \
                 agent VARCHAR(64) NOT NULL, \
                 created_at DATETIME(6) NOT NULL, \
                 PRIMARY KEY (board_id, target_kind, target, agent))"
            ),
            _ => unreachable!("矩阵测试仅 PG/MySQL"),
        };
        db.conn()
            .execute_unprepared(&old_ddl)
            .await
            .unwrap_or_else(|e| panic!("建旧 schema {table} 失败: {e}"));
        let board_a = Uuid::now_v7();
        let board_b = Uuid::now_v7();
        match backend {
            DatabaseBackend::Postgres => {
                for sql in [format!(
                    "INSERT INTO {table} (board_id, target_kind, target, agent, created_at) \
                         VALUES ('{board_a}', 1, '{root_uuid}', 'agent-a', NOW())"
                )] {
                    db.conn()
                        .execute_unprepared(&sql)
                        .await
                        .unwrap_or_else(|e| panic!("插旧行 {table} 失败: {e}"));
                }
            }
            DatabaseBackend::MySql => {
                for (kind, target_hex) in
                    [(1i16, root_hex.as_str()), (0i16, legacy_padded_chan_hex)]
                {
                    let board_hex = Uuid::now_v7().simple().to_string();
                    let sql = format!(
                        "INSERT INTO {table} (board_id, target_kind, target, agent, created_at) \
                         VALUES (UNHEX('{board_hex}'), {kind}, UNHEX('{target_hex}'), 'agent-a', NOW(6))"
                    );
                    db.conn()
                        .execute_unprepared(&sql)
                        .await
                        .unwrap_or_else(|e| panic!("插旧行 {table} 失败: {e}"));
                }
            }
            _ => unreachable!(),
        }
        // 迁移本体（与 Migration::up 同一 SQL 出口）
        for sql in
            db_migration::m20261231_000002_board_target_text::upgrade_statements(backend, table)
        {
            db.conn()
                .execute_unprepared(&sql)
                .await
                .unwrap_or_else(|e| panic!("存量修正 SQL 失败（{table}）{sql}: {e}"));
        }
        assert_eq!(
            target_column_type(db, table).await,
            expected_target_type(backend),
            "存量修正后 {table}.target 须为文本型"
        );
        // 旧 kind=1 UUID 行转成文本形态仍可按文本等值命中
        let got = db
            .conn()
            .query_one_raw(Statement::from_string(
                backend,
                format!("SELECT target FROM {table} WHERE target_kind = 1 AND agent = 'agent-a'"),
            ))
            .await
            .unwrap_or_else(|e| panic!("读转换后 kind=1 行失败: {e}"))
            .unwrap_or_else(|| panic!("转换后 kind=1 行丢失"));
        let got_target: String = got
            .try_get_by_index(0)
            .unwrap_or_else(|e| panic!("读 target 文本失败: {e}"));
        assert_eq!(
            got_target,
            root_uuid.to_string(),
            "旧 UUID 行须转为标准文本"
        );
        if backend == DatabaseBackend::MySql {
            let padded = db
                .conn()
                .query_one_raw(Statement::from_string(
                    backend,
                    format!(
                        "SELECT target FROM {table} WHERE target_kind = 0 AND agent = 'agent-a'"
                    ),
                ))
                .await
                .unwrap_or_else(|e| panic!("读转换后 kind=0 行失败: {e}"))
                .unwrap_or_else(|| panic!("转换后 kind=0 行丢失"));
            let padded_target: String = padded
                .try_get_by_index(0)
                .unwrap_or_else(|e| panic!("读 kind=0 target 失败: {e}"));
            assert_eq!(
                padded_target, "legacychan",
                "旧频道名行须去掉 BINARY 右补零"
            );
        }
        // 文本频道目标写入 + 等值检索（修复后运行期写面）
        let insert_new = match backend {
            DatabaseBackend::Postgres => format!(
                "INSERT INTO {table} (board_id, target_kind, target, agent, created_at) \
                 VALUES ('{board_b}', 0, '{channel}', 'agent-b', NOW())"
            ),
            DatabaseBackend::MySql => format!(
                "INSERT INTO {table} (board_id, target_kind, target, agent, created_at) \
                 VALUES (UNHEX('{}'), 0, '{channel}', 'agent-b', NOW(6))",
                Uuid::now_v7().simple()
            ),
            _ => unreachable!(),
        };
        db.conn()
            .execute_unprepared(&insert_new)
            .await
            .unwrap_or_else(|e| panic!("写文本频道目标 {table} 失败: {e}"));
        let hit = db
            .conn()
            .query_one_raw(Statement::from_string(
                backend,
                format!(
                    "SELECT COUNT(*) FROM {table} \
                     WHERE target_kind = 0 AND target = '{channel}' AND agent = 'agent-b'"
                ),
            ))
            .await
            .unwrap_or_else(|e| panic!("文本等值检索 {table} 失败: {e}"))
            .unwrap_or_else(|| panic!("COUNT 无结果"));
        let n: i64 = hit
            .try_get_by_index(0)
            .unwrap_or_else(|e| panic!("COUNT 取值失败: {e}"));
        assert_eq!(n, 1, "文本频道目标等值检索应命中 1 行（{table}）");
        db.conn()
            .execute_unprepared(&format!("DROP TABLE {table}"))
            .await
            .unwrap_or_else(|e| panic!("清临时旧表 {table} 失败: {e}"));
    }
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
    // DF-2：target 文本型新装路径断言
    assert_target_text_fresh(&db).await;
    let down = Migrator::down(db.conn(), None).await.map(|_| ()).is_ok();
    assert!(down, "矩阵库 down 可执行");
    // DF-2：存量表 ALTER 路径断言（down 后手工复刻旧 schema）
    assert_target_text_legacy_upgrade(&db).await;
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
