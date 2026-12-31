//! goals 五态表迁移测试（建表+默认值 / 单会话单 goal 唯一键 / CHECK 约束）。
//! SQLite 本地必跑段；PG 侧 DDL 由 matrix_test 迁移 roundtrip 覆盖（MySQL 支持已下线）。
//! 断言形态照 migration_test.rs：panic! 断言，禁 unwrap/expect。
use sea_orm::{ConnectionTrait, DatabaseConnection, QueryResult, Statement};

/// 测试固定 UUID（SQLite 侧 uuid 列渲染为 TEXT，直接用字符串字面量）。
const TENANT_ID: &str = "11111111-1111-1111-1111-111111111111";
const USER_ID: &str = "22222222-2222-2222-2222-222222222222";
const TEAM_ID: &str = "66666666-6666-6666-6666-666666666666";
const SESSION_ID: &str = "33333333-3333-3333-3333-333333333333";
const GOAL_ID: &str = "44444444-4444-4444-4444-444444444444";
const GOAL_ID_2: &str = "55555555-5555-5555-5555-555555555555";
const PROVIDER_ID: &str = "65000000-0000-0000-0000-000000000001";
const PROJECT_ID: &str = "60000000-0000-0000-0000-000000000001";
const TS: &str = "2026-12-06T00:00:00Z";

async fn setup_migrated_db() -> DatabaseConnection {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    if let Err(e) = db_migration::migrate(&db).await {
        panic!("迁移失败：{e:?}");
    }
    db.conn().clone()
}

/// 造 FK 父行链 tenants → users → teams → sessions（foreign_keys=ON 时 goals 插入依赖父行；
/// 会话自组织基座迁移起必带 team_id）。
async fn seed_parent_rows(db: &DatabaseConnection) {
    for sql in [
        format!(
            "INSERT INTO tenants (id, name, created_at) VALUES ('{TENANT_ID}', 'goal-test-tenant', '{TS}');"
        ),
        format!(
            // users 全局化（m20261212）：无 tenant_id 列
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES ('{USER_ID}', 'goal-tester', 'hash', 'goal 测试用户', '{TS}');"
        ),
        format!(
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES ('{TEAM_ID}', '{TENANT_ID}', 'goal-test-team', '{USER_ID}', '{TS}');"
        ),
        // 供应商行（sessions.provider_id 必选语义 FK 父行）
        format!(
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES ('{PROVIDER_ID}', '{TENANT_ID}', '{TEAM_ID}', 'goal-test-provider', 1, \
             'https://example.invalid/v1', NULL, NULL, 1, '{USER_ID}', 1);"
        ),
        // 默认项目行（sessions.project_id 必选语义 FK 父行）
        format!(
            "INSERT INTO projects (id, tenant_id, team_id, name, created_by, created_at, updated_at) \
             VALUES ('{PROJECT_ID}', '{TENANT_ID}', '{TEAM_ID}', '默认项目', '{USER_ID}', '{TS}', '{TS}');"
        ),
        format!(
            "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, project_id, provider_id, source, last_active_at, created_at, updated_at) \
             VALUES ('{SESSION_ID}', '{TENANT_ID}', '{USER_ID}', '{TEAM_ID}', '{PROJECT_ID}', '{PROVIDER_ID}', 1, '{TS}', '{TS}', '{TS}');"
        ),
    ] {
        if let Err(e) = db
            .execute_raw(Statement::from_string(
                sea_orm::DatabaseBackend::Sqlite,
                sql.clone(),
            ))
            .await
        {
            panic!("父行造数失败 [{sql}]: {e}");
        }
    }
}

async fn exec(db: &DatabaseConnection, sql: String) -> Result<u64, ()> {
    db.execute_raw(Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        sql,
    ))
    .await
    .map(|r| r.rows_affected())
    .map_err(|_| ())
}

async fn query_one(db: &DatabaseConnection, sql: String) -> Option<QueryResult> {
    db.query_one_raw(Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        sql,
    ))
    .await
    .ok()
    .flatten()
}

