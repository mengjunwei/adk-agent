//! 审批/ask 回填 REST 路由测试（goal P2 Task 2）：无人值守停靠轮的 ask 文本回填
//! 与等待表只读端点。
//!
//! 语义锁定（56bdb75"无人值守恒 4101"的有意变更，互审知会点）：ask-answer 端点
//! 扩停靠轮路径——answer_tx 缺失（运行中文本通道未挂）且窄 pending 存在时，文本
//! 经决定通道收敛为 `Approve { answer }` 写窄等待表 + 双视图镜像 + wake 停靠轮；
//! 运行中 run 原语义不变（answer_tx 命中原路径优先）。等待表只读端点为无人值守轮
//! 的寻址键来源兜底（triage ②-8 SSE 缺口的 REST 补位）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use adk_core::{ApprovalScope, ApprovalStore as AdkStore, ToolConfirmationRequest};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sha2::Digest;
use tower::ServiceExt;
use uuid::Uuid;

use goal::store::{GoalEventSink, GoalStore};
use goal::worker::GoalWorkerConfig;
use http_api::routes::goals::GoalRuntime;
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};

// ---------------------------------------------------------------------------
// 夹具辅助（goals_route_test 同款形态）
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
        name: Set("approvals-provider".into()),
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
        title: Set(Some("审批路由测试会话".into())),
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

/// 独立文件 SqliteRunStore（双池裁决：与业务库物理隔离）。
async fn sqlite_runs() -> std::sync::Arc<dyn adk_core::DurableRunStore> {
    let file = std::env::temp_dir().join(format!("approval-route-{}.db", Uuid::now_v7().simple()));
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

/// 测试面 goal 运行时（lifecycle 供 wake_parked_after_decide 消费）。
/// 返回 (GoalRuntime, runs)——runs 须与停靠轮造轮共享同一实例（wake_session_parked
/// 扫描 lifecycle 持有的 store，双实例互不可见）。
async fn goal_runtime(
    db: db_core::Database,
) -> (GoalRuntime, std::sync::Arc<dyn adk_core::DurableRunStore>) {
    let storage = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("测试存储装配失败: {e}"));
    let sessions = std::sync::Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), storage),
    ));
    let runs = sqlite_runs().await;
    let cfg = GoalWorkerConfig {
        queue: "goals".into(),
        worker_id: "approval-route-worker".into(),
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
    (GoalRuntime { store, lifecycle }, runs)
}

/// 带 goal 运行时 + 独立审批域 gate 的 state（gate 句柄另行返回供登记/断言）。
/// 返回 (state, tenant, user, runs, gate)。
async fn state_with_goal_and_gate() -> (
    http_api::state::AppState,
    Uuid,
    Uuid,
    std::sync::Arc<dyn adk_core::DurableRunStore>,
    std::sync::Arc<approval::ApprovalGateImpl>,
) {
    let (mut state, tenant, _team) = http_api::test_support::minimal_state().await;
    let user = tester_user_id(state.db.conn()).await;
    let (rt, runs) = goal_runtime(state.db.clone()).await;
    state.set_goal(rt);
    let gate = std::sync::Arc::new(approval::ApprovalGateImpl::new(state.db.clone()));
    state.inject_approval(gate.clone());
    (state, tenant, user, runs, gate)
}

/// 造停靠轮（复刻 worker 停靠序列：enqueue → claim → wait(None)），返回 run_id。
/// app/user 按 identity 装配口径（tenant/owner UUID 字符串——原生 apply 的
/// RunFilter 会话三元过滤据此命中停靠轮）。
async fn park_run(
    runs: &std::sync::Arc<dyn adk_core::DurableRunStore>,
    tenant: Uuid,
    user: Uuid,
    session: Uuid,
) -> String {
    let run = adk_core::NewRun::new(
        "goals",
        tenant.to_string(),
        user.to_string(),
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
            "approval-route-worker",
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

/// 窄等待项样本（call_id 寻址键；owner/session 归属本租户 tester）。
fn pending_req(tenant: Uuid, owner: Uuid, session: Uuid, call_id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: Uuid::now_v7(),
        tenant_id: tenant,
        owner_user_id: owner,
        session_id: session,
        run_id: "route-parked".into(),
        function_call_id: call_id.into(),
        tool: "ask_user".into(),
        preview: r#"{"question":"周三下午几点开会？"}"#.into(),
        created_at: chrono::Utc::now(),
    }
}

/// 登记窄 pending（call_id 寻址键），返回 request_id。
async fn register_pending(
    gate: &std::sync::Arc<approval::ApprovalGateImpl>,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    call_id: &str,
) -> Uuid {
    let req = pending_req(tenant, owner, session, call_id);
    let request_id = req.request_id;
    ApprovalStore::record_pending(gate.as_ref(), req)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));
    request_id
}

