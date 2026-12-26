//! run 生命周期端点鉴权面回归：GET /run 与 GET /run/stream 的 401（无凭证）与
//! 404（查无会话，不泄露存在性）。P4 起执行链路唯一为 native（运行态/流语义由
//! `native_kernel_route_test` 跨实例全链覆盖）——本文件保留鉴权前置面（在 native
//! 分支之前，与装配形态正交）。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    format!(
        "Bearer {}",
        json["data"]["accessToken"].as_str().unwrap_or_default()
    )
}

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