#[tokio::test]
async fn goals_table_created_and_row_inserts() {
    let db = setup_migrated_db().await;
    seed_parent_rows(&db).await;
    // 默认值列（status/tokens_used/run_seq/consecutive_empty_runs）省略插入，验证 DEFAULT 子句
    let insert = format!(
        "INSERT INTO goals (goal_id, tenant_id, session_id, objective, pause_reason, token_budget, created_at, updated_at) \
         VALUES ('{GOAL_ID}', '{TENANT_ID}', '{SESSION_ID}', '把仓库测试补齐到全绿', NULL, 100000, '{TS}', '{TS}');"
    );
    assert!(exec(&db, insert).await.is_ok(), "合法 active 行必须可插入");
    let row = query_one(
        &db,
        format!(
            "SELECT objective, status, pause_reason, token_budget, tokens_used, run_seq, consecutive_empty_runs \
             FROM goals WHERE goal_id = '{GOAL_ID}';"
        ),
    )
    .await;
    let Some(row) = row else {
        panic!("插入行必须可读回");
    };
    let objective: String = row.try_get_by_index(0).unwrap_or_default();
    assert_eq!(objective, "把仓库测试补齐到全绿", "objective 读回一致");
    let status: i16 = row.try_get_by_index(1).unwrap_or_default();
    assert_eq!(status, 1, "status 缺省必须为 DEFAULT 1（active）");
    let pause_reason: Option<String> = row.try_get_by_index(2).ok().flatten();
    assert_eq!(pause_reason, None, "pause_reason 缺省必须为 NULL");
    let token_budget: Option<i64> = row.try_get_by_index(3).ok().flatten();
    assert_eq!(token_budget, Some(100000), "token_budget 读回一致");
    let tokens_used: i64 = row.try_get_by_index(4).unwrap_or_default();
    assert_eq!(tokens_used, 0, "tokens_used 缺省必须为 DEFAULT 0");
    let run_seq: i64 = row.try_get_by_index(5).unwrap_or_default();
    assert_eq!(
        run_seq, 0,
        "run_seq 缺省必须为 DEFAULT 0（续跑轮序号，非租约列）"
    );
    let empty_runs: i16 = row.try_get_by_index(6).unwrap_or_default();
    assert_eq!(empty_runs, 0, "consecutive_empty_runs 缺省必须为 DEFAULT 0");
}

#[tokio::test]
async fn unique_tenant_session_rejects_duplicate() {
    let db = setup_migrated_db().await;
    seed_parent_rows(&db).await;
    let insert = |goal_id: &str| {
        format!(
            "INSERT INTO goals (goal_id, tenant_id, session_id, objective, created_at, updated_at) \
             VALUES ('{goal_id}', '{TENANT_ID}', '{SESSION_ID}', '目标', '{TS}', '{TS}');"
        )
    };
    assert!(exec(&db, insert(GOAL_ID)).await.is_ok(), "首次插入必须成功");
    assert!(
        exec(&db, insert(GOAL_ID_2)).await.is_err(),
        "同 (tenant_id, session_id) 二次插入必须报唯一键冲突（单会话单 goal）"
    );
}

#[tokio::test]
async fn status_check_rejects_unknown_code() {
    let db = setup_migrated_db().await;
    seed_parent_rows(&db).await;
    let insert_with_status = |goal_id: &str, status: i16| {
        format!(
            "INSERT INTO goals (goal_id, tenant_id, session_id, objective, status, created_at, updated_at) \
             VALUES ('{goal_id}', '{TENANT_ID}', '{SESSION_ID}', '目标', {status}, '{TS}', '{TS}');"
        )
    };
    assert!(
        exec(&db, insert_with_status(GOAL_ID, 6)).await.is_err(),
        "status=6 必须报 CHECK 约束错误（五态之外非法）"
    );
    // status=5（complete，唯一可被新目标覆盖的终态）合法；其余业务列走 DEFAULT
    assert!(
        exec(&db, insert_with_status(GOAL_ID, 5)).await.is_ok(),
        "status=5（complete）必须合法"
    );
    let row = query_one(
        &db,
        format!("SELECT status, tokens_used FROM goals WHERE goal_id = '{GOAL_ID}';"),
    )
    .await;
    let Some(row) = row else {
        panic!("complete 行必须可读回");
    };
    let status: i16 = row.try_get_by_index(0).unwrap_or_default();
    assert_eq!(status, 5, "status 读回一致");
    let tokens_used: i64 = row.try_get_by_index(1).unwrap_or_default();
    assert_eq!(tokens_used, 0, "未显式赋值的业务列走 DEFAULT 0");
}
