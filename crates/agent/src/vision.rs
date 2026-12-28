//! 视觉能力消费面（item 186 期A）：before_model_callback 视觉防线。
//!
//! 入口门（native_kernel::executor::user_content_of）只看本次 run 的附件；本模块
//! 的防线挂每次模型调用前，兜住入口门之后的漏网图（steer 多模态、工具结果注入
//! inline_data、历史重建回灌的旧图）。非视觉模型命中即 Skip 短路模型调用（零
//! provider 流量），以指引文案收口本回合——镜像 adk-vision ImagePrivacyGuardrail
//! 的 before_model_callback 同挂点形态，拒绝语义对齐「保守不可」。
//!
//! 零本地推理约束（owner 2026-12-28）：视觉只走远程 provider（OpenAICompatible
//! data URI / Anthropic base64 图块）；本防线只判「建档是否声明吃图」，严禁引入
//! onnx/ort/sam 等本地推理依赖（C3 远景单列，永不默认混入）。

use adk_core::{Content, LlmRequest, LlmResponse, Part};

/// 防线拒绝文案（与入口门 4301 文案同源语义：指路模型选择器换视觉模型）。
pub const VISION_REJECT_MESSAGE: &str =
    "当前模型不支持图片输入：请在输入框下方模型选择器中换用视觉模型，或移除图片附件后重试";

/// 请求 contents 是否携带图片 InlineData（入口门同口径：mime `image/*` 前缀）。
/// 只认 Contents 里的 `Part::InlineData` 图像——FileData 引用与文本降级附件不经
/// 本判定（provider convert 层自行处理）。
pub fn has_image_parts(request: &LlmRequest) -> bool {
    request.contents.iter().any(|c| {
        c.parts.iter().any(|p| {
            matches!(p, Part::InlineData { mime_type, .. } if mime_type.to_ascii_lowercase().starts_with("image/"))
        })
    })
}

/// 视觉出站防线工厂（item 186 期C1 接口反转）：agent 层只认框架
/// `BeforeModelCallback` 类型，adk-vision `ImagePrivacyGuardrail` 的具体构造在
/// L3 server-core 装配段（feature `vision` + `[vision].enabled`）。None 返回 =
/// 该模型不挂出站防线（如解析失败/本地模型——零本地推理约束下本地模型不产生
/// 出站图）。
pub trait VisionGuardFactory: Send + Sync {
    /// 按模型名与目标主机构造出站防线 callback（每 run 解析后调用一次；实现方
    /// 自行缓存跨 run 的 release 状态，如镜像 EgressGate 的已放行 digest 记录）。
    fn build_guard(
        &self,
        model_key: &str,
        destination_host: &str,
    ) -> Option<adk_core::callbacks::BeforeModelCallback>;
}

