//! 模型解析与 provider 构造薄适配（设计 §1.2 内核层 llm）。
//! 不自研 provider trait：唯一接口为 `adk_core::Llm`，本 crate 只做
//! 「DB 三级解析 → ResolvedModel → adk_model provider 构造」与 AdkError 映射出口。
