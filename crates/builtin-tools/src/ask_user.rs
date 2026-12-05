//! ask_user 工具：经 ToolContext::set_actions 挂 tool_confirmation，进入审批回路。
//! 请求体由 tools::ask_user_request 统一构造（Task 4 定稿，避免重复拼装）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};
use tools::ask_user_request;

pub fn ask_user_tool() -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "ask_user",
            "向用户提问并等待确认（触发审批回路）",
            move |ctx: Arc<dyn ToolContext>, args: Value| {
                let ctx = ctx.clone();
                async move {
                    let question = args
                        .get("question")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let actions = ask_user_request(ctx.function_call_id(), "ask_user", question);
                    ctx.set_actions(actions);
                    Ok(json!({ "status": "pending", "question": question }))
                }
            },
        )
        .with_effect(ToolEffect::NonIdempotent),
    )
}
