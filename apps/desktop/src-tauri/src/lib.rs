//! adk-agent 桌面壳：编排进程内嵌 server-core（solo）与 WebView。
//! 本任务先落最小入口；启动编排（Task 12）、配对（Task 13）、关停（Task 14）逐任务填充。
pub fn run() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| panic!("桌面壳启动失败: {e}"));
}
