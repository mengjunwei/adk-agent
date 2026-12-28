//! screenshot 工具：截屏能力接口反转（L3 desktop 宿主实现）。
//!
//! item 186 期B（三重沉睡唤醒之一：结果形态改造）——模型可见性正法：
//! - 工具返回走框架多模态约定（adk-core `FunctionResponseData::from_tool_result`）：
//!   顶层 `inline_data` 数组由框架摘出注入 FunctionResponse（三 provider convert
//!   原生承载——Anthropic ToolResult Image 块 / OpenAICompatible `with_images`
//!   展开 user image part），模型**直接看到图片**而非 base64 JSON 文本（B4 消除）；
//! - `response` 键承载体积可忽略的轻量 JSON（mime/宽高/字节数）——模型读得懂的
//!   元信息，不再有 base64 正文进上下文（1568 边截图 ≈ 1.5K token 图像 + 数十字
//!   JSON，对比旧形态数十万 token base64 文本）；
//! - base64 视图留给前端工具卡：翻译层（agent::translate）从 FunctionResponse 的
//!   inline_data 回填 `base64` 字段进 SSE/落库副本——模型可见面与 UI 可见面分离
//!   （O6：ToolCard 数据源不变）。
//!
//! 输出治理登记（backlog Q4 确认，维持登记不修）：图像载荷不经 OutputGovernor——
//! governor 的 64KB 上界治理语义是**文本输出**的容量/脱敏防线，二进制图像是该
//! 语义之外的数据通道（截屏 PNG 尺寸由屏幕分辨率与宿主端限幅决定，截断只会产出
//! 不可解码的废图）。治理点在宿主实现限尺寸（xcap 捕获后降采样到
//! [`SCREENSHOT_MAX_SIDE`]）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};
use util::AppResult;

/// 截屏长边上限（与归一化面 `NormalizeConfig.max_image_side` 同口径——Claude
/// 长边 1568 两档的镜像低档；宿主实现捕获后按此降采样，限住 inline_data 与
/// 落库副本的体积放大）。
pub const SCREENSHOT_MAX_SIDE: u32 = 1568;

/// inline_data 注入的字节预算（>此值跳过注入、只回轻量 JSON——防超大屏 PNG
/// 撞 adk-core `MAX_INLINE_DATA_SIZE` 与上下文预算；宿主限幅后正常截图远低于此）。
const INLINE_BUDGET_BYTES: usize = 4 * 1024 * 1024;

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
            "Capture the current screen. The screenshot image is attached to the \
             result (you receive it as an image, not text); the JSON part carries \
             its mimeType/width/height/bytes. Refer to the attached image directly.",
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
                    // 框架多模态约定：response 键 = 模型可见轻量 JSON；inline_data
                    // 键 = 摘出注入的图像（from_tool_result 摘除后模型看不到原始键）。
                    // 超预算走纯 JSON 直返（无多模态键时框架按原样透传——response
                    // 包裹约定只在有 inline_data 时生效），模型拿到元信息与
                    // inlineSkipped 注记，可自行决定重试/报告。
                    let mut response = json!({
                        "mimeType": shot.mime_type,
                        "width": shot.width,
                        "height": shot.height,
                        "bytes": shot.bytes.len(),
                    });
                    if shot.bytes.len() > INLINE_BUDGET_BYTES {
                        response["inlineSkipped"] =
                            json!("screenshot exceeds inline budget; image not attached");
                        return Ok(response);
                    }
                    Ok(json!({
                        "response": response,
                        "inline_data": [{ "mime_type": shot.mime_type, "data": shot.bytes }],
                    }))
                }
            },
        )
        .with_read_only(true)
        .with_concurrency_safe(true)
        .with_effect(ToolEffect::ReadOnly),
    )
}

/// 工具结果图像剥离视图（非视觉模型运行面）：拦掉结果里的 `inline_data` 键——
/// 非视觉模型下浏览器截图/截图类工具保持纯 JSON 形态（期A 的 before_model_callback
/// 防线不会因工具注入图误触发）。`response` 键承载值原样透出。
pub struct StripInlineImages;

