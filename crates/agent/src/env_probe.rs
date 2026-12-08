//! 启动探测 runtime 存在性（environment 层数据源，cortex env_probe 裁剪版）：
//! python/node/git --version 各 2s 超时、失败跳过；进程级 OnceCell 缓存——探测
//! 一次，结果在进程生命周期内 stable（不击穿 instruction 缓存前缀）。刻意只报
//! 「有哪些 runtime + 版本」，不枚举具体能力（pip 包/库可否 import）——对齐
//! codex「只给上下文、不过度枚举」，模型按需用 shell 自查。
use std::time::Duration;

static MANIFEST: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();

/// 工具工作区根（进程级 stable——装配期 server-core 设定一次，canonicalize 绝对
/// 路径；environment 层 Working directory 行数据源。None = 未设定（单测环境/
/// 极端装配失败）——environment 层省略该行）。O-2 真机误判根治的锚点：文件/
/// 命令工具可见世界 = 此根，提示词此前不报 cwd（多租户裁剪理由已随
/// tool_workspace_root 落地失效），模型按对话语境猜相对路径根（读 crates/**
/// 得出「工作区是空的」——终验场景 5 实证）。
static WORKSPACE_ROOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 装配期设定工作区根（幂等——OnceLock 首设生效；重复调用静默忽略）。
pub fn set_workspace_root(root: String) {
    let _ = WORKSPACE_ROOT.set(root);
}

/// 装配期锚点读取（None = 未设定）。
pub fn workspace_root() -> Option<&'static str> {
    WORKSPACE_ROOT.get().map(|s| s.as_str())
}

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
