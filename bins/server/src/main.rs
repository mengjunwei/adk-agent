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

/// tokio worker（含 blocking 池线程——两者共用 Builder::thread_stack_size）的
/// 栈大小（2026-12-28 8080 栈溢出热修）。根因链（生产 dump 实锤）：
/// `tokio-rt-worker has overflowed its stack`，异常点 = sqlx
/// `PoolInner::acquire` 的巨型单帧调 `__chkstk` 越界——debug 构建（8080 部署
/// 口径）下 async future 不做布局优化，sqlx acquire 把「信号量→pop_idle→
/// check_idle→增量连接→SQLite connect 全路径」内联进**一个** async 帧并附加
/// `crate::rt::timeout` 包裹，单帧数百 KB；native run 装配链（durable worker
/// → executor → resolve_model/precompact/agent/runner）到首个会话库查询时
/// 实测已深 ~394KB（探针 TEB 采样），二者相加穿破 Windows 1MiB 默认 worker
/// 栈。release 构建帧退化后无此问题，但部署口径为 debug——与其逐点规避深链
/// 上的 pool acquire（触碰面大且易回潮），直接给 worker 线程足够的栈预算：
/// 8MiB = Linux rustc 主线程默认量级，lazy commit 无常驻内存代价，rt worker
/// 与 blocking 池同时受益。953e4ee 之前该面仅 provider 探活触达（浅链），item
/// 198（953e4ee）放行 fake-ip 后 web_fetch 小模型解析在工具最深点首次触达
/// pool acquire，冷池/饱和池场景（QA 并发压测窗口）即撞线——事故时点与此吻合。
pub const WORKER_STACK_SIZE: usize = 8 * 1024 * 1024;

// 编译期预算合同（8080 栈溢出热修回归锁，比运行期断言更强——调低直接编不过）：
// debug 构建下 native run 装配链实测 ~400KB 深（TEB 探针采样），叠加 sqlx
// `Pool::acquire` 整循环内联巨型帧（数百 KB）必须留数倍裕量；改回
// `#[tokio::main]` 默认 1MiB 即复现 2026-12-28 20:50 事故形态。
const _: () = assert!(
    WORKER_STACK_SIZE >= 4 * 1024 * 1024,
    "worker 栈预算不可低于 4MiB：debug run 链 ~400KB + sqlx acquire 巨帧，     1MiB Windows 默认栈在深链首次 pool acquire 即溢出（事故 2026-12-28 20:50）"
);

/// 生产运行时构建：multi_thread + enable_all（`#[tokio::main]` 默认形态），
/// 外加 worker 栈预算（见 [`WORKER_STACK_SIZE`]）。
fn build_runtime() -> Result<tokio::runtime::Runtime, tokio::io::Error> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_STACK_SIZE)
        .build()
}

fn main() -> std::process::ExitCode {
    let rt = match build_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            // stderr 直写（print_stderr 工作区禁用；此时尚无 tracing 订阅可用）
            use std::io::Write as _;
            let _ = std::io::stderr().write_all(
                format!("tokio runtime 构建失败：{e}\n")
                    .into_bytes()
                    .as_slice(),
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    rt.block_on(async_main())
}

async fn async_main() -> std::process::ExitCode {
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

/// 优雅关停信号：Linux/macOS 收 SIGTERM + SIGINT（ctrl_c）；Windows 除 CTRL_C_EVENT
/// 外还必须监听 `ctrl_close`（CTRL_CLOSE_EVENT：关控制台窗口 / 系统会话注销）与
/// `ctrl_shutdown`（CTRL_SHUTDOWN_EVENT：Windows 系统关机）——三者任一到达统一
/// 取消同一个 CancellationToken，走 server_core 既有优雅关停链（补 run_interrupted
/// 与资源收口），避免宿主关机/关窗直接杀进程。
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
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_c, ctrl_close, ctrl_shutdown};
        let mut ctrl_c = ctrl_c().ok();
        let mut close = ctrl_close().ok();
        let mut shutdown = ctrl_shutdown().ok();
        // 三信号监听任一注册失败时该臂 pending（其余臂仍可达），全部缺席则挂起等待
        // ——与原 ctrl_c() 失败仅 .ok() 容错语义一致。
        tokio::select! {
            _ = async { match ctrl_c.as_mut() { Some(s) => { s.recv().await; }, None => std::future::pending::<()>().await } } => {}
            _ = async { match close.as_mut() { Some(s) => { s.recv().await; }, None => std::future::pending::<()>().await } } => {}
            _ = async { match shutdown.as_mut() { Some(s) => { s.recv().await; }, None => std::future::pending::<()>().await } } => {}
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        tokio::signal::ctrl_c().await.ok();
    }
}

#[cfg(all(test, windows))]
mod tests {
    /// 三路 Windows 控制台信号监听构造函数可用性（不向本进程发送 CTRL_CLOSE_EVENT
    /// ——内核级信号可能连带终止测试宿主）。有控制台句柄时断言监听均注册成功且
    /// 无事件时 `wait_signal` 挂起；无控制台句柄的裸宿主上（tokio 返回 Err，生产
    /// 侧 `.ok()` 降级其余臂）验证 `wait_signal` 自身构造/短路不 panic。
    #[tokio::test]
    async fn windows_ctrl_close_and_shutdown_listeners_register() {
        use tokio::signal::windows::{ctrl_c, ctrl_close, ctrl_shutdown};
        let c = ctrl_c();
        let close = ctrl_close();
        let shutdown = ctrl_shutdown();
        drop((c, close, shutdown));
        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(50), super::wait_signal()).await;
        assert!(
            waited.is_err(),
            "无信号到达时 wait_signal 应挂起而非立即返回"
        );
    }
}
