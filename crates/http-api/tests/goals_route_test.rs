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

/// 造会话行（sessions FK：tenant/owner 父行由夹具提供；会话自组织基座迁移起
/// 归属团队——夹具补一个 teams 父行，可见性私有）。
async fn insert_session(conn: &DatabaseConnection, tenant: Uuid, owner: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now();
    let team = db_entities::fixtures::seed_team(conn, tenant, owner).await;
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("goal-route-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("插 provider 失败: {e}"));
    let project = db_entities::fixtures::seed_project(conn, tenant, team, owner).await;
    let row = db_entities::sessions::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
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
        created_by: sea_orm::Set(None),
        id: Set(tenant),
        name: Set("foreign-t".into()),
        brand_ref: Set(None),
        created_at: Set(now),

        status: Set(1),

        archived_at: Set(None),
    };
    t.insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造外租户失败: {e}"));
    let u = db_entities::users::ActiveModel {
        id: Set(user),
        username: Set(Some("foreign-user".into())),
        deleted_username: Set(None),
        password_hash: Set(util_crypto::password::hash_password("pw123456").unwrap_or_default()),
        display_name: Set("外租户用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        deleted_at: Set(None),
        disabled_at: Set(None),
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
        activity_hook: None,
        event_forwarder: None,
        approval_service: None,
        audit: None,
        verify_every_rounds: 0, // F1 goal 校验轮（0 = 禁用——测试既有行为）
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
    let (mut state, tenant, _team) = http_api::test_support::minimal_state().await;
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
        StatusCode::FORBIDDEN,
        "跨租户访问按会话矩阵无关系 403（spec §4.2：404 只属于会话不存在）"
    );
}

// ---------------------------------------------------------------------------
// 用例 4：goal 未启用（Inner.goal = None）端点兜底 404
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_endpoint_without_runtime_falls_back_404() {
    // minimal_state 的 goal 挂点恒 None（生产由 server-core 装配直填）——
    // 端点在未装配 goal 运行时时走"未启用"兜底 404
    let (state, tenant, _team) = http_api::test_support::minimal_state().await;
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

// ---------------------------------------------------------------------------
// 用例 5：decide wake 钩子端到端（2026-12-06 主控移交任务）——approve /
// ask-answer 决定成功后唤醒该会话停靠轮（pause 档 not_before=NULL 只能被
// wake 唤醒，worker.rs:719 停靠语义）；goal 挂点缺省时端点不 wake 不报错。
// ---------------------------------------------------------------------------

/// 造停靠轮（复刻 worker 停靠序列 worker.rs:722-724：enqueue → claim → wait(None)）。
async fn park_run(runs: &std::sync::Arc<dyn adk_core::DurableRunStore>, session: Uuid) -> String {
    let run = adk_core::NewRun::new(
        "goals",
        "route-test-tenant",
        "route-test-user",
        "goal",
        serde_json::json!({ "text": "停靠轮" }),
    )
    .with_session_id(session.to_string())
    .with_concurrency_key(format!("session:{session}"), adk_core::OnConflict::Enqueue);
    let enqueued = runs
        .enqueue(run)
        .await
        .unwrap_or_else(|e| panic!("enqueue 失败：{} {}", e.code, e.message));
    let run_id = match &enqueued {
        adk_core::Enqueued::Created(r) | adk_core::Enqueued::Existing(r) => r.run_id.clone(),
        adk_core::Enqueued::Rejected { .. } => panic!("停靠轮 enqueue 不应被并发拒绝"),
    };
    let claimed = runs
        .claim(
            "goals",
            "route-test-worker",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message));
    let claimed = claimed.unwrap_or_else(|| panic!("停靠轮应可被 claim"));
    runs.wait(&claimed.record.run_id, claimed.epoch, None)
        .await
        .unwrap_or_else(|e| panic!("wait 停靠失败：{} {}", e.code, e.message));
    assert_eq!(
        claimed.record.run_id, run_id,
        "单轮队列 claim 应命中刚入队轮"
    );
    run_id
}

/// 登记审批等待项（call_id 寻址键；approve 端点 decide_by_call 的事实源）。
/// 返回登记条目的 request_id（ask-answer 文本通道的寻址键——request_id UUID）。
async fn register_pending(
    gate: &std::sync::Arc<approval::ApprovalGateImpl>,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    call_id: &str,
) -> Uuid {
    let store = gate.for_session(tenant, session, owner);
    let request_id = Uuid::now_v7();
    store
        .record_pending(tools::ApprovalRequest {
            request_id,
            tenant_id: tenant,
            owner_user_id: owner,
            session_id: session,
            run_id: "route-parked".into(),
            function_call_id: call_id.into(),
            tool: "shell".into(),
            preview: "{}".into(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));
    request_id
}

#[tokio::test]
async fn approve_success_wakes_parked_goal_run() {
    let (mut state, tenant, user, _store, runs) = state_with_goal().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let gate = std::sync::Arc::new(approval::ApprovalGateImpl::new(state.db.clone()));
    state.inject_approval(gate.clone());
    let run_id = park_run(&runs, session).await;
    register_pending(&gate, tenant, user, session, "call-wake-approve").await;

    // 停靠态前置断言：Waiting + not_before=NULL（pause 档只能被 wake 唤醒）
    let parked = runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get 停靠轮失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("停靠轮应存在"));
    assert_eq!(parked.state, adk_core::RunState::Waiting, "前置：停靠态");
    assert!(parked.not_before.is_none(), "前置：not_before=NULL");

    // HTTP approve（callId 寻址回填成功）
    let app = http_api::build_router(state.clone());
    let req = Request::post(format!("/api/runs/{}/approve", Uuid::now_v7()))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"approvalId":"call-wake-approve","approved":true}"#,
        ))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK, "approve 回执 HTTP 200");

    // 决定成功补 wake：停靠轮 not_before 置 now（可认领）
    let woken = runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get 恢复轮失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("恢复轮应存在"));
    assert_eq!(woken.state, adk_core::RunState::Waiting, "wake 不改状态");
    assert!(
        woken.not_before.is_some(),
        "approve 成功必须唤醒停靠轮（not_before NULL→now），实际 {:?}",
        woken.not_before
    );
}

