//! 把全部 wire 类型导出到前端 `apps/web/src/api/types/`。
//! 运行：`cargo run -p wire --bin export_ts`（CI 与前端构建前各跑一次，产物入库）。
//! 进程退出码表达成败：导出成功且日志写入成功 exit 0，其余一律 exit 1。
fn main() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/web/src/api/types");
    match wire::export::export_all_ts(dir) {
        Ok(n) => {
            // 成功分支：日志写入失败视为失败（调用方只读退出码，日志是唯一的成败证据）
            let ok = write_export_log(&format!("TS 导出完成：{n} 个文件 -> {dir}"));
            std::process::exit(if ok { 0 } else { 1 });
        }
        Err(e) => {
            // 失败分支：尽力写日志后恒 exit 1，绝不允许失败被吞成成功码
            let _ = write_export_log(&format!("TS 导出失败：{e:?}"));
            std::process::exit(1);
        }
    }
}

/// bin 不引入 tracing 依赖时的最小输出：wire crate 的 clippy 禁 print_stdout/print_stderr，
/// 消息写入导出目录旁的 `.export-log` 文件；返回写入是否成功。
fn write_export_log(msg: &str) -> bool {
    use std::io::Write;
    match std::fs::File::create(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../apps/web/src/api/types/.export-log"
    )) {
        Ok(mut f) => writeln!(f, "{msg}").is_ok(),
        Err(_) => false,
    }
}