/// 登记窄 pending（直接给条目——跨租户用例需要 foreign tenant_id 原样入库）。
async fn register_pending_raw(
    gate: &std::sync::Arc<approval::ApprovalGateImpl>,
    req: ApprovalRequest,
) -> Uuid {
    let request_id = req.request_id;
    ApprovalStore::record_pending(gate.as_ref(), req)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));
    request_id
}

/// 双视图登记：adk pending（governed hold 形态——停靠轮恢复扫描的事实源），
/// function_call_id 与窄登记同键（镜像桥反查锚点）。返回 (scope, fingerprint)。
async fn seed_adk_pending(
    gate: &std::sync::Arc<approval::ApprovalGateImpl>,
    tenant: Uuid,
    session: Uuid,
    call_id: &str,
) -> (ApprovalScope, String) {
    let scope = ApprovalScope::new(tenant.to_string(), "route-test-user", session.to_string());
    let call = ToolConfirmationRequest::new(
        "ask_user",
        serde_json::json!({ "question": "周三下午几点开会？" }),
    )
    .with_function_call_id(call_id);
    let fingerprint = call.fingerprint();
    AdkStore::record_pending(gate.as_ref(), &scope, &call)
        .await
        .unwrap_or_else(|e| panic!("adk pending 登记失败: {e}"));
    (scope, fingerprint)
}

