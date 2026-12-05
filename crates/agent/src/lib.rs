//! 内核层组装点：以 adk-agent/adk-runner 为骨架，把 wire/llm/session-store/tools 等薄适配
//! 装配为可运行 Agent（设计 §1.2 内核层 agent）。主循环在 adk_runner::Runner，本 crate
//! 只做装配、压缩配置、会话互斥与会话面；Event→SseEvent 翻译与 transcript 落库在 Task 9。
pub mod builder;
pub mod compaction;
pub mod deps;
pub mod identity;
pub mod runtime;

pub use builder::{AgentBuildContext, build_agent, build_runner, model_changed};
pub use deps::{AgentDeps, RunInput, SessionLease, StoreSessionLease};
pub use identity::identity_of;
pub use runtime::{AgentService, PreparedRun, RunAdmit, SessionRuntime, SessionTable};
