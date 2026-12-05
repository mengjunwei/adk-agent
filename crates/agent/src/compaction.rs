//! 上下文压缩配置装配（设计 §4.3）：intra 阈值估算 + 事件轮换摘要 + 窗口截断兜底。
//!
//! 归属说明：原计划 3 的 `context` crate 不再存在，本模块是其唯一继承点；
//! token 估算用 `adk_core::intra_compaction::estimate_tokens`，不自研估算器。
use std::sync::Arc;

use adk_core::IntraCompactionConfig;
use adk_core::callbacks::{BaseEventsSummarizer, EventsCompactionConfig};

/// turn 内压缩（超阈值触发 summary）。
///
/// crates.io adk-core 3.0.0 的 `IntraCompactionConfig` 为 8 字段版（含
/// enabled/context_window_fraction/native/background 等，见偏差登记）：
/// 显式给定 token_threshold（Some），其余取镜像默认档。
pub fn build_intra(
    token_threshold: u64,
    overlap_event_count: usize,
    chars_per_token: u32,
) -> IntraCompactionConfig {
    use adk_core::intra_compaction::{
        DEFAULT_BACKGROUND_FRACTION, DEFAULT_CONTEXT_WINDOW_FRACTION,
    };
    IntraCompactionConfig {
        enabled: true,
        token_threshold: Some(token_threshold),
        context_window_fraction: DEFAULT_CONTEXT_WINDOW_FRACTION,
        overlap_event_count,
        chars_per_token,
        native: true,
        background: false,
        background_fraction: DEFAULT_BACKGROUND_FRACTION,
    }
}

/// 跨 turn 事件轮换（compaction_interval 轮换一次，overlap_size 重叠窗口）。
pub fn build_events(
    compaction_interval: u32,
    overlap_size: u32,
    summarizer: Arc<dyn BaseEventsSummarizer>,
) -> EventsCompactionConfig {
    EventsCompactionConfig {
        compaction_interval,
        overlap_size,
        summarizer,
    }
}

/// 窗口截断兜底（feature `context-compaction`）：预算超限时截断保近期。
pub fn build_context(
    context_budget: usize,
    max_retries: usize,
) -> adk_runner::compaction::CompactionConfig {
    adk_runner::compaction::CompactionConfig {
        strategy: Box::new(adk_runner::compaction::TruncationCompaction { preserve_recent: 8 }),
        context_budget,
        max_retries,
    }
}
