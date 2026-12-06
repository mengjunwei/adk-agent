//! 集群装配冒烟（Task 11）：无外部依赖的失败路径 + env 门控的全栈路径。
//! 全栈路径需要 PG + Redis + S3（CI cluster 矩阵容器；D9：集群共享 DB 以 PG 先行），
//! 设 ADK_TEST_CLUSTER=1 才执行。仅 feature "cluster" 下编译（solo 整文件置空，
//! `cargo test --workspace` 默认面不引用 cluster_setup）。
#![cfg(feature = "cluster")]

fn missing_node_id_cfg() -> config::AppConfig {
    // cluster 合法段组合（§5.5 交叉校验：cluster 必须 mysql/postgres + s3 + redis）——
    // serve_cluster 首步即 cfg.validate()?（与 serve_solo 同源），夹具必须给合法组合
    // 才能穿过校验到达目标失败步（ADK_NODE_ID 缺失）；postgres dsn 不会被消费
    // （校验与身份检查先于 db 连接，此测试路径连不上数据库即返回）。
    config::AppConfig {
        profile: config::Profile::Cluster,
        server: config::ServerSection {
            listen: "127.0.0.1:0".into(),
        },
        database: Some(config::DatabaseSection {
            backend: "postgres".into(),
            dsn: "postgres://adk:adk@127.0.0.1:1/adk".into(),
        }),
        storage: Some(config::StorageSection {
            backend: "s3".into(),
            endpoint: "http://127.0.0.1:1".into(),
            bucket: "adk-test".into(),
        }),
        kv: Some(config::KvSection {
            backend: "redis".into(),
            addrs: vec!["127.0.0.1:1".into()],
        }),
        cluster: Some(config::ClusterSection::default()),
        goal: None,
        telemetry: Default::default(),
    }
}

/// edition 2024 起 env 变更为 unsafe（进程级全局态）；两用例默认互斥执行
/// （reaches_ready 无 ADK_TEST_CLUSTER 时提前返回不动 env），set/remove 窗口
/// 竞态不影响断言。
#[allow(unsafe_code)] // edition 2024 起 env 变更为 unsafe；测试进程内串行假设成立
fn set_env(k: &str, v: &str) {
    // SAFETY：测试进程内串行假设成立（见上注），无其他线程并发读取同键
    unsafe { std::env::set_var(k, v) }
}

#[allow(unsafe_code)] // 同 set_env
fn remove_env(k: &str) {
    // SAFETY：同 set_env
    unsafe { std::env::remove_var(k) }
}

/// 裸 TCP GET（serve_test 同款惯例）：探活内部集群端点。零新 dev 依赖（登记
/// 偏差：brief 用 reqwest dev-dep，本实现以裸 TCP 替代——离线纪律 + 依赖面最小）。
async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .ok()
        .unwrap_or_else(|| panic!("连接失败"));
    let req = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.ok();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

#[tokio::test]
async fn missing_node_id_is_clear_error() {
    // ADK_NODE_ID 未设置时必须给出明确指引（不 panic）
    remove_env("ADK_NODE_ID");
    let handle = server_core::cluster_setup::serve_cluster(
        missing_node_id_cfg(),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(handle.is_err());
    let msg = handle.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        msg.contains("ADK_NODE_ID"),
        "错误信息必须指明缺失的环境变量：{msg}"
    );
}

/// 负例（§5.5 回归）：cluster profile 配 sqlite backend 必须在装配入口被 validate
/// 拒绝——不允许 cluster 节点以 sqlite backend 静默启动后运行期才在共享协调面上
/// 暴露不一致。validate 是 serve_cluster 首步纯同步检查，无外部依赖（离线可跑）。
#[tokio::test]
async fn cluster_sqlite_backend_rejected_at_entry() {
    let mut cfg = missing_node_id_cfg();
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: ":memory:".into(),
    });
    let handle =
        server_core::cluster_setup::serve_cluster(cfg, tokio_util::sync::CancellationToken::new())
            .await;
    assert!(
        handle.is_err(),
        "cluster + sqlite backend 必须被入口校验拒绝"
    );
    let msg = handle.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        msg.contains("mysql/postgres"),
        "错误信息必须指明 cluster 数据库后端约束（mysql/postgres）：{msg}"
    );
}

#[tokio::test]
async fn cluster_stack_reaches_ready() {
    if std::env::var("ADK_TEST_CLUSTER")
        .ok()
        .filter(|v| v == "1")
        .is_none()
    {
        return; // 需要真实 PG + Redis（CI cluster 矩阵设置 ADK_TEST_CLUSTER=1 与配套连接串；D9 PG 先行）
    }
    set_env("ADK_NODE_ID", "1");
    let mut cfg = missing_node_id_cfg();
    if let Ok(dsn) = std::env::var("ADK_TEST_DB_DSN") {
        cfg.database = Some(config::DatabaseSection {
            backend: std::env::var("ADK_TEST_DB_BACKEND").unwrap_or_default(),
            dsn,
        });
    }
    if let Ok(addr) = std::env::var("ADK_TEST_REDIS") {
        let stripped = addr
            .strip_prefix("redis://")
            .unwrap_or_default()
            .to_string();
        if let Some(kv) = &mut cfg.kv {
            kv.addrs = vec![stripped];
        }
    }
    let shutdown = tokio_util::sync::CancellationToken::new();
    let handle = server_core::cluster_setup::serve_cluster(cfg, shutdown.clone()).await;
    let Some(h) = handle.ok() else {
        remove_env("ADK_NODE_ID");
        panic!("全栈装配必须到达 ready");
    };
    // 探活：内部集群状态端点可达
    let url_path = "/internal/cluster/status";
    let (status, body) = http_get(h.addr, url_path).await;
    assert_eq!(status, 200, "status 端点必须可达（内部集群管理面）：{body}");
    h.shutdown.cancel(); // main 现状 ServerHandle 字段：shutdown 为 CancellationToken
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(h.addr),
    )
    .await;
    assert!(
        stopped.map(|r| r.is_ok()).unwrap_or(false),
        "优雅关停必须在超时内完成"
    );
    remove_env("ADK_NODE_ID");
}