/// POST ask-answer（body 原样 JSON 字符串）。
async fn post_ask_answer(
    state: &http_api::state::AppState,
    user: Uuid,
    body: String,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::post("/api/ask-answer")
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

/// POST approve（body 原样 JSON 字符串；路径 run_id 仅语义占位）。
async fn post_approve(
    state: &http_api::state::AppState,
    user: Uuid,
    body: String,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::post(format!("/api/runs/{}/approve", Uuid::now_v7()))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

// ---------------------------------------------------------------------------
// 用例 1：停靠轮 ask-answer 文本回填（决定通道收敛 + 镜像 + wake）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ask_answer_parked_round_fills_text_and_wakes() {
    let (state, tenant, user, runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let run_id = park_run(&runs, tenant, user, session).await;
    register_pending(&gate, tenant, user, session, "call-park-ask").await;
    // adk 视图 pending（停靠轮 governed hold 登记形态）——镜像桥反查锚点
    let (scope, fingerprint) = seed_adk_pending(&gate, tenant, session, "call-park-ask").await;

    // 停靠态前置：Waiting + not_before=NULL（pause 档只能被 wake 唤醒）
    let parked = runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get 停靠轮失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("停靠轮应存在"));
    assert_eq!(parked.state, adk_core::RunState::Waiting, "前置：停靠态");
    assert!(parked.not_before.is_none(), "前置：not_before=NULL");

    // POST ask-answer（callId 寻址 + 文本答案）
    let resp = post_ask_answer(
        &state,
        user,
        r#"{"approvalId":"call-park-ask","answer":"周三下午两点"}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "回执 HTTP 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "停靠轮路径成功回执：{json}");

    // 窄决定 Approve{answer} 落库（take_decision 取走验证）
    let taken = ApprovalStore::take_decision(gate.as_ref(), "call-park-ask")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    match taken {
        Some(ApprovalDecision::Approve { answer }) => {
            assert_eq!(
                answer.as_deref(),
                Some("周三下午两点"),
                "文本经决定通道落库，实际 {answer:?}"
            );
        }
        other => panic!("窄决定应为 Approve{{answer}}，实际 {other:?}"),
    }

    // adk 视图镜像命中：take_approval 回完整 ToolApproval（message 承载答案文本）
    let approval = AdkStore::take_approval(gate.as_ref(), &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("take_approval 失败: {e}"));
    match approval {
        Some(a) => {
            assert_eq!(
                a.decision,
                adk_core::ToolConfirmationDecision::Approve,
                "镜像决定方向"
            );
            assert_eq!(
                a.message.as_deref(),
                Some("周三下午两点"),
                "答案文本经 ToolApproval.message 承载，实际 {:?}",
                a.message
            );
        }
        None => panic!("adk 视图镜像未命中（恢复扫描将永不重派）"),
    }

    // wake 生效：停靠轮 not_before 置 now（可认领）
    let woken = runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get 恢复轮失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("恢复轮应存在"));
    assert_eq!(woken.state, adk_core::RunState::Waiting, "wake 不改状态");
    assert!(
        woken.not_before.is_some(),
        "ask-answer 停靠轮路径必须 wake（not_before NULL→now），实际 {:?}",
        woken.not_before
    );
}

// ---------------------------------------------------------------------------
// 用例 2：approve note 文本载体（note=Some(非空) → Approve{answer}）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approve_note_carries_answer_text() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    register_pending(&gate, tenant, user, session, "call-note-approve").await;

    // POST approve（approved=true + note=答案文本）
    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-note-approve","approved":true,"note":"答案是 42"}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "approve 回执 HTTP 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "决定成功回执：{json}");

    // 窄决定 Approve{answer: Some("答案是 42")} 落库
    let taken = ApprovalStore::take_decision(gate.as_ref(), "call-note-approve")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    match taken {
        Some(ApprovalDecision::Approve { answer }) => {
            assert_eq!(
                answer.as_deref(),
                Some("答案是 42"),
                "note 经 answer 文本载体落库，实际 {answer:?}"
            );
        }
        other => panic!("窄决定应为 Approve{{answer}}，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 用例 3：运行中 run 原语义回归（answer_tx 通道优先，不写决定面）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ask_answer_running_round_keeps_answer_tx_semantics() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let request_id = register_pending(&gate, tenant, user, session, "call-running-ask").await;

    // 运行中形态：wait_answer 挂起 answer_tx（工具真实 await 的等价物）
    let gate_for_wait = gate.clone();
    let waiter = tokio::spawn(async move {
        gate_for_wait
            .wait_answer(request_id)
            .await
            .unwrap_or_else(|e| panic!("wait_answer 失败: {e}"))
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await; // 等通道挂上

    // POST ask-answer（request_id UUID 寻址——旧路径兼容）
    let body = format!(r#"{{"approvalId":"{request_id}","answer":"文本答案"}}"#);
    let resp = post_ask_answer(&state, user, body).await;
    assert_eq!(resp.status(), StatusCode::OK, "回执 HTTP 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "运行中通道成功回执：{json}");

    // 文本走 answer_tx（wait_answer 收到）——原语义回归
    assert_eq!(
        waiter.await.ok().as_deref(),
        Some("文本答案"),
        "ask 文本经等待通道送达"
    );
    // 决定面无残留：运行中通道不写 decided（通道与决定通道分立）
    let taken = ApprovalStore::take_decision(gate.as_ref(), "call-running-ask")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert!(taken.is_none(), "运行中通道不走决定面，实际 {taken:?}");
}

// ---------------------------------------------------------------------------
// 用例 4：等待项不存在 → 4101 幂等回执（不泄露存在性；UUID 与 call_id 形态同形）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ask_answer_missing_pending_receipts_4101() {
    let (state, _tenant, user, _runs, _gate) = state_with_goal_and_gate().await;

    // 未知 UUID（run 已结束/从未登记）
    let ghost = Uuid::now_v7();
    let resp = post_ask_answer(
        &state,
        user,
        format!(r#"{{"approvalId":"{ghost}","answer":"x"}}"#),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "幂等丢弃也返回 200 信封");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 4101, "未知等待项幂等回执：{json}");

    // 未知非 UUID（call_id 形态合法化后查无同形——防枚举口径不变）
    let resp = post_ask_answer(
        &state,
        user,
        r#"{"approvalId":"call-ghost","answer":"x"}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 4101, "未知 call_id 同形幂等回执：{json}");
}

// ---------------------------------------------------------------------------
// 用例 5：跨租户等待项 → 4101（归属过滤回归）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ask_answer_cross_tenant_receipts_4101() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    // 外租户条目（tenant_id 原样入库——record_pending 不改写归属）
    let foreign_tenant = Uuid::now_v7();
    let req = ApprovalRequest {
        request_id: Uuid::now_v7(),
        tenant_id: foreign_tenant,
        owner_user_id: Uuid::now_v7(),
        session_id: Uuid::now_v7(),
        run_id: "foreign-run".into(),
        function_call_id: "call-foreign-ask".into(),
        tool: "ask_user".into(),
        preview: "{}".into(),
        created_at: chrono::Utc::now(),
    };
    let foreign_rid = register_pending_raw(&gate, req).await;

    // 本租户 principal 回填外租户条目 → 4101
    let body = format!(r#"{{"approvalId":"{foreign_rid}","answer":"x"}}"#);
    let resp = post_ask_answer(&state, user, body).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 4101, "跨租户等待项 4101 幂等回执：{json}");
    let _ = tenant;
}

// ---------------------------------------------------------------------------
// 用例 6：等待表只读端点（本会话列举 + 跨租户 404 防探测）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_session_approvals_scoped_by_access() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let _rid1 = register_pending(&gate, tenant, user, session, "call-list-1").await;
    let _rid2 = register_pending(&gate, tenant, user, session, "call-list-2").await;

    // 本会话列举：两条 pending，字段一致
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/sessions/{session}/approvals"))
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
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "列举成功信封：{json}");
    let items = json["data"]["approvals"].as_array().unwrap_or_else(|| {
        panic!("data.approvals 应为数组：{json}");
    });
    if items.len() != 2 {
        panic!("本会话应列举 2 条等待项，实际 {}：{json}", items.len());
    }
    for item in items {
        let call_id = item["callId"].as_str().unwrap_or_default().to_string();
        assert!(
            call_id == "call-list-1" || call_id == "call-list-2",
            "callId 寻址键回读：{item}"
        );
        assert_eq!(item["tool"], "ask_user", "tool 字段回读：{item}");
        assert!(
            item["preview"].as_str().is_some(),
            "preview 字段回读：{item}"
        );
        assert!(
            item["createdAt"].is_string(),
            "createdAt 字段回读（camelCase）：{item}"
        );
    }

    // 跨租户用户访问：404（ensure_access 既有口径——跨租户资源不可见防探测）
    let foreign_user = insert_foreign_tenant_user(state.db.conn()).await;
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/sessions/{session}/approvals"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(foreign_user)),
        )
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "跨租户访问按会话矩阵无关系 403（spec §4.2：404 只属于会话不存在）"
    );
}

// ---------------------------------------------------------------------------
// 用例 7（登记项 2）：approve remember=true 落 standing 常驻规则
// ---------------------------------------------------------------------------

/// shell 等待项样本（preview 带 command 字段——remember 规则的命令事实源形态）。
fn shell_pending_req(tenant: Uuid, owner: Uuid, session: Uuid, call_id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: Uuid::now_v7(),
        tenant_id: tenant,
        owner_user_id: owner,
        session_id: session,
        run_id: "route-remember".into(),
        function_call_id: call_id.into(),
        tool: "shell".into(),
        preview: r#"{"command":"cargo test --workspace"}"#.into(),
        created_at: chrono::Utc::now(),
    }
}

#[tokio::test]
async fn approve_remember_persists_standing_rule() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    // 登记 shell 等待项（call_id 寻址键；owner=夹具 tester——规则的 user 归属事实源）
    let req = shell_pending_req(tenant, user, session, "call-remember-1");
    ApprovalStore::record_pending(gate.as_ref(), req)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));

    // POST approve（approved=true + remember=true）
    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-remember-1","approved":true,"remember":true}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "approve 回执 HTTP 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "决定成功回执：{json}");

    // 决定已回填（纯批准——remember 不占 note 通道）
    let taken = ApprovalStore::take_decision(gate.as_ref(), "call-remember-1")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    match taken {
        Some(ApprovalDecision::Approve { .. }) => {}
        other => panic!("窄决定应为 Approve，实际 {other:?}"),
    }

    // standing 常驻规则行已落库（对照 standing approvals 既有行形态：
    // fingerprint=NULL + prefix_digest=sha256(prefix)，scope=0 哨兵会话，user/tool 锁定）
    let rows = db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(tenant))
        .all(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("规则行查询失败: {e}"));
    if rows.len() != 1 {
        panic!("应恰好落 1 条常驻规则，实际 {} 条：{rows:?}", rows.len());
    }
    let row = &rows[0];
    assert_eq!(row.user_id, user, "规则 user 归属锁定等待项属主");
    assert_eq!(row.scope, 0, "scope=0 常驻（跨会话）");
    assert_eq!(
        row.session_id,
        approval::ZERO_SESSION,
        "哨兵会话（规范 12）"
    );
    assert_eq!(row.tool.as_deref(), Some("shell"), "tool 归属锁定");
    assert_eq!(
        row.prefix.as_deref(),
        Some("cargo test --workspace"),
        "prefix = 审批命令（等待项 preview 事实源）"
    );
    assert!(
        row.fingerprint.is_none(),
        "fingerprint=NULL（standing 行形态）"
    );
    let digest = sha2::Sha256::digest("cargo test --workspace".as_bytes()).to_vec();
    assert_eq!(
        row.prefix_digest.as_deref(),
        Some(digest.as_slice()),
        "prefix_digest=sha256(prefix)"
    );
    assert!(row.enabled, "默认启用");

    // 语义闭环：落库后 standing_allow 对同前缀命令命中 Allow（下次免审批卡）
    let hit = gate
        .standing_allow(tenant, session, user, "shell", "cargo test --workspace")
        .await
        .unwrap_or_else(|e| panic!("standing_allow 失败: {e}"));
    assert!(
        matches!(hit, Some(approval::Verdict::Allow)),
        "落库规则应被 standing 判定命中，实际 {hit:?}"
    );
}

