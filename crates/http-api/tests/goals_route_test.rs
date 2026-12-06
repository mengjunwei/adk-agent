//! goal REST 回读路由测试（Task 9）：GET 快照回读（goals 表唯一事实源）/
//! PATCH 恢复触发续跑 enqueue / 跨租户访问拒绝（ensure_access 既有口径——
//! 跨租户资源不可见，404 防探测）/ goal 未启用兜底。
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    EntityTrait, QueryFilter, Set, Statement,
};
use tower::ServiceExt;
use uuid::Uuid;

use goal::store::{GoalEventSink, GoalStore};
use goal::worker::GoalWorkerConfig;
use http_api::routes::goals::GoalRuntime;

// ---------------------------------------------------------------------------
// 夹具辅助（http_basic_test 同款形态）
// ---------------------------------------------------------------------------

/// 读响应体 JSON（无效体回退 Value::Null，由调用方断言失败呈现）。
async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let body = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&body).unwrap_or_default()
}

/// 以夹具同 secret（minimal_state 用 [3u8; 32]）签 access token。
fn signed_access_token(user_id: Uuid) -> String {
    let issuer = util_crypto::jwt::JwtIssuer::new(&[3u8; 32]);
    let now = chrono::Utc::now().timestamp();
    let claims = util_crypto::jwt::Claims {
        sub: user_id.to_string(),
        exp: now + 600,
        iat: now - 60,
        jti: Uuid::now_v7().to_string(),
        token_type: "access".into(),
    };
    issuer
        .issue(&claims)
        .unwrap_or_else(|e| panic!("签发测试 token 失败: {e}"))
}

/// 夹具用户（tester）的 user_id（AuthPrincipal.tenant_id 的判定源头）。
async fn tester_user_id(conn: &DatabaseConnection) -> Uuid {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(conn)
        .await
        .ok()
        .flatten();
    m.unwrap_or_else(|| panic!("夹具用户 tester 应存在")).id
}

/// 造会话行（sessions FK：tenant/owner 父行由夹具提供）。
async fn insert_session(conn: &DatabaseConnection, tenant: Uuid, owner: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now();
    let row = db_entities::sessions::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        title: Set(Some("goal 路由测试会话".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
        archived_at: Set(None),
    };
    row.insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造会话行失败: {e}"));
    id
}

/// 跨租户造行：独立租户 + 用户（token sub 指向它即得跨租户 principal）。
async fn insert_foreign_tenant_user(conn: &DatabaseConnection) -> Uuid {
    let tenant = Uuid::now_v7();
    let user = Uuid::now_v7();
    let now = chrono::Utc::now();
    let t = db_entities::tenants::ActiveModel {
        id: Set(tenant),
        name: Set("foreign-t".into()),
        brand_ref: Set(None),
        created_at: Set(now),
    };
    t.insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造外租户失败: {e}"));
    let u = db_entities::users::ActiveModel {
        id: Set(user),
        tenant_id: Set(tenant),
        username: Set(Some("foreign-user".into())),
        deleted_username: Set(None),
        password_hash: Set(util_crypto::password::hash_password("pw123456").unwrap_or_default()),
        display_name: Set("外租户用户".into()),
        is_admin: Set(false),
        created_at: Set(now),
        deleted_at: Set(None),
    };
    u.insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造外租户用户失败: {e}"));
    user
}

/// no-op GoalEventSink（路由测试只锁 REST 面，推送序列由 server-core 装配测试覆盖）。
struct NoopSink;

impl GoalEventSink for NoopSink {
    fn on_goal_updated(&self, _goal: &wire::dto::GoalSnapshot) -> util::AppResult<()> {
        Ok(())
    }
}

/// 独立文件 SqliteRunStore（双池裁决：与业务库物理隔离，Task 5 结论）。
async fn sqlite_runs() -> std::sync::Arc<dyn adk_core::DurableRunStore> {
    let file = std::env::temp_dir().join(format!("goal-route-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let store = adk_session::SqliteRunStore::new(&url)
        .await
        .unwrap_or_else(|e| panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message));
    store
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("adk_runs 迁移失败：{} {}", e.code, e.message));
    std::sync::Arc::new(store)
}

/// 测试面 goal 运行时（store + runs + lifecycle；lifecycle 供 PATCH resume 消费）。
async fn goal_runtime(
    db: db_core::Database,
) -> (
    std::sync::Arc<GoalStore>,
    std::sync::Arc<dyn adk_core::DurableRunStore>,
    GoalRuntime,
) {
    let storage = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("测试存储装配失败: {e}"));
    let sessions = std::sync::Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), storage),
    ));
    let runs = sqlite_runs().await;
    let cfg = GoalWorkerConfig {
        queue: "goals".into(),
        worker_id: "route-test-worker".into(),
        lease_ttl: std::time::Duration::from_secs(30),
        poll_interval: std::time::Duration::from_millis(50),
        heartbeat_interval: std::time::Duration::from_secs(10),
        max_attempts: 3,
        empty_run_blocked_threshold: 3,
        run_budget: config::GoalRunBudget::default(),
        target: "goal".into(),
        wait_until_secs: None,
    };
    let store = std::sync::Arc::new(GoalStore::new(db.clone()));
    let lifecycle = std::sync::Arc::new(goal::GoalLifecycle::new(
        store.clone(),
        runs.clone(),
        sessions,
        std::sync::Arc::new(NoopSink),
        cfg,
    ));
    let rt = GoalRuntime {
        store: store.clone(),
        lifecycle,
    };
    (store, runs, rt)
}

