//! 会话 thinking 设置 → 运行时模型请求参数接线（④ 断点修复，QA ②-1 实证验收对齐）。
//!
//! 断点实证（修复前，QA 报告 ②-1）：`sessions.settings.thinkingLevel` 只经
//! `session::to_dto` 投影 `effectiveThinkingLevel` 回显；`routes/run.rs` 硬编码
//! `RunInput.thinking = false`，而 `RunInput.thinking` 仅作 durable 元数据存取；
//! `build_agent` 不设 `generate_content_config`，`ProviderFactory` 也不设 effort——
//! `/chat/completions` body 各档位零差异。另外 adk-model 还有两层契约闸：
//! ① `adk_core::Effort` 只有 Low/Medium/High，无 Off；
//! ② `request_reasoning_effort` 仅在 `configured.is_some() || takes_reasoning_effort(model)`
//! 时放行请求级 effort（OpenAI 兼容的 `takes_reasoning_effort` 只认 gpt-oss/o数字/gpt-5+）。
//!
//! 本模块的接线（wire DTO 零改动、PROTOCOL_VERSION 不 bump）：
//! - 生效档位 → [`llm::ThinkingPlan`]（default/off/low/medium/high 映射见类型注释）：
//!   - `Default`：client 不带 effort，请求 `config.effort` 也不写 → 模型默认、body 无参；
//!   - `Off`：OpenAI 走 client `OpenAIReasoningEffort::None` → body `"reasoning_effort":"none"`；
//!     Anthropic 走 `RequestAdapter` 写原生 `thinking:{"type":"disabled"}`；
//!   - `Level`：client 预置默认 effort（打开 `configured.is_some()` 白名单旁路）+
//!     `before_model_callback` 每次请求写 typed `request.config.effort`（typed 优先、
//!     不走 extensions），框架序列化出 body `reasoning_effort`（OpenAI）/ `output_config.effort`（Anthropic）。
//! - 下发链位置（供验收标注）：在 `ProviderFactory::build_with_thinking_plan`（client
//!   构造）与 `LlmAgent` 模型调用前的 `before_model_callback`（请求级 `LlmRequest` 改写），
//!   均位于 adk-model 内部 `request_reasoning_effort` / `request_posture` 白名单闸的**上游**，
//!   而 `configured.is_some()` 预置保证请求到达闸口时放行通过。
//! - `RunInput.thinking` 布尔元数据由 `routes/run.rs` 按会话档位回填（off→false，其余 true）。

/// 显式非默认思考档（与 DTO `effectiveThinkingLevel` 共用 `wire::dto` 解析源）：
/// 仅返回合法显式档位 `off/low/medium/high`；未设置 / `null` / `"default"` / 非法值 → None。
pub fn explicit_thinking_level(settings: Option<&serde_json::Value>) -> Option<String> {
    let s = settings.and_then(wire::dto::explicit_thinking_level_value)?;
    if s == "default" {
        None
    } else {
        Some(s.to_string())
    }
}

/// 会话 settings 展示档（DTO/元数据用）：与 `wire::dto::resolve_thinking_level` 完全同源，
/// 显式合法值（含 `"default"`）优先，缺省/`null`/非法值回 `DEFAULT_THINKING_LEVEL`。
pub fn settings_thinking_level(settings: Option<&serde_json::Value>) -> String {
    settings
        .map(wire::dto::resolve_thinking_level)
        .unwrap_or_else(|| wire::dto::DEFAULT_THINKING_LEVEL.to_string())
}

/// `RunInput.thinking` 布尔元数据口径：`off` 为 false，其余档位为 true。
pub fn thinking_input_flag(level: &str) -> bool {
    !level.trim().eq_ignore_ascii_case("off")
}

/// 会话 settings → 模型请求思考计划（default/off/low/medium/high 真值映射）：
/// - `low`/`medium`/`high` → `Level(Effort::*)`；
/// - `off` → `Off`；
/// - 未设置 / `default` / 非法值（如 QA ④-D4 的 `"turbo"`）→ `Default`（模型默认不带参，
///   不凭空发送无效 effort）。
pub fn thinking_plan_from_settings(settings: Option<&serde_json::Value>) -> llm::ThinkingPlan {
    use adk_core::Effort;
    match explicit_thinking_level(settings).as_deref() {
        None => llm::ThinkingPlan::Default,
        Some("off") => llm::ThinkingPlan::Off,
        Some("low") => llm::ThinkingPlan::Level(Effort::Low),
        Some("medium") => llm::ThinkingPlan::Level(Effort::Medium),
        Some("high") => llm::ThinkingPlan::Level(Effort::High),
        Some(_) => llm::ThinkingPlan::Default,
    }
}