/// remember=false / 缺省（旧客户端）不落规则——附加物语义只随显式勾选生效。
#[tokio::test]
async fn approve_without_remember_persists_no_rule() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let req = shell_pending_req(tenant, user, session, "call-remember-0");
    ApprovalStore::record_pending(gate.as_ref(), req)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));
    // remember 缺省（旧客户端 body 形态）
    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-remember-0","approved":true}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "纯批准回执：{json}");
    let rows = db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(tenant))
        .all(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("规则行查询失败: {e}"));
    assert!(
        rows.is_empty(),
        "remember 缺省不落规则，实际 {} 条",
        rows.len()
    );
}

// ---------------------------------------------------------------------------
// 用例 8（登记项 3）：ask-answer 停靠路径空白串拒绝回填（4101 对称兜底）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ask_answer_blank_text_receipts_4101() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    register_pending(&gate, tenant, user, session, "call-blank-ask").await;

    // 空串答案：停靠路径拒绝回填（4101 幂等不落库不 wake——与 approve 空白 note
    // 兜底对称：口径对称 / 垃圾轮次防护 / 防误触）
    let resp = post_ask_answer(
        &state,
        user,
        r#"{"approvalId":"call-blank-ask","answer":""}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "幂等回执 HTTP 200 信封");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 4101, "空白串拒绝回填（4101 幂等）：{json}");

    // 纯空白串同口径（trim 兜底）
    let resp = post_ask_answer(
        &state,
        user,
        r#"{"approvalId":"call-blank-ask","answer":"   "}"#.into(),
    )
    .await;
    let json = body_json(resp).await;
    assert_eq!(json["code"], 4101, "纯空白串同口径拒绝：{json}");

    // 决定面无残留：拒绝回填不落库（等待项仍可后续正常回填）
    let taken = ApprovalStore::take_decision(gate.as_ref(), "call-blank-ask")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert!(taken.is_none(), "空白串不得落决定面，实际 {taken:?}");

    // 等待项未被破坏：合法文本仍可正常回填（防误触不误伤后续真实回答）
    let resp = post_ask_answer(
        &state,
        user,
        r#"{"approvalId":"call-blank-ask","answer":"合法回答"}"#.into(),
    )
    .await;
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "后续合法回答照常回填：{json}");
}

