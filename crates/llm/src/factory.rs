//! ResolvedModel → adk_model provider 构造（唯一接口 adk_core::Llm）。
use std::sync::Arc;
use std::time::Duration;

/// LLM HTTP 显式超时（QA-DEF-P2-13③）：connect/idle 双双小于 goal worker 租约
/// TTL 默认值（30s）——上游无响应在租约过期前以真错误浮出，不被「租约耗尽」
/// 掩盖；流式生成 token 间隙远小于 idle，正常生成不受影响。
const LLM_HTTP_TIMEOUTS: adk_model::HttpTimeouts =
    adk_model::HttpTimeouts::new(Duration::from_secs(10), Duration::from_secs(20));

use adk_core::Llm;
use util::{AppError, AppResult};

use crate::source::{ProviderProtocol, ResolvedModel};

pub struct ProviderFactory;

impl ProviderFactory {
    /// 按协议分派构造 provider；构造失败统一为"模型不可用"语义（4301 由调用方落到信封）。
    /// test-support feature 下优先返回 `test_support::install_default` 注册的全局 mock
    /// （端到端测试无需 seed provider 行；生产构建不含该分支）。
    pub fn build(m: &ResolvedModel) -> AppResult<Arc<dyn Llm>> {
        #[cfg(feature = "test-support")]
        if let Some(mock) = crate::test_support::default_mock() {
            return Ok(mock);
        }
        match m.protocol {
            ProviderProtocol::OpenAiCompatible => {
                // 证据：adk-model/src/openai_compatible.rs:86（new(api_key, model)）、:106（with_base_url）、
                //       :450（OpenAICompatible::new(config) -> Result<Self, AdkError>）、:947（impl Llm）
                let cfg =
                    adk_model::OpenAICompatibleConfig::new(m.api_key.clone(), m.model_key.clone())
                        .with_base_url(m.base_url.clone());
                let client = adk_model::OpenAICompatible::new(cfg)
                    .map_err(map_adk)?
                    // HTTP 显式超时（QA-DEF-P2-13③）：上游无响应必须以真错误浮出，
                    // 不许挂到 goal worker 租约过期（默认 30s）被「租约耗尽」掩盖——
                    // connect 10s / idle 20s 双双小于租约 TTL（glm 流式 token 间隙
                    // 远小于 20s，正常生成不受影响）。
                    .with_timeouts(LLM_HTTP_TIMEOUTS)
                    .map_err(map_adk)?;
                Ok(Arc::new(client))
            }
            ProviderProtocol::Anthropic => {
                // 证据：adk-model/src/anthropic/config.rs:244（new(api_key, model)）、:249（with_max_tokens）、:280（with_base_url）、
                //       adk-model/src/anthropic/client.rs:137（AnthropicClient::new）、:163-165（max_tokens 兜底）、:717（impl Llm）
                let mut cfg = adk_model::anthropic::AnthropicConfig::new(
                    m.api_key.clone(),
                    m.model_key.clone(),
                )
                .with_base_url(m.base_url.clone());
                // 输出预算显式下发（DB 能力面 ResolvedModel.max_output，对齐 codex
                // 的显式 max_output_tokens 请求面）：思考计入同一上限（client.rs:718
                // "thinking included"），框架兜底只认 Claude 目录（catalog.rs:530）——
                // 未识别模型名（glm-* 等第三方）落 4096，思考类模型轻易烧光预算致
                // 正文零输出（finish reason MaxTokens 空响应，真机 01a2535a 实证；
                // soft_finish 收尾轮复用同一 model 同受此兜底累加失败）。缺省 0 保持
                // 框架默认不动。
                if m.max_output > 0 {
                    cfg = cfg.with_max_tokens(m.max_output);
                }
                let client = adk_model::AnthropicClient::new(cfg)
                    .map_err(map_adk)?
                    // HTTP 显式超时（QA-DEF-P2-13③，同 OpenAI 分支：connect 10s /
                    // idle 20s < goal 租约 TTL 30s，上游无响应以真错误浮出）
                    .with_timeouts(LLM_HTTP_TIMEOUTS)
                    .map_err(map_adk)?
                    // 兼容 Bearer 型网关（Claude Code 生态 ANTHROPIC_AUTH_TOKEN 口径、
                    // cc 类代理）：request_adapter 追加 Authorization: Bearer（SDK 的
                    // x-api-key 保留——双发）。QA-DEF-P2-04 真机定案：bigmodel 对两
                    // 头均收（真 key 走 x-api-key 过认证 400-model、Claude Code 走
                    // Bearer 同 key 可用），官方 Anthropic 双头均收——双发对两头-only
                    // 型网关都兼容；key 值两头一致，分池校验型网关任一头读到同 key。
                    .with_request_adapter({
                        let key = m.api_key.clone();
                        std::sync::Arc::new(move |_body, headers| {
                            let value =
                                reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))
                                    .map_err(|e| {
                                        adk_core::AdkError::model(format!("Bearer 头构造失败：{e}"))
                                    })?;
                            headers.insert(reqwest::header::AUTHORIZATION, value);
                            Ok(())
                        })
                    });
                Ok(Arc::new(client))
            }
        }
    }
}

fn map_adk(e: adk_core::AdkError) -> AppError {
    AppError::Validation(format!("provider 构造失败：{} {}", e.code, e.message))
}
