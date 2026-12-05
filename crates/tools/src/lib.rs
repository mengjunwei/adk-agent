//! 工具层公共面（设计 §1.2 内核层 tools）：注册表、并发策略、输出治理、审批窄接口。
//!
//! 工具接口一律 `adk_core::Tool`；本 crate 不定义工具 trait，只做执行治理与审批桥。
pub mod approval;
pub mod ask_user;
pub mod concurrency;
pub mod govern;
pub mod registry;

pub use approval::{
    AdkConfirmationBridge, ApprovalCtx, ApprovalDecision, ApprovalRequest, ApprovalStore,
    adk_decision, hold_or_take_decision, identity_from_ctx, to_adk,
};
pub use ask_user::{ask_user_request, confirmation_actions};
pub use concurrency::{ConcurrencyPolicy, ToolCall, ToolCallResult, execute_all};
pub use govern::OutputGovernor;
pub use registry::ToolRegistry;
