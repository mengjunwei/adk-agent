//! 平台兜底钩子（best-practices §2.3，P0）：模型失败体面终答 + 工具失败回填。
//!
//! 内置 LlmAgent 对模型失败/工具失败默认以 Err 终止 run（llm_agent.rs:5324-5333
//! 空轮、4471-4477 超限；recover_model_error 仅按序询问 invocation hooks）——
//! 不注册钩子等于白丢内核唯一恢复点。本模块经 `RunConfig.invocation_hooks`
//! 注入（adk-core callbacks.rs:243 InvocationHooks trait），全租户每次 run 生效：
//! - `on_model_error`：返回体面终答（"answers the turn instead"，callbacks.rs
//!   文档语义）——把硬 Err 变成用户可读的失败说明；重试已由 adk-model client 层
//!   内置（retry.rs 默认开启），到达此钩子的失败是重试耗尽后的最终失败，不在此层重试。
//! - `on_tool_error`：**不覆盖**（trait 默认返回 `Ok(None)` 让位，item 110 低项 3
//!   major-1 收敛）——框架回调链为 invocation hooks 先行、agent 级回调随后、
//!   首个 `Some` 即 break（llm_agent.rs:4068-4077），让位后分派如下：
//!   ① 4 个审批 deny code（`tool.shell/web_fetch/browser_navigate/browser_action.denied`）
//!   由 agent 级 [`approval_tool_error_callback`] 回灌 reason+code；
//!   ② 三域门控拒绝码交框架原生拒绝回执（Forbidden 拒绝语义，原生
//!   `tool_error_response` 自带截断 reason 且保留 `ToolResultStatus`/错误标注）；
//!   ③ 其余工具错误（MCP/内部/上游）走框架默认脱敏回填（非拒绝类只带
//!   component.category+code，message 不出）——不再把原始 `AdkError` Display
//!   回灌模型上下文。
//! - 框架排除项（Guardrail/预算类错误到不了本钩子）由上层另行处理（best-practices §11.4）。
use std::sync::Arc;

use adk_core::{AdkError, CallbackContext, Content, InvocationHooks, LlmRequest, LlmResponse};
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

/// 审批拒绝错误回调（agent 级 `LlmAgentBuilder::on_tool_error` 注册，attended/goal
/// 两条生产装配路径均在）：major-1 收敛后**唯一**的 `Some` 来源——仅 4 个审批 deny
/// code（`tool.shell.denied`/`tool.web_fetch.denied`/`tool.browser_navigate.denied`/
/// `tool.browser_action.denied`）回灌 `{"error": message, "code": code}`（operator
/// 拒绝 reason 必达模型；此类错误为 `ErrorCategory::Unavailable` 非拒绝类，若让位
/// 给框架默认回填 message 会被脱敏吞掉，故必须由本回调显式回灌）。
/// 三域门控拒绝码交原生拒绝回执（见 `is_gating_denial`）；其余工具错误返回
/// `Ok(None)` 让位框架默认脱敏回填——不再经任何回调层回灌错误原文。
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

    // on_tool_error 不覆盖（trait 默认 Ok(None)）：major-1 收敛——历史上本钩子对
    // 全部工具错误无条件回灌原始 AdkError Display（`component.category: message`）
    // 且先于 agent 级回调 break 链，把 MCP/内部/上游错误原文送进模型上下文，并使
    // approval_tool_error_callback 成死代码。让位后分派见模块文档；服务端工具错误
    // 观测由框架 tool_error warn 日志（code/category/message）承载，不在此层重复。
}
