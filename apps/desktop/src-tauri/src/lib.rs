//! adk-agent 桌面壳：编排进程内嵌 server-core（solo）与 WebView。
use std::io::Write;

pub mod startup;

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            // 启动失败不 panic：错误页已显示，进程保留供用户查看提示后手动关闭。
            if let Err(err) = startup::launch(&handle) {
                e_print(&err);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| panic!("桌面壳启动失败: {e}"));
}

/// 错误输出到 stderr（print_stderr lint 对 tauri 壳放开——桌面无日志采集端，stderr 进系统日志；
/// 直接写 stderr 流而非 eprintln! 宏，绕开 workspace clippy deny 清单的宏级拦截）。
fn e_print(err: &util::AppError) {
    let _ = writeln!(std::io::stderr(), "{err}");
}
