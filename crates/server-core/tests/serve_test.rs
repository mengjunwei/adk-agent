//! serve 装配端到端（Task 13）：真实 TCP 绑定随机高端口 + health 探针 + 优雅关停
//! join + profile×段校验前置 + 静态目录缺失降级。离线运行（内存 kv + SQLite 文件库，
//! 不触网——LLM 路径由 http-api 侧 MockLlm 用例覆盖）。
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn solo_cfg() -> config::AppConfig {
    let dir = std::env::temp_dir().join(format!("adk-serve-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    let mut cfg = config::AppConfig::default();
    cfg.server.listen = "127.0.0.1:0".into();
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: format!(
            "sqlite://{}/data.db?mode=rwc",
            dir.display().to_string().replace('\\', "/")
        ),
    });
    cfg
}

async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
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

/// edition 2024 起 env 变更为 unsafe（进程级全局态）；测试进程内 3 例共用同一
/// 主密钥值，set/remove 的窗口竞态不影响断言（dist 用例与 health 用例各自独立）。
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

/// run store 数据目录指到临时位置（ADK_DATA_DIR 未设时 native 池落 ./data 固定
/// 路径——测试 cwd 产物不入仓库目录，goal/subagent_assembly_test 同款惯例；
/// P4 默认翻转后 serve_solo 必装配 native 池，两 serve 用例并行共享 ./data 会
/// 同进程双池并发锁同一 `adk-runs.db` → SQLITE_BUSY）。
#[allow(unsafe_code)]
fn set_temp_data_dir() {
    let dir = std::env::temp_dir().join(format!("adk-serve-data-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    set_env("ADK_DATA_DIR", &dir.to_string_lossy());
}

/// serve 全链用例进程内串行锁（配合各自独立的临时 ADK_DATA_DIR：串行域 =
/// env 写入 → serve → join 收尾，杜绝 env 竞争与同库双池；`invalid_profile_-
/// config_rejected` 在 config.validate 前置即失败、不触 env/池，不入锁）。
static SERVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn solo_serve_health_then_graceful_stop() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    let cfg = solo_cfg();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("serve 失败"));
    assert!(handle.addr.port() > 0, "随机端口已绑定");
    // 健康探针（无鉴权）
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"capabilities\""),
        "能力清单在响应中：{body}"
    );
    assert!(
        body.contains("\"agent\"") && body.contains("\"auth\""),
        "agent/auth 恒开能力在清单中：{body}"
    );
    // 优雅关停：触发后 join 返回
    shutdown.cancel();
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(handle.addr),
    )
    .await;
    assert!(
        stopped.map(|r| r.is_ok()).unwrap_or(false),
        "join 必须在超时内完成"
    );
}

#[tokio::test]
async fn invalid_profile_config_rejected() {
    // P5 起 [cluster] 段已随 chitchat 退役（旧 toml 中的未知段被 serde 忽略，
    // 不再是非法配置）——solo profile 非法组合锚改用后端约束：solo 必须 sqlite。
    let mut cfg = solo_cfg();
    cfg.database = Some(config::DatabaseSection {
        backend: "postgres".into(),
        dsn: "postgres://adk:adk@127.0.0.1:1/adk".into(),
    });
    let shutdown = tokio_util::sync::CancellationToken::new();
    assert!(
        server_core::serve(cfg, shutdown).await.is_err(),
        "solo 配置带 postgres 后端必须装配失败（config.validate 前置）"
    );
}

#[tokio::test]
async fn static_dir_missing_is_warning_not_error() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    let mut cfg = solo_cfg();
    set_env(
        "ADK_WEB_DIST",
        &std::env::temp_dir().join("no-such-dist").to_string_lossy(),
    );
    cfg.server.listen = "127.0.0.1:0".into();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("dist 缺失只告警不报错"));
    let (status, _) = http_get(handle.addr, "/").await;
    assert_eq!(status, 404, "无静态资源时 / 走统一回退");
    shutdown.cancel();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(handle.addr),
    )
    .await;
    remove_env("ADK_WEB_DIST");
}
