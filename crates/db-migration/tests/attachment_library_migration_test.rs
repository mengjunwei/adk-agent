//! item 316 G7 附件库迁移测试（T-5，SQLite 常跑面）：`m20270101_000001_attachment_library`
//! ——三列（origin/display_name/team_id）+ 两索引 + 存量回填（display_name 分页
//! Rust 回填、origin `vision-` 启发）+ down/up 往返幂等。PG 方言矩阵见
//! matrix_test（ADK_TEST_PG_DSN 门控）。
use db_core::dialect::build_stmt;
use db_migration::{Migrator, migrate};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value};
use sea_orm_migration::{MigrationTrait, MigratorTrait};
use uuid::Uuid;

async fn column_names(db: &db_core::Database) -> Vec<String> {
    db.conn()
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA table_info(attachments)".to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("读表结构失败: {e}"))
        .into_iter()
        .map(|r| r.try_get_by_index::<String>(1).unwrap_or_default())
        .collect()
}

async fn index_names(db: &db_core::Database) -> Vec<String> {
    db.conn()
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='attachments'"
                .to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("读索引失败: {e}"))
        .into_iter()
        .map(|r| r.try_get_by_index::<String>(0).unwrap_or_default())
        .collect()
}

/// 插一行旧 schema（迁移前）attachments：只带旧列（origin/display_name/team_id 不在）。
async fn insert_legacy_row(
    db: &db_core::Database,
    id: Uuid,
    tenant: Uuid,
    owner: Uuid,
    mime: &str,
    kind: i16,
    object_key: &str,
) {
    let stmt = build_stmt(
        DatabaseBackend::Sqlite,
        "INSERT INTO attachments (id, tenant_id, owner_user_id, session_id, kind, mime, size, object_key, digest, created_at) \
         VALUES ({0}, {1}, {2}, {3}, {4}, {5}, {6}, {7}, {8}, {9})",
        &[
            Value::Uuid(Some(id)),
            Value::Uuid(Some(tenant)),
            Value::Uuid(Some(owner)),
            Value::Uuid(None),
            Value::SmallInt(Some(kind)),
            Value::String(Some(mime.to_string())),
            Value::BigInt(Some(4)),
            Value::String(Some(object_key.to_string())),
            Value::Bytes(Some(vec![0u8; 32])),
            Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
        ],
    );
    db.conn()
        .execute_raw(stmt)
        .await
        .unwrap_or_else(|e| panic!("插旧行失败: {e}"));
}

/// 读 (origin, display_name, team_id)。
async fn row_of(db: &db_core::Database, id: Uuid) -> (i16, Option<String>, Option<Uuid>) {
    let stmt = build_stmt(
        DatabaseBackend::Sqlite,
        "SELECT origin, display_name, team_id FROM attachments WHERE id = {0}",
        &[Value::Uuid(Some(id))],
    );
    let row = db
        .conn()
        .query_one_raw(stmt)
        .await
        .unwrap_or_else(|e| panic!("读迁移后行失败: {e}"))
        .unwrap_or_else(|| panic!("行丢失: {id}"));
    (
        row.try_get_by_index::<i16>(0).unwrap_or_default(),
        row.try_get_by_index::<Option<String>>(1)
            .unwrap_or_default(),
        row.try_get_by_index::<Option<Uuid>>(2).unwrap_or_default(),
    )
}

