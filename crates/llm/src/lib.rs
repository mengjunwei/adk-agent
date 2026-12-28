//! 模型解析与 provider 构造薄适配（设计 §1.2 内核层 llm）。
//!
//! 唯一模型接口是 `adk_core::Llm`：本 crate 不定义 provider trait，
//! 只做「DB 三级解析 → ResolvedModel → adk_model provider 构造」，
//! 以及 `AdkError → ErrorEnvelope` 的唯一映射出口。
pub mod db_source;
pub mod error;
pub mod factory;
pub mod resolver;
pub mod source;

#[cfg(feature = "test-support")]
pub mod test_support;

pub use db_source::{DbModelSource, api_key_aad};
pub use error::{adk_code, adk_error_envelope};
pub use factory::ProviderFactory;
pub use resolver::ModelResolver;
pub use source::{
    ModelSource, ProviderProtocol, ResolvedModel, ThinkingCapability, ThinkingPlan,
    VisionCapability,
};