// 语义锁定【goal P2 Task 2 有意变更，56bdb75"无人值守恒 4101"锁定解除；互审知会点，
// 原测试名 ask_answer_text_channel_is_running_run_only_no_wake 按新语义修订留痕】：
// ask-answer 扩停靠轮路径——answer_tx 缺失（非运行中 run）且窄 pending 存在时，
// 文本收敛为窄决定 Approve{answer} 写等待表（decide 双寻址）+ wake 停靠轮 + 200
// 成功回执；运行中 run 原语义不变（answer_tx 命中原路径优先，http_flow_test /
// approvals_route_test 回归锁）。全链镜像与 call_id 寻址形态见
// approvals_route_test::ask_answer_parked_round_fills_text_and_wakes。
#[tokio::test]
async fn ask_answer_parked_round_fills_text_via_decision_channel_and_wakes() {
    let (mut state, tenant, user, _store, runs) = state_with_goal().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let gate = std::sync::Arc::new(approval::ApprovalGateImpl::new(state.db.clone()));
    state.inject_approval(gate.clone());
    let run_id = park_run(&runs, session).await;
    let request_id = register_pending(&gate, tenant, user, session, "call-wake-ask").await;

    let app = http_api::build_router(state.clone());
    let body = format!(r#"{{"approvalId":"{request_id}","answer":"文本答案"}}"#);
    let req = Request::post("/api/ask-answer")
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    let status = resp.status();
    let json = body_json(resp).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "ask-answer 回执 HTTP 200，实际 {json}"
    );
    assert_eq!(
        json["code"], 0,
        "停靠轮路径（answer_tx 缺失）经决定通道成功回执，实际 {json}"
    );

    // 窄决定 Approve{answer} 落库（request_id 回落 decide 双寻址；文本经决定通道）
    let taken = tools::ApprovalStore::take_decision(gate.as_ref(), "call-wake-ask")
        .await
        .ok()
        .flatten();
    match taken {
        Some(tools::ApprovalDecision::Approve { answer }) => {
            assert_eq!(
                answer.as_deref(),
                Some("文本答案"),
                "文本经决定通道落库，实际 {answer:?}"
            );
        }
        other => panic!("窄决定应为 Approve{{answer}}，实际 {other:?}"),
    }

    // wake 生效：停靠轮 not_before 置 now（pause 档唯一自动恢复入口）
    let woken = runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get 恢复轮失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("恢复轮应存在"));
    assert_eq!(woken.state, adk_core::RunState::Waiting);
    assert!(
        woken.not_before.is_some(),
        "停靠轮回填必须 wake（not_before NULL→now），实际 {:?}",
        woken.not_before
    );
}
