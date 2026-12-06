//! get_context_remaining 自查工具（best-practices §3.6 层 1，P0）。
//!
//! 模型可自查"剩余上下文预算"，近闸时引导收敛收尾。数据源三层：
//! 窗口经 `WindowProvider` 注入（serve 装配时绑定当前默认模型）、会话历史经
//! `ToolContext::session()`（runner 运行时暴露）、估算用 adk pub 的
//! `estimate_content_tokens`（与 runner 压缩器同款口径，chars_per_token 与
//! 压缩推荐档一致取 3）。usage 种子（P2）接入后此工具自动受益，接口不变。
use std::sync::Arc;

use adk_core::intra_compaction::{DEFAULT_CONTEXT_WINDOW_FRACTION, estimate_content_tokens};
use adk_core::{Tool, ToolContext};
use adk_tool::FunctionTool;
use serde_json::{Value, json};

/// 窗口提供者：返回当前生效模型的 context_window（tokens）；None=暂不可知。
pub type WindowProvider = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// 近闸提示线：估算占用达到阈值的 9/10（即窗口的 72%）即引导收尾。
const NEAR_LIMIT_NUM: u64 = 9;
const NEAR_LIMIT_DEN: u64 = 10;

/// 近闸收尾指引文案（context_test 锁定存在性）。
pub const NEAR_LIMIT_HINT: &str =
    "Context budget is nearly exhausted. Wrap up the current task now; avoid large outputs and new tool calls.";

pub fn context_usage_tool(window_of: WindowProvider, chars_per_token: u32) -> Arc<dyn Tool> {
    Arc::new(FunctionTool::new(
        "get_context_remaining",
        "Check the remaining context budget (tokens) for this session. When near_limit=true, wrap up the current task.",
        move |ctx: Arc<dyn ToolContext>, _args: Value| {
            let window_of = Arc::clone(&window_of);
            async move {
                let Some(window) = window_of() else {
                    return Ok(json!({ "available": false }));
                };
                let threshold = (window as f64 * DEFAULT_CONTEXT_WINDOW_FRACTION) as u64;
                let history = ctx
                    .session()
                    .map(|s| s.conversation_history())
                    .unwrap_or_default();
                let estimated = estimate_content_tokens(&history, chars_per_token);
                let remaining = threshold.saturating_sub(estimated);
                let near_limit = estimated * NEAR_LIMIT_DEN >= threshold * NEAR_LIMIT_NUM;
                let hint = near_limit.then_some(NEAR_LIMIT_HINT);
                Ok(json!({
                    "available": true,
                    "estimated_tokens": estimated,
                    "window_tokens": window,
                    "threshold_tokens": threshold,
                    "remaining_tokens": remaining,
                    "near_limit": near_limit,
                    "hint": hint,
                }))
            }
        },
    ))
}
