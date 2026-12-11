//! 全项目唯一错误出口与通用工具（错误码分段契约见本 crate `error` 模块）。

pub mod egress;
pub mod error;
pub use error::{AppError, AppResult, ErrorCode, ErrorEnvelope};
