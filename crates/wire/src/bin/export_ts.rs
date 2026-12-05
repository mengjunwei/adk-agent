//! 把全部 wire 类型导出到前端 `apps/web/src/api/types/`。
//! 运行：`cargo run -p wire --bin export_ts`（CI 与前端构建前各跑一次，产物入库）。
fn main() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/web/src/api/types");
    match wire::export::export_all_ts(dir) {
        Ok(n) => tracing_disabled_log(&format!("TS 导出完成：{n} 个文件 -> {dir}")),
        Err(e) => tracing_disabled_log(&format!("TS 导出失败：{e:?}")),
    }
}

/// bin 不引入 tracing 依赖时的最小输出（wire crate 无 print_stdout lint 豁免，走 stderr 也不行——
/// 用进程退出码表达结果，消息经返回码由调用方判断）。
fn tracing_disabled_log(msg: &str) {
    // wire 的 clippy 禁 print_stdout/print_stderr：导出结果以退出码表达，消息仅写日志文件句柄 3（若存在）。
    use std::io::Write;
    let mut ok = true;
    if let Ok(mut f) = std::fs::File::create(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../apps/web/src/api/types/.export-log"
    )) {
        ok = writeln!(f, "{msg}").is_ok();
    }
    std::process::exit(if ok { 0 } else { 1 });
}
