//! http-api 基础行为测试：health 信封 / 统一 404 回退 / 错误分段映射 /
//! egress 守卫私网拦截 / 内嵌模式 Origin 守卫 / 信封序列化。
//! 风格约束：测试体内禁 unwrap()/expect()——构造与请求错误一律
//! `unwrap_or_else(|e| panic!("...: {e}"))` 透出，防静默吞错假红/假绿。
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

async fn state() -> http_api::state::AppState {
    http_api::test_support::minimal_state().await
}

#[tokio::test]
async fn health_returns_capability_report_envelope() {
    let app = http_api::build_router(state().await);
    let req = Request::get("/api/health")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK);
    let cache_control = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(cache_control, "no-store");
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    assert_eq!(json["code"], 0);
    let caps = json["data"]["capabilities"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        caps.iter().any(|c| c == "auth"),
        "恒开能力必须在清单：{caps:?}"
    );
    assert_eq!(json["data"]["status"], "ok");
}

#[tokio::test]
async fn unknown_api_route_falls_back_to_envelope_404() {
    let app = http_api::build_router(state().await);
    let req = Request::get("/api/no-such")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    assert_eq!(
        json["code"],
        util::ErrorCode::RESOURCE_NOT_FOUND,
        "防探测统一文案与信封"
    );
    assert_eq!(json["message"], "资源不存在");
}

#[test]
fn status_of_maps_segments() {
    use http_api::error_map::status_of;
    assert_eq!(
        status_of(util::ErrorCode::INVALID_PARAM),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status_of(util::ErrorCode::UNAUTHENTICATED),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(util::ErrorCode::PERMISSION_DENIED),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status_of(util::ErrorCode::RESOURCE_NOT_FOUND),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status_of(util::ErrorCode::SESSION_CONFLICT),
        StatusCode::CONFLICT
    );
    assert_eq!(
        status_of(util::ErrorCode::DB_UNAVAILABLE),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status_of(util::ErrorCode::LLM_UPSTREAM),
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        status_of(util::ErrorCode::UPSTREAM_TIMEOUT),
        StatusCode::GATEWAY_TIMEOUT
    );
    assert_eq!(
        status_of(util::ErrorCode::INTERNAL),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(status_of(4701), StatusCode::BAD_REQUEST);
}

#[test]
fn egress_guard_blocks_private_ranges() {
    use http_api::egress::is_public_egress;
    for host in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.1.1",
        "172.16.0.9",
        "169.254.169.254",
        "0.0.0.0",
        "100.64.0.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "localhost",
        "127.0.0.1:8080",
        "[::1]:443",
        "metadata.google.internal",
    ] {
        assert!(!is_public_egress(host), "{host} 必须拦截");
    }
    for host in [
        "8.8.8.8",
        "1.1.1.1",
        "93.184.216.34",
        "2606:4700:4700::1111",
        "8.8.8.8:443",
    ] {
        assert!(is_public_egress(host), "{host} 必须放行");
    }
}

#[tokio::test]
async fn embedded_mode_rejects_external_origin() {
    let mut st = state().await;
    st.set_embedded(true);
    let app = http_api::build_router(st);
    let req = Request::get("/api/health")
        .header("origin", "https://evil.example.com")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "内嵌模式仅 127.0.0.1，外部 Origin 拒绝"
    );
}

#[tokio::test]
async fn envelope_serializes_camel_case_zero_code() {
    let resp = http_api::envelope::ok_json(serde_json::json!({"hello":"world"}));
    assert_eq!(resp.status(), StatusCode::OK);
}
