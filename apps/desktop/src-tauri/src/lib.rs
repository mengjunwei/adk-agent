//! adk-agent 桌面壳：编排进程内嵌 server-core（solo）与 WebView。
//! 启动见 startup（§5.1），关停见 shutdown（§5.2 六步，10s 上限）。
#![allow(clippy::print_stderr)] // 桌面壳 stderr 是启动失败时的唯一诊断出口（服务侧仍走 tracing）

pub mod shutdown;
pub mod startup;

use std::io::Write;

use tauri::Manager;

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            // 启动失败不 panic：错误页已显示，进程保留供用户查看提示后手动关闭。
            if let Err(err) = startup::launch(&handle) {
                let _ = writeln!(std::io::stderr(), "{err}");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // CloseRequested 由 shutdown 模块内匹配处理（其余事件透传走默认行为）
            shutdown::on_close_requested(window.app_handle(), event);
        })
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| panic!("桌面壳启动失败: {e}"));
}
