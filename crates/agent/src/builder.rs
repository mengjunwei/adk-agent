//! LlmAgent + Runner 装配（唯一入口；模型变化时整套重建）。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::{LlmAgent, LlmAgentBuilder};
use adk_core::callbacks::{BaseEventsSummarizer, EventsCompactionConfig};
use adk_core::{IntraCompactionConfig, Llm, ToolConfirmationDecision};
use adk_runner::{Runner, compaction::CompactionConfig};
use adk_session::SessionService;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::compaction::{build_context, build_events, build_intra};

/// 一次装配所需的全部输入。
///
/// 不实现 Clone：`CompactionConfig.strategy` 为 `Box<dyn CompactionStrategy>`
/// 不可克隆；需要多份时重新构造（见 builder_test 的 make_ctx）。
pub struct AgentBuildContext {
    pub app_name: String,
    pub agent_name: String,
    pub instruction: String,
    pub model: Arc<dyn Llm>,
    pub tools: Arc<dyn adk_core::Toolset>,
    pub max_iterations: u32,
    pub tool_timeout: Duration,
    pub intra: Option<IntraCompactionConfig>,
    pub events_compaction: Option<EventsCompactionConfig>,
    pub context_compaction: Option<CompactionConfig>,
    /// REST approve 回填（function_call_id → 决定），随 run 装入 RunConfig
    pub tool_confirmation_decisions: std::collections::HashMap<String, ToolConfirmationDecision>,
}

impl AgentBuildContext {
    /// 用默认压缩档装配（供 Task 8/9 测试与 serve 复用）。
    pub fn default_parts(
        summarizer: Arc<dyn BaseEventsSummarizer>,
    ) -> (
        Option<IntraCompactionConfig>,
        Option<EventsCompactionConfig>,
        Option<CompactionConfig>,
    ) {
        (
            Some(build_intra(100_000, 10, 4)),
            Some(build_events(20, 5, summarizer)),
            Some(build_context(60_000, 3)),
        )
    }
}

/// 构造 LlmAgent（工具经 Toolset 注入；工具级确认由工具侧 tool_confirmation 触发，
/// agent 级 policy 保持镜像默认 Never，避免与 PerTool 元组变体的语义混淆）。
pub async fn build_agent(ctx: AgentBuildContext) -> AppResult<LlmAgent> {
    // 证据：adk-agent/src/llm_agent.rs:1069-1816（builder 方法名）
    let builder = LlmAgentBuilder::new(ctx.agent_name.clone())
        .model(ctx.model.clone())
        .instruction(ctx.instruction.clone())
        .toolset(ctx.tools.clone())
        .max_iterations(ctx.max_iterations)
        .tool_timeout(ctx.tool_timeout);
    builder
        .build()
        .map_err(|e| AppError::Internal(format!("LlmAgent 构造失败：{} {}", e.code, e.message)))
}

/// 构造 Runner（压缩配置 + 会话服务；approval_store 用 adk 宽接口，L3 直接实现）。
pub async fn build_runner(
    agent: Arc<dyn adk_core::Agent>,
    session_service: Arc<dyn SessionService>,
    ctx: AgentBuildContext,
) -> AppResult<Runner> {
    // 证据：adk-runner/src/builder.rs:60-657（typestate builder）、runner.rs:458-562（RunnerConfig 字段）
    let mut b = Runner::builder()
        .app_name(ctx.app_name.clone())
        .agent(agent)
        .session_service(session_service);
    if let Some(intra) = ctx.intra.clone() {
        b = b.intra_compaction_config(intra);
    }
    if let Some(ec) = ctx.events_compaction.clone() {
        b = b.compaction_config(ec);
    }
    if let Some(cc) = ctx.context_compaction {
        // feature context-compaction 门控（根 Cargo.toml 已启用）
        b = b.context_compaction(cc);
    }
    b.build()
        .map_err(|e| AppError::Internal(format!("Runner 构造失败：{} {}", e.code, e.message)))
}

/// 模型变化判定（runtime 重建触发条件）。
pub fn model_changed(current: Option<Uuid>, resolved: Uuid) -> bool {
    current != Some(resolved)
}