// ---------------------------------------------------------------------------
// 用例 N（审批链原生化对齐）：原生收件箱主路径——submit_inbox 入箱 → GET 列出
// （原生请求卡片形态）→ POST approve 走原生 decide → 决策落宽视图 store + 停靠轮
// 由原生 apply 唤醒（wake 钩子在原生路径退役）+ 窄联动写等待表。
// ---------------------------------------------------------------------------

/// 停靠调用样本（hold_or_take_decision ②b 构造的同款 ApprovalCall 形态）。
fn held_call(tenant: Uuid, owner: Uuid, session: Uuid, call_id: &str) -> adk_core::ApprovalCall {
    adk_core::ApprovalCall {
        scope: adk_core::ApprovalScope::new(
            tenant.to_string(),
            owner.to_string(),
            session.to_string(),
        ),
        request: ToolConfirmationRequest::new(
            "ask_user",
            serde_json::json!({ "question": "原生路径几点开会？" }),
        )
        .with_function_call_id(call_id),
        reason: "Tool 'ask_user' requires user approval".into(),
        agent_name: "root".into(),
        invocation_id: "inv-native".into(),
        run_id: None,
        acting: None,
    }
}

#[tokio::test]
async fn native_inbox_approve_decision_wakes_parked_run() {
    let (state, tenant, user, runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;

    // 造停靠轮（worker.rs 停靠序列严格同款：enqueue → claim → set_checkpoint
    // (AwaitingApproval 指纹) → wait——原生 apply 的会话扫描按 checkpoint 指纹
    // 过滤命中；wait 先于 checkpoint 会令 epoch 失效，序不可换）
    let fingerprint = held_call(tenant, user, session, "call-native-1")
        .request
        .fingerprint();
    let new = adk_core::NewRun::new(
        "goals",
        tenant.to_string(),
        user.to_string(),
        "goal",
        serde_json::json!({ "text": "停靠轮" }),
    )
    .with_session_id(session.to_string())
    .with_concurrency_key(format!("session:{session}"), adk_core::OnConflict::Enqueue);
    let run_id = match runs
        .enqueue(new)
        .await
        .unwrap_or_else(|e| panic!("enqueue 失败：{} {}", e.code, e.message))
    {
        adk_core::Enqueued::Created(r) | adk_core::Enqueued::Existing(r) => r.run_id.clone(),
        adk_core::Enqueued::Rejected { .. } => panic!("停靠轮 enqueue 不应被并发拒绝"),
    };
    let claimed = runs
        .claim(
            "goals",
            "approval-route-worker",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("停靠轮应可被 claim"));
    runs.set_checkpoint(
        &run_id,
        claimed.epoch,
        adk_core::RunCheckpointRef::AwaitingApproval {
            session_id: session.to_string(),
            invocation_id: None,
            fingerprints: vec![fingerprint],
            expires_at: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("set_checkpoint 失败：{} {}", e.code, e.message));
    runs.wait(&run_id, claimed.epoch, None)
        .await
        .unwrap_or_else(|e| panic!("wait 停靠失败：{} {}", e.code, e.message));

    // 原生服务装配（生产 serve 流程同构——goal 装配段带 run store 注入）
    gate.init_approval_service(Some(runs.clone()))
        .unwrap_or_else(|e| panic!("init_approval_service 失败：{e}"));

    // 停靠提交（submit_inbox——工具内确认 ②b 面）：收件箱产生请求卡片
    let submitted = ApprovalStore::submit_inbox(
        gate.as_ref(),
        held_call(tenant, user, session, "call-native-1"),
    )
    .await
    .unwrap_or_else(|e| panic!("submit_inbox 失败：{e}"));
    assert!(submitted, "服务已装配，提交必须走原生面");

    // GET approvals：原生请求卡片可见（callId 经停靠调用反查；preview 为原始 args）
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/sessions/{session}/approvals"))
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
    assert_eq!(resp.status(), StatusCode::OK, "GET approvals 回执 200");
    let json = body_json(resp).await;
    let items = json["data"]["approvals"]
        .as_array()
        .unwrap_or_else(|| panic!("data.approvals 应为数组：{json}"));
    assert_eq!(items.len(), 1, "原生收件箱恰一条：{json}");
    assert_eq!(
        items[0]["callId"], "call-native-1",
        "callId 反查自停靠调用：{json}"
    );
    assert_eq!(items[0]["tool"], "ask_user");
    assert!(
        items[0]["requestId"]
            .as_str()
            .unwrap_or_default()
            .starts_with("apr_"),
        "原生请求 id 形态（apr_ 前缀）：{json}"
    );

    // POST approve（callId 寻址）——原生 decide 主路径
    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-native-1","approved":true}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "approve 回执 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "原生决策路径成功回执：{json}");

    // 宽视图：决定落 store（恢复轮 take_approval 闭环的事实源）+ 收件箱转终态
    let scope = ApprovalScope::new(tenant.to_string(), user.to_string(), session.to_string());
    let fingerprint = held_call(tenant, user, session, "call-native-1")
        .request
        .fingerprint();
    let approval = AdkStore::take_approval(gate.as_ref(), &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("take_approval 失败: {e}"))
        .unwrap_or_else(|| panic!("原生决策必须落宽视图 store"));
    assert_eq!(
        approval.decision,
        adk_core::ToolConfirmationDecision::Approve
    );

    // GET approvals：open 请求已终态 + applied，不再列出
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/sessions/{session}/approvals"))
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
    let json = body_json(resp).await;
    assert_eq!(
        json["data"]["approvals"].as_array().map(|a| a.len()),
        Some(0),
        "决策后收件箱本会话不再有待批项：{json}"
    );

    // 窄面清场形态：本用例不登记窄等待项（模拟 attended clear_pending_approvals /
    // 桥超时 cancel_pending 之后的收件箱独存形态）——can_touch 靠原生兜底寻址
    // （native_ownership）命中，窄联动写回自然 miss（无害）
    let taken = ApprovalStore::take_decision(gate.as_ref(), "call-native-1")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert!(
        taken.is_none(),
        "窄面单轨清场形态下无窄决定，实际 {taken:?}"
    );

    // 原生 apply 唤醒停靠轮（wake 钩子退役的等价性证据——REST 主路径零 wake 调用）
    let woken = runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get 恢复轮失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("恢复轮应存在"));
    assert_eq!(woken.state, adk_core::RunState::Waiting, "wake 不改状态");
    assert!(
        woken.not_before.is_some(),
        "原生 apply 必须唤醒指纹命中的停靠轮（not_before NULL→now），实际 {:?}",
        woken.not_before
    );
}

