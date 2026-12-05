//! 桌面内嵌服务启动编排（设计 §1.1 / §4.3 / §5.1）：
//! 数据目录 → solo 零配置 → 专属线程 tokio Runtime 阻塞 serve → 健康轮询 → WebView 导航。
//! 白屏防护：窗口 visible=false 起步，健康通过才 show；超时展示本地错误页。
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

/// 端口绑定等待上限（serve 返回 addr 的通道超时）。
const BIND_TIMEOUT: Duration = Duration::from_secs(5);
/// 健康轮询总窗口。
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// 轮询间隔。
const PROBE_INTERVAL: Duration = Duration::from_millis(200);

/// 内嵌服务句柄：地址、关停令牌与承载线程的 join 句柄（Task 14 关停编排消费）。
pub struct EmbeddedServer {
    pub addr: SocketAddr,
    pub shutdown: CancellationToken,
    pub join: std::thread::JoinHandle<util::AppResult<()>>,
}

static EMBEDDED: OnceLock<EmbeddedServer> = OnceLock::new();

/// 全局单例访问（关停编排经此取 addr/shutdown 触发 §5.2 六步并 join 收尾）。
pub fn embedded() -> Option<&'static EmbeddedServer> {
    EMBEDDED.get()
}

/// 桌面数据目录：{app_data_dir}/adk-agent（SQLite、config.toml、对象存储本地根都在其下）。
pub fn data_dir(app: &AppHandle) -> PathBuf {
    let base = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("adk-agent-fallback"));
    base.join("adk-agent")
}

/// solo 零配置（设计 §5.5）：listen 随机端口 + 本地 SQLite，其余段取默认（本地盘/内存 kv）。
fn solo_config(dir: &std::path::Path) -> config::AppConfig {
    // 结构体更新语法覆盖两段（field_reassign_with_default 在 workspace clippy deny 清单）
    config::AppConfig {
        server: config::ServerSection {
            listen: "127.0.0.1:0".into(),
        },
        database: Some(config::DatabaseSection {
            backend: "sqlite".into(),
            dsn: dir.join("adk-agent.db").to_string_lossy().into_owned(),
        }),
        ..config::AppConfig::default()
    }
}

/// 手写最小 HTTP/1.1 GET /api/health 探测（避免为一次轮询引入 HTTP 客户端依赖）。
pub async fn probe_health(addr: SocketAddr) -> bool {
    let mut stream =
        match tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(addr)).await {
            Ok(Ok(s)) => s,
            _ => return false,
        };
    let req = format!("GET /api/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).await.is_err() {
        return false;
    }
    let mut buf = Vec::with_capacity(512);
    if tokio::time::timeout(Duration::from_secs(1), stream.read_to_end(&mut buf))
        .await
        .is_err()
    {
        return false;
    }
    let head = String::from_utf8_lossy(&buf);
    head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
}

/// 健康轮询：窗口内每 200ms 探测一次。
pub async fn wait_for_ready(addr: SocketAddr, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if probe_health(addr).await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(PROBE_INTERVAL).await;
    }
}

/// 启动编排入口（setup 钩子调用）。成功时 WebView 已导航到内嵌服务并显示。
/// 失败路径统一接错误页（Task 12 审查带账①：任何出口都保证窗口可见，进程可手动关闭），
/// 并把真实错误回传给 setup 写 stderr。
pub fn launch(app: &AppHandle) -> util::AppResult<()> {
    let result = launch_inner(app);
    if result.is_err()
        && let Some(window) = app.get_webview_window("main")
    {
        show_failure(&window);
    }
    result
}

