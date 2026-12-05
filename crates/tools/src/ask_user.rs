//! ask_user 决策回路的公共类型：工具经 `ToolContext::set_actions` 挂确认请求
//! （镜像 tool.rs:390-392 `actions()/set_actions()`）。
use adk_core::{EventActions, ToolConfirmationRequest};

/// 生成携带 `tool_confirmation` 的 EventActions（ask_user/shell 审批共用）。
pub fn ask_user_request(function_call_id: &str, tool: &str, question: &str) -> EventActions {
    EventActions {
        tool_confirmation: Some(
            ToolConfirmationRequest::new(tool, serde_json::json!({ "question": question }))
                .with_function_call_id(function_call_id),
        ),
        ..Default::default()
    }
}
