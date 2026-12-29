//! env_probe：只读运行环境探针（无敏感 env 泄漏）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};

pub fn env_probe_tool() -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "env_probe",
            "Probe the runtime environment (os/arch/cwd/versions).",
            move |_ctx: Arc<dyn ToolContext>, _args: Value| async move {
                // item229 P2 路径虚拟化（item178 C2 消）：cwd=虚拟锚（宿主服务进程
                // cwd/pid 真值不再出面——pid 为宿主进程枚举面一并撤除）
                Ok(json!({
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "cwd": crate::path_anchor::WORKSPACE_ANCHOR,
                    "rustc": option_env!("RUSTC_VERSION").unwrap_or("unknown"),
                }))
            },
        )
        .with_read_only(true)
        .with_concurrency_safe(true)
        .with_effect(ToolEffect::ReadOnly),
    )
}
