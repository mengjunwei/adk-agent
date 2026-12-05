//! 集群路由判定测试：仅 cluster profile 编译（solo profile 整文件置空，
//! `cargo test --workspace` 不带 --features cluster 时不得编译失败）。
#![cfg(feature = "cluster")]

mod common;

use std::sync::Arc;

use common::FakeView;
use http_api::routing::{ClusterRouter, RoutingDecision, extract_session_id};

async fn new_router(
    nodes: Vec<(String, String, u64)>,
    healthy: bool,
) -> Option<Arc<ClusterRouter>> {
    let db = common::setup_db().await?;
    let view = Arc::new(FakeView::with(nodes));
    let transcript = common::transcript_for(&db).await?;
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    let router = Arc::new(cluster::SessionRouter::new(
        db,
        view.clone() as Arc<dyn cluster::MembershipView>,
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok()?,
    ));
    // 固定健康态的探针：healthy 传入值决定（不启动后台任务）
    let probe = if healthy {
        kv_redis::test_support::static_probe(true)
    } else {
        kv_redis::test_support::static_probe(false)
    };
    Some(Arc::new(ClusterRouter {
        router,
        self_node: "http://10.0.0.9:8080".into(),
        self_node_uuid: uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok()?,
        probe,
    }))
}

#[test]
fn extract_session_id_parses_and_rejects() {
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/run")),
        Some(sid)
    );
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/steer")),
        Some(sid)
    );
    assert_eq!(extract_session_id("/api/sessions/not-a-uuid/run"), None);
    assert_eq!(extract_session_id("/api/sessions"), None);
    assert_eq!(extract_session_id("/api/health"), None);
}

#[tokio::test]
async fn local_session_executes() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.9:8080".into(),
            "01940000-0000-7000-8000-000000000009".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::Execute,
        "本节点会话即便总线降级也直接执行"
    );
}

#[tokio::test]
async fn remote_session_executes_via_bus_when_healthy() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        true,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::Execute,
        "总线健康时远端会话放行（SSE handler 经 bus 订阅转发——main 现状已有）"
    );
}

#[tokio::test]
async fn remote_session_redirects_when_bus_down() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::RedirectTo("http://10.0.0.1:8080".into()),
        "总线降级时必须 307 到执行节点（本节点直连降级，设计 §5.6）"
    );
}

#[tokio::test]
async fn middleware_redirects_sse_request() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt; // oneshot
    let sid = uuid::Uuid::new_v4();
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "sse-stream" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&svc),
            http_api::routing::sse_routing_mw,
        ));
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{sid}/run"))
        .body(axum::body::Body::empty())
        .ok();
    let Some(req) = req else {
        return;
    };
    let resp = app.oneshot(req).await.ok();
    let Some(resp) = resp else {
        return;
    };
    assert_eq!(
        resp.status(),
        StatusCode::TEMPORARY_REDIRECT,
        "降级必须回 307"
    );
    let loc = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        loc.contains("10.0.0.1:8080"),
        "Location 必须指向执行节点：{loc}"
    );
}
