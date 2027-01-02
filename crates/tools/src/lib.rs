//! 工具层公共面（设计 §1.2 内核层 tools）：注册表、输出治理、审批窄接口。
//!
//! 工具接口一律 `adk_core::Tool`；本 crate 不定义工具 trait，只做执行治理与审批桥。
//! 并发分派由框架 `adk-agent` 的 `ToolDispatchMode::Auto`（只读并发/副作用串行）承担。
pub mod approval;
pub mod ask_user;
pub mod atomic_write;
/// builtin 模块（原 builtin-tools crate，item 160 期 3 并入——与上游
/// adk-tool/src/builtin 同形）：code 五件套/shell/screenshot/ask_user/env_probe。
pub mod builtin;
pub mod gating;
pub mod govern;
pub mod path_anchor;
pub mod registry;
pub mod session_root;
pub mod suggestion;
pub mod tool_results;

pub use approval::{
    AdkConfirmationBridge, ApprovalCtx, ApprovalDecision, ApprovalRequest, ApprovalStore,
    adk_decision, hold_or_take_decision, identity_from_ctx, pending_run_id, to_adk,
};
pub use ask_user::{ask_user_request, confirmation_actions};
pub use atomic_write::{atomic_write, atomic_write_async};
pub use govern::OutputGovernor;
pub use path_anchor::{AnchorTable, LEGACY_ANCHOR, WORKSPACE_ANCHOR, rewrite_host_paths};
pub use registry::ToolRegistry;
pub use session_root::{SessionRootResolver, SessionRootSet};
pub use tool_results::{
    GovernedText, SavedToolResult, ToolResultStore, ToolResultsTool, ToolResultsToolset,
};