// ---------------------------------------------------------------------------
// 用例 8（后端联动批 1）：approve 结构化粒度——tokens 前缀 + scope 两档落库
// （offered-only 复核 / 会话级规则对 standing_allow 的会话过滤生效）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approve_remember_scoped_tokens_and_session_scope() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    // shell 等待项（preview 命令 cargo test --workspace——建议候选 cargo/cargo test）
    let req = shell_pending_req(tenant, user, session, "call-remember-s1");
    ApprovalStore::record_pending(gate.as_ref(), req)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));

    // 结构化粒度：tokens=["cargo"] + scope="session"（仅本会话）
    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-remember-s1","approved":true,"rememberTokens":["cargo"],"rememberScope":"session"}"#
            .into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "结构化粒度决定成功：{json}");

    let rows = db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(tenant))
        .all(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("规则行查询失败: {e}"));
    if rows.len() != 1 {
        panic!(
            "结构化粒度应恰好落 1 条规则，实际 {} 条：{rows:?}",
            rows.len()
        );
    }
    let row = &rows[0];
    assert_eq!(row.scope, 1, "scope=1 会话级（rememberScope=session）");
    assert_eq!(row.session_id, session, "会话级规则挂真实会话（非哨兵）");
    assert_eq!(
        row.prefix.as_deref(),
        Some("cargo"),
        "前缀 = 复核命中的 tokens join"
    );

    // standing_allow 会话过滤生效：本会话命中 / 其他会话不命中
    let hit = gate
        .standing_allow(tenant, session, user, "shell", "cargo test --workspace")
        .await
        .unwrap_or_else(|e| panic!("standing_allow 失败：{e}"));
    assert!(
        matches!(hit, Some(approval::Verdict::Allow)),
        "本会话应命中会话级规则"
    );
    let other_session = insert_session(state.db.conn(), tenant, user).await;
    let miss = gate
        .standing_allow(
            tenant,
            other_session,
            user,
            "shell",
            "cargo test --workspace",
        )
        .await
        .unwrap_or_else(|e| panic!("standing_allow 失败：{e}"));
    assert!(miss.is_none(), "其他会话不应命中会话级规则");
}