fn launch_inner(app: &AppHandle) -> util::AppResult<()> {
    let dir = data_dir(app);
    std::fs::create_dir_all(&dir).map_err(|e| {
        util::AppError::Internal(format!("数据目录创建失败 {}: {e}", dir.display()))
    })?;

    let cfg = solo_config(&dir);
    // phase4 定稿契约：关停信号是 CancellationToken（clone 共享，cancel() 触发 §5.2 六步）。
    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

    // 起 tokio runtime → server_core::serve（solo 零配置），serve 完成端口绑定后回传地址。
    let join = std::thread::Builder::new()
        .name("adk-embedded-server".into())
        .spawn(move || {
            let rt = Runtime::new()
                .map_err(|e| util::AppError::Internal(format!("tokio runtime 创建失败: {e}")))?;
            rt.block_on(async move {
                let handle = server_core::serve(cfg, server_shutdown).await?;
                let _ = addr_tx.send(handle.addr);
                // 服务运行至优雅关停完成（shutdown.cancel() 触发 §5.2 六步，join(addr) 收尾）。
                server_core::join(handle.addr).await
            })
        })
        .map_err(|e| util::AppError::Internal(format!("内嵌服务线程启动失败: {e}")))?;

    let addr = match addr_rx.recv_timeout(BIND_TIMEOUT) {
        Ok(addr) => addr,
        // 通道关闭 ⇒ 服务线程已退出且未回传地址（带账①：不吞 Disconnected）——
        // 此刻线程必已结束，join 立即返回，取出真实错误回传。
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            return Err(match join.join() {
                Ok(Ok(())) => util::AppError::Internal("内嵌服务提前退出且未绑定端口".into()),
                Ok(Err(e)) => e,
                Err(_) => util::AppError::Internal("内嵌服务线程异常终止（panic）".into()),
            });
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // 5s 未完成端口绑定：cancel 通知服务线程走 §5.2 退出，避免无人收尸线程。
            shutdown.cancel();
            return Err(util::AppError::Internal(
                "内嵌服务 5s 内未完成端口绑定".into(),
            ));
        }
    };

    let server = EmbeddedServer {
        addr,
        shutdown: shutdown.clone(),
        join,
    };
    let addr = server.addr;
    if EMBEDDED.set(server).is_err() {
        // 带账②（理论不可达兜底）：cancel 已 spawn 的服务线程，避免线程泄漏。
        shutdown.cancel();
        return Err(util::AppError::Internal("内嵌服务重复启动".into()));
    }

    let main_window = app
        .get_webview_window("main")
        .ok_or_else(|| util::AppError::Internal("主窗口 main 缺失".into()))?;

    // 健康轮询（复用 tauri 自带 tokio runtime 阻塞执行，窗口保持隐藏，杜绝白屏竞态）。
    let ready = tauri::async_runtime::block_on(wait_for_ready(addr, READY_TIMEOUT));
    if !ready {
        // 错误页由外层 launch 统一展示，此处仅回传错误
        return Err(util::AppError::Internal(
            "内嵌服务健康检查超时（10s）".into(),
        ));
    }

    let url: tauri::Url = format!("http://{addr}/")
        .parse()
        .map_err(|e| util::AppError::Internal(format!("内嵌地址解析失败: {e}")))?;
    main_window
        .navigate(url)
        .map_err(|e| util::AppError::Internal(format!("WebView 导航失败: {e}")))?;
    main_window
        .show()
        .map_err(|e| util::AppError::Internal(format!("窗口显示失败: {e}")))?;
    Ok(())
}

/// 白屏防护兜底：加载本地错误页并显示（data URL 无网络依赖）。
fn show_failure(window: &WebviewWindow) {
    let html = "<!doctype html><html lang=\"zh-CN\"><body style=\"font-family:system-ui;padding:48px;background:#f8fafc;color:#0f172a\"><h2>服务启动失败</h2><p>内嵌服务未在预期时间内就绪。请关闭应用后重试；若持续失败请查看日志目录中的诊断信息。</p></body></html>";
    let data_url = format!("data:text/html;charset=utf-8,{html}");
    if let Ok(url) = data_url.parse::<tauri::Url>() {
        let _ = window.navigate(url);
    }
    let _ = window.show();
}
