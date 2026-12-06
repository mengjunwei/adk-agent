//! screenshot 工具：截屏能力接口反转（L3 desktop 宿主实现）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};
use util::AppResult;

#[derive(Debug, Clone)]
pub struct CaptureOutput {
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[async_trait::async_trait]
pub trait ScreenCapturer: Send + Sync {
    async fn capture(&self) -> AppResult<CaptureOutput>;
}

pub fn screenshot_tool(capturer: Arc<dyn ScreenCapturer>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "screenshot",
            "Capture the current screen (returns a base64 PNG).",
            move |_ctx: Arc<dyn ToolContext>, _args: Value| {
                let capturer = capturer.clone();
                async move {
                    let shot = capturer.capture().await.map_err(|e| {
                        adk_core::AdkError::new(
                            adk_core::ErrorComponent::Tool,
                            adk_core::ErrorCategory::Unavailable,
                            "tool.screenshot.failed",
                            e.to_string(),
                        )
                    })?;
                    Ok(json!({
                        "mimeType": shot.mime_type,
                        "width": shot.width,
                        "height": shot.height,
                        "base64": base64_of(&shot.bytes),
                    }))
                }
            },
        )
        .with_read_only(true)
        .with_concurrency_safe(true)
        .with_effect(ToolEffect::ReadOnly),
    )
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