#[tokio::test]
async fn approve_remember_tokens_offered_only_rejected() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let req = shell_pending_req(tenant, user, session, "call-remember-s2");
    ApprovalStore::record_pending(gate.as_ref(), req)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));

    // offered-only 复核拦截：伪造宽 token（非命令词前缀）
    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-remember-s2","approved":true,"rememberTokens":["*"],"rememberScope":"user"}"#
            .into(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "审批决定本身成功");
    assert_eq!(body_json(resp).await["code"], 0);

    // 审批决定已回填但规则零落库（复核失格静默拒绝——单次批准已生效）
    let taken = ApprovalStore::take_decision(gate.as_ref(), "call-remember-s2")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert!(taken.is_some(), "决定应已回填");
    let rows = db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(tenant))
        .all(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("规则行查询失败: {e}"));
    assert!(
        rows.is_empty(),
        "伪造宽 token 应被 offered-only 复核拒绝零落库，实际 {} 条：{rows:?}",
        rows.len()
    );
}

#[tokio::test]
async fn approve_remember_user_scope_standing_rule() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    let req = shell_pending_req(tenant, user, session, "call-remember-s3");
    ApprovalStore::record_pending(gate.as_ref(), req)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败：{e}"));

    // 结构化粒度：tokens=["cargo","test"] + scope="user"（长期跨会话）
    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-remember-s3","approved":true,"rememberTokens":["cargo","test"],"rememberScope":"user"}"#
            .into(),
    )
    .await;
    assert_eq!(body_json(resp).await["code"], 0);

    let rows = db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(tenant))
        .all(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("规则行查询失败: {e}"));
    if rows.len() != 1 {
        panic!("应恰好落 1 条规则，实际 {} 条：{rows:?}", rows.len());
    }
    let row = &rows[0];
    assert_eq!(row.scope, 0, "scope=0 长期（rememberScope=user）");
    assert_eq!(row.session_id, approval::ZERO_SESSION, "长期规则挂哨兵会话");
    assert_eq!(
        row.prefix.as_deref(),
        Some("cargo test"),
        "两词前缀复核命中落库"
    );
    // 跨会话命中（长期语义——与用例 8 的会话级 miss 形成对照）
    let other_session = insert_session(state.db.conn(), tenant, user).await;
    let hit = gate
        .standing_allow(
            tenant,
            other_session,
            user,
            "shell",
            "cargo test --workspace",
        )
        .await
        .unwrap_or_else(|e| panic!("standing_allow 失败：{e}"));
    assert!(
        matches!(hit, Some(approval::Verdict::Allow)),
        "长期规则跨会话命中"
    );
}

