//! 内核层组装点：以 adk-agent/adk-runner 为骨架，把 wire/llm/session-store/tools 等薄适配
//! 装配为可运行 Agent（设计 §1.2 内核层 agent）。主循环在 adk_runner::Runner，本 crate
//! 只做装配、压缩配置、会话互斥、Event→SseEvent 翻译、transcript 落库与会话面。
pub mod builder;
pub mod compaction;
pub mod context_breakdown;
pub mod deps;
pub mod durable;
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
pub mod runtime;
pub mod service;
pub mod soft_finish;
pub mod thinking;
pub mod translate;
pub mod window;

pub use builder::{AgentBuildContext, build_agent, build_runner, model_changed};
pub use deps::{
    AgentDeps, RunInput, SessionLease, SessionLeaseGuard, StaticToolset, StoreSessionLease,
    SubagentSlot, TeamTools, ToolsetSource,
};
pub use durable::{
    ATTENDED_QUEUE, AttendedDurable, BacklogRx, BacklogTx, HeartbeatHandle, restore_run_input,
};
pub use history_compactor::SummarizingHistoryProcessor;
pub use hooks::PlatformHooks;
pub use identity::identity_of;
pub use memory::{
    MemoryIdentity, build_memory_service, memory_identity, postgres_service_offline,
    session_project_id, validate_memory_config,
};
pub use normalize::normalize_function_pairs;
pub use precompact::precompact_if_needed;
pub use runtime::{AgentService, PreparedRun, RunAdmit, SessionRuntime, SessionTable};
pub use service::EventSink;
pub use soft_finish::{SOFT_FINISH_INSTRUCTION, SoftFinishAgent};
pub use translate::{Outbound, plan, row_lifecycle, sse_of_error};
pub use window::{
    SharedWindowSlot, USAGE_SEED_KEY, WindowSeed, new_window_slot, read_window_slot,
    usage_seed_value, write_window_slot,
};
