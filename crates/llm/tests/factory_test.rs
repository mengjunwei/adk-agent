use llm::{
    ProviderFactory, ProviderProtocol, ResolvedModel, ThinkingCapability, VisionCapability,
    adk_error_envelope,
};
use uuid::Uuid;

fn model(p: ProviderProtocol) -> ResolvedModel {
    ResolvedModel {
        model_id: Uuid::new_v4(),
        model_key: "gpt-test".into(),
        protocol: p,
        base_url: "https://example.invalid/v1".into(),
        api_key: "sk-test".into(),
        context_window: 128_000,
        thinking: ThinkingCapability::Disabled,
        vision: VisionCapability::Disabled,
        max_output: 8192,
    }
}

/// 测试兜底 provider（避免 unwrap/expect 触发 clippy deny）。
fn noop() -> std::sync::Arc<dyn adk_core::Llm> {
    struct Noop;
    #[async_trait::async_trait]
    impl adk_core::Llm for Noop {
        fn name(&self) -> &str {
            "noop"
        }
        async fn generate_content(
            &self,
            _req: adk_core::LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            Ok(Box::pin(futures::stream::empty()))
        }
    }
    std::sync::Arc::new(Noop)
}

#[test]
fn factory_builds_provider_for_both_protocols() {
    // 不联网：仅验证构造成功且 name() 返回 model_key
    let oai = ProviderFactory::build(&model(ProviderProtocol::OpenAiCompatible))
        .unwrap_or_else(|_| noop());
    assert_eq!(oai.name(), "gpt-test");
    let ant =
        ProviderFactory::build(&model(ProviderProtocol::Anthropic)).unwrap_or_else(|_| noop());
    assert_eq!(ant.name(), "gpt-test");
}

#[test]
fn llm_upstream_maps_to_6002() {
    let adk_err = adk_core::AdkError::new(
        adk_core::ErrorComponent::Model,
        adk_core::ErrorCategory::Unavailable,
        "model.openai.rate_limited",
        "429 too many requests",
    );
    let env = adk_error_envelope(&adk_err, "trace-1");
    assert_eq!(env.code, util::ErrorCode::LLM_UPSTREAM);
    assert_eq!(env.trace_id, "trace-1");
    assert!(!env.message.is_empty());
}

/// test_support 随 feature 编译（不带 feature 的 `cargo test -p llm` 同样绿）。
#[cfg(feature = "test-support")]
#[test]
fn mock_llm_replays_and_records() {
    use adk_core::{Content, Llm, LlmResponse};
    let mut resp = LlmResponse::new(Content::new("model").with_text("你好"));
    resp.usage_metadata = Some(adk_core::UsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 2,
        total_token_count: 12,
        ..Default::default()
    });
    let mock = llm::test_support::MockLlm::new("mock", vec![vec![resp]]);
    let req = adk_core::LlmRequest::new("mock", vec![Content::new("user").with_text("hi")]);
    let mut got = 0usize;
    let mut stream = futures::executor::block_on(mock.generate_content(req, true))
        .unwrap_or_else(|_| Box::pin(futures::stream::empty()));
    while let Some(item) = futures::executor::block_on(futures::StreamExt::next(&mut stream)) {
        if item.is_ok() {
            got += 1;
        }
    }
    assert_eq!(got, 1, "脚本回放 1 条响应");
    assert_eq!(mock.recorded().len(), 1, "录制到 1 条请求");
}

/// 上游默认重试守卫（P1-3 确认项，2026-12-06）：adk-model 3.0.0 的 client 层
/// 重试默认开启（retry.rs:22-33），factory 未调任何 retry setter 即受益。
/// adk-model 升级若改默认（如 3→5），此测试先红提示人工确认——有意的升级信号。
#[test]
fn anthropic_default_retry_config_guard() {
    let client = adk_model::AnthropicClient::new(adk_model::anthropic::AnthropicConfig::new(
        "test-key",
        "claude-test",
    ))
    .unwrap_or_else(|e| panic!("构造不应失败: {e}"));
    let rc = client.retry_config();
    assert!(rc.enabled, "模型调用重试必须默认开启（零改动即生效的前提）");
    assert_eq!(rc.max_retries, 3);
    assert_eq!(rc.initial_delay, std::time::Duration::from_millis(250));
}

#[test]
fn openai_compatible_default_retry_config_guard() {
    let client = adk_model::OpenAICompatible::new(adk_model::OpenAICompatibleConfig::new(
        "test-key", "gpt-test",
    ))
    .unwrap_or_else(|e| panic!("构造不应失败: {e}"));
    let rc = client.retry_config();
    assert!(rc.enabled);
    assert_eq!(rc.max_retries, 3);
}
