//! screenshot 工具：截屏能力接口反转（L3 desktop 宿主实现）。
//!
//! 输出治理登记（backlog Q4 确认）：base64 图像载荷不经 OutputGovernor——
//! governor 的 64KB 上界治理语义是**文本输出**的容量/脱敏防线，二进制图像的
//! base64 视图是该语义之外的数据通道（截屏 PNG 尺寸由屏幕分辨率决定，截断
//! base64 只会产出不可解码的废图）。维持登记不修；若未来出现超大屏截屏的
//! 内存压力，治理点应在 CaptureOutput.bytes 的源头（宿主实现限尺寸），非此处。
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
