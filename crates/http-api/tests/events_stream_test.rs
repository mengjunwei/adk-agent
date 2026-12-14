//! 会话事件流订阅端点测试（F2 分屏面板增流）：GET /api/sessions/{id}/events/stream
//! ——bus 频道直通 SSE（纯增量，无 RunRegistry 判定/终态关流）。锁定：鉴权面
//! （401 无 token）、订阅后 bus 注入事件实时下发、跨会话事件不串流（频道隔离）、
//! 客户端断连不挂死（流 drop 即断）。
//!
//! 与 run_stream_test 的差异：events_stream 无终态帧（子会话频道没有 run 终态）
//! ——断言用限时逐帧读（into_data_stream + next），不做全 body 收集。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::StreamExt;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tower::ServiceExt;

async fn send(app: &axum::Router, req: Request<Body>) -> axum::response::Response {
    app.clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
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

/// 登录取夹具用户 token（run_stream_test 同款）。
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    format!(
        "Bearer {}",
        json["data"]["accessToken"].as_str().unwrap_or_default()
    )
}

async fn create_session(
    app: &axum::Router,
    st: &http_api::state::AppState,
    team: uuid::Uuid,
    token: &str,
    title: &str,
) -> String {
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
    let project =
        db_entities::fixtures::seed_project(st.db.conn(), team_row.tenant_id, team, tester.id)
            .await;
    let provider =
        db_entities::fixtures::seed_provider(st.db.conn(), team_row.tenant_id, team, tester.id)
            .await;
    let resp = send(
        app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(token),
            &format!(
                r#"{{"title":"{}","projectId":"{project}","providerId":"{provider}"}}"#,
                title
            ),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "建会话应 200");
    let bytes = axum::body::to_bytes(resp.into_body(), 65536)
        .await
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    json["data"]["id"].as_str().unwrap_or_default().to_string()
}

/// 限时读一帧（event 名 + data JSON）；超时 None = 窗内无帧。
async fn next_frame(
    stream: &mut axum::body::BodyDataStream,
    secs: u64,
) -> Option<(String, serde_json::Value)> {
    let frame = tokio::time::timeout(std::time::Duration::from_secs(secs), stream.next()).await;
    let raw = frame.ok()??.ok()?;
    let text = String::from_utf8_lossy(&raw);
    let mut ev_name = String::new();
    let mut data = String::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("event: ") {
            ev_name = name.trim().to_string();
        } else if let Some(d) = line.strip_prefix("data: ") {
            data.push_str(d.trim());
        }
    }
    if data.is_empty() {
        return None;
    }
    Some((ev_name, serde_json::from_str(&data).unwrap_or_default()))
}

/// 订阅后 bus 注入事件实时下发（帧名 = 变体 snake_case——协议形态与 run/stream
/// 一致）；跨会话事件不串流（频道隔离）。
#[tokio::test]
async fn events_stream_delivers_published_frames_and_isolates_channels() {
    let (st, _tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let sid = create_session(&app, &st, team_var, &token, "events-stream-a").await;
    let sid_uuid: uuid::Uuid = sid.parse().unwrap_or_else(|e| panic!("sid 解析失败: {e}"));

    // 订阅（响应头即刻返回，body 为长驻 SSE 流）
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}/events/stream"),
            Some(&token),
            "",
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "订阅应 200");
    let mut stream = resp.into_body().into_data_stream();

    // 跨会话负例：先注另一会话的事件——本流不收
    let other = uuid::Uuid::now_v7();
    let _ = st
        .bus
        .publish_session_event(
            other,
            wire::SseEvent::ToolCallStarted {
                call_id: "other-call".into(),
                tool: "shell".into(),
            },
        )
        .await;
    let none = next_frame(&mut stream, 1).await;
    assert!(none.is_none(), "跨会话事件不应串流：{none:?}");

    // 本会话注入工具事件——实时下发（分屏面板增量源）
    let _ = st
        .bus
        .publish_session_event(
            sid_uuid,
            wire::SseEvent::ToolCallFinished {
                call_id: "child-call-1".into(),
                tool: "write_file".into(),
                is_error: false,
                summary: "written".into(),
                response: serde_json::json!({ "path": "out.txt", "ok": true }),
            },
        )
        .await;
    let (name, data) = next_frame(&mut stream, 5)
        .await
        .unwrap_or_else(|| panic!("窗内应收本会话帧"));
    assert_eq!(name, "tool_call_finished", "帧名 = 变体 snake_case");
    assert_eq!(
        data["callId"].as_str(),
        Some("child-call-1"),
        "载荷经 bus 全链透传：{data}"
    );

    // 客户端断连（drop 流）——订阅通道随发送失败自退（不挂死即验证）
    drop(stream);
}

/// 鉴权面：无 token 401（与 run/stream 同款 ensure_access 前置）。
#[tokio::test]
async fn events_stream_requires_auth() {
    let (st, _tenant, _team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let resp = send(
        &app,
        json_req(
            Method::GET,
            "/api/sessions/00000000-0000-0000-0000-000000000000/events/stream",
            None,
            "",
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "无 token 应 401");
}