/// 带 goal 运行时的 state（GET/PATCH 前装配）。
async fn state_with_goal() -> (
    http_api::state::AppState,
    Uuid,
    Uuid,
    std::sync::Arc<GoalStore>,
    std::sync::Arc<dyn adk_core::DurableRunStore>,
) {
    let (mut state, tenant) = http_api::test_support::minimal_state().await;
    let user = tester_user_id(state.db.conn()).await;
    let (store, runs, rt) = goal_runtime(state.db.clone()).await;
    state.set_goal(rt);
    (state, tenant, user, store, runs)
}

async fn get_goal(
    state: &http_api::state::AppState,
    user: Uuid,
    session: Uuid,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/sessions/{session}/goal"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

// ---------------------------------------------------------------------------
// 用例 1：GET 快照回读 + 无 goal 信封空
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_goal_returns_snapshot() {
    let (state, tenant, user, store, _runs) = state_with_goal().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let snap = store
        .create(tenant, session, "整理 issue 清单", Some(1000))
        .await
        .unwrap_or_else(|e| panic!("造 goal 行失败：{e}"));
    let resp = get_goal(&state, user, session).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "信封 200：{json}");
    assert_eq!(
        json["data"]["goalId"], snap.goal_id,
        "goalId 回读一致：{json}"
    );
    assert_eq!(json["data"]["status"], "active", "快照状态：{json}");
    assert_eq!(
        json["data"]["tokenBudget"], 1000,
        "预算字段 camelCase 回读：{json}"
    );

    // 无 goal 的会话：404 语义以空信封承载（None → data 空对象）
    let session2 = insert_session(state.db.conn(), tenant, user).await;
    let resp = get_goal(&state, user, session2).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0);
    assert!(
        json["data"].as_object().is_none_or(|m| m.is_empty()),
        "无 goal 应返回空信封 data：{json}"
    );
}

// ---------------------------------------------------------------------------
// 用例 2：PATCH 恢复（paused → active）触发 resume 续跑 enqueue
// ---------------------------------------------------------------------------

#[tokio::test]
async fn patch_resume_reenqueues_run() {
    let (state, tenant, user, store, runs) = state_with_goal().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let snap = store
        .create(tenant, session, "待恢复目标", None)
        .await
        .unwrap_or_else(|e| panic!("造 goal 行失败：{e}"));
    let goal_uid = Uuid::parse_str(&snap.goal_id).unwrap_or_default();
    store
        .pause_if_active(goal_uid)
        .await
        .unwrap_or_else(|e| panic!("置 paused 失败：{e}"));
    let paused = store
        .get(goal_uid)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("goal 行应存在"));
    if paused.status != "paused" {
        panic!("前置：goal 应 paused，实际 {paused:?}");
    }

    let app = http_api::build_router(state.clone());
    let req = Request::patch(format!("/api/sessions/{session}/goal"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .header("content-type", "application/json")
        .body(Body::from(r#"{"status":"active"}"#))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["data"]["status"], "active", "恢复后 active：{json}");
    assert!(
        json["data"]["pauseReason"].is_null(),
        "恢复后 pause_reason 清空：{json}"
    );

    // resume 续跑 enqueue：adk_runs 出现 Queued（run_seq=1 幂等键）
    let filter = adk_core::RunFilter::default()
        .queue("goals")
        .states(vec![adk_core::RunState::Queued]);
    let queued = runs
        .list(filter)
        .await
        .unwrap_or_else(|e| panic!("runs.list 失败：{} {}", e.code, e.message));
    if queued.len() != 1 {
        panic!(
            "PATCH resume 应触发续跑 enqueue 恰一条，实际 Queued {} 条",
            queued.len()
        );
    }
    let key = queued[0]
        .idempotency_key
        .clone()
        .unwrap_or_else(|| panic!("续跑轮幂等键应存在"));
    if key != format!("goal:{goal_id_patched}:1", goal_id_patched = snap.goal_id) {
        panic!("续跑轮幂等键应为 goal:{{id}}:1，实际 {key}");
    }
}

// ---------------------------------------------------------------------------
// 用例 3：跨租户拒绝（ensure_access 既有口径：跨租户资源不可见 → 404 防探测）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_goal_rejects_cross_tenant() {
    let (state, tenant, user, store, _runs) = state_with_goal().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    store
        .create(tenant, session, "他租户不可见的目标", None)
        .await
        .unwrap_or_else(|e| panic!("造 goal 行失败：{e}"));
    let foreign_user = insert_foreign_tenant_user(state.db.conn()).await;
    let resp = get_goal(&state, foreign_user, session).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "跨租户访问按不可见拒绝（404 防探测既有口径）"
    );
}

// ---------------------------------------------------------------------------
// 用例 4：goal 未启用（Inner.goal = None）端点兜底 404
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_endpoint_without_runtime_falls_back_404() {
    // minimal_state 的 goal 挂点恒 None（生产由 server-core 装配直填）——
    // 端点在未装配 goal 运行时时走"未启用"兜底 404
    let (state, tenant) = http_api::test_support::minimal_state().await;
    let user = tester_user_id(state.db.conn()).await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let app = http_api::build_router(state);
    let req = Request::get(format!("/api/sessions/{session}/goal"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "goal 未启用端点兜底 404"
    );
}

/// raw SQL 兜底辅助（迁移完整性冒烟：goals 表存在）——用例 1 前置的隐式校验，
/// 独立断言迁移面（恒建全表含 goals）。
#[tokio::test]
async fn goals_table_exists_after_migrate() {
    let (state, _tenant, _user, _store, _runs) = state_with_goal().await;
    let ok = state
        .db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT 1 FROM goals LIMIT 1",
            vec![],
        ))
        .await
        .is_ok();
    assert!(ok, "迁移后 goals 表必须存在（恒建全表）");
}
