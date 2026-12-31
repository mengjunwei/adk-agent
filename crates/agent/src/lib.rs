//! 内核层组装点：以 adk-agent/adk-runner 为骨架，把 wire/llm/session（含 store 模块——原
//! session-store，item 170 期 1 并入）/tools 等薄适配
//! 装配为可运行 Agent（设计 §1.2 内核层 agent）。主循环在 adk_runner::Runner，本 crate
//! 只做装配、压缩配置、Event→SseEvent 翻译、transcript 落库与依赖注入面。
//! P4 起 legacy attended 执行面（AgentService/SessionTable/EventSink/SessionLease/
//! AttendedDurable）已退役——attended 执行唯一链路是 `native_kernel`（feature
//! "native-kernel"，默认编入）。
pub mod builder;
pub mod compaction;
pub mod context_breakdown;
pub mod deps;
pub mod env_probe;
pub mod history_compactor;
pub mod hooks;
pub mod identity;
pub mod loop_guard;
pub mod memory;
#[cfg(feature = "native-kernel")]
pub mod native_kernel;
pub mod normalize;
pub mod precompact;
pub mod prompts;
pub mod retry_reflect;
pub mod service;
pub mod soft_finish;
pub mod thinking;
pub mod translate;
pub mod vision;
pub mod window;
pub mod workspace_hook;

pub use builder::{
    AgentBuildContext, DEFAULT_MAX_ITERATIONS, build_agent, build_runner, model_changed,
};
pub use deps::{AgentDeps, RunInput, StaticToolset, SubagentSlot, TeamTools, ToolsetSource};
pub use history_compactor::SummarizingHistoryProcessor;
pub use hooks::PlatformHooks;
pub use identity::identity_of;
pub use memory::{
    MemoryIdentity, build_memory_service, memory_identity, postgres_service_offline,
    session_project_id, validate_memory_config,
};
pub use normalize::normalize_function_pairs;
pub use precompact::precompact_if_needed;
pub use retry_reflect::{RetryReflectPluginHandle, build_retry_reflect_plugin};
pub use service::push_subagent_toolsets;
pub use soft_finish::{SOFT_FINISH_INSTRUCTION, SoftFinishAgent};
pub use translate::{Outbound, plan, row_lifecycle, sse_of_error};
pub use vision::{
    VISION_REJECT_MESSAGE, VisionGuardFactory, has_image_parts,
    vision_defense_before_model_callback,
};
pub use window::{
    SharedWindowSlot, USAGE_SEED_KEY, WindowSeed, new_window_slot, read_window_slot,
    usage_seed_value, write_window_slot,
};
pub use workspace_hook::{RunWorkspace, WorkspaceAffinity};
