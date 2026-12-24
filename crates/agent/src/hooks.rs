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

/// 审批拒绝错误回调：我方审批包装器的 deny 错误（operator 拒绝原因、规则拒绝原因）
/// 属自产英文文案，经 `on_tool_error` 作为 role:tool 消息体回灌模型（`error` 键保留，
/// SSE `is_error` 判定不变）；其余工具错误返回 `Ok(None)` 走框架默认脱敏回填。
pub fn approval_tool_error_callback() -> adk_core::OnToolErrorCallback {
    Box::new(|ctx, _tool, _args, _error_msg| {
        Box::pin(async move {
            let Some(outcome) = ctx.tool_outcome() else {
                return Ok(None);
            };
            let Some(err) = outcome.error.as_ref() else {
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
        _ctx: Arc<dyn CallbackContext>,
        _tool: Arc<dyn Tool>,
        _args: serde_json::Value,
        error: String,
    ) -> adk_core::Result<Option<serde_json::Value>> {
        tracing::warn!(error = %error, "工具执行失败，回填 error JSON 供模型自纠");
        Ok(Some(json!({ "error": error })))
    }
}
