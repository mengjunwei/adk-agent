//! 平台兜底钩子（best-practices §2.3，P0）：模型失败体面终答 + 工具失败回填。
//!
//! 内置 LlmAgent 对模型失败/工具失败默认以 Err 终止 run（llm_agent.rs:5324-5333
//! 空轮、4471-4477 超限；recover_model_error 仅按序询问 invocation hooks）——
//! 不注册钩子等于白丢内核唯一恢复点。本模块经 `RunConfig.invocation_hooks`
//! 注入（adk-core callbacks.rs:243 InvocationHooks trait），全租户每次 run 生效：
//! - `on_model_error`：返回体面终答（"answers the turn instead"，callbacks.rs
//!   文档语义）——把硬 Err 变成用户可读的失败说明；重试已由 adk-model client 层
//!   内置（retry.rs 默认开启），到达此钩子的失败是重试耗尽后的最终失败，不在此层重试。
//! - `on_tool_error`：工具失败转 `{"error": ...}` JSON 回填模型自纠，弱工具
//!   （MCP/外部 API）故障不再终止整个 run。
//! - 框架排除项（Guardrail/预算类错误到不了本钩子）由上层另行处理（best-practices §11.4）。
use std::sync::Arc;

use adk_core::{
    AdkError, CallbackContext, Content, InvocationHooks, LlmRequest, LlmResponse, Tool,
};
use serde_json::json;

/// 平台兜底钩子（全租户共享，无状态）。
#[derive(Debug)]
pub struct PlatformHooks;

impl PlatformHooks {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PlatformHooks {
    fn default() -> Self {
        Self::new()
    }
}

/// 三域门控拒绝码（`tool.mcp.denied`/`tool.subagent.denied`/`tool.file_write.denied`）统一
/// 交框架原生拒绝回执：错误已是 `ErrorCategory::Forbidden`（`is_rejection()=true` 且
/// `should_retry=false`），框架 `tool_error_response` 自带完整原因文本，并保留
/// `ToolResultStatus`（is_error=true）与 `error_code`/`error_category` 标注。on_tool_error
/// 回调若返回 `Some(...)`，框架 `llm_agent` 会把 `status` 清为 `None` 丢弃拒绝标注——
/// 故两个回调层都识别并返回 `Ok(None)` 放行原生回执，保证有无本回调时行为完全一致。
fn is_gating_denial(outcome_code: Option<&str>, error_str: &str) -> bool {
    if let Some(code) = outcome_code {
        return tools::gating::is_gating_denied_code(code);
    }
    // 无 tool_outcome（直接单测裸调回调）时按自产拒绝文案特征兜底识别
    error_str.contains("rejected by rule:") || error_str.contains("denied by operator:")
}

/// 审批拒绝错误回调：既有 4 个审批 deny code 维持原白名单透传（`{"error": message, "code": code}`）；
/// 三域门控拒绝码交原生拒绝回执（见 `is_gating_denial`）；其余工具错误返回 `Ok(None)`。
pub fn approval_tool_error_callback() -> adk_core::OnToolErrorCallback {
    Box::new(|ctx, _tool, _args, error_msg| {
        Box::pin(async move {
            let outcome = ctx.tool_outcome();
            let outcome_err = outcome.as_ref().and_then(|o| o.error.as_deref());
            let outcome_code = outcome_err.map(|e| e.code);
            if is_gating_denial(outcome_code, &error_msg) {
                return Ok(None);
            }
            let Some(err) = outcome_err else {
                return Ok(None);
            };
            let code: &str = err.code;
            if !matches!(
                code,
                "tool.shell.denied"
                    | "tool.web_fetch.denied"
                    | "tool.browser_navigate.denied"
                    | "tool.browser_action.denied"
            ) {
                return Ok(None);
            }
            Ok(Some(json!({
                "error": err.message,
                "code": err.code,
            })))
        })
    })
}

/// 兜底终答文案：解释失败 + 给行动指引（hooks_test 锁定关键词）。
pub const MODEL_FALLBACK_TEXT: &str =
    "模型服务暂时无法处理请求，本轮对话已中止。请稍后重试；若持续失败，请检查网络或联系管理员。";

#[async_trait::async_trait]
impl InvocationHooks for PlatformHooks {
    /// 我们确实要在 `on_model_error` 兜底：声明 true 让 agent 保留请求副本
    ///（callbacks.rs handles_model_errors 文档）。
    fn handles_model_errors(&self) -> bool {
        true
    }

    async fn on_model_error(
        &self,
        _ctx: Arc<dyn CallbackContext>,
        _request: LlmRequest,
        error: &AdkError,
    ) -> adk_core::Result<Option<LlmResponse>> {
        tracing::error!(
            error.code = %error.code,
            "模型调用最终失败（重试已耗尽），以兜底终答收尾"
        );
        let response = LlmResponse {
            content: Some(Content::new("model").with_text(MODEL_FALLBACK_TEXT)),
            turn_complete: true,
            ..LlmResponse::default()
        };
        Ok(Some(response))
    }

    async fn on_tool_error(
        &self,
        ctx: Arc<dyn CallbackContext>,
        _tool: Arc<dyn Tool>,
        _args: serde_json::Value,
        error: String,
    ) -> adk_core::Result<Option<serde_json::Value>> {
        // B2 短路修复：PlatformHooks 在 hook_callbacks 链上先于 approval_tool_error_callback
        // 执行（首个 Some 即 break）；三域门控拒绝码必须放行原生拒绝回执，不得覆盖成
        // 无状态标注的通用 error JSON。
        let outcome = ctx.tool_outcome();
        let outcome_code = outcome
            .as_ref()
            .and_then(|o| o.error.as_ref())
            .map(|e| e.code);
        if is_gating_denial(outcome_code, &error) {
            return Ok(None);
        }
        tracing::warn!(error = %error, "工具执行失败，回填 error JSON 供模型自纠");
        Ok(Some(json!({ "error": error })))
    }
}
