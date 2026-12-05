//! ask_user 决策回路的公共类型：工具经 `ToolContext::set_actions` 挂确认请求
//! （镜像 tool.rs:390-392 `actions()/set_actions()`）。
//!
//! C1 修复（shell Ask 事件流路径）后的共用形态：shell 审批包装与 ask_user 都经
//! [`confirmation_actions`] 从 `ToolConfirmationRequest` 构造确认事件 actions——框架
//! （镜像 llm_agent.rs:3754-3785）看到 `actions.tool_confirmation` 后把调用置 Held、
//! 发确认事件并以挂起结束 run，翻译层据此产生 SSE `approval_requested`。
use adk_core::{EventActions, ToolConfirmationRequest};

/// 从确认请求构造携带 `tool_confirmation` 的 EventActions（ask_user/shell 审批共用）。
pub fn confirmation_actions(request: ToolConfirmationRequest) -> EventActions {
    EventActions {
        tool_confirmation: Some(request),
        ..Default::default()
    }
}

/// 生成携带 `tool_confirmation` 的 EventActions（ask_user 形态便捷封装）。
pub fn ask_user_request(function_call_id: &str, tool: &str, question: &str) -> EventActions {
    confirmation_actions(
        ToolConfirmationRequest::new(tool, serde_json::json!({ "question": question }))
            .with_function_call_id(function_call_id),
    )
}
