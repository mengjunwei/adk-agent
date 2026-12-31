//! db-core 连接工厂测试（SQLite 后端本地全量；PG 矩阵在 db-migration 的 CI 门控测试覆盖；
//! MySQL 支持已下线，由下方显式拒绝回归锁覆盖）。
use db_core::Database;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

#[tokio::test]
async fn sqlite_connect_reports_sqlite_backend() {
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    assert!(matches!(db.backend(), DatabaseBackend::Sqlite));
}

#[tokio::test]
async fn sqlite_wal_journal_mode_is_enabled() {
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    let row: Option<String> = db
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA journal_mode;",
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<String>(0).ok());
    assert_eq!(
        row.as_deref(),
        Some("wal"),
        "SQLite 必须启用 WAL（设计 §1.3 solo 行）"
    );
}

#[tokio::test]
async fn sqlite_foreign_keys_pragma_is_on() {
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    let row: Option<i64> = db
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_keys;",
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<i64>(0).ok());
    assert_eq!(row, Some(1), "SQLite 外键约束必须开启（规范 2 全 FK）");
}

#[tokio::test]
async fn sqlite_write_pool_serializes_concurrent_writes() {
    // 写池=1 + busy_timeout：8 个并发建表/写操作全部成功，不允许出现 database is locked
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    let ddl = Statement::from_string(
        DatabaseBackend::Sqlite,
        "CREATE TABLE IF NOT EXISTS pool_probe (id INTEGER PRIMARY KEY, v TEXT);",
    );
    db.conn().execute_raw(ddl).await.ok();
    let conn = db.conn().clone();
    let mut handles = Vec::new();
    for i in 0..8 {
        let c = conn.clone();
        handles.push(tokio::spawn(async move {
            let sql = Statement::from_string(
                DatabaseBackend::Sqlite,
                format!("INSERT INTO pool_probe (v) VALUES ('v{i}');"),
            );
            c.execute_raw(sql).await.is_ok()
        }));
    }
    // 逐个 await 收割（spawn 时已并发调度；避免 current_thread runtime 下 blocking_wait panic）
    let mut ok_count = 0usize;
    for h in handles {
        if let Ok(true) = h.await {
            ok_count += 1;
        }
    }
    assert_eq!(
        ok_count, 8,
        "并发写必须全部成功（写池=1 串行化 + busy_timeout 兜底）"
    );
}

#[tokio::test]
async fn sqlite_busy_timeout_pragma_is_set() {
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    let row: Option<i64> = db
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA busy_timeout;",
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<i64>(0).ok());
    assert_eq!(row, Some(5000), "写连接 busy_timeout 必须为 5000ms");
}

#[tokio::test]
async fn uncompiled_backend_is_rejected() {
    // 合法后端名但 feature 未编译（本 crate default 仅 sqlite）必须在 connect 阶段报 Invalid，
    // 真正命中 cfg! 门控守卫而非非法名兜底臂。若未来 CI/默认开启 postgres feature，本用例需调整。
    let cfg = config::DatabaseSection {
        backend: "postgres".into(),
        dsn: String::new(),
    };
    let Err(err) = Database::connect(&cfg).await else {
        panic!("未编译后端必须拒绝连接");
    };
    assert!(
        matches!(err, util::AppError::Invalid(_)),
        "未编译后端必须报 AppError::Invalid，实际 {err:?}"
    );

    // 非法名字（拼错）同样报 Invalid，不落到底层 DSN 解析
    let cfg = config::DatabaseSection {
        backend: "oracle".into(),
        dsn: String::new(),
    };
    let Err(err) = Database::connect(&cfg).await else {
        panic!("非法后端名必须拒绝连接");
    };
    assert!(matches!(err, util::AppError::Invalid(_)));
}

#[tokio::test]
async fn retired_mysql_backend_is_rejected_with_clear_message() {
    // MySQL 支持已下线（owner 2026-12-31 裁定）：连接工厂入口显式 Invalid 拒绝，
    // 文案必须明确「已下线」并指明可用后端（不落成 feature 未编译的模糊报错）。
    let cfg = config::DatabaseSection {
        backend: "mysql".into(),
        dsn: "mysql://u:p@h/db".into(),
    };
    let Err(err) = Database::connect(&cfg).await else {
        panic!("mysql 后端必须拒绝连接");
    };
    let msg = err.to_string();
    assert!(
        matches!(err, util::AppError::Invalid(_)),
        "下线的 mysql 后端必须报 AppError::Invalid，实际 {err:?}"
    );
    assert!(
        msg.contains("mysql") && msg.contains("已下线"),
        "报错文案必须明确 mysql 已下线：{msg}"
    );
}
