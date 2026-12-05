//! 工具层 AdkError 便捷构造：Input/Internal 两类，语义见设计 §2.5。
use adk_core::{AdkError, ErrorCategory, ErrorComponent};

pub(crate) fn input_err(msg: impl Into<String>) -> AdkError {
    AdkError::new(
        ErrorComponent::Tool,
        ErrorCategory::InvalidInput,
        "TOOL_INPUT",
        msg,
    )
}

pub(crate) fn internal_err(msg: impl Into<String>) -> AdkError {
    AdkError::internal(ErrorComponent::Tool, "TOOL_INTERNAL", msg)
}
