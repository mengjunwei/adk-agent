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
}

impl FakeCtx {
    fn new() -> Self {
        Self {
            content: Content::new("user"),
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

#[tokio::test]
async fn on_tool_error_backfills_error_payload() {
    let hooks = PlatformHooks::new();
    let out = hooks
        .on_tool_error(
            Arc::new(FakeCtx::new()),
            Arc::new(FakeTool),
            serde_json::json!({"cmd": "ls"}),
            "命令超时".to_string(),
        )
        .await
        .unwrap_or_else(|e| panic!("hook 本身不应失败: {e}"));
    let out =
        out.unwrap_or_else(|| panic!("工具失败必须回填 error JSON 让模型自纠，而非上抛终止 run"));
    assert_eq!(out["error"], "命令超时", "错误消息原样回填：{out}");
}
