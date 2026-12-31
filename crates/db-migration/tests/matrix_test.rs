//! MySQL/PG 迁移矩阵（设计 §2.1 规范 11：CI 三库矩阵；DDL 先 MySQL 实测）。
//! 本地：ADK_TEST_MYSQL_DSN / ADK_TEST_PG_DSN 未设置时跳过。
//! CI：Task 12 的 services 容器注入 DSN（CI job 使用固定测试库 adk_test，由 job 一次性创建）。
//!
//! DF-2 回归面（QA P2-D F15，PG/SQLite 面；MySQL 支持已按 owner 2026-12-31 裁定
//! 下线，DF-2 不留 MySQL 断言）：board 订阅 target 列文本型——PG 新装路径列型
//! 断言 + 频道名/线程 UUID 文本写入与等值检索往返；down 后手工复刻旧 schema
//! （PG uuid）验证追加迁移 m20261231_000002_board_target_text 的存量 ALTER 路径。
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

/// 读某表 target 列型（PG 面；统一渲染 `类型(长度)` 便于断言）。
async fn target_column_type(db: &db_core::Database, table: &str) -> String {
    let backend = db.backend();
    assert_eq!(
        backend,
        DatabaseBackend::Postgres,
        "DF-2 列型断言仅 PG 面（MySQL 支持已下线）"
    );
    let sql = format!(
        "SELECT data_type || '(' || character_maximum_length || ')' \
         FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = '{table}' \
         AND column_name = 'target'"
    );
    let row = db
        .conn()
        .query_one_raw(Statement::from_string(backend, sql))
        .await
        .unwrap_or_else(|e| panic!("{table}.target 列型查询失败: {e}"))
        .unwrap_or_else(|| panic!("{table}.target 列不存在"));
    row.try_get_by_index::<String>(0)
        .unwrap_or_else(|e| panic!("{table}.target 列型取值失败: {e}"))
}

/// 新装路径断言（PG 面）：migrate 全链后 target 为文本型；频道名（kind=0）与
/// 线程 root UUID 文本（kind=1）在订阅/退订两表均可写入并按文本等值检索
/// （DF-2 修复前 PG 写入即 `column "target" is of type uuid but expression is of
/// type text`，等值检索 `operator does not exist: uuid = text`）。
async fn assert_target_text_fresh(db: &db_core::Database) {
    for table in db_migration::m20261231_000002_board_target_text::TARGET_TABLES {
        assert_eq!(
            target_column_type(db, table).await,
            "character varying(64)",
            "{table}.target 须为文本型 VARCHAR(64)（DF-2）"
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

/// 存量表 ALTER 路径断言（PG 面；down 后表已清空，手工复刻旧 schema 后执行
/// 迁移本体 `upgrade_statements`）：旧 UUID 行转小写标准文本 + 文本写入/检索
/// 闭合 + 列型终态。
async fn assert_target_text_legacy_upgrade(db: &db_core::Database) {
    let backend = db.backend();
    assert_eq!(
        backend,
        DatabaseBackend::Postgres,
        "DF-2 存量 ALTER 断言仅 PG 面（MySQL 支持已下线）"
    );
    let root_uuid = Uuid::now_v7();
    let channel = format!("df2-chan-{}", Uuid::now_v7().simple());
    for table in db_migration::m20261231_000002_board_target_text::TARGET_TABLES {
        // 旧 schema（DF-2 修正前 m20251206_000002 的字面 DDL）
        let old_ddl = format!(
            "CREATE TABLE {table} (\
             board_id uuid NOT NULL, \
             target_kind SMALLINT NOT NULL CHECK (target_kind IN (0, 1)), \
             target uuid NOT NULL, \
             agent VARCHAR(64) NOT NULL, \
             created_at timestamptz NOT NULL, \
             PRIMARY KEY (board_id, target_kind, target, agent))"
        );
        db.conn()
            .execute_unprepared(&old_ddl)
            .await
            .unwrap_or_else(|e| panic!("建旧 schema {table} 失败: {e}"));
        let board_a = Uuid::now_v7();
        let board_b = Uuid::now_v7();
        let insert_legacy = format!(
            "INSERT INTO {table} (board_id, target_kind, target, agent, created_at) \
             VALUES ('{board_a}', 1, '{root_uuid}', 'agent-a', NOW())"
        );
        db.conn()
            .execute_unprepared(&insert_legacy)
            .await
            .unwrap_or_else(|e| panic!("插旧行 {table} 失败: {e}"));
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
            "character varying(64)",
            "存量修正后 {table}.target 须为文本型"
        );
        // 旧 kind=1 UUID 行转成小写标准文本（运行期 root.to_string() 等值锚）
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
            "旧 UUID 行须转为小写标准文本"
        );
        // 文本频道目标写入 + 等值检索（修复后运行期写面）
        let insert_new = format!(
            "INSERT INTO {table} (board_id, target_kind, target, agent, created_at) \
             VALUES ('{board_b}', 0, '{channel}', 'agent-b', NOW())"
        );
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
    let is_pg = db.backend() == DatabaseBackend::Postgres;
    // DF-2：target 文本型新装路径断言（PG 面；MySQL 支持已下线）
    if is_pg {
        assert_target_text_fresh(&db).await;
    }
    let down = Migrator::down(db.conn(), None).await.map(|_| ()).is_ok();
    assert!(down, "矩阵库 down 可执行");
    // DF-2：存量表 ALTER 路径断言（PG 面；down 后手工复刻旧 schema）
    if is_pg {
        assert_target_text_legacy_upgrade(&db).await;
    }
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
