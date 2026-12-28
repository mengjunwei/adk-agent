//! LlmAgent/Runner 装配测试（MockLlm + 内存 SessionService，不触网）。
use std::sync::Arc;
use std::time::Duration;

use adk_core::callbacks::BaseEventsSummarizer;
use adk_core::{Agent, Llm};
use agent::{AgentBuildContext, build_agent, build_runner, identity_of};
use llm::test_support::MockLlm;

struct NoopSummary;

#[async_trait::async_trait]
impl BaseEventsSummarizer for NoopSummary {
    async fn summarize_events(
        &self,
        _events: &[adk_core::Event],
    ) -> adk_core::Result<Option<adk_core::Event>> {
        Ok(None)
    }
}

/// 构造一次装配输入（CompactionConfig 持 Box<dyn> 不可 Clone，故按需重复构造）。
fn make_ctx(llm: Arc<dyn Llm>, summarizer: Arc<dyn BaseEventsSummarizer>) -> AgentBuildContext {
    AgentBuildContext {
        thinking_effort: None,
        vision: true,
        pre_model_guard: None,
        app_name: "tenant".into(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: llm,
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: Duration::from_secs(60),
        intra: Some(agent::compaction::build_intra(10, 3)),
        events_compaction: Some(agent::compaction::build_events(20, 5, summarizer)),
        context_compaction: Some(agent::compaction::build_context(60_000, 3)),
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: None,
        retry_reflect: None,
    }
}

#[test]
fn identity_maps_tenant_owner_session() {
    let t = uuid::Uuid::now_v7();
    let u = uuid::Uuid::now_v7();
    let s = uuid::Uuid::now_v7();
    let id =
        identity_of(t, u, s).unwrap_or_else(|e| panic!("UUID 字符串恒合法，构造不应失败：{e}"));
    assert_eq!(id.app_name.to_string(), t.to_string());
    assert_eq!(id.user_id.to_string(), u.to_string());
    assert_eq!(id.session_id.to_string(), s.to_string());
}

#[tokio::test]
async fn build_agent_and_runner_with_mock_llm() {
    let summarizer: Arc<dyn BaseEventsSummarizer> = Arc::new(NoopSummary);
    let ctx = make_ctx(
        Arc::new(MockLlm::new("mock", vec![])),
        Arc::clone(&summarizer),
    );
    let agent = match build_agent(ctx).await {
        Ok(a) => a,
        Err(e) => panic!("build_agent 失败：{e}"),
    };
    assert_eq!(agent.name(), "root", "LlmAgent 名字取自 agent_name");
    let sessions = adk_session::InMemorySessionService::default();
    let ctx2 = make_ctx(Arc::new(MockLlm::new("mock", vec![])), summarizer);
    let runner = match build_runner(Arc::new(agent), Arc::new(sessions), ctx2).await {
        Ok(r) => r,
        Err(e) => panic!("build_runner 失败：{e}"),
    };
    assert_eq!(
        runner.app_name(),
        "tenant",
        "Runner 装配成功并持有 app_name"
    );
    let _ = runner.session_service();
}
