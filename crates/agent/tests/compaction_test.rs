//! 压缩配置装配与 token 估算（设计 §4.3 上下文治理；推荐档依据 best-practices §3.2）。
use std::sync::Arc;

use adk_core::callbacks::BaseEventsSummarizer;
use adk_core::intra_compaction::{IntraCompactionConfig, estimate_tokens};

struct NoopSummary;

#[async_trait::async_trait]
impl BaseEventsSummarizer for NoopSummary {
    async fn summarize_events(
        &self,
        _events: &[adk_core::Event],
    ) -> adk_core::Result<Option<adk_core::Event>> {
        Ok(None)
    }
}

#[test]
fn build_intra_recommended_profile() {
    // 推荐档（2026-12-05 拍板）：阈值跟随模型窗口分率推导（None），不再固定
    // 100k（对 128k 窗口占 78% 偏晚）或窗口全量（service 旧传参=无提前量）；
    // 估算偏保守：中文 1 token≈1.5 字符，默认 4 字符/token 系统性低估→冷启动漏压缩；
    // 后台摘要开启：低于阈值即预热，摘要跨 run 换入（adk-core intra_compaction.rs:90-94）。
    let cfg = agent::compaction::build_intra(10, 3);
    assert_eq!(
        cfg.token_threshold, None,
        "阈值跟随模型 context_window 分率推导，不显式固定"
    );
    assert_eq!(
        cfg.context_window_fraction,
        adk_core::intra_compaction::DEFAULT_CONTEXT_WINDOW_FRACTION
    );
    assert_eq!(cfg.overlap_event_count, 10);
    assert_eq!(cfg.chars_per_token, 3, "3 字符/token 估算偏保守");
    assert!(cfg.background, "后台摘要开启（跨 run 换入）");
    assert!(cfg.enabled);
    assert!(cfg.native);
}

#[test]
fn default_parts_uses_recommended_profile() {
    // serve 复用档必须与推荐档一致（防止调用侧回退旧参数）。
    let summarizer: Arc<dyn BaseEventsSummarizer> = Arc::new(NoopSummary);
    let (intra, _events, _context) = agent::AgentBuildContext::default_parts(summarizer);
    let cfg = intra.unwrap_or_else(|| panic!("推荐档 intra 必须装配"));
    assert_eq!(cfg.token_threshold, None);
    assert_eq!(cfg.chars_per_token, 3);
    assert!(cfg.background);
}

#[test]
fn estimate_tokens_uses_chars_per_token() {
    let ev: Vec<adk_core::Event> = vec![];
    assert_eq!(estimate_tokens(&ev, 4), 0);
    let d = IntraCompactionConfig::default();
    assert_eq!(d.overlap_event_count, 10, "镜像默认档 overlap=10");
    assert_eq!(d.chars_per_token, 4, "镜像默认档 chars_per_token=4");
    assert_eq!(
        d.threshold_for(None),
        adk_core::intra_compaction::DEFAULT_TOKEN_THRESHOLD,
        "默认阈值经窗口分率推导，兜底 100000"
    );
}

#[test]
fn build_context_budget_and_retries() {
    let cfg = agent::compaction::build_context(60_000, 3);
    assert_eq!(cfg.context_budget, 60_000);
    assert_eq!(cfg.max_retries, 3);
}
