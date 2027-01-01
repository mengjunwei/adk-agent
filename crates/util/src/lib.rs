//! 全项目唯一错误出口与通用工具（错误码分段契约见本 crate `error` 模块）。

#[cfg(feature = "crypto")]
pub mod crypto;
pub mod egress;
pub mod error;
pub mod filename;
pub mod id;
pub mod redact;
pub use error::{AppError, AppResult, ErrorCode, ErrorEnvelope};
