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

/// effort 姿态（评审 ③b 返工面）：`adk-model` 两侧 effort 闸的上游统一判定口径。
///
/// `adk-core::Effort` 只有 Low/Medium/High，请求级 typed effort 是否真正落到 HTTP body
/// 由各 provider 的闸决定（Anthropic `anthropic/client.rs:188 request_posture` 的
/// `EffortControl`、OpenAI 兼容 `openai/config.rs:105 request_reasoning_effort` 的
/// `takes_reasoning_effort`）；本枚举在**上游**统一分类，好在最终序列化前剥除不该下发的
/// effort/thinking 参数，避免预置 client effort 被 `Unsupported` 分支的 `return configured`
/// 原样带出（返工前的真实回归：`claude-sonnet-4-5-*`/`claude-3-5-*` 带出 `output_config.effort`）。
///
/// 分类口径必须分清两类（PM/QA 反复强调）：
/// - **Unknown = 目录未收录**（非 `claude-` 系列，或 `claude-` 后家族/版本号无法解析）：
///   保持可下发——glm-* 等第三方型号靠 client 预置 `configured` effort 打开闸；
/// - **Unsupported = 目录明确不支持 effort**（`claude-3-x`、`claude-sonnet-4-5-*` 等）：
///   一律不下发 `output_config.effort`/`reasoning_effort`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortPosture {
    /// Claude 4.6+ / Fable / Mythos：`output_config.effort` + adaptive thinking。
    Adaptive,
    /// Claude Opus 4.5：只发 `output_config.effort`，不开 thinking。
    EffortOnly,
    /// 目录未收录（模型名不含 `claude-`，或 `claude-` 后家族/版本号解析不了）。
    Unknown,
    /// 目录明确不支持 effort（`claude-3-x`、`claude-sonnet-4-5-*` 等）。
    Unsupported,
}

/// 模型名 → effort 姿态（镜像 `adk-model/src/anthropic/client.rs` `effort_control` 的
/// 逐字规则，独立实现以便两协议共用；附单测锁住与框架同判）。
pub fn effort_posture(model_key: &str) -> EffortPosture {
    let Some(start) = model_key.find("claude-") else {
        // 非 Claude 系列（glm-*、gpt-*、deepseek-* …）＝ 目录未收录。
        return EffortPosture::Unknown;
    };
    let Some((family, version)) = model_key[start + "claude-".len()..].split_once('-') else {
        return EffortPosture::Unknown;
    };
    if matches!(family, "fable" | "mythos") {
        return EffortPosture::Adaptive;
    }
    if !matches!(family, "opus" | "sonnet" | "haiku") {
        // `claude-3-5-sonnet-…` 的 family 是 "3"（版本首位前缀）→ 目录明确不支持。
        return EffortPosture::Unsupported;
    }
    let mut numbers = version.split(['-', '@', '.', ':']);
    let Some(Ok(major)) = numbers.next().map(str::parse::<u32>) else {
        return EffortPosture::Unknown;
    };
    // 日期快照（`-20250929`）不是小版本号（长度 > 2 会被过滤）。
    let minor = numbers
        .next()
        .filter(|part| part.len() <= 2)
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    match (family, (major, minor)) {
        (_, version) if version >= (4, 6) => EffortPosture::Adaptive,
        ("opus", (4, 5)) => EffortPosture::EffortOnly,
        // `claude-sonnet-4-5-20250929` = (4,5) 且非 opus → 目录明确不支持 effort。
        _ => EffortPosture::Unsupported,
    }
}

/// 该型号能否接收 effort/thinking 控制参数（item 110 低项 2：thinking 能力三态化，
/// 缺键 `Unknown` 保守不可下发——与显式 `Disabled` 行为一致但解析面显式记录）：
/// - `capabilities.thinking == Disabled/Unknown`（显式非思考型号 / 建档缺键）→ false；
/// - effort 姿态为 `Unsupported`（目录明确不支持）→ false；
/// - 其余（`Enabled` × `Adaptive`/`EffortOnly`/`Unknown`，含 glm-4.6 目录外 Unknown）→ true。
pub fn model_takes_effort(
    model_key: &str,
    thinking_capability: crate::source::ThinkingCapability,
) -> bool {
    thinking_capability.conservative_bool()
        && effort_posture(model_key) != EffortPosture::Unsupported
}

/// 不支持 effort/thinking 的型号在最终序列化前剥除的 body 键（评审处方
/// 「在 RequestAdapter 内对非支持型号删除参数」）——防御纵深：即使请求级
/// `config.effort` 被 `before_model_callback` 写上、或框架 `request_posture`/
/// `request_reasoning_effort` 因目录/白名单放行，body 里也绝不出现这些参数。
fn strip_unsupported_effort_fields(body: &mut serde_json::Value) {
    if let Some(map) = body.as_object_mut() {
        map.remove("output_config");
        map.remove("reasoning_effort");
        map.remove("thinking");
        map.remove("thinking_config");
        map.remove("reasoning");
    }
}

