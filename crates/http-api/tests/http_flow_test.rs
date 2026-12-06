//! 端点组 A 全链路行为测试（Task 11）：认证（含 pairing）/ 会话 CRUD 与两段式删除 /
//! run SSE 端到端（MockLlm 回放）/ steer/cancel 幂等回执 / 审批幂等丢弃 / 上传与代理读 /
//! 审计中间件。
//! 风格约束：测试体内禁 unwrap()/expect()——构造与请求错误一律
//! `unwrap_or_else(|e| panic!("...: {e}"))` 或 `unwrap_or_default()` 透出（workspace lints）。
use adk_core::ToolConfirmationHandler; // AdkConfirmationBridge::decide 的 trait 源
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::ActiveModelTrait;
use sea_orm::ActiveValue::Set;
use tower::ServiceExt;

async fn app() -> (axum::Router, http_api::state::AppState) {
    let (st, _) = http_api::test_support::minimal_state().await;
    (http_api::build_router(st.clone()), st)
}

async fn send(app: &axum::Router, req: Request<Body>) -> axum::response::Response {
    app.clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

/// 读响应体 JSON（无效体回退 Value::Null，由调用方断言失败呈现）。
async fn body_json(resp: axum::response::Response, limit: usize) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), limit)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// JSON 请求构造（可选 Bearer token）。
fn json_req(method: Method, url: &str, token: Option<&str>, body: String) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(url);
    if let Some(t) = token {
        b = b.header("authorization", t);
    }
    b.header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

