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
                let cwd = std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                Ok(json!({
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "cwd": cwd,
                    "rustc": option_env!("RUSTC_VERSION").unwrap_or("unknown"),
                    "pid": std::process::id(),
                }))
            },
        )
        .with_read_only(true)
        .with_concurrency_safe(true)
        .with_effect(ToolEffect::ReadOnly),
    )
}
