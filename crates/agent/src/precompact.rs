//! run 前预压缩器（best-practices §3.5，P2）：AgentService run 启动前读
//! usage 种子 + 字符估算，超阈值先把旧历史摘要压缩落库，再放行 runner。
//!
//! 为什么需要：runner 的压缩阈值每 turn 无状态（max(字符估算, provider 上报值)），
//! 冷启动（新 run 首次模型调用前）只有字符估算——中文/图片/大 JSON 工具输出会
//! 系统性低估 → 漏压缩。usage 种子（window.rs USAGE_SEED_KEY）补上真实占用。
//!
//! 摘要落库后历史投影闭环（adk-runner context.rs:146-176）：加载时找最近
//! compaction 事件，timestamp <= end 的旧事件全部跳过、以 compacted_content 开头
//! ——物理删除不需要，run 内压缩（IntraCompaction）叠加无害。
//!
//! 尽力而为：任何失败仅 warn 并返回 compacted=false，不阻断 run。
use std::sync::Arc;

use adk_core::intra_compaction::{
    estimate_tokens, IntraCompactionConfig, DEFAULT_CONTEXT_WINDOW_FRACTION,
};
use adk_core::{AdkIdentity, Llm, LlmEventSummarizer};
use adk_runner::IntraInvocationCompactor;
use adk_session::SessionService as _;
use session_store::DbSessionService;

use crate::window::USAGE_SEED_KEY;

/// 预压缩执行报告。
#[derive(Debug, Clone, Copy)]
pub struct PrecompactReport {
    /// 是否实际压缩落库
    pub compacted: bool,
    pub events_before: usize,
    /// max(字符估算, usage 种子)
    pub estimated: u64,
    pub seed_total: Option<i64>,
    pub threshold: u64,
}

fn skipped(events_before: usize, seed_total: Option<i64>) -> PrecompactReport {
    PrecompactReport {
        compacted: false,
        events_before,
        estimated: 0,
        seed_total,
        threshold: 0,
    }
}

/// run 前预压缩（尽力而为，不阻断）。
pub async fn precompact_if_needed(
    sessions: &DbSessionService,
    identity: &AdkIdentity,
    window: u64,
    llm: Arc<dyn Llm>,
) -> PrecompactReport {
    // ① window==0（capabilities 未配 context_window）→ 整个 P2 链路无意义
    if window == 0 {
        return skipped(0, None);
    }
    let Ok(sess) = sessions.get_for_identity(identity).await else {
        return skipped(0, None);
    };
    let events = sess.events().all();
    let events_before = events.len();

    // ② 字符估算（与压缩推荐档同口径 chars_per_token=3）
    let char_est = estimate_tokens(&events, 3);

    // ③ usage 种子（session state）
    let seed_total = sess
        .state()
        .get(USAGE_SEED_KEY)
        .and_then(|v| v.get("total").and_then(|t| t.as_i64()));
    let seed_est = seed_total.map(|t| t.max(0) as u64).unwrap_or(0);

    // ④ 窗口失配检测（cortex setup.rs 等价）：种子记的窗口 != 本次窗口 → warn，
    //    仍取 max（新窗口可能已超阈值，压缩立即触发是正确行为）
    let seed_window = sess
        .state()
        .get(USAGE_SEED_KEY)
        .and_then(|v| v.get("window").cloned())
        .and_then(|w| w.as_u64());
    if let (Some(sw), true) = (seed_window, seed_est > 0) {
        if sw != window {
            tracing::warn!(
                seed_window = sw,
                current_window = window,
                "usage 种子窗口与当前模型窗口失配，取 max 口径继续"
            );
        }
    }

    let estimated = char_est.max(seed_est);

    // ⑤ 阈值：窗口 8 折（与 run 内 DEFAULT_CONTEXT_WINDOW_FRACTION 一致）
    let threshold = ((window as f64) * DEFAULT_CONTEXT_WINDOW_FRACTION) as u64;
    if estimated <= threshold {
        return skipped(events_before, seed_total);
    }

    // ⑥ 摘要压缩：阈值固化进 token_threshold（maybe_compact 内部 threshold_for(None)
    //    不感知窗口——固化后内外阈值一致）；每次 run 新建实例（cycle guard 一次即锁）
    let cfg = IntraCompactionConfig {
        enabled: true,
        token_threshold: Some(threshold),
        overlap_event_count: 10,
        chars_per_token: 3,
        ..IntraCompactionConfig::default()
    };
    let compactor = IntraInvocationCompactor::new(cfg, Arc::new(LlmEventSummarizer::new(llm)));
    let Ok(Some(compacted)) = compactor.maybe_compact(&events).await else {
        return PrecompactReport {
            compacted: false,
            events_before,
            estimated,
            seed_total,
            threshold,
        };
    };

    // ⑦ 只落库带 compaction action 的摘要事件（compacted[0]；overlap 原事件已在
    //    库里，重复 append 会双写——runner 内存替换语义不适用于持久化路径）
    let Some(summary) = compacted.first().filter(|e| e.actions.compaction.is_some()) else {
        return PrecompactReport {
            compacted: false,
            events_before,
            estimated,
            seed_total,
            threshold,
        };
    };
    let session_id = identity.session_id.as_ref();
    if let Err(e) = sessions.append_event(session_id, summary.clone()).await {
        tracing::warn!(error = %e, session_id = %session_id, "预压缩摘要落库失败（不阻断）");
        return PrecompactReport {
            compacted: false,
            events_before,
            estimated,
            seed_total,
            threshold,
        };
    }
    tracing::info!(
        session_id = %session_id,
        estimated,
        threshold,
        events_before,
        "run 前预压缩完成（usage 种子 + 字符估算超阈值）"
    );
    PrecompactReport {
        compacted: true,
        events_before,
        estimated,
        seed_total,
        threshold,
    }
}