/// 空体请求构造（GET/DELETE）。
fn empty_req(method: Method, url: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(url);
    if let Some(t) = token {
        b = b.header("authorization", t);
    }
    b.body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

/// 登录取 access token（夹具用户 tester/pw123456），返回 "Bearer {jwt}"。
async fn login_token(app: &axum::Router) -> String {
    let resp = send(
        app,
        json_req(
            Method::POST,
            "/api/auth/login",
            None,
            r#"{"username":"tester","password":"pw123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "夹具用户登录必须成功");
    let json = body_json(resp, 1024 * 1024).await;
    format!(
        "Bearer {}",
        json["data"]["accessToken"].as_str().unwrap_or_default()
    )
}

// ---------------------------------------------------------------------------
// 认证端点
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pairing_code_then_login_over_http() {
    // 配对端点仅桌面内嵌模式放行（Task 13 ledger ③ 服务器模式门控）——夹具切
    // embedded；内嵌模式 origin_guard 要求 host 环回，请求统一带环回 host 头
    let (mut st, _) = http_api::test_support::minimal_state().await;
    st.set_embedded(true);
    let app = http_api::build_router(st.clone());
    let embedded_req = |method: Method, url: &str, body: Option<String>| {
        let is_body = body.is_some();
        let mut b = Request::builder()
            .method(method)
            .uri(url)
            .header("host", "127.0.0.1");
        if is_body {
            b = b.header("content-type", "application/json");
        }
        b.body(body.map(Body::from).unwrap_or_else(Body::empty))
            .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
    };
    // GET 取码（无鉴权）
    let resp = send(
        &app,
        embedded_req(Method::GET, "/api/auth/pairing/code", None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    let code = json["data"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!code.is_empty(), "配对码非空");
    assert_eq!(
        json["data"]["expiresInSecs"].as_i64().unwrap_or(0),
        300,
        "5 分钟时效"
    );
    // POST 配对登录（无鉴权）→ Envelope<TokenPair>
    let login_body = format!(r#"{{"code":"{code}"}}"#);
    let resp = send(
        &app,
        embedded_req(
            Method::POST,
            "/api/auth/pairing/login",
            Some(login_body.clone()),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    assert!(
        !json["data"]["accessToken"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "配对登录签发令牌对"
    );
    // 一次性：同码二次登录失败
    let resp = send(
        &app,
        embedded_req(Method::POST, "/api/auth/pairing/login", Some(login_body)),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "一次性配对码二次使用拒绝"
    );
}

#[tokio::test]
async fn pairing_endpoints_gated_in_server_mode() {
    // Task 13 ledger ③：服务器模式（embedded=false，夹具默认）配对端点必须门控——
    // 取码无鉴权 + pairing_login 自动建号在 B/S 部署是越权面，落与统一回退一致的
    // 404（不泄露端点存在性）
    let (app, _) = app().await;
    let resp = send(&app, empty_req(Method::GET, "/api/auth/pairing/code", None)).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "服务器模式取码必须 404 门控"
    );
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/pairing/login",
            None,
            r#"{"code":"123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "服务器模式配对登录必须 404 门控"
    );
}

#[tokio::test]
async fn login_then_me_and_wrong_password_code() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    assert!(token.len() > 20, "token 非空");
    let resp = send(&app, empty_req(Method::GET, "/api/auth/me", Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 0);
    assert_eq!(json["data"]["username"], "tester", "me 回显夹具用户名");
    // 错误密码 → 401 + 2003
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/login",
            None,
            r#"{"username":"tester","password":"nope"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], util::ErrorCode::BAD_CREDENTIAL);
    // 未带 token → 401
    let resp = send(&app, empty_req(Method::GET, "/api/sessions", None)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn refresh_rotation_then_logout_revokes() {
    let (app, _) = app().await;
    // 登录拿 refresh token（camelCase 请求体）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/login",
            None,
            r#"{"username":"tester","password":"pw123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let refresh = json["data"]["refreshToken"].as_str().unwrap_or_default();
    let access = format!(
        "Bearer {}",
        json["data"]["accessToken"].as_str().unwrap_or_default()
    );
    assert!(!refresh.is_empty(), "login 签发 refresh token");
    // refresh 轮换 → 新令牌对
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/refresh",
            None,
            format!(r#"{{"refreshToken":"{refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "refresh 轮换成功");
    let json = body_json(resp, 65536).await;
    let new_refresh = json["data"]["refreshToken"].as_str().unwrap_or_default();
    assert!(!new_refresh.is_empty());
    // 旧 refresh 已被 CAS 撤销 → 复用失败 401
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/refresh",
            None,
            format!(r#"{{"refreshToken":"{refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "旧 refresh 重放拒绝"
    );
    // logout 撤销新 refresh（Bearer 鉴权闸；幂等 200）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/logout",
            Some(&access),
            format!(r#"{{"refreshToken":"{new_refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // 已撤销的 refresh 再 refresh → 401
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/refresh",
            None,
            format!(r#"{{"refreshToken":"{new_refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "logout 后 refresh 失效"
    );
}

// ---------------------------------------------------------------------------
// 会话 CRUD 与两段式删除
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sessions_crud_two_phase_delete() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/sessions",
            Some(&token),
            r#"{"title":"测试","source":2}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "create 返回会话 id");
    // 列表非空
    let resp = send(&app, empty_req(Method::GET, "/api/sessions", Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    assert!(
        json["data"]["items"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "列表含新会话"
    );
    // PATCH 改名
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{id}"),
            Some(&token),
            r#"{"title":"改名"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "patch 成功");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["data"]["title"], "改名", "patch 生效回显");
    // 两段式：第一次 DELETE 归档，列表消失
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("/api/sessions/{id}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = send(&app, empty_req(Method::GET, "/api/sessions", Some(&token))).await;
    let json = body_json(resp, 1024 * 1024).await;
    assert!(
        json["data"]["items"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(false),
        "归档后不出列表"
    );
    // 第二次 DELETE 物理清除；回放 404
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("/api/sessions/{id}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events"),
            Some(&token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "purge 后回放 404");
}

// ---------------------------------------------------------------------------
// run SSE 端到端（MockLlm 回放）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_sse_end_to_end_with_mock_llm() {
    let (mut st, _) = http_api::test_support::minimal_state().await;
    st.inject_mock_agent(http_api::test_support::mock_agent_echo(
        st.db.clone(),
        st.test_storage
            .clone()
            .unwrap_or_else(|| panic!("夹具必须持有测试存储")),
        st.approval.clone(), // Option：None 时 mock 以无审批模式构造
    ));
    let app = http_api::build_router(st);
    let token = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/sessions",
            Some(&token),
            r#"{"title":"sse"}"#.into(),
        ),
    )
    .await;
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty());
    // run SSE
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/sessions/{id}/run"),
            Some(&token),
            r#"{"messages":[{"role":"user","text":"你好"}]}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "text/event-stream",
        "SSE content-type"
    );
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "no-cache",
        "SSE no-cache"
    );
    // oneshot 收全部事件帧（终态帧后服务端关流）
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&bytes).to_string();
    assert!(
        body.contains("event: run_started"),
        "缺少 run_started：{body}"
    );
    assert!(
        body.contains("event: text_delta"),
        "缺少 text_delta：{body}"
    );
    assert!(
        body.contains("event: run_finished"),
        "缺少 run_finished：{body}"
    );
    // run 结束后回放游标可读（事件已落库）
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events?cursor=0"),
            Some(&token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(!items.is_empty(), "回放必须有事件");
}

/// 终审 F1 放行链路端到端：桥 decide 挂起（真实 call_id）→ approve 端点以
/// approvalId=callId 寻址回填（前端审批卡真实调用形态）→ 桥轮询取到 Approve——
/// 放行链路闭合（修复前：前端只能以 runId 寻址 → 查无 pending → 4101 假回执 →
/// 桥 60s 超时 Deny）；二次回填同 callId 落 4101 幂等（run 收尾清场后）。
#[tokio::test]
async fn approve_by_call_id_closes_release_loop() {
    let (mut st, tenant) = http_api::test_support::minimal_state().await;
    let gate = std::sync::Arc::new(approval::ApprovalGateImpl::new(st.db.clone(), tenant));
    st.inject_approval(gate.clone());
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;

    // 属主取 tester 本人（me 端点）：桥登记 owner 与 principal 一致，走 owner==user 放行路径
    let resp = send(&app, empty_req(Method::GET, "/api/auth/me", Some(&token))).await;
    let json = body_json(resp, 65536).await;
    let owner = uuid::Uuid::parse_str(json["data"]["userId"].as_str().unwrap_or_default())
        .ok()
        .unwrap_or_else(|| panic!("me 端点必须返回合法 userId"));

    // 桥挂起：真实 call_id 的工具确认（Windows 桌面 sandbox 占位 → Ask 的人工审批形态）
    let session_id = uuid::Uuid::now_v7();
    let store = gate.for_session(session_id, owner);
    let ctx = tools::ApprovalCtx {
        tenant_id: tenant,
        owner_user_id: owner,
        session_id,
        run_id: "run-e2e".into(),
    };
    let bridge = tools::AdkConfirmationBridge::new(store, ctx, std::time::Duration::from_secs(5))
        .with_poll_interval(std::time::Duration::from_millis(5));
    let confirm = adk_core::ToolConfirmationRequest::new(
        "shell",
        serde_json::json!({ "command": "rm -rf /tmp/x" }),
    )
    .with_function_call_id("call-e2e-1");
    let bridge_task = tokio::spawn(async move { bridge.decide(&confirm).await });

    // 等桥按 call_id 登记 pending（轮询归属命中）
    let mut registered = false;
    for _ in 0..200 {
        if tools::ApprovalStore::ownership_by_call(gate.as_ref(), "call-e2e-1")
            .await
            .ok()
            .flatten()
            .is_some()
        {
            registered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(registered, "桥必须先按 call_id 登记 pending");

    // 前端审批卡真实调用形态：approvalId = SSE functionCallId（允许）
    let approve = json_req(
        Method::POST,
        &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
        Some(&token),
        r#"{"approvalId":"call-e2e-1","approved":true}"#.into(),
    );
    let resp = send(&app, approve).await;
    assert_eq!(resp.status(), StatusCode::OK, "放行回执 HTTP 200");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 0, "callId 寻址回填成功（code=0 信封）");

    // 桥轮询取到决定 → 放行（修复前此处 60s 超时 Deny）
    let decision = bridge_task
        .await
        .unwrap_or_else(|e| panic!("桥任务 join 失败: {e}"))
        .ok()
        .unwrap_or_else(|| panic!("桥 decide 失败"));
    assert_eq!(
        decision,
        adk_core::ToolConfirmationDecision::Approve,
        "放行链路闭合：桥取到 Approve 而非超时 Deny"
    );

    // run 收尾清场（AgentService::clear_pending_approvals 同款，cancel_pending）
    assert!(
        tools::ApprovalStore::cancel_pending(gate.as_ref(), "call-e2e-1")
            .await
            .unwrap_or(false),
        "run 收尾清场命中"
    );

    // 假回执回归：清场后再次回填同 callId → 4101 幂等（不复活、不重复放行）
    let replay = json_req(
        Method::POST,
        &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
        Some(&token),
        r#"{"approvalId":"call-e2e-1","approved":true}"#.into(),
    );
    let resp = send(&app, replay).await;
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 4101, "决定已消费，迟到回填幂等丢弃");
}

// ---------------------------------------------------------------------------
// 审批幂等回执（等待项已消失 → 200 + 4101）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approval_idempotent_drop_receipt() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    // 未知等待项（run 已结束或从未登记）→ 回填幂等丢弃（活跃登记/放行路径由 approval 域单测覆盖）
    let ghost_id = uuid::Uuid::now_v7();
    let ghost = json_req(
        Method::POST,
        &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
        Some(&token),
        format!(r#"{{"approvalId":"{ghost_id}","approved":true}}"#),
    );
    let resp = send(&app, ghost).await;
    assert_eq!(resp.status(), StatusCode::OK, "回填丢弃也返回 200 信封");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 4101, "RUN_NOT_ACTIVE 幂等丢弃回执");
}

/// 归属过滤（Task 13 ledger ②）：等待项须 tenant==principal.tenant 且
/// owner==principal.user（或 admin）；其余一律 200 + 4101（不泄露存在性）。
#[tokio::test]
async fn approve_and_ask_answer_ownership_filter() {
    let (mut st, tenant) = http_api::test_support::minimal_state().await;
    let gate = std::sync::Arc::new(approval::ApprovalGateImpl::new(st.db.clone(), tenant));
    st.inject_approval(gate.clone());
    st.inject_mock_agent(http_api::test_support::mock_agent_echo(
        st.db.clone(),
        st.test_storage
            .clone()
            .unwrap_or_else(|| panic!("夹具必须持有测试存储")),
        Some(gate.clone()),
    ));
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;

    let pending = |owner: uuid::Uuid, tenant_id: uuid::Uuid| tools::ApprovalRequest {
        request_id: uuid::Uuid::now_v7(),
        tenant_id,
        owner_user_id: owner,
        session_id: uuid::Uuid::now_v7(),
        run_id: "run-own".into(),
        function_call_id: format!("call-{}", uuid::Uuid::now_v7().simple()),
        tool: "shell".into(),
        preview: "{}".into(),
        created_at: chrono::Utc::now(),
    };
    let post_approve = |approval_id: uuid::Uuid| {
        json_req(
            Method::POST,
            &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
            Some(&token),
            format!(r#"{{"approvalId":"{approval_id}","approved":true}}"#),
        )
    };
    let post_answer = |approval_id: uuid::Uuid| {
        json_req(
            Method::POST,
            "/api/ask-answer",
            Some(&token),
            format!(r#"{{"approvalId":"{approval_id}","answer":"文本"}}"#),
        )
    };
    let code_of = |resp: axum::response::Response| async move {
        let json = body_json(resp, 65536).await;
        json["code"].as_i64().unwrap_or(0)
    };

    // ① 夹具 tester 为管理员：本租户他人（owner≠tester）的等待项放行（admin 例外）
    let other = uuid::Uuid::now_v7();
    let own = pending(other, tenant);
    let rid = own.request_id;
    tools::ApprovalStore::record_pending(gate.as_ref(), own)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败: {e}"));
    assert_eq!(
        code_of(send(&app, post_approve(rid)).await).await,
        0,
        "admin 回填本租户他人等待项放行（code=0 成功信封）"
    );
    // ask 回填同口径（admin 对他人等待项放行）：挂 wait_answer 等待通道后回填闭环
    let gate_for_wait = gate.clone();
    let waiter = tokio::spawn(async move {
        gate_for_wait
            .wait_answer(rid)
            .await
            .unwrap_or_else(|e| panic!("wait_answer 失败: {e}"))
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await; // 等通道挂上
    assert_eq!(
        code_of(send(&app, post_answer(rid)).await).await,
        0,
        "admin ask 回填他人等待项放行"
    );
    assert_eq!(
        waiter.await.ok().as_deref(),
        Some("文本"),
        "ask 文本经等待通道送达"
    );

    // ② 跨租户等待项：一律 4101 不泄露存在性（owner 即使是本人）
    let tenant_b = uuid::Uuid::now_v7();
    let cross = pending(uuid::Uuid::now_v7(), tenant_b);
    let cross_rid = cross.request_id;
    tools::ApprovalStore::record_pending(gate.as_ref(), cross)
        .await
        .unwrap_or_else(|e| panic!("登记跨租户 pending 失败: {e}"));
    assert_eq!(
        code_of(send(&app, post_approve(cross_rid)).await).await,
        4101,
        "跨租户等待项 4101 幂等回执"
    );
    assert_eq!(
        code_of(send(&app, post_answer(cross_rid)).await).await,
        4101,
        "跨租户 ask 等待项 4101 幂等回执"
    );

    // ③ 非属主非管理员：4101（把 tester 降级为普通用户后回填他人等待项）
    st.downgrade_to_normal_user().await;
    let stranger = pending(other, tenant);
    let stranger_rid = stranger.request_id;
    tools::ApprovalStore::record_pending(gate.as_ref(), stranger)
        .await
        .unwrap_or_else(|e| panic!("登记他人 pending 失败: {e}"));
    assert_eq!(
        code_of(send(&app, post_approve(stranger_rid)).await).await,
        4101,
        "非属主非管理员回填他人等待项 4101"
    );
    assert_eq!(
        code_of(send(&app, post_answer(stranger_rid)).await).await,
        4101,
        "非属主非管理员 ask 回填 4101"
    );

    // ④ 属主本人（owner==principal.user）：放行——principal 取 me 端点返回的
    // tester userId（verify_access 重读 DB，降级后 is_admin=false，纯 owner 命中路径）
    let resp = send(&app, empty_req(Method::GET, "/api/auth/me", Some(&token))).await;
    let json = body_json(resp, 65536).await;
    let me = uuid::Uuid::parse_str(json["data"]["userId"].as_str().unwrap_or_default())
        .ok()
        .unwrap_or_else(|| panic!("me 端点必须返回合法 userId"));
    let mine = pending(me, tenant);
    let mine_rid = mine.request_id;
    tools::ApprovalStore::record_pending(gate.as_ref(), mine)
        .await
        .unwrap_or_else(|e| panic!("登记本人 pending 失败: {e}"));
    assert_eq!(
        code_of(send(&app, post_approve(mine_rid)).await).await,
        0,
        "owner==user 路径放行"
    );
}

// ---------------------------------------------------------------------------
// 上传与归属校验代理读
// ---------------------------------------------------------------------------

#[tokio::test]
async fn uploads_and_proxy_read_roundtrip() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    let boundary = "----adktest";
    let png: &[u8] = b"\x89PNG\r\n\x1a\nfake";
    // 二进制安全拼接（控制字节经 from_utf8_lossy 会被替换破坏 magic bytes）
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"pic.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(png);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let up = Request::post("/api/uploads")
        .header("authorization", &token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let resp = send(&app, up).await;
    assert_eq!(resp.status(), StatusCode::OK, "上传失败");
    let json = body_json(resp, 65536).await;
    assert_eq!(
        json["data"]["mime"], "image/png",
        "服务端 sniff 不信任客户端声明"
    );
    let fid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!fid.is_empty(), "UploadAck.id 非空");
    // 代理读回原字节
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/files/{fid}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "image/png",
        "代理读回显 sniff mime"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    assert_eq!(&bytes[..], png, "代理读字节与上传一致");
}

// ---------------------------------------------------------------------------
// steer/cancel：无活跃 run → 200 + 4101 幂等回执（契约 A）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn steer_and_cancel_without_active_run() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/sessions",
            Some(&token),
            r#"{"title":"x"}"#.into(),
        ),
    )
    .await;
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    for path in [
        format!("/api/sessions/{id}/steer"),
        format!("/api/sessions/{id}/cancel"),
    ] {
        let req = json_req(
            Method::POST,
            &path,
            Some(&token),
            r#"{"content":"hi"}"#.into(),
        );
        let resp = send(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK, "无活跃 run：{path}");
        let json = body_json(resp, 65536).await;
        assert_eq!(
            json["code"], 4101,
            "契约 A：run 非活跃落 4101 幂等回执：{path}"
        );
    }
}

// ---------------------------------------------------------------------------
// 审计中间件（非 GET /api 请求异步落审计）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn audit_middleware_records_writes() {
    let (st, tenant) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let create = json_req(
        Method::POST,
        "/api/sessions",
        Some(&token),
        r#"{"title":"a"}"#.into(),
    );
    let resp = send(&app, create).await;
    // 中间件链路：写请求经审计中间件（记录器缺席时 Noop 不落行），响应链路不受影响
    assert_eq!(resp.status(), StatusCode::OK, "审计中间件不得阻塞响应");
    // 真实落库与检索断言在 audit 域（record_redacts_detail_and_persists）与
    // server-core 装配（Inner.audit_query 直填，ledger ⑤）覆盖——minimal_state
    // 不装配 audit 实现，检索挂点 None 时端点落 404 兜底（§1.3 连带行为矩阵）。
    let resp = send(
        &app,
        empty_req(Method::GET, "/api/audit-logs", Some(&token)),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "未装配审计检索时 404 兜底"
    );
    let _ = tenant;
}

// ---------------------------------------------------------------------------
// 审查 I-3：授权 deny 与边界（跨 owner 读/写、他人文件代理读、ask-answer 回填、
// 409 双 run 冲突、uploads 超限 413）
// ---------------------------------------------------------------------------

/// 插入非管理员用户（跨 owner deny 用例的属主/越权方；夹具 tester 是 admin，
/// can_access_session 对 admin 恒放行，不能作被害者）。
async fn seed_plain_user(
    st: &http_api::state::AppState,
    tenant: uuid::Uuid,
    username: &str,
) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        username: Set(Some(username.into())),
        deleted_username: Set(None),
        password_hash: Set("test-only".into()),
        display_name: Set(username.into()),
        is_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
    }
    .insert(st.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入测试用户失败: {e}"));
    id
}

/// 以夹具同 secret（minimal_state 用 [3u8; 32]）为任意已存在用户直签 access token。
/// 返回裸 JWT：调用方须自行拼 "Bearer " 前缀（json_req/empty_req 收完整头值）。
fn sign_access_token(user_id: uuid::Uuid) -> String {
    let issuer = util_crypto::jwt::JwtIssuer::new(&[3u8; 32]);
    let now = chrono::Utc::now().timestamp();
    let claims = util_crypto::jwt::Claims {
        sub: user_id.to_string(),
        exp: now + 300,
        iat: now - 60,
        jti: uuid::Uuid::now_v7().to_string(),
        token_type: "access".into(),
    };
    issuer
        .issue(&claims)
        .unwrap_or_else(|e| panic!("签发测试 token 失败: {e}"))
}

/// 跨 owner 读他人会话（events 回放）与写他人会话（PATCH）→ 403。
#[tokio::test]
async fn cross_owner_session_read_and_update_denied() {
    let (st, tenant) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let alice = seed_plain_user(&st, tenant, "alice-ow").await;
    let bob = seed_plain_user(&st, tenant, "bob-ow").await;
    let alice_token = format!("Bearer {}", sign_access_token(alice));
    let bob_token = format!("Bearer {}", sign_access_token(bob));
    // alice 创建会话（非 admin 对本端点无障碍）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/sessions",
            Some(&alice_token),
            r#"{"title":"alice 的会话"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主建会话应成功");
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "create 返回会话 id");
    // ① 跨 owner 读（events 回放，走 ensure_access）→ 403
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events"),
            Some(&bob_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "跨 owner 读必须 403");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], util::ErrorCode::PERMISSION_DENIED);
    // ② 跨 owner 写（PATCH update）→ 403
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{id}"),
            Some(&bob_token),
            r#"{"title":"越权篡改"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "跨 owner 写必须 403");
    // 回归：属主自己读不受影响
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主读自己的会话放行");
}

/// 非 owner 读他人上传文件（files 代理读，artifacts.read 归属校验）→ 403。
#[tokio::test]
async fn cross_owner_file_proxy_read_denied() {
    let (st, tenant) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let alice = seed_plain_user(&st, tenant, "alice-f").await;
    let bob = seed_plain_user(&st, tenant, "bob-f").await;
    let alice_token = format!("Bearer {}", sign_access_token(alice));
    let bob_token = format!("Bearer {}", sign_access_token(bob));
    // alice 上传
    let boundary = "----adkdeny";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"a.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"\x89PNG\r\n\x1a\nfake");
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let up = Request::post("/api/uploads")
        .header("authorization", &alice_token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let resp = send(&app, up).await;
    assert_eq!(resp.status(), StatusCode::OK, "属主上传应成功");
    let json = body_json(resp, 65536).await;
    let fid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!fid.is_empty(), "UploadAck.id 非空");
    // bob 读 alice 的文件 → 403
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/files/{fid}"), Some(&bob_token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "非 owner 读必须 403");
    // 回归：属主自己读放行
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/files/{fid}"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主读自己的文件放行");
}

/// ask-answer 回填：未知等待项（UUID 与 call_id 形态同形）→ 200 + 4101 幂等丢弃回执。
/// 【goal P2 Task 2 连带修订留痕】原"非 UUID approvalId → 400"分支随 call_id 寻址
/// 合法化解除（非 UUID 是合法 call_id 形态——前端只拿得到 SSE functionCallId），
/// 查无统一落 4101（防枚举口径不变，与未知 UUID 同形不泄露键形态差异）。
#[tokio::test]
async fn ask_answer_receipts_for_missing_and_malformed() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    // 未知等待项（合法 UUID，run 已结束/从未登记）→ 幂等丢弃回执
    let ghost = uuid::Uuid::now_v7();
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/ask-answer",
            Some(&token),
            format!(r#"{{"approvalId":"{ghost}","answer":"文本回答"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "回填丢弃也返回 200 信封");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 4101, "RUN_NOT_ACTIVE 幂等丢弃回执");
    // 未知非 UUID（call_id 形态查无）→ 同形 4101（见上方修订留痕）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/ask-answer",
            Some(&token),
            r#"{"approvalId":"not-a-uuid","answer":"x"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "查无回执 HTTP 200 信封");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 4101, "未知 call_id 同形幂等回执");
}

/// 同会话第二个 run → 409（4002 单活跃冲突）：注册表手工占坑制造可达冲突窗口
/// （真实并发互斥由 run_registry 原子登记单测与 agent 租约测试覆盖）。
#[tokio::test]
async fn concurrent_second_run_conflicts_409() {
    let (mut st, _) = http_api::test_support::minimal_state().await;
    st.inject_mock_agent(http_api::test_support::mock_agent_echo(
        st.db.clone(),
        st.test_storage
            .clone()
            .unwrap_or_else(|| panic!("夹具必须持有测试存储")),
        st.approval.clone(),
    ));
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/sessions",
            Some(&token),
            r#"{"title":"409"}"#.into(),
        ),
    )
    .await;
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty());
    let sid = uuid::Uuid::parse_str(&id).unwrap_or_else(|e| panic!("会话 id 非法: {e}"));
    // 占坑：模拟同会话已有活跃 run 的注册表状态（首个 run 挂起中）
    st.runs
        .register_or_fail(sid, uuid::Uuid::now_v7())
        .unwrap_or_else(|e| panic!("占坑登记失败: {e}"));
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/sessions/{id}/run"),
            Some(&token),
            r#"{"messages":[{"role":"user","text":"你好"}]}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT, "双 run 必须 409");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], util::ErrorCode::SESSION_CONFLICT, "4002 分段");
}

/// uploads 超限：21MB 载荷（路由 body limit 25MB 内）→ artifacts.store 判 4501 →
/// 413 改判（统一信封，非 axum 层裸截断）。
#[tokio::test]
async fn upload_over_20mb_rejected_413() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    let big = vec![0x41u8; 21 * 1024 * 1024];
    let boundary = "----adkbig";
    let mut body: Vec<u8> = Vec::with_capacity(big.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&big);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let up = Request::post("/api/uploads")
        .header("authorization", &token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let resp = send(&app, up).await;
    assert_eq!(
        resp.status(),
        StatusCode::PAYLOAD_TOO_LARGE,
        "21MB 超限必须 413"
    );
    let json = body_json(resp, 65536).await;
    assert_eq!(
        json["code"],
        util::ErrorCode::ARTIFACT_TOO_LARGE,
        "4501 分段"
    );
    assert!(
        !json["traceId"].as_str().unwrap_or_default().is_empty(),
        "trace_id 必须填充（信封 camelCase）"
    );
}
