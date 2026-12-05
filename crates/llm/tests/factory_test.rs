use llm::{ProviderFactory, ProviderProtocol, ResolvedModel, adk_error_envelope};
use uuid::Uuid;

fn model(p: ProviderProtocol) -> ResolvedModel {
    ResolvedModel {
        model_id: Uuid::new_v4(),
        model_key: "gpt-test".into(),
        protocol: p,
        base_url: "https://example.invalid/v1".into(),
        api_key: "sk-test".into(),
        context_window: 128_000,
        thinking: false,
        vision: false,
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