/// 视觉防线 callback（非视觉模型每次模型调用前）：
/// ① 工具结果图像静默摘除（item 186 期B B1 互补面）——FunctionResponse 的
///    `inline_data`/`file_data` 从本请求清空（browser_screenshot 等保留工具在
///    非视觉模型下保持纯 JSON 形态；本改动只作用于当次请求，落库原值不动，
///    历史重建逐请求重摘——模型永远不因工具注入图吃 400，防线不误触发整轮 Skip）；
/// ② 剩余图片（user turn 附件/steer 补图/历史回灌旧图 InlineData）→ Skip 短路
///    模型调用（零 provider 流量），以指引文案收口本回合。
pub fn vision_defense_before_model_callback() -> adk_core::callbacks::BeforeModelCallback {
    Box::new(|_ctx, mut request| {
        Box::pin(async move {
            for content in &mut request.contents {
                for part in &mut content.parts {
                    if let Part::FunctionResponse {
                        function_response, ..
                    } = part
                    {
                        function_response.inline_data.clear();
                        function_response.file_data.clear();
                    }
                }
            }
            if !has_image_parts(&request) {
                return Ok(adk_core::callbacks::BeforeModelResult::Continue(request));
            }
            let mut content = Content::new("model");
            content.parts.push(Part::Text {
                text: VISION_REJECT_MESSAGE.into(),
            });
            Ok(adk_core::callbacks::BeforeModelResult::Skip(
                LlmResponse::new(content),
            ))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{CallbackContext, ReadonlyContext};
    use std::sync::Arc;

    /// callback ctx 形参占位（防线不读上下文；框架 trait 最小实现）。
    struct FakeCtx(Content);
    impl ReadonlyContext for FakeCtx {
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
        fn user_content(&self) -> &Content {
            &self.0
        }
    }
    impl CallbackContext for FakeCtx {
        fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
            None
        }
    }

    #[test]
    fn has_image_parts_detects_image_inline_data_only() {
        let mut req = LlmRequest::new("root", Vec::new());
        req.contents
            .push(Content::new("user").with_text("看这张图"));
        assert!(!has_image_parts(&req));
        req.contents[0].parts.push(Part::InlineData {
            mime_type: "image/png".into(),
            data: vec![0x89, 0x50],
            uri: None,
            annotations: None,
        });
        assert!(has_image_parts(&req));
        // 非 image mime（pdf）不触发防线
        let mut pdf_req = LlmRequest::new("root", Vec::new());
        pdf_req
            .contents
            .push(Content::new("user").with_inline_data("application/pdf", vec![0x25, 0x50]));
        assert!(!has_image_parts(&pdf_req));
    }

    #[tokio::test]
    async fn defense_callback_skips_on_image_and_continues_without() {
        let cb = vision_defense_before_model_callback();
        let ctx: Arc<dyn CallbackContext> = Arc::new(FakeCtx(Content::new("user")));
        let mut req = LlmRequest::new("root", Vec::new());
        req.contents.push(Content::new("user").with_text("纯文本"));
        let out = cb(ctx.clone(), req)
            .await
            .unwrap_or_else(|e| panic!("纯文本请求 callback 失败: {e}"));
        assert!(matches!(
            out,
            adk_core::callbacks::BeforeModelResult::Continue(_)
        ));

        let mut img_req = LlmRequest::new("root", Vec::new());
        img_req
            .contents
            .push(Content::new("user").with_text("带图"));
        img_req.contents[0].parts.push(Part::InlineData {
            mime_type: "image/jpeg".into(),
            data: vec![0xFF, 0xD8],
            uri: None,
            annotations: None,
        });
        let out = cb(ctx, img_req)
            .await
            .unwrap_or_else(|e| panic!("带图请求 callback 失败: {e}"));
        let adk_core::callbacks::BeforeModelResult::Skip(resp) = out else {
            panic!("带图请求应 Skip");
        };
        assert!(resp.turn_complete);
        let text = resp
            .content
            .as_ref()
            .map(|c| c.parts.iter().filter_map(Part::text).collect::<String>())
            .unwrap_or_default();
        assert_eq!(text, VISION_REJECT_MESSAGE);
    }

    /// 期B B1 互补面：工具结果注入图在防线被静默摘除（模型保持纯 JSON 工具面，
    /// 不触发 Skip）；用户 turn 的图仍 Skip。
    #[tokio::test]
    async fn defense_strips_tool_result_images_but_skips_user_images() {
        let cb = vision_defense_before_model_callback();
        let ctx: Arc<dyn CallbackContext> = Arc::new(FakeCtx(Content::new("user")));

        // ① 工具结果带图 + 用户纯文本 → 摘除后 Continue，FunctionResponse 清空
        let mut req = LlmRequest::new("root", Vec::new());
        let mut tool_content = Content::new("function");
        tool_content.parts.push(Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::with_inline_data(
                "screenshot",
                serde_json::json!({"mimeType": "image/png", "width": 2}),
                vec![adk_core::InlineDataPart {
                    mime_type: "image/png".into(),
                    data: vec![1, 2, 3],
                    uri: None,
                    annotations: None,
                }],
            ),
            id: Some("c1".into()),
            annotations: None,
        });
        req.contents.push(tool_content);
        req.contents.push(Content::new("user").with_text("纯文本"));
        let out = cb(ctx.clone(), req)
            .await
            .unwrap_or_else(|e| panic!("工具图请求 callback 失败: {e}"));
        let adk_core::callbacks::BeforeModelResult::Continue(clean) = out else {
            panic!("工具结果图应被摘除并 Continue");
        };
        assert!(
            clean
                .contents
                .iter()
                .all(|c| c.parts.iter().all(|p| match p {
                    Part::FunctionResponse {
                        function_response, ..
                    } => {
                        function_response.inline_data.is_empty()
                            && function_response.file_data.is_empty()
                    }
                    _ => true,
                })),
            "FunctionResponse 多模态键已清空"
        );
        // 轻量 JSON response 保留
        assert!(
            clean
                .contents
                .iter()
                .any(|c| c.parts.iter().any(|p| matches!(
                    p,
                    Part::FunctionResponse { function_response, .. }
                        if function_response.response.get("mimeType").is_some()
                ))),
            "工具轻量 JSON 原样保留"
        );

        // ② 工具图 + 用户 turn 图 → 仍 Skip（用户漏网图防线语义不变）
        let mut req2 = LlmRequest::new("root", Vec::new());
        let mut tc = Content::new("function");
        tc.parts.push(Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::with_inline_data(
                "screenshot",
                serde_json::json!({}),
                vec![adk_core::InlineDataPart {
                    mime_type: "image/png".into(),
                    data: vec![1],
                    uri: None,
                    annotations: None,
                }],
            ),
            id: None,
            annotations: None,
        });
        req2.contents.push(tc);
        let mut user_c = Content::new("user").with_text("看图");
        user_c.parts.push(Part::InlineData {
            mime_type: "image/png".into(),
            data: vec![2],
            uri: None,
            annotations: None,
        });
        req2.contents.push(user_c);
        let out = cb(ctx, req2)
            .await
            .unwrap_or_else(|e| panic!("用户图请求 callback 失败: {e}"));
        assert!(
            matches!(out, adk_core::callbacks::BeforeModelResult::Skip(_)),
            "用户 InlineData 仍触发防线 Skip"
        );
    }
}
