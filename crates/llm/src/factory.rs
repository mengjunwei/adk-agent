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
        Self::build_with_thinking_plan(m, crate::ThinkingPlan::Default)
    }

    /// 带会话思考计划构造 provider（④ 接通，语义见 [`crate::ThinkingPlan`]）：
    /// - OpenAICompatible：`Default` client 不带 effort；`Off` client 带
    ///   `OpenAIReasoningEffort::None`（请求级 effort 不写 → 落 body `reasoning_effort:"none"`）；
    ///   `Level(e)` client 带默认 effort 使 `request_reasoning_effort` 的 `configured.is_some()`
    ///   闸放行任意 model_key（含白名单外的 glm 等型号），请求级 typed effort 覆盖下发。
    /// - Anthropic：`Level(e)` client 预置 `with_effort`（同样开 `EffortControl::Unknown` 闸）；
    ///   `Off` 在 RequestAdapter 内写 `thinking: {"type":"disabled"}`（adk-anthropic 原生
    ///   `ThinkingConfig::Disabled` 反序列化校验后原样下发）；`Default` 不加任何参数。
    pub fn build_with_thinking_plan(
        m: &ResolvedModel,
        plan: crate::ThinkingPlan,
    ) -> AppResult<Arc<dyn Llm>> {
        #[cfg(feature = "test-support")]
        if let Some(mock) = crate::test_support::default_mock() {
            return Ok(mock);
        }
        match m.protocol {
            ProviderProtocol::OpenAiCompatible => {
                let cfg =
                    adk_model::OpenAICompatibleConfig::new(m.api_key.clone(), m.model_key.clone())
                        .with_base_url(m.base_url.clone());
                let built = match plan {
                    crate::ThinkingPlan::Default => adk_model::OpenAICompatible::new(cfg),
                    crate::ThinkingPlan::Off => {
                        adk_model::OpenAICompatible::new_with_reasoning_effort(
                            cfg,
                            Some(adk_model::openai::OpenAIReasoningEffort::None),
                        )
                    }
                    crate::ThinkingPlan::Level(eff) => {
                        adk_model::OpenAICompatible::new_with_reasoning_effort(
                            cfg,
                            Some(adk_model::openai::OpenAIReasoningEffort::from(eff)),
                        )
                    }
                };
                let client = built
                    .map_err(map_adk)?
                    // HTTP 显式超时（QA-DEF-P2-13③）：上游无响应以真错误浮出（connect 10s /
                    // idle 20s < goal 租约 TTL 30s）。
                    .with_timeouts(LLM_HTTP_TIMEOUTS)
                    .map_err(map_adk)?;
                Ok(Arc::new(client))
            }
            ProviderProtocol::Anthropic => {
                let mut cfg = adk_model::anthropic::AnthropicConfig::new(
                    m.api_key.clone(),
                    m.model_key.clone(),
                )
                .with_base_url(m.base_url.clone());
                if let crate::ThinkingPlan::Level(eff) = plan {
                    cfg = cfg.with_effort(adk_model::anthropic::Effort::from(eff));
                }
                // 输出预算显式下发（DB 能力面 ResolvedModel.max_output）：思考计入同一上限，
                // 框架兜底只认 Claude 目录——未识别模型名落 4096 思考类模型易烧光预算。
                if m.max_output > 0 {
                    cfg = cfg.with_max_tokens(m.max_output);
                }
                let disable_thinking = matches!(plan, crate::ThinkingPlan::Off);
                let client = adk_model::AnthropicClient::new(cfg)
                    .map_err(map_adk)?
                    .with_timeouts(LLM_HTTP_TIMEOUTS)
                    .map_err(map_adk)?
                    // 单一 RequestAdapter 双职：off 时写入 adk 原生 thinking disabled 块；
                    // 兼容 Bearer 型网关追加 Authorization: Bearer（x-api-key 双发保留）。
                    .with_request_adapter({
                        let key = m.api_key.clone();
                        std::sync::Arc::new(move |body, headers| {
                            if disable_thinking {
                                body["thinking"] = serde_json::json!({"type": "disabled"});
                            }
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
