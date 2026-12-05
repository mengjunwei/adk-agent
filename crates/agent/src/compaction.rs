//! 上下文压缩配置装配（设计 §4.3）：intra 阈值估算 + 事件轮换摘要 + 窗口截断兜底。
//!
//! 归属说明：原计划 3 的 `context` crate 不再存在，本模块是其唯一继承点；
//! token 估算用 `adk_core::intra_compaction::estimate_tokens`，不自研估算器。
use std::sync::Arc;

use adk_core::IntraCompactionConfig;
use adk_core::callbacks::{BaseEventsSummarizer, EventsCompactionConfig};

/// turn 内压缩（超阈值触发 summary）——推荐档（best-practices §3.2，2026-12-05）。
///
/// crates.io adk-core 3.0.0 的 `IntraCompactionConfig` 为 8 字段版：
/// - `token_threshold: None`：阈值跟随模型 `context_window` 分率推导（DEFAULT 0.8），
///   避免固定 100k 对小窗口偏晚、大窗口偏早，也修掉旧调用把窗口全量当阈值的错位；
/// - `chars_per_token` 由调用方传 3：中文 1 token≈1.5 字符，默认 4 字符/token
///   系统性低估 token → 冷启动漏压缩（详见 best-practices §3.2）；
/// - `background: true`：低于阈值即预热后台摘要，摘要跨 run 换入
///   （adk-core intra_compaction.rs:90-94），缓解首次模型调用前的估算低估。
pub fn build_intra(overlap_event_count: usize, chars_per_token: u32) -> IntraCompactionConfig {
    use adk_core::intra_compaction::{
        DEFAULT_BACKGROUND_FRACTION, DEFAULT_CONTEXT_WINDOW_FRACTION,
    };
    IntraCompactionConfig {
        enabled: true,
        token_threshold: None,
        context_window_fraction: DEFAULT_CONTEXT_WINDOW_FRACTION,
        overlap_event_count,
        chars_per_token,
        native: true,
        background: true,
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