/// 每次模型请求把 typed effort 写入 `request.config.effort`（保留 temperature 等其他项）。
pub fn effort_before_model_callback(
    effort: adk_core::Effort,
) -> adk_core::callbacks::BeforeModelCallback {
    Box::new(move |_ctx, mut request| {
        Box::pin(async move {
            let mut cfg = request.config.clone().unwrap_or_default();
            cfg.effort = Some(effort);
            request.config = Some(cfg);
            Ok(adk_core::callbacks::BeforeModelResult::Continue(request))
        })
    })
}

/// 从业务 `sessions` 表按 (tenant_id, session_id) 读取会话思考计划（经 TenantScope
/// 注入 tenant_id 条件；行缺失/查询失败回 `Default` 模型默认不带参，不阻断 run）。
pub async fn session_thinking_plan_from_db(
    db: &db_core::Database,
    tenant_id: uuid::Uuid,
    session_id: uuid::Uuid,
) -> llm::ThinkingPlan {
    match db
        .tenant_scope(tenant_id)
        .find_by_id::<db_entities::sessions::Entity>(session_id)
        .await
    {
        Ok(Some(row)) => thinking_plan_from_settings(row.settings.as_ref()),
        Ok(None) => llm::ThinkingPlan::Default,
        Err(e) => {
            tracing::debug!(%session_id, error = %e, "读取会话 thinkingLevel 失败，回 Default 不带参");
            llm::ThinkingPlan::Default
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::Effort;

    #[test]
    fn thinking_plan_maps_default_off_levels_and_invalid() {
        assert_eq!(settings_thinking_level(None), "medium");
        assert_eq!(
            thinking_plan_from_settings(None),
            llm::ThinkingPlan::Default
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&serde_json::json!({"thinkingLevel": "default"}))),
            llm::ThinkingPlan::Default
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&serde_json::json!({"thinkingLevel": "off"}))),
            llm::ThinkingPlan::Off
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&serde_json::json!({"thinkingLevel": "low"}))),
            llm::ThinkingPlan::Level(Effort::Low)
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&serde_json::json!({"thinkingLevel": "medium"}))),
            llm::ThinkingPlan::Level(Effort::Medium)
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&serde_json::json!({"thinking_level": "high"}))),
            llm::ThinkingPlan::Level(Effort::High)
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&serde_json::json!({"thinkingLevel": "HIGH"}))),
            llm::ThinkingPlan::Default
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&serde_json::json!({"thinkingLevel": "turbo"}))),
            llm::ThinkingPlan::Default
        );
        assert!(!thinking_input_flag("off"));
        assert!(thinking_input_flag("high"));
        assert_eq!(llm::ThinkingPlan::Off.request_effort(), None);
        assert_eq!(
            llm::ThinkingPlan::Level(Effort::High).request_effort(),
            Some(Effort::High)
        );
    }

    #[test]
    fn resolve_echo_and_runtime_plan_share_source() {
        use llm::ThinkingPlan;
        let cases = [
            ("default", ThinkingPlan::Default),
            ("off", ThinkingPlan::Off),
            ("low", ThinkingPlan::Level(Effort::Low)),
            ("medium", ThinkingPlan::Level(Effort::Medium)),
            ("high", ThinkingPlan::Level(Effort::High)),
        ];
        for (level, plan) in cases {
            for settings in [
                serde_json::json!({"thinkingLevel": level}),
                serde_json::json!({"thinking_level": level}),
            ] {
                assert_eq!(settings_thinking_level(Some(&settings)), level);
                assert_eq!(wire::dto::resolve_thinking_level(&settings), level);
                assert_eq!(thinking_plan_from_settings(Some(&settings)), plan);
            }
        }
        // default 档显式回显 "default" 且计划为 Default
        let explicit_default = serde_json::json!({"thinkingLevel": "default"});
        assert_eq!(settings_thinking_level(Some(&explicit_default)), "default");
        assert_eq!(explicit_thinking_level(Some(&explicit_default)), None);
        assert_eq!(
            thinking_plan_from_settings(Some(&explicit_default)),
            ThinkingPlan::Default
        );

        // camel null 不穿透 snake；非法值回默认
        let null_not_penetrate =
            serde_json::json!({"thinkingLevel": null, "thinking_level": "high"});
        assert_eq!(
            wire::dto::resolve_thinking_level(&null_not_penetrate),
            "medium"
        );
        assert_eq!(
            thinking_plan_from_settings(Some(&null_not_penetrate)),
            ThinkingPlan::Default
        );
        let garbage = serde_json::json!({"thinkingLevel": "garbage_123"});
        assert_eq!(wire::dto::resolve_thinking_level(&garbage), "medium");
        assert_eq!(settings_thinking_level(Some(&garbage)), "medium");
        assert_eq!(
            thinking_plan_from_settings(Some(&garbage)),
            ThinkingPlan::Default
        );
    }
}
