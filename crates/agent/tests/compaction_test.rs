//! 压缩配置装配与 token 估算（设计 §4.3 上下文治理）。
use adk_core::intra_compaction::{IntraCompactionConfig, estimate_tokens};

#[test]
fn build_intra_defaults_match_spec() {
    let cfg = agent::compaction::build_intra(100_000, 10, 4);
    assert_eq!(
        cfg.token_threshold,
        Some(100_000),
        "3.0.0 字段为 Option<u64>，显式给定"
    );
    assert_eq!(cfg.overlap_event_count, 10);
    assert_eq!(cfg.chars_per_token, 4);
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
