//! 窗口关闭 → §5.2 六步优雅关停（设计 §5.2：桌面壳只做三件事——发信号、限时等待、退出；
//! 六步本体（停接新连接 → run 截止 → SSE 排空 → 租约让渡 → kv/storage 收尾 → DB 池关闭）
//! 由 server-core 的 serve 在 CancellationToken cancel 后执行，桌面侧仅对接）。
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tauri::AppHandle;

/// 桌面关停超时上限（设计 §5.2：10s，超时强制退出）。
pub const DESKTOP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// 等待步进间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// CloseRequested 事件处理：prevent_close 后异步走关停编排，完成后 exit(0)。
/// 非 CloseRequested 事件直接透传返回（由 tauri 默认行为处理）。
pub fn on_close_requested(app: &AppHandle, event: &tauri::WindowEvent) {
    let tauri::WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    api.prevent_close(); // 先阻止默认销毁：等待存量 run 走完关停窗口
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(server) = crate::startup::embedded() {
            // 触发 server-core §5.2 六步（停新连接/run 截止窗口/SSE 排空/租约让渡/kv-storage/DB 池）
            server.shutdown.cancel();
            // 10s 上限等待六步完成；超时不再等待（app.exit 强制退出即兜底路径）
            let _ = wait_thread_exit(&server.join, DESKTOP_SHUTDOWN_TIMEOUT);
        }
        app.exit(0);
    });
}

/// 步进等待线程退出；超时返回 false（调用方按强退处理）。
pub fn wait_thread_exit(join: &JoinHandle<util::AppResult<()>>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if join.is_finished() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}
