//! 会话持久化薄适配：adk_session 服务 trait 落到 DB 存储（原 session-store crate，
//! item 170 归并期 1 整体搬入——对标上游 adk-session「service + stores 同 crate」形态；
//! 合并件定层 L2：agent 等内核侧消费方同层横向先例 agent→tools/llm）。
//!
//! 旧 crate 根符号（DbSessionService 等）经 session crate 根 `pub use` 兼容重导出，
//! 消费方 use 路径机械替换零逻辑改动；模块级完整路径为 `session::store::*`。
pub mod codec;
pub mod service;
pub mod session;
pub mod state;
