//! `adk_core::AdkError` → 本项目 `ErrorEnvelope` 的唯一映射出口（设计 §2.5）。
//!
//! 为什么不复用 `AppError: Into<ErrorEnvelope>`：`AppError` 只有 12 个粗粒度变体，
//! 映射不到 6002（LLM 上游）/ 4301（模型不可用）/ 4401（MCP 不可达）等子段；
//! adk 侧错误自带 `code: &'static str` 与 component/category，可精确落到分段表。
use adk_core::{AdkError, ErrorCategory, ErrorComponent};
use util::{ErrorCode, ErrorEnvelope};

/// AdkError → 分段错误码（设计 §2.5）。
pub fn adk_code(err: &AdkError) -> i32 {
    match err.component {
        ErrorComponent::Model => ErrorCode::LLM_UPSTREAM,
        ErrorComponent::Session => match err.category {
            ErrorCategory::NotFound => ErrorCode::SESSION_NOT_FOUND,
            ErrorCategory::Conflict => ErrorCode::SESSION_CONFLICT,
            _ => ErrorCode::INVALID_PARAM,
        },
        ErrorComponent::Agent => match err.category {
            ErrorCategory::NotFound | ErrorCategory::Cancelled => ErrorCode::RUN_NOT_ACTIVE,
            ErrorCategory::InvalidInput => ErrorCode::INVALID_PARAM,
            _ => ErrorCode::INTERNAL,
        },
        ErrorComponent::Tool => match err.category {
            ErrorCategory::Forbidden => ErrorCode::PERMISSION_DENIED,
            ErrorCategory::InvalidInput => ErrorCode::INVALID_PARAM,
            _ => ErrorCode::INTERNAL,
        },
        _ => match err.category {
            ErrorCategory::Unavailable | ErrorCategory::Timeout => ErrorCode::UPSTREAM_TIMEOUT,
            ErrorCategory::InvalidInput => ErrorCode::INVALID_PARAM,
            ErrorCategory::Forbidden => ErrorCode::PERMISSION_DENIED,
            ErrorCategory::NotFound => ErrorCode::RESOURCE_NOT_FOUND,
            _ => ErrorCode::INTERNAL,
        },
    }
}

/// AdkError → 错误信封（message 携带 adk 的 code，便于前端定位；detail 不透出内部堆栈）。
pub fn adk_error_envelope(err: &AdkError, trace_id: &str) -> ErrorEnvelope {
    ErrorEnvelope {
        code: adk_code(err),
        message: format!("{}：{}", err.code, err.message),
        detail: None,
        trace_id: trace_id.to_string(),
    }
}