// ---------------------------------------------------------------------------
// 用例：变更集批量批准（scope=invocation，借鉴 harness §7.26）——同 (session,
// run) 的全部未决兄弟一并回填；跨会话兄弟不卷入；默认单项行为不变
// ---------------------------------------------------------------------------

/// POST approve 带 scope 查询参数（批量变更集入口）。
async fn post_approve_scope(
    state: &http_api::state::AppState,
    user: Uuid,
    body: String,
    scope: &str,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::post(format!(
        "/api/runs/{}/approve?scope={scope}",
        Uuid::now_v7()
    ))
    .header(
        "authorization",
        format!("Bearer {}", signed_access_token(user)),
    )
    .header("content-type", "application/json")
    .body(Body::from(body))
    .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

/// 批量批准：同 (session, run) 三兄弟一并 Approve；跨会话条目不卷入。
#[tokio::test]
async fn approve_scope_invocation_decides_all_siblings() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    register_pending(&gate, tenant, user, session, "call-batch-1").await;
    register_pending(&gate, tenant, user, session, "call-batch-2").await;
    register_pending(&gate, tenant, user, session, "call-batch-3").await;
    // 跨会话兄弟：同 run_id 但不同 session——不得被卷入
    let other_session = insert_session(state.db.conn(), tenant, user).await;
    register_pending(&gate, tenant, user, other_session, "call-other").await;

    let resp = post_approve_scope(
        &state,
        user,
        r#"{"approvalId":"call-batch-1","approved":true}"#.into(),
        "invocation",
    )
    .await;
    assert_eq!(
        resp.status(),
        axum::http::StatusCode::OK,
        "批量批准回执 200"
    );
    let body_bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_else(|e| panic!("读响应体失败：{e}"));
    let json: serde_json::Value =
        serde_json::from_slice(&body_bytes).unwrap_or_else(|e| panic!("响应非 JSON：{e}"));
    assert_eq!(json["data"]["applied"], 3, "三兄弟全部回填：{json}");

    // 三兄弟已决（take_decision 拾取）
    for id in ["call-batch-1", "call-batch-2", "call-batch-3"] {
        let d = ApprovalStore::take_decision(gate.as_ref(), id)
            .await
            .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
        assert!(
            matches!(d, Some(ApprovalDecision::Approve { .. })),
            "{id} 应已决 Approve：{d:?}"
        );
    }
    // 跨会话兄弟仍未决
    let other = ApprovalStore::take_decision(gate.as_ref(), "call-other")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert!(other.is_none(), "跨会话兄弟不得被批量卷入：{other:?}");
}

/// 批量拒绝：scope=invocation + approved=false → 兄弟全部 Deny。
#[tokio::test]
async fn deny_scope_invocation_denies_all_siblings() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    register_pending(&gate, tenant, user, session, "call-deny-1").await;
    register_pending(&gate, tenant, user, session, "call-deny-2").await;

    let resp = post_approve_scope(
        &state,
        user,
        r#"{"approvalId":"call-deny-1","approved":false,"note":"no"}"#.into(),
        "invocation",
    )
    .await;
    assert_eq!(
        resp.status(),
        axum::http::StatusCode::OK,
        "批量拒绝回执 200"
    );
    for id in ["call-deny-1", "call-deny-2"] {
        let d = ApprovalStore::take_decision(gate.as_ref(), id)
            .await
            .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
        assert!(
            matches!(d, Some(ApprovalDecision::Deny { .. })),
            "{id} 应已决 Deny：{d:?}"
        );
    }
}

/// 默认（无 scope）：只决锚点自身，兄弟保持未决——单项行为不变。
#[tokio::test]
async fn approve_without_scope_decides_only_anchor() {
    let (state, tenant, user, _runs, gate) = state_with_goal_and_gate().await;
    let session = insert_session(state.db.conn(), tenant, user).await;
    register_pending(&gate, tenant, user, session, "call-solo-1").await;
    register_pending(&gate, tenant, user, session, "call-solo-2").await;

    let resp = post_approve(
        &state,
        user,
        r#"{"approvalId":"call-solo-1","approved":true}"#.into(),
    )
    .await;
    assert_eq!(resp.status(), axum::http::StatusCode::OK, "单项批准 200");
    let d1 = ApprovalStore::take_decision(gate.as_ref(), "call-solo-1")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert!(
        matches!(d1, Some(ApprovalDecision::Approve { .. })),
        "锚点已决"
    );
    let d2 = ApprovalStore::take_decision(gate.as_ref(), "call-solo-2")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert!(d2.is_none(), "兄弟不得被单项批准卷入：{d2:?}");
}
