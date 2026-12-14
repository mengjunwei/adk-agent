//! 活跃 run 刷新恢复订阅端点回归（脱管终结）：GET /api/sessions/{id}/run 运行态
//! 查询 + GET /api/sessions/{id}/run/stream 恢复订阅。锁定的缺口面：run 执行中
//! 刷新页面 = POST /run 的 SSE 流中断、增量永久丢失（模型回复只在下一轮回放才可见）。
//! 恢复链三面断言——运行态查询驱动挂流决策、bus 注事件全链下发（与 POST /run 同一
//! 回流通道）、终态关流 + 注册表清理 + 无活跃 run 立即 EOF、鉴权面（401/404）。
//!
//! 活跃 run 构造方式：手工 register_or_fail 占位 + bus 直注事件（SseEvent 经
//! publish_session_event 即 BusSink 同一通道）——真实 run 全链已有
//! approve_resume_replay_test 覆盖，此处聚焦订阅/清理语义本身。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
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

fn json_req(method: Method, url: &str, token: Option<&str>, body: &str) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(url);
    if let Some(t) = token {
        b = b.header("authorization", t);
    }
    b.header("content-type", "application/json")
        .body(Body::from(body.to_string()))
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
            r#"{"username":"tester","password":"pw123456"}"#,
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

/// 团队供应商行（sessions.providerId 必填的 POST 用例共用）。
async fn seed_team_provider(st: &http_api::state::AppState, team: uuid::Uuid) -> uuid::Uuid {
    let team_row = db_entities::teams::Entity::find_by_id(team)
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具团队应存在"));
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    db_entities::fixtures::seed_provider(st.db.conn(), team_row.tenant_id, team, tester.id).await
}

async fn create_session(
    app: &axum::Router,
    st: &http_api::state::AppState,
    team: uuid::Uuid,
    token: &str,
    title: &str,
) -> String {
    let project = seed_team_project(st, team).await;
    let provider = seed_team_provider(st, team).await;
    let resp = send(
        app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(token),
            &format!(r#"{{"title":"{title}","projectId":"{project}","providerId":"{provider}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "建会话应 200");
    body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// 读全 SSE body 并拆帧（终态关流 / 空流 EOF 后 to_bytes 返回）。
async fn read_sse(resp: axum::response::Response) -> Vec<(String, serde_json::Value)> {
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&bytes);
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

/// 无活跃 run：运行态查询落 running=false，恢复订阅空流立即 EOF（零帧，不挂死）。
#[tokio::test]
async fn no_active_run_status_false_and_stream_ends_immediately() {
    let (st, _tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let sid = create_session(&app, &st, team_var, &token, "stream-idle").await;

    // 运行态查询：无活跃 run → {running: false}（无 runId 字段）
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/run"),
            Some(&token),
            "",
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "运行态查询应 200");
    let body = body_json(resp, 65536).await;
    assert_eq!(
        body["data"]["running"].as_bool(),
        Some(false),
        "实际 {body}"
    );

    // 恢复订阅：空流立即 EOF（to_bytes 不挂死即关流证据），零帧下发
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/run/stream"),
            Some(&token),
            "",
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "恢复订阅应 200（空流 EOF）");
    let frames = read_sse(resp).await;
    assert!(frames.is_empty(), "无活跃 run 不得下发任何帧：{frames:?}");
}

/// 活跃 run：bus 注事件全链下发（text_delta + run_finished），终态关流 + 注册表
/// 清理——清后运行态回 false、再挂恢复订阅立即 EOF（防泄漏 + 幂等恢复闭环）。
#[tokio::test]
async fn active_run_streams_bus_events_then_finalizes() {
    let (st, _tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let sid: uuid::Uuid = create_session(&app, &st, team_var, &token, "stream-active")
        .await
        .parse()
        .unwrap_or_else(|e| panic!("sid 解析失败: {e}"));
    // 手工登记活跃 run（POST /run 之外的等价簿记态）：st.clone() 与 router 共享同
    // 一 Inner（Arc），st.runs 即 handler 所见注册表——BusSink 发布即同一通道
    let run_id = uuid::Uuid::now_v7();
    st.runs
        .register_or_fail(sid, run_id)
        .unwrap_or_else(|e| panic!("活跃 run 登记失败: {e}"));

    // 运行态查询：活跃 → {running: true, runId}
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/run"),
            Some(&token),
            "",
        ),
    )
    .await;
    let body = body_json(resp, 65536).await;
    assert_eq!(body["data"]["running"].as_bool(), Some(true), "实际 {body}");
    assert_eq!(
        body["data"]["runId"].as_str(),
        Some(run_id.to_string().as_str()),
        "runId 须回传登记的 run（前端恢复运行态幂等键）：{body}"
    );

    // 恢复订阅挂流（订阅在 handler 内完成——response 返回即订阅就位）
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/run/stream"),
            Some(&token),
            "",
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "恢复订阅应 200");

    // bus 直注事件（BusSink 同款通道）：一段增量 + 终态（终态触发关流 + 清注册表）
    st.bus
        .publish_session_event(
            sid,
            wire::SseEvent::TextDelta {
                delta: "刷新后续流".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("bus 注事件失败: {e}"));
    st.bus
        .publish_session_event(
            sid,
            wire::SseEvent::RunFinished {
                run_id: run_id.to_string(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("bus 注终态失败: {e}"));

    let frames = read_sse(resp).await;
    let names: Vec<&str> = frames.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec!["text_delta", "run_finished"],
        "恢复流须按序下发注入事件且终态后关流：{names:?}"
    );
    assert_eq!(
        frames[0].1["delta"].as_str(),
        Some("刷新后续流"),
        "增量载荷透传：{:?}",
        frames[0]
    );

    // 终态清理：注册表已摘除 → 运行态回 false + 再挂恢复订阅立即 EOF（幂等恢复）
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/run"),
            Some(&token),
            "",
        ),
    )
    .await;
    let body = body_json(resp, 65536).await;
    assert_eq!(
        body["data"]["running"].as_bool(),
        Some(false),
        "终态后注册表必须已清理（实际 {body}）"
    );
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/run/stream"),
            Some(&token),
            "",
        ),
    )
    .await;
    let frames = read_sse(resp).await;
    assert!(frames.is_empty(), "清场后再挂流必须立即 EOF：{frames:?}");
}

/// 鉴权面：无 Bearer 401；跨租户不可见会话 404（防探测口径——ensure_access 同款）。
#[tokio::test]
async fn run_endpoints_require_access() {
    let (st, _tenant, _team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let sid = uuid::Uuid::now_v7();

    for path in [
        format!("/api/sessions/{sid}/run"),
        format!("/api/sessions/{sid}/run/stream"),
    ] {
        // 无凭证 → 401（Auth 提取器统一拒绝）
        let resp = send(&app, json_req(Method::GET, &path, None, "")).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "无 token 须 401：{path}"
        );
        // 有凭证但会话不存在/跨租户不可见 → 404（不泄露存在性）
        let resp = send(&app, json_req(Method::GET, &path, Some(&token), "")).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "查无会话须 404：{path}"
        );
    }
}

/// 团队默认项目行（sessions.projectId 必填的 POST 用例共用；tenant 从 team 行反查）。
async fn seed_team_project(st: &http_api::state::AppState, team: uuid::Uuid) -> uuid::Uuid {
    let team_row = db_entities::teams::Entity::find_by_id(team)
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具团队应存在"));
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    db_entities::fixtures::seed_project(st.db.conn(), team_row.tenant_id, team, tester.id).await
}
