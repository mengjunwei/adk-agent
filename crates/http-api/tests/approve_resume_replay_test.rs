//! 审批恢复链 HTTP 端点全链回归（真机流程测试缺陷"恢复轮平台事件断链"的锁定面）：
//! run1 SSE 挂起（approval_requested + run_interrupted）→ REST approve 双寻址回填 →
//! 前端同款空文本 resume run（消费决定真实执行工具）→ /events 回放含恢复轮产出
//! （tool_result/message/run_finished）且无二次停靠。帧序与落库双面断言，形同真机
//! attended 时序（run 端点 spawn + BusSink + 终态关流全链在环）。
use adk_core::{Content, LlmResponse, Part, UsageMetadata};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use tower::ServiceExt;

async fn send(app: &axum::Router, req: Request<Body>) -> axum::response::Response {
    app.clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

async fn body_json(resp: axum::response::Response, limit: usize) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), limit)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn json_req(method: Method, url: &str, token: Option<&str>, body: String) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(url);
    if let Some(t) = token {
        b = b.header("authorization", t);
    }
    b.header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

/// 登录取夹具用户 token（"Bearer {jwt}"）。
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

/// MockLlm 脚本轮 1：ask_user 调用（挂起）。
fn call_ask(args: serde_json::Value, call_id: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "ask_user".into(),
            args,
            id: Some(call_id.into()),
            thought_signature: None,
        }],
    });
    r.turn_complete = false;
    r
}

/// MockLlm 脚本轮 2：最终回复（恢复轮模型接续）。
fn final_text(text: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content::new("model").with_text(text));
    r.turn_complete = true;
    r.usage_metadata = Some(UsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 5,
        total_token_count: 15,
        ..Default::default()
    });
    r
}

/// 读完整 SSE 响应体到 EOF（终态帧后服务端关流），解析为 (event, data_json) 列表。
async fn read_sse(resp: axum::response::Response) -> Vec<(String, serde_json::Value)> {
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&bytes).to_string();
    let mut out = Vec::new();
    let mut ev_name = String::new();
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("event: ") {
            ev_name = name.trim().to_string();
        } else if let Some(data) = line.strip_prefix("data: ") {
            let v = serde_json::from_str(data.trim()).unwrap_or_default();
            out.push((ev_name.clone(), v));
        }
    }
    out
}

#[tokio::test]
async fn approve_then_resume_replay_contains_recovery_events() {
    let (mut st, _tenant, team_var) = http_api::test_support::minimal_state().await;
    // MockLlm：run1 = ask_user 挂起；run2 = 最终回复（恢复轮模型接续）
    let mock = std::sync::Arc::new(llm::test_support::MockLlm::new(
        "mock-shell-resume",
        vec![
            vec![call_ask(
                serde_json::json!({ "question": "继续执行吗？" }),
                "call-resume-e2e-1",
            )],
            vec![final_text("已获用户确认，任务继续")],
        ],
    ));
    llm::test_support::install_default(mock.clone());
    // agent：ask_user 工具（带审批等待表——真机装配形态：工具自行登记 + resume 重入
    // 消费决定；shell 形态的域内同构回归见 server-core shell_approve_resume_*）
    let gate = st
        .approval
        .clone()
        .unwrap_or_else(|| panic!("夹具须有审批域"));
    let store: std::sync::Arc<dyn tools::ApprovalStore> = gate.clone();
    let agent = http_api::test_support::mock_agent_with_tools(
        st.db.clone(),
        st.test_storage
            .clone()
            .unwrap_or_else(|| panic!("夹具存储缺失")),
        Some(gate),
        |reg| {
            reg.register(builtin_tools::ask_user_tool(Some(store.clone())));
        },
    );
    st.inject_mock_agent(agent);
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;

    // 建会话（团队域路径；tester 的租户/团队身份来自夹具成员行；projectId 必填 FK 父行先行）
    use sea_orm::EntityTrait;
    let team_row = db_entities::teams::Entity::find_by_id(team_var)
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具团队应存在"));
    let tester = db_entities::users::Entity::find_by_id(team_row.created_by)
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具团队创建人应存在"));
    let project =
        db_entities::fixtures::seed_project(st.db.conn(), team_row.tenant_id, team_var, tester.id)
            .await;
    let provider =
        db_entities::fixtures::seed_provider(st.db.conn(), team_row.tenant_id, team_var, tester.id)
            .await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team_var}/sessions"),
            Some(&token),
            format!(
                r#"{{"title":"resume-replay","projectId":"{project}","providerId":"{provider}"}}"#
            ),
        ),
    )
    .await;
    let sid = body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!sid.is_empty(), "建会话必须返回 id");

    // —— run1：挂起（SSE 读到终态关流）——
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/sessions/{sid}/run"),
            Some(&token),
            r#"{"messages":[{"role":"user","text":"问一下用户"}]}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "run1 应 200");
    let frames1 = read_sse(resp).await;
    let names1: Vec<&str> = frames1.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names1.contains(&"approval_requested") && names1.contains(&"run_interrupted"),
        "run1 必须产生审批事件与挂起终态，实际 {names1:?}"
    );
    let call_id = frames1
        .iter()
        .find(|(n, _)| n == "approval_requested")
        .and_then(|(_, v)| v["functionCallId"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("run1 缺 approval_requested 帧：{names1:?}"));

    // —— approve（前端审批卡真实形态：approvalId = SSE functionCallId）——
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
            Some(&token),
            format!(r#"{{"approvalId":"{call_id}","approved":true}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "approve 应 200");
    let receipt = body_json(resp, 65536).await;
    assert_eq!(
        receipt["code"].as_i64(),
        Some(0),
        "等待项存活时回填必须成功（4101 = 决定面断链回归），实际 {receipt}"
    );

    // —— run2：空文本 resume（前端同款立即发起）——
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/sessions/{sid}/run"),
            Some(&token),
            r#"{"messages":[{"role":"user","text":""}]}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "resume run 应 200");
    let frames2 = read_sse(resp).await;
    let names2: Vec<&str> = frames2.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names2.contains(&"tool_call_finished") && names2.contains(&"run_finished"),
        "resume run 必须消费决定（重派收尾）并正常完成，实际 {names2:?}"
    );
    assert!(
        !names2.contains(&"approval_requested"),
        "恢复轮不得二次停靠（二次审批卡 = 决定未消费回归），实际 {names2:?}"
    );

    // —— 回放（前端重放面 = transcript 平台面）：恢复轮产出必须可回放 ——
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/events?cursor=0"),
            Some(&token),
            String::new(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "回放应 200");
    let replay = body_json(resp, 4 * 1024 * 1024).await;
    let items = replay["data"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(!items.is_empty(), "回放必须有事件");
    // 挂起轮终态之后的行全部属于恢复轮
    let held_end = items
        .iter()
        .position(|it| it["kind"].as_str() == Some("run_interrupted"))
        .unwrap_or_else(|| panic!("回放必须含挂起终态行"));
    let recovery = &items[held_end + 1..];
    let kinds: Vec<&str> = recovery
        .iter()
        .filter_map(|it| it["kind"].as_str())
        .collect();
    for kind in ["run_started", "tool_result", "message", "run_finished"] {
        assert!(
            kinds.contains(&kind),
            "恢复轮回放必须含 {kind} 行（产出落平台面），实际 {kinds:?}"
        );
    }
    assert!(
        !kinds.contains(&"approval_requested"),
        "恢复轮回放不得含二次审批事件（决定未消费回归），实际 {kinds:?}"
    );
    llm::test_support::reset_default();
}