pub struct ProviderFactory;

impl ProviderFactory {
    /// 按协议分派构造 provider；构造失败统一为"模型不可用"语义（4301 由调用方落到信封）。
    /// test-support feature 下优先返回 `test_support::install_default` 注册的全局 mock
    /// （端到端测试无需 seed provider 行；生产构建不含该分支）。
    pub fn build(m: &ResolvedModel) -> AppResult<Arc<dyn Llm>> {
        Self::build_with_thinking_plan(m, crate::ThinkingPlan::Default)
    }

    /// 带会话思考计划构造 provider（④ 接通 + 评审 ③b 返工面，语义见 [`crate::ThinkingPlan`]）：
    /// - 型号不支持 effort/thinking（`capabilities.thinking` 显式 false 或缺键
    ///   Unknown 保守，或 effort 姿态 `Unsupported`）时**计划整体降级为 `Default`**：不预置
    ///   client effort、不发 thinking 控制参数，且 RequestAdapter 在最终序列化前剥除
    ///   残余 effort 键（`Default` 档本就干净不带参，保持不变）。
    /// - OpenAICompatible：`Default` client 不带 effort；`Off` client 带
    ///   `OpenAIReasoningEffort::None`（请求级 effort 不写 → 落 body `reasoning_effort:"none"`）；
    ///   `Level(e)` client 带默认 effort 使 `request_reasoning_effort` 的 `configured.is_some()`
    ///   闸放行任意目录外 model_key（含 glm 等），请求级 typed effort 覆盖下发。
    /// - Anthropic：`Level(e)` 仅对 **Unknown（目录未收录）** 型号预置 `with_effort`
    ///   打开 `request_posture` 的 `configured` 闸——`Adaptive`/`EffortOnly` 靠请求级
    ///   typed effort 即可下发（评审处方：这两类无需 client 预置）；`Off` 在 RequestAdapter
    ///   内写 `thinking: {"type":"disabled"}`（adk-anthropic 原生 `ThinkingConfig::Disabled`
    ///   反序列化校验后原样下发）；`Default` 不加任何参数。
    pub fn build_with_thinking_plan(
        m: &ResolvedModel,
        plan: crate::ThinkingPlan,
    ) -> AppResult<Arc<dyn Llm>> {
        #[cfg(feature = "test-support")]
        if let Some(mock) = crate::test_support::default_mock() {
            return Ok(mock);
        }
        let takes_effort = model_takes_effort(&m.model_key, m.thinking);
        // 型号不支持 effort/thinking → 计划降级 Default（Default 档对所有型号均不带参）
        let plan = if takes_effort {
            plan
        } else {
            crate::ThinkingPlan::Default
        };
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
                    .map_err(map_adk)?
                    // 剥除不支持 effort/thinking 型号上的残余参数（评审 ③b 防御纵深：
                    // 目录白名单放行的 gpt-5 类 + capabilities.thinking=false 也绝不下发）
                    .with_request_adapter({
                        let strip = !takes_effort;
                        std::sync::Arc::new(move |body: &mut serde_json::Value, _headers| {
                            if strip {
                                strip_unsupported_effort_fields(body);
                            }
                            Ok(())
                        })
                    });
                Ok(Arc::new(client))
            }
            ProviderProtocol::Anthropic => {
                let mut cfg = adk_model::anthropic::AnthropicConfig::new(
                    m.api_key.clone(),
                    m.model_key.clone(),
                )
                .with_base_url(m.base_url.clone());
                // 仅 Unknown（目录未收录）需要 client 预置 effort 打开 request_posture 的
                // configured 闸；Adaptive/EffortOnly 请求级 typed effort 即可下发——不预置，
                // 否则预置值会被 `Unsupported` 分支的 `return configured` 原样带出（返工根因）。
                if let crate::ThinkingPlan::Level(eff) = plan
                    && effort_posture(&m.model_key) == EffortPosture::Unknown
                {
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
                    // 单一 RequestAdapter 三职：off 时写入 adk 原生 thinking disabled 块；
                    // 不支持 effort/thinking 的型号剥除残余 effort/thinking 键；兼容
                    // Bearer 型网关追加 Authorization: Bearer（x-api-key 双发保留）。
                    .with_request_adapter({
                        let key = m.api_key.clone();
                        let strip = !takes_effort;
                        std::sync::Arc::new(move |body: &mut serde_json::Value, headers| {
                            if strip {
                                strip_unsupported_effort_fields(body);
                            } else if disable_thinking {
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

#[cfg(test)]
mod tests {
    use super::{
        EffortPosture, effort_posture, model_takes_effort, strip_unsupported_effort_fields,
    };

    #[test]
    fn effort_posture_mirrors_adk_model_catalog_rules() {
        // 与 adk-model `effort_control` 同判的代表型号（评审实证型号在列）
        assert_eq!(
            effort_posture("claude-sonnet-4-5-20250929"),
            EffortPosture::Unsupported
        );
        assert_eq!(
            effort_posture("claude-3-5-sonnet-20241022"),
            EffortPosture::Unsupported
        );
        assert_eq!(effort_posture("claude-sonnet-4-6"), EffortPosture::Adaptive);
        assert_eq!(effort_posture("claude-opus-4-5"), EffortPosture::EffortOnly);
        assert_eq!(effort_posture("claude-fable-5-2"), EffortPosture::Adaptive);
        // 目录未收录：非 claude 系列保持可下发
        assert_eq!(effort_posture("glm-4.6"), EffortPosture::Unknown);
        assert_eq!(effort_posture("gpt-4o"), EffortPosture::Unknown);
        assert_eq!(effort_posture("gpt-5-mock-qa234"), EffortPosture::Unknown);
    }

    #[test]
    fn model_takes_effort_gates_on_capability_and_posture() {
        use crate::source::ThinkingCapability;
        // 三态：缺键 Unknown 保守不可下发（与 Disabled 同判，解析面另有 warn 显式记录）
        assert!(!model_takes_effort("glm-4.6", ThinkingCapability::Unknown));
        // 显式 Disabled（非思考型号如 gpt-4o）→ 不下发
        assert!(!model_takes_effort("gpt-4o", ThinkingCapability::Disabled));
        // 显式 Enabled
        // - 目录明确不支持（Unsupported）→ 不下发，即使 capabilities.thinking=true
        assert!(!model_takes_effort(
            "claude-sonnet-4-5-20250929",
            ThinkingCapability::Enabled
        ));
        assert!(!model_takes_effort(
            "claude-3-5-sonnet-20241022",
            ThinkingCapability::Enabled
        ));
        // - 支持面：Adaptive/EffortOnly/Unknown + thinking 能力 Enabled
        assert!(model_takes_effort(
            "claude-sonnet-4-6",
            ThinkingCapability::Enabled
        ));
        assert!(model_takes_effort(
            "claude-opus-4-5",
            ThinkingCapability::Enabled
        ));
        assert!(model_takes_effort("glm-4.6", ThinkingCapability::Enabled));
        assert!(model_takes_effort(
            "gpt-5-mock-qa234",
            ThinkingCapability::Enabled
        ));
    }

    #[test]
    fn thinking_capability_three_states_from_caps_json() {
        // item 110 低项 2 三态读源：显式 true/false 各归其位，缺键（含 caps 整体
        // 缺失/JSON null/键值非布尔）一律 Unknown——不再静默折叠为 false
        use crate::source::ThinkingCapability;
        assert_eq!(
            ThinkingCapability::from_caps_json(Some(&serde_json::json!({"thinking": true}))),
            ThinkingCapability::Enabled
        );
        assert_eq!(
            ThinkingCapability::from_caps_json(Some(&serde_json::json!({"thinking": false}))),
            ThinkingCapability::Disabled
        );
        // 缺键面：无 capabilities 列 / 空对象 / thinking 键缺席 / 值非布尔
        assert_eq!(
            ThinkingCapability::from_caps_json(None),
            ThinkingCapability::Unknown
        );
        assert_eq!(
            ThinkingCapability::from_caps_json(Some(&serde_json::json!({}))),
            ThinkingCapability::Unknown
        );
        assert_eq!(
            ThinkingCapability::from_caps_json(Some(
                &serde_json::json!({"context_window": 128_000})
            )),
            ThinkingCapability::Unknown
        );
        assert_eq!(
            ThinkingCapability::from_caps_json(Some(&serde_json::json!({"thinking": "yes"}))),
            ThinkingCapability::Unknown
        );
    }

    #[test]
    fn strip_removes_all_effort_and_thinking_keys() {
        let mut body = serde_json::json!({
            "model": "m",
            "messages": [],
            "reasoning_effort": "medium",
            "thinking": {"type": "adaptive"},
            "thinking_config": {"type": "enabled"},
            "reasoning": {"effort": "high"},
            "output_config": {"effort": "medium"},
        });
        strip_unsupported_effort_fields(&mut body);
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("thinking").is_none());
        assert!(body.get("thinking_config").is_none());
        assert!(body.get("reasoning").is_none());
        assert!(body.get("output_config").is_none());
        assert_eq!(body["model"], serde_json::json!("m"), "其他字段不受影响");
    }
}