#[tokio::test]
async fn sqlite_migration_adds_columns_indexes_and_backfills() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    // 先迁到上一版本（23 层），构造旧 schema 存量库
    Migrator::up(db.conn(), Some(23))
        .await
        .unwrap_or_else(|e| panic!("迁到 23 层失败: {e}"));
    let cols_before = column_names(&db).await;
    for c in ["origin", "display_name", "team_id"] {
        assert!(
            !cols_before.contains(&c.to_string()),
            "迁移前不应有 {c} 列：{cols_before:?}"
        );
    }
    let org = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let (t, u) = (org.tenant, org.owner);

    // 存量四行：普通上传 png / vision 产物 png / 非 PNG 的 vision- 名 / 上传命名 vision-*.png
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let c = Uuid::now_v7();
    let d = Uuid::now_v7();
    insert_legacy_row(
        &db,
        a,
        t,
        u,
        "image/png",
        1,
        &format!("uploads/{t}/{u}/{a}/my_photo.png"),
    )
    .await;
    insert_legacy_row(
        &db,
        b,
        t,
        u,
        "image/png",
        1,
        &format!("uploads/{t}/{u}/{b}/vision-crop-123.png"),
    )
    .await;
    insert_legacy_row(
        &db,
        c,
        t,
        u,
        "application/pdf",
        2,
        &format!("uploads/{t}/{u}/{c}/vision-doc.pdf"),
    )
    .await;
    insert_legacy_row(
        &db,
        d,
        t,
        u,
        "image/png",
        1,
        &format!("uploads/{t}/{u}/{d}/vision-user.png"),
    )
    .await;

    // 追加迁移（第 24 层）
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("追加迁移失败: {e}"));
    let applied = Migrator::get_applied_migrations(db.conn())
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    assert_eq!(applied, 24, "迁移链 24 层");
    let cols = column_names(&db).await;
    for c in ["origin", "display_name", "team_id"] {
        assert!(cols.contains(&c.to_string()), "迁移后应有 {c} 列：{cols:?}");
    }
    let idx = index_names(&db).await;
    for idx_name in [
        "idx_attachments_owner_created",
        "idx_attachments_session_created",
    ] {
        assert!(
            idx.contains(&idx_name.to_string()),
            "索引 {idx_name} 在位：{idx:?}"
        );
    }

    // display_name Rust 回填 + origin 启发回填
    assert_eq!(
        row_of(&db, a).await,
        (0, Some("my_photo.png".into()), None),
        "普通存量 png：origin 0 + display_name=key 末段 + team_id NULL"
    );
    assert_eq!(
        row_of(&db, b).await,
        (2, Some("vision-crop-123.png".into()), None),
        "vision- 前缀 PNG → origin 2"
    );
    assert_eq!(
        row_of(&db, c).await,
        (0, Some("vision-doc.pdf".into()), None),
        "非 PNG 的 vision- 名不启发（origin 0），display_name 仍回填"
    );
    assert_eq!(
        row_of(&db, d).await,
        (2, Some("vision-user.png".into()), None),
        "用户命名 vision-*.png 误标 origin 2（表现层启发，登记可接受）"
    );

    // 新写入行缺省 origin = 0（列 DEFAULT）——旧代码 INSERT 只写旧列仍可用
    let e = Uuid::now_v7();
    insert_legacy_row(
        &db,
        e,
        t,
        u,
        "application/octet-stream",
        3,
        &format!("uploads/{t}/{u}/{e}/plain.bin"),
    )
    .await;
    let (origin_e, display_e, team_e) = row_of(&db, e).await;
    assert_eq!(origin_e, 0, "origin 列 DEFAULT 0");
    assert_eq!(
        display_e, None,
        "DEFAULT 不回填新插入行（由 store_with_origin 写入）"
    );
    assert_eq!(team_e, None);

    // 重放幂等：再次 migrate 不报错、回填不覆盖既有值
    migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("重复迁移应幂等: {e}"));
    assert_eq!(
        row_of(&db, b).await.1.as_deref(),
        Some("vision-crop-123.png"),
        "重放后 display_name 不变"
    );
}

#[tokio::test]
async fn sqlite_down_up_roundtrip_keeps_rows_and_rebackfills() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let org = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let (t, u) = (org.tenant, org.owner);
    let id = Uuid::now_v7();
    let stmt = build_stmt(
        DatabaseBackend::Sqlite,
        "INSERT INTO attachments (id, tenant_id, owner_user_id, session_id, kind, mime, size, object_key, digest, created_at, origin, display_name, team_id) \
         VALUES ({0}, {1}, {2}, {3}, {4}, {5}, {6}, {7}, {8}, {9}, {10}, {11}, {12})",
        &[
            Value::Uuid(Some(id)),
            Value::Uuid(Some(t)),
            Value::Uuid(Some(u)),
            Value::Uuid(None),
            Value::SmallInt(Some(1)),
            Value::String(Some("image/png".into())),
            Value::BigInt(Some(4)),
            Value::String(Some(format!("uploads/{t}/{u}/{id}/vision-x.png"))),
            Value::Bytes(Some(vec![0u8; 32])),
            Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
            Value::SmallInt(Some(2)),
            Value::String(Some("Custom Name.png".into())),
            Value::Uuid(Some(org.team)),
        ],
    );
    db.conn()
        .execute_raw(stmt)
        .await
        .unwrap_or_else(|e| panic!("插行失败: {e}"));
    assert_eq!(
        row_of(&db, id).await,
        (2, Some("Custom Name.png".into()), Some(org.team)),
        "新 schema 三列读写往返"
    );

    // 回滚末层（我们的迁移）：列与索引移除、行保留
    Migrator::down(db.conn(), Some(1))
        .await
        .unwrap_or_else(|e| panic!("回滚末层失败: {e:?}"));
    let cols = column_names(&db).await;
    for c in ["origin", "display_name", "team_id"] {
        assert!(
            !cols.contains(&c.to_string()),
            "down 后 {c} 列移除：{cols:?}"
        );
    }
    let idx = index_names(&db).await;
    for idx_name in [
        "idx_attachments_owner_created",
        "idx_attachments_session_created",
    ] {
        assert!(
            !idx.contains(&idx_name.to_string()),
            "down 后索引 {idx_name} 移除"
        );
    }
    let n = db
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM attachments".to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("计数失败: {e}"))
        .unwrap_or_else(|| panic!("COUNT 无结果"))
        .try_get_by_index::<i64>(0)
        .unwrap_or_default();
    assert_eq!(n, 1, "down 不删行（列回退，数据保留）");

    // 重放 up：列/索引恢复 + display_name 由 key 末段回填 + origin 启发 2
    migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("重放 up 失败: {e}"));
    assert_eq!(
        row_of(&db, id).await,
        (2, Some("vision-x.png".into()), None),
        "重放 up：display_name 按 key 末段回填、origin 启发 2、team_id 未持久化（列重建）"
    );
}

