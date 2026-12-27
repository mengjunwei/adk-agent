//! 平台兜底钩子（best-practices §2.3，P0）：模型失败体面终答 + 工具失败回填。
//!
//! 背景（2026-12-05 拍板）：内置 LlmAgent 对模型失败/工具失败默认硬 Err 终止 run
//! （llm_agent.rs:5324-5333 空轮、5972-5992 recover 仅问 hooks）——不注册钩子等于
//! 白丢内核唯一恢复点。PlatformHooks 经 RunConfig.invocation_hooks 全租户生效。
use std::sync::Arc;

use adk_core::{
    AdkError, Artifacts, CallbackContext, Content, ErrorCategory, ErrorComponent, InvocationHooks,
    LlmRequest, ReadonlyContext, Tool, ToolContext,
};
use agent::PlatformHooks;

#[derive(Debug)]
struct FakeCtx {
    content: Content,
    outcome: Option<adk_core::ToolOutcome>,
}

impl FakeCtx {
    fn new() -> Self {
        Self {
            content: Content::new("user"),
            outcome: None,
        }
    }

    fn with_tool_error(code: &'static str, message: &str) -> Self {
        Self {
            content: Content::new("user"),
            outcome: Some(adk_core::ToolOutcome {
                tool_name: "fake".into(),
                tool_args: serde_json::json!({}),
                success: false,
                duration: std::time::Duration::from_millis(1),
                error_message: Some(message.to_string()),
                error: Some(std::sync::Arc::new(AdkError::new(
                    ErrorComponent::Tool,
                    ErrorCategory::Unavailable,
                    code,
                    message.to_string(),
                ))),
                attempt: 0,
            }),
        }
    }
}

impl ReadonlyContext for FakeCtx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn app_name(&self) -> &str {
        "a"
    }
    fn session_id(&self) -> &str {
        "s"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.content
    }
}

#[async_trait::async_trait]
impl CallbackContext for FakeCtx {
    fn artifacts(&self) -> Option<Arc<dyn Artifacts>> {
        None
    }
    fn tool_outcome(&self) -> Option<adk_core::ToolOutcome> {
        self.outcome.clone()
    }
}

#[derive(Debug)]
struct FakeTool;

#[async_trait::async_trait]
impl Tool for FakeTool {
    fn name(&self) -> &str {
        "fake"
    }
    fn description(&self) -> &str {
        "fake"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn ToolContext>,
        _args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
}

fn sample_error() -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Unavailable,
        "model.unavailable",
        "上游连接失败",
    )
}

#[test]
fn declares_model_error_handling() {
    // handles_model_errors=true 时 agent 会保留请求副本供 on_model_error 使用
    //（callbacks.rs handles_model_errors 文档）；我们确实要兜底，必须声明。
    assert!(PlatformHooks::new().handles_model_errors());
}

