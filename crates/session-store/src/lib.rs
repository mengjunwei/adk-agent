//! 会话持久化薄适配：adk_session 服务 trait 落到 DB 存储（设计 §1.2 内核层 session-store）。
pub mod codec;
pub mod service;
pub mod session;
pub mod state;

pub use service::{
    DbSessionService, INITIAL_STATE_KEY, PARENT_SESSION_STATE_KEY, PROVIDER_STATE_KEY,
    TEAM_STATE_KEY,
};
pub use session::{DbSession, MemEvents};
pub use state::MemState;
