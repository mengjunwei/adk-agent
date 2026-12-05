//! 无头服务节点：加载配置 → serve → 等待 systemd/终端信号 → 优雅关停（§5.2）。
use clap::Parser;
use tokio_util::sync::CancellationToken;

#[derive(Parser, Debug)]
struct Args {
    /// 配置文件路径（缺省零配置 solo：SQLite 本地 / 本地盘 / kv-memory）
    #[arg(long)]
    config: Option<String>,
    /// profile 覆盖（solo | cluster）
    #[arg(long)]
    profile: Option<String>,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let args = Args::parse();
    let _ = telemetry::init(&telemetry::TelemetryConfig {
        otlp_endpoint: None,
        log_level: "info".into(),
    });
    if let Err(code) = run(args).await {
        return code;
    }
    std::process::ExitCode::SUCCESS
}

async fn run(args: Args) -> Result<(), std::process::ExitCode> {
    let cfg = match config::load(args.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "配置加载失败");
            return Err(std::process::ExitCode::FAILURE);
        }
    };
    let cfg = match args.profile.as_deref() {
        Some("solo") => {
            let mut c = cfg;
            c.profile = config::Profile::Solo;
            c
        }
        Some("cluster") => {
            let mut c = cfg;
            c.profile = config::Profile::Cluster;
            c
        }
        Some(other) => {
            tracing::error!(profile = other, "未知 profile（仅 solo|cluster）");
            return Err(std::process::ExitCode::FAILURE);
        }
        None => cfg,
    };
    let shutdown = CancellationToken::new();
    let signal_shutdown = shutdown.clone();
    tokio::spawn(async move {
        wait_signal().await;
        tracing::info!("收到关停信号，开始优雅关停（§5.2）");
        signal_shutdown.cancel();
    });
    let handle = match server_core::serve(cfg, shutdown).await {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(error = %e, "服务启动失败（按依赖逆序回滚已启动模块）");
            return Err(std::process::ExitCode::FAILURE);
        }
    };
    tracing::info!(addr = %handle.addr, "服务就绪（健康探针 /api/health）");
    handle.shutdown.cancelled().await;
    if let Err(e) = server_core::join(handle.addr).await {
        tracing::error!(error = %e, "优雅关停异常");
        return Err(std::process::ExitCode::FAILURE);
    }
    tracing::info!("已优雅退出");
    Ok(())
}

/// systemd 优雅关停：SIGTERM 优先；Windows/macOS 开发环境 ctrl_c。
async fn wait_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).ok();
        let mut int = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async { match term.as_mut() { Some(s) => s.recv().await, None => std::future::pending::<()>().await } } => {}
            _ = async { match int.as_mut() { Some(s) => s.recv().await, None => std::future::pending::<()>().await } } => {}
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.ok();
    }
}