#[tokio::test]
async fn on_model_error_answers_turn_gracefully() {
    let hooks = PlatformHooks::new();
    let request = LlmRequest::new("test-model", vec![Content::new("user")]);
    let resp = hooks
        .on_model_error(Arc::new(FakeCtx::new()), request, &sample_error())
        .await
        .unwrap_or_else(|e| panic!("hook 本身不应失败: {e}"));
    let resp =
        resp.unwrap_or_else(|| panic!("模型失败必须给出体面终答，而非硬 Err 丢弃整轮上下文"));
    assert!(resp.turn_complete, "兜底答复必须是终态");
    assert!(!resp.partial, "兜底答复不是流式 partial 帧");
    assert!(
        resp.error_code.is_none(),
        "兜底答复是正常应答帧，不是 provider 错误帧"
    );
    let text = resp
        .content
        .unwrap_or_else(|| panic!("兜底答复必须携带文本"))
        .parts
        .iter()
        .find_map(|p| match p {
            adk_core::Part::Text { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(text.contains("暂时无法"), "文案须解释失败：{text}");
    assert!(text.contains("重试"), "文案须给行动指引：{text}");
}

/// item 110 低项 3（major-1 收敛）：PlatformHooks 对工具错误一律让位
/// （`Ok(None)`）——框架回调链（invocation hooks 先行、首个 Some 即 break）据此
/// 落到 agent 级回调（4 个审批 deny code 回灌 reason+code）或框架默认脱敏回填
/// （其余错误 message 不出）。原始错误 Display 不得经本钩子进模型上下文。
#[tokio::test]
async fn on_tool_error_yields_to_agent_callback_and_framework_sanitized_backfill() {
    let hooks = PlatformHooks::new();
    for error_text in [
        "model.unavailable: 上游连接失败",
        "tool.shell.denied: Shell command denied by operator: no",
        "rejected by rule: mcp:echo:",
    ] {
        let out = hooks
            .on_tool_error(
                Arc::new(FakeCtx::new()),
                Arc::new(FakeTool),
                serde_json::json!({"cmd": "ls"}),
                error_text.to_string(),
            )
            .await
            .unwrap_or_else(|e| panic!("hook 本身不应失败: {e}"));
        assert!(
            out.is_none(),
            "工具错误 {error_text} 必须让位（Ok(None)），不得回灌原文: {out:?}"
        );
    }
}

fn tool_outcome_ctx(code: &'static str, message: &str) -> FakeCtx {
    FakeCtx::with_tool_error(code, message)
}

/// item 110 低项 3：4 个审批 deny code 是审批回调唯一的 `Some` 来源——
/// operator 拒绝 reason 以 `{"error": message, "code": code}` 回灌模型。
#[tokio::test]
async fn approval_callback_backfills_reason_with_code_for_deny_codes() {
    let cb = agent::hooks::approval_tool_error_callback();
    for (code, message) in [
        (
            "tool.shell.denied",
            "Shell command denied by operator: no secrets today",
        ),
        (
            "tool.web_fetch.denied",
            "URL denied by operator: internal host",
        ),
        (
            "tool.browser_navigate.denied",
            "URL denied by operator: keep out",
        ),
        (
            "tool.browser_action.denied",
            "browser_click denied by operator: not this page",
        ),
    ] {
        let ctx = tool_outcome_ctx(code, message);
        let out = cb(
            Arc::new(ctx),
            Arc::new(FakeTool),
            serde_json::json!({}),
            message.to_string(),
        )
        .await
        .unwrap_or_else(|e| panic!("回调本身不应失败: {e}"));
        let out = out.unwrap_or_else(|| {
            panic!("审批 deny code {code} 必须回灌 reason（Some），而非让位脱敏吞掉 reason")
        });
        assert_eq!(
            out["code"], code,
            "回灌必须带 code（机制锁，评审 O1）: {out}"
        );
        assert_eq!(out["error"], message, "operator reason 必须原样回灌: {out}");
    }
}

/// item 110 低项 3：非 deny 错误（含三域门控拒绝码）不回灌原文——
/// 门控码让位原生拒绝回执，其余让位框架默认脱敏回填。
#[tokio::test]
async fn approval_callback_yields_non_deny_and_gating_errors() {
    let cb = agent::hooks::approval_tool_error_callback();
    let cases = [
        // 三域门控拒绝码：交框架原生拒绝回执（Forbidden 拒绝语义 + 状态标注）
        (
            "tool.mcp.denied",
            "Tool 'mcp__srv__echo' rejected by rule: mcp:echo:",
        ),
        // 非 deny 普通工具错误：让位框架默认脱敏回填（message 不出）
        (
            "tool.upstream.unavailable",
            "connect postgres://admin:secret@db.internal/prod failed",
        ),
        // 裸错误文本不含 deny code（outcome 缺失时按文案特征识别门控，均不命中）
        ("model.unavailable", "上游连接失败"),
    ];
    for (code, message) in cases {
        let ctx = tool_outcome_ctx(code, message);
        let out = cb(
            Arc::new(ctx),
            Arc::new(FakeTool),
            serde_json::json!({}),
            format!("{code}: {message}"),
        )
        .await
        .unwrap_or_else(|e| panic!("回调本身不应失败: {e}"));
        assert!(
            out.is_none(),
            "非 deny 错误 {code} 必须让位（Ok(None)），不得回灌原文: {out:?}"
        );
    }
}
