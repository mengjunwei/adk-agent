//! 无头服务节点：加载配置 → serve → 等待 systemd/终端信号 → 优雅关停（§5.2）。
//! profile 分派在 server_core::serve 内完成（solo/cluster 装配流程共用装配段）；
//! main 只透传配置与关停令牌，并在 cluster 未编译时给出更早的指引（Task 11）。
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
    // cluster profile × 编译期 feature 前置指引（Task 11；serve 内同款校验兜底——
    // 此处报错早于配置校验，运维指引更直接）。workspace lints 对 bins 同样 deny
    // print_stderr，输出走 tracing（tracing 系统在上方已初始化）
    if matches!(cfg.profile, config::Profile::Cluster) {
        #[cfg(not(feature = "cluster"))]
        {
            tracing::error!(
                "配置为 cluster 但本二进制未编译 cluster feature；用 cargo build --features cluster 重建"
            );
            return Err(std::process::ExitCode::FAILURE);
        }
    }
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
        // 返工对照（WSL 集成测试发现 #1 Linux 编译断裂 E0308）：tokio 1.x 的
        // Signal::recv 返回 Option<()>，与 None 臂 pending::<()>() 的 () 不一致——
        // 解锁补丁处方为两臂 Some 包裹；此处以语句块丢弃 Option 归一为 ()，
        // 语义同（信号到达即返回，recv 返回值无消费面）。
        tokio::select! {
            _ = async { match term.as_mut() { Some(s) => { s.recv().await; }, None => std::future::pending::<()>().await } } => {}
            _ = async { match int.as_mut() { Some(s) => { s.recv().await; }, None => std::future::pending::<()>().await } } => {}
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.ok();
    }
}
