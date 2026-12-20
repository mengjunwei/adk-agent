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
    // 租约桥接（评审 M-1）：SessionRouter 直收 StoreSessionLease 实例（防重入
    // 门闩在实例字段——裸 InMemoryLeaseStore 不可直传，e93b732 直替后同款）
    let lease = agent::StoreSessionLease::new(Arc::new(adk_core::InMemoryLeaseStore::new()));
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
    // 拦截面收窄（ledger Task 11 硬要求⑥）：只有会话执行面端点（run/run/stream/
    // steer/cancel/events）触发 assign 落行——读改/未知子资源路径不判定
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/cancel")),
        Some(sid)
    );
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/events")),
        Some(sid)
    );
    // run/stream 同入拦截面：终态判定读本节点 RunRegistry，远端注册表恒空会误判
    // "无活跃 run"立即 EOF——必须随 run 同 307 到执行节点
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/run/stream")),
        Some(sid)
    );
    // 会话本体读改（GET/PATCH/DELETE /api/sessions/{id}）不得触发 assign 落行
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}")),
        None,
        "无子动作的会话本体路径不在拦截面（未认证读不触发 assign 落行）"
    );
    // 未知子资源同样不在拦截面
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/messages")),
        None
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
    // 硬要求⑦：Location 必须含原路径（307 语义 = 客户端以同方法同 body 重放
    // Location）——仅 origin 会让 POST run 落到对端根路径（404）
    assert!(
        loc.contains(&format!("/api/sessions/{sid}/run")),
        "Location 必须携带原请求路径（307 follow 的 POST 落点）：{loc}"
    );
}

/// 两阶段视图：首次调用返回远端存活节点，其后恒空——精确模拟 decide 内部
/// assign（第 1 次 live_nodes）与 live_addr（第 2 次）之间节点离开 live 视图、
/// 且 nodes 表无兜底行的窗口（硬要求⑧ 的 307 自环触发面）。
struct TwoPhaseView {
    node: tokio::sync::Mutex<Option<cluster::NodeView>>,
}

#[async_trait::async_trait]
impl cluster::MembershipView for TwoPhaseView {
    async fn live_nodes(&self) -> Vec<cluster::NodeView> {
        self.node.lock().await.take().into_iter().collect()
    }
}

/// 硬要求⑧：live_addr 查无（节点已离开 live 视图且 nodes 表无兜底行）时放行自处理，
/// 不得回退 307 到本节点 origin（自环：307 → 自己 → 再判定 → 再 307 死循环）。
#[tokio::test]
async fn missing_live_addr_executes_instead_of_self_redirect() {
    let Some(db) = common::setup_db().await else {
        return;
    };
    let view = Arc::new(TwoPhaseView {
        node: tokio::sync::Mutex::new(Some(cluster::NodeView {
            node_id: "http://10.0.0.1:8080".into(),
            uuid: "01940000-0000-7000-8000-000000000001".into(),
            addr: "http://10.0.0.1:8080".into(),
            state: "Alive".into(),
            heartbeat: 1,
            load: Default::default(),
        })),
    });
    let Some(transcript) = common::transcript_for(&db).await else {
        return;
    };
    // 租约桥接（评审 M-1，同 make_router）：StoreSessionLease 实例直传
    let lease = agent::StoreSessionLease::new(Arc::new(adk_core::InMemoryLeaseStore::new()));
    let Some(self_uuid) = uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok() else {
        return;
    };
    let router = Arc::new(cluster::SessionRouter::new(
        db,
        view.clone() as Arc<dyn cluster::MembershipView>,
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let svc = Arc::new(ClusterRouter {
        router,
        self_node: "http://10.0.0.9:8080".into(),
        self_node_uuid: self_uuid,
        probe: kv_redis::test_support::static_probe(false),
    });
    let sid = uuid::Uuid::new_v4();
    // decide 内部：assign（第 1 次 live_nodes，取走唯一远端节点）成功指向远端；
    // live_addr（第 2 次 live_nodes）查无——视图空 + nodes 表无兜底行
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::Execute,
        "目标地址查无时必须放行自处理（防 307 自环），而非重定向到本节点"
    );
}
