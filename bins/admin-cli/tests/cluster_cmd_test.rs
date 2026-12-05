//! Task 12 集群子命令测试：status 命中内部端点 / join 携带成员清单 POST / clap 解析。
//! 本地回环假节点（axum Router + 随机端口），离线可跑。
use admin_cli::cluster_cmd::AdminClusterCmd;
use clap::Parser;

/// 本地回环假节点：记录 membership 请求体并返回 ok。
#[tokio::test]
async fn status_queries_internal_endpoint() {
    let hit = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hit2 = std::sync::Arc::clone(&hit);
    let app = axum::Router::new()
        .route(
            "/internal/cluster/status",
            axum::routing::get(move || {
                let hit = std::sync::Arc::clone(&hit2);
                async move {
                    hit.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "leader": 1, "is_leader": true }))
                }
            }),
        )
        .route(
            "/internal/cluster/membership",
            axum::routing::post(|body: String| async move {
                axum::Json(serde_json::json!({ "ok": true, "echo": body }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok();
    let Some(listener) = listener else {
        return;
    };
    let addr = listener.local_addr().ok();
    let Some(addr) = addr else {
        return;
    };
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    let server = format!("http://{addr}");

    let cmd = AdminClusterCmd::Status {
        server: server.clone(),
    };
    assert!(cmd.run().await.is_ok());
    assert_eq!(
        hit.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "status 必须命中内部端点"
    );
}

#[tokio::test]
async fn join_posts_membership_request() {
    let seen = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
    let seen2 = std::sync::Arc::clone(&seen);
    let app = axum::Router::new()
        .route(
            // join 实现先 GET status 读取现状成员（meta.members）再合并提交——假节点需提供
            "/internal/cluster/status",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "meta": { "members": [ { "node_id": 1, "addr": "http://10.0.0.1:8080" } ] }
                }))
            }),
        )
        .route(
            "/internal/cluster/membership",
            axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let seen = std::sync::Arc::clone(&seen2);
                async move {
                    *seen.lock().await = body.to_string();
                    axum::Json(serde_json::json!({ "ok": true }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok();
    let Some(listener) = listener else {
        return;
    };
    let addr = listener.local_addr().ok();
    let Some(addr) = addr else {
        return;
    };
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });

    let cmd = AdminClusterCmd::Join {
        server: format!("http://{addr}"),
        node_id: 2,
        addr: "http://10.0.0.2:8080".into(),
    };
    assert!(cmd.run().await.is_ok());
    let body = seen.lock().await.clone();
    assert!(
        body.contains("\"node_id\":2"),
        "请求体必须携带新节点号：{body}"
    );
    assert!(
        body.contains("10.0.0.2:8080"),
        "请求体必须携带新节点地址：{body}"
    );
    assert!(
        body.contains("\"node_id\":1"),
        "现状成员必须保留在合并清单：{body}"
    );
}

#[test]
fn cluster_subcommand_parses() {
    use admin_cli::cluster_cmd::ClusterCli;
    let ClusterCli { command: cmd } =
        ClusterCli::parse_from(["cluster", "status", "--server", "http://10.0.0.1:8080"]);
    assert!(matches!(cmd, AdminClusterCmd::Status { .. }));
    let ClusterCli { command: join } = ClusterCli::parse_from([
        "cluster",
        "join",
        "--server",
        "http://10.0.0.1:8080",
        "--node-id",
        "3",
        "--addr",
        "http://10.0.0.3:8080",
    ]);
    assert!(matches!(join, AdminClusterCmd::Join { node_id: 3, .. }));
    let ClusterCli { command: leave } = ClusterCli::parse_from([
        "cluster",
        "leave",
        "--server",
        "http://10.0.0.1:8080",
        "--node-id",
        "3",
    ]);
    assert!(matches!(leave, AdminClusterCmd::Leave { node_id: 3, .. }));
}
