//! 启动探测 runtime 存在性（environment 层数据源，参照实现 env_probe 裁剪版）：
//! python/node/git --version 各 2s 超时、失败跳过；进程级 OnceCell 缓存——探测
//! 一次，结果在进程生命周期内 stable（不击穿 instruction 缓存前缀）。刻意只报
//! 「有哪些 runtime + 版本」，不枚举具体能力（pip 包/库可否 import）——对齐
//! codex「只给上下文、不过度枚举」，模型按需用 shell 自查。
use std::time::Duration;

static MANIFEST: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();

// 工作区根 OnceLock 面（set_workspace_root/workspace_root）已随 item229 P2 路径
// 虚拟化退役：提示词 Working directory 行改恒虚拟锚 `/workspace`（prompts.rs 经
// tools::path_anchor 常量注入——常量串不击穿指令缓存前缀，且宿主真值不再入库
// item178 C1）。

/// 探测 runtime 清单（多行 markdown；探测全失败/全部超时返回空串——调用方跳过）。
pub async fn manifest() -> String {
    MANIFEST
        .get_or_init(|| async {
            let mut out = String::new();
            let mut any = false;
            for (label, program, arg) in [
                ("Python", "python", "--version"),
                ("Node.js", "node", "--version"),
                ("Git", "git", "--version"),
            ] {
                let mut cmd = tokio::process::Command::new(program);
                cmd.arg(arg);
                cmd.stdin(std::process::Stdio::null());
                cmd.stdout(std::process::Stdio::piped());
                cmd.stderr(std::process::Stdio::piped());
                let version = match tokio::time::timeout(Duration::from_secs(2), cmd.output()).await
                {
                    Ok(Ok(output)) => String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    // 超时/不存在/非 UTF-8 一律跳过——探测是 best-effort
                    _ => String::new(),
                };
                if !version.is_empty() {
                    any = true;
                    out.push_str(&format!("\n- {label}: {version}"));
                }
            }
            if any {
                format!("## Available runtimes{out}")
            } else {
                String::new()
            }
        })
        .await
        .clone()
}