#[test]
fn migration_helpers_shape() {
    use db_migration::m20270101_000001_attachment_library::{
        BACKFILL_BATCH_SIZE, DISPLAY_NAME_MAX_CHARS, display_name_from_key, index_statements,
        origin_backfill_statements,
    };
    assert_eq!(BACKFILL_BATCH_SIZE, 500);
    assert_eq!(DISPLAY_NAME_MAX_CHARS, 255);
    assert_eq!(
        display_name_from_key("uploads/t/u/id/vision-a.png"),
        "vision-a.png"
    );
    assert_eq!(display_name_from_key("no-slash"), "no-slash");
    assert_eq!(display_name_from_key("trailing/"), "file", "空段回落 file");
    let long = "a".repeat(400);
    assert_eq!(
        display_name_from_key(&long).chars().count(),
        255,
        "截断 255"
    );
    let idx = index_statements();
    assert!(idx.iter().any(|s| {
        s.contains("idx_attachments_owner_created ON attachments (owner_user_id, created_at, id)")
    }));
    assert!(idx.iter().any(|s| {
        s.contains("idx_attachments_session_created ON attachments (session_id, created_at, id)")
    }));
    assert!(
        idx.iter()
            .all(|s| s.starts_with("CREATE INDEX IF NOT EXISTS"))
    );
    let ob = origin_backfill_statements();
    assert_eq!(ob.len(), 1);
    assert!(ob[0].contains("origin = 2"));
    assert!(ob[0].contains("image/png"));
    assert!(ob[0].contains("%/vision-%"));
}

// ---------------------------------------------------------------------------
// QA G7 验收 Low-1：SQLite 事务化迁移（use_transaction == Some(true)）
// ---------------------------------------------------------------------------

/// Low-1 最小验证：本迁移声明 `use_transaction() == Some(true)`——SQLite 下
/// `sea-orm-migration` 的 `should_use_transaction` 据此把 `up`/`down` 包进事务
/// （框架缺省仅 Postgres 包事务，SQLite 不包 → 中途失败残留半途列且无迁移行）。
#[test]
fn use_transaction_forces_transaction_on_sqlite() {
    let migration = db_migration::m20270101_000001_attachment_library::Migration;
    assert_eq!(
        migration.use_transaction(),
        Some(true),
        "Low-1：SQLite 半途状态窗关闭——本迁移必须强制包事务"
    );
}

async fn exec_sql(db: &db_core::Database, sql: &str) {
    db.conn()
        .execute_unprepared(sql)
        .await
        .unwrap_or_else(|e| panic!("执行 SQL 失败（{sql}）: {e}"));
}

async fn applied_versions(db: &db_core::Database) -> Vec<String> {
    db.conn()
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT version FROM seaql_migrations".to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("读 seaql_migrations 失败: {e}"))
        .into_iter()
        .map(|r| r.try_get_by_index::<String>(0).unwrap_or_default())
        .collect()
}

