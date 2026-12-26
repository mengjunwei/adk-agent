//! agent crate 服务面残留模块（P4 后）：legacy attended 执行面（`AgentService` 的
//! run/steer/cancel/resume_run/guard 续租/心跳 watcher 与 `EventSink`、`SessionTable`
//! 运行时表）已随 P4 整体退役（git 历史可溯），attended 执行唯一链路是
//! `native_kernel`。本文件仅保留一个跨消费面的共享件：
//! [`push_subagent_toolsets`]——子代理四工具的 runtime_toolsets 注入
//! （native executor 与 server-core 装配/测试同源调用）；
//! `AgentDeps::transcript_append` 已随 AgentDeps 移至 `deps.rs`。
use std::sync::Arc;

/// 子代理四工具注入（subagent P3 Task 4）：框架 `SubagentTools::new(host).tools()`
/// 四工具（start_subagent/subagent_status/message_subagent/cancel_subagent——名称
/// 以框架常量为准）经独立 registry（with_name("subagent")）push 进
/// runtime_toolsets。host=None = kill switch（零注入）。pub 供测试断言与装配侧
/// 复用（goal 链走 LlmAgentBuilder `.tool()` 形态，见 server-core
/// production_goal_runner_factory——同一 SubagentTools 源）。
///
/// 审批门控（G2）：`approvals` 携带具备策略裁决能力的 store（生产
/// `ApprovalGateImpl`）时四工具一律包 `tools::gating::GatedTool`（Subagent 域）——
/// 三档策略统一裁决，Ask 走框架 `tool_confirmation` 事件流挂起（native worker
/// AwaitingApproval/parked 唤醒链自动生效，拒绝以明确工具错误回模型）。
pub fn push_subagent_toolsets(
    run_config: &mut adk_core::RunConfig,
    host: Option<Arc<dyn adk_core::SubagentHost>>,
    approvals: Option<Arc<dyn tools::ApprovalStore>>,
) {
    let Some(host) = host else {
        return;
    };
    let mut reg = tools::ToolRegistry::new().with_name("subagent");
    let gate = approvals.and_then(|s| s.policy_gate());
    let tools_list = adk_agent::subagents::SubagentTools::new(host).tools();
    for t in tools::gating::wrap_tools(tools_list, gate, tools::gating::GatingDomain::Subagent) {
        reg.register(t);
    }
    run_config
        .runtime_toolsets
        .push(adk_core::RuntimeToolset::new(Arc::new(reg)));
}