/// 结果 JSON → 非视觉模型可见形态：`inline_data`/`file_data` 摘除（response 键
/// 值优先透出）；无多模态键原样返回。
pub fn strip_inline_images(value: &Value) -> Value {
    let Some(obj) = value.as_object() else {
        return value.clone();
    };
    let has_multimodal = obj.contains_key("inline_data") || obj.contains_key("file_data");
    if !has_multimodal {
        return value.clone();
    }
    if let Some(resp) = obj.get("response") {
        return resp.clone();
    }
    let mut clean = obj.clone();
    clean.remove("inline_data");
    clean.remove("file_data");
    Value::Object(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OkCapturer(Vec<u8>);
    #[async_trait::async_trait]
    impl ScreenCapturer for OkCapturer {
        async fn capture(&self) -> AppResult<CaptureOutput> {
            Ok(CaptureOutput {
                mime_type: "image/png".into(),
                bytes: self.0.clone(),
                width: 2,
                height: 2,
            })
        }
    }

    #[tokio::test]
    async fn screenshot_result_follows_multimodal_convention() {
        let tool = screenshot_tool(Arc::new(OkCapturer(vec![1, 2, 3, 4])));
        let out = tool
            .execute(
                Arc::new(NoCtx),
                serde_json::Value::Object(Default::default()),
            )
            .await
            .unwrap_or_else(|e| panic!("execute: {e}"));
        // from_tool_result 口径自证：inline_data 可被框架摘出、response 为轻量 JSON
        let frd = adk_core::FunctionResponseData::from_tool_result("screenshot", out.clone());
        assert_eq!(frd.inline_data.len(), 1, "图像随 inline_data 摘出");
        assert_eq!(frd.inline_data[0].data, vec![1, 2, 3, 4]);
        assert!(
            frd.response.get("base64").is_none(),
            "模型可见面无 base64 文本：{}",
            frd.response
        );
        assert_eq!(frd.response["mimeType"], "image/png");
        // 剥离视图：非视觉模型只见轻量 JSON
        let stripped = strip_inline_images(&out);
        let frd2 = adk_core::FunctionResponseData::from_tool_result("screenshot", stripped);
        assert!(frd2.inline_data.is_empty(), "剥离后无图像");
        assert_eq!(frd2.response["width"], 2);
    }

    #[tokio::test]
    async fn oversized_capture_skips_inline_but_keeps_response() {
        struct BigCapturer;
        #[async_trait::async_trait]
        impl ScreenCapturer for BigCapturer {
            async fn capture(&self) -> AppResult<CaptureOutput> {
                Ok(CaptureOutput {
                    mime_type: "image/png".into(),
                    bytes: vec![0u8; INLINE_BUDGET_BYTES + 1],
                    width: 99,
                    height: 99,
                })
            }
        }
        let tool = screenshot_tool(Arc::new(BigCapturer));
        let out = tool
            .execute(
                Arc::new(NoCtx),
                serde_json::Value::Object(Default::default()),
            )
            .await
            .unwrap_or_else(|e| panic!("execute: {e}"));
        let frd = adk_core::FunctionResponseData::from_tool_result("screenshot", out.clone());
        assert!(frd.inline_data.is_empty(), "超预算不注入");
        assert!(
            frd.response.get("inlineSkipped").is_some(),
            "超预算注记在模型可见面"
        );
    }

    /// callback ctx 形参占位（FunctionTool 执行不读上下文；框架 trait 最小实现）。
    struct NoCtx;
    impl adk_core::ReadonlyContext for NoCtx {
        fn invocation_id(&self) -> &str {
            "t"
        }
        fn agent_name(&self) -> &str {
            "t"
        }
        fn user_id(&self) -> &str {
            "t"
        }
        fn app_name(&self) -> &str {
            "t"
        }
        fn session_id(&self) -> &str {
            "t"
        }
        fn branch(&self) -> &str {
            ""
        }
        fn user_content(&self) -> &adk_core::Content {
            static EMPTY: std::sync::OnceLock<adk_core::Content> = std::sync::OnceLock::new();
            EMPTY.get_or_init(|| adk_core::Content::new("user"))
        }
    }
    impl adk_core::CallbackContext for NoCtx {
        fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
            None
        }
    }
    #[async_trait::async_trait]
    impl adk_core::ToolContext for NoCtx {
        fn function_call_id(&self) -> &str {
            "t-call"
        }
        fn actions(&self) -> adk_core::EventActions {
            adk_core::EventActions::default()
        }
        fn set_actions(&self, _actions: adk_core::EventActions) {}
        async fn search_memory(
            &self,
            _query: &str,
        ) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
            Ok(Vec::new())
        }
    }
}