/// Low-1 核心回归：迁移中途失败（三列已加、第一索引已建后，第二索引因同名冲突
/// 表失败）→ 事务整体回滚：不残留半途列、不残留首索引、不写迁移行；清障后重放
/// 可自愈成功（up 重返 24 层且三列两索引就位）。
#[tokio::test]
async fn sqlite_midway_failure_rolls_back_partial_ddl() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    // 先迁到上一版本（23 层），构造旧 schema 存量库
    Migrator::up(db.conn(), Some(23))
        .await
        .unwrap_or_else(|e| panic!("迁到 23 层失败: {e}"));
    // 同名冲突表：migration 第二索引 `CREATE INDEX IF NOT EXISTS
    // idx_attachments_session_created` 将因「已存在同名表」失败（SQLite 表/索引
    // 共享命名空间，IF NOT EXISTS 只豁免同名索引）——失败点位于三列 ALTER +
    // display_name/origin 回填 + 第一索引之后，恰为半途位置。
    exec_sql(
        &db,
        "CREATE TABLE idx_attachments_session_created (x INTEGER)",
    )
    .await;
    let err = Migrator::up(db.conn(), None).await;
    assert!(
        err.is_err(),
        "第二索引同名冲突表应使迁移失败（中途失败注入）: {err:?}"
    );
    // 事务回滚：三列未残留、首索引未残留、迁移行未写
    let cols = column_names(&db).await;
    for c in ["origin", "display_name", "team_id"] {
        assert!(
            !cols.contains(&c.to_string()),
            "回滚后不得残留半途列 {c}（use_transaction 事务性未生效？）：{cols:?}"
        );
    }
    let idx = index_names(&db).await;
    assert!(
        !idx.contains(&"idx_attachments_owner_created".to_string()),
        "回滚后不得残留半途索引 idx_attachments_owner_created：{idx:?}"
    );
    let applied = applied_versions(&db).await;
    assert_eq!(applied.len(), 23, "失败不写迁移行（仍 23 层）：{applied:?}");
    assert!(
        !applied
            .iter()
            .any(|v| v == "m20270101_000001_attachment_library"),
        "m20270101_000001 不得出现在 seaql_migrations"
    );

    // 清障后重放：干净自愈（若首轮残留半途列，此处会 5002 重复列）
    exec_sql(&db, "DROP TABLE idx_attachments_session_created").await;
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("清障后重放应自愈成功（无半途残留）: {e}"));
    let cols = column_names(&db).await;
    for c in ["origin", "display_name", "team_id"] {
        assert!(cols.contains(&c.to_string()), "重放后应有 {c} 列：{cols:?}");
    }
    let idx = index_names(&db).await;
    for i in [
        "idx_attachments_owner_created",
        "idx_attachments_session_created",
    ] {
        assert!(idx.contains(&i.to_string()), "重放后索引 {i} 在位：{idx:?}");
    }
    assert_eq!(applied_versions(&db).await.len(), 24, "重放后 24 层");
}

/// Low-1 补充：**旧版二进制**崩溃遗留的半途状态（三列已存在、无迁移行）重放——
/// 显式失败（不静默、不 200 假成功），且因事务包裹不产生任何新副作用（其余两列/
/// 索引不被补建、迁移行不写）；人工清障（删列）后重放可自愈。
#[tokio::test]
async fn sqlite_preexisting_partial_state_fails_loudly_without_new_residue() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    Migrator::up(db.conn(), Some(23))
        .await
        .unwrap_or_else(|e| panic!("迁到 23 层失败: {e}"));
    // 模拟旧版二进制（无事务）加列后崩溃遗留：仅 origin 列在、无迁移行
    exec_sql(
        &db,
        "ALTER TABLE attachments ADD COLUMN origin SMALLINT NOT NULL DEFAULT 0",
    )
    .await;
    let err = Migrator::up(db.conn(), None).await;
    assert!(
        err.is_err(),
        "既有半途列重放应显式失败（SQLite 重复列），不得静默成功: {err:?}"
    );
    let applied = applied_versions(&db).await;
    assert_eq!(applied.len(), 23, "失败不写迁移行（仍 23 层）");
    let cols = column_names(&db).await;
    assert!(cols.contains(&"origin".to_string()), "既有半途列原样保留");
    for c in ["display_name", "team_id"] {
        assert!(
            !cols.contains(&c.to_string()),
            "事务回滚：失败后不得新增 {c} 列：{cols:?}"
        );
    }
    assert!(
        !index_names(&db)
            .await
            .contains(&"idx_attachments_owner_created".to_string()),
        "事务回滚：失败后不得残留索引"
    );

    // 人工清障（删遗留列）后重放 → 自愈到 24 层
    exec_sql(&db, "ALTER TABLE attachments DROP COLUMN origin").await;
    migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("清障后重放应成功: {e}"));
    assert_eq!(applied_versions(&db).await.len(), 24, "清障后 24 层");
}
