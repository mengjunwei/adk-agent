//! HaSection 装载测试：未声明段缺省 / TOML 调快覆盖 / ADK_HA__* env 分层 / 下限校验。
//!
//! env 改写是进程级全局（defaults 断言与 override 断言同键域）——静态互斥串行
//!（memory_section_test.rs 同款 ENV_GATE 先例）。
// 测试需要临时改写进程环境变量（edition 2024 起 set_var 为 unsafe），仅在本测试 crate 内豁免。
#![allow(unsafe_code)]

use config::AppConfig;
use std::sync::{Mutex, MutexGuard};

static ENV_GATE: Mutex<()> = Mutex::new(());

/// 内联 TOML 写临时文件后走 `load` 分层装载（与既有 config_test.rs 同风格；tag 防并发互踩）。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-ha-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

fn lock_env() -> MutexGuard<'static, ()> {
    // unwrap_used deny 纪律：中毒显式 panic 带因（env 改写测试 panic 泄漏所致）
    ENV_GATE
        .lock()
        .unwrap_or_else(|_| panic!("ENV_GATE 中毒——env 改写测试 panic 泄漏"))
}

#[test]
fn ha_section_defaults_are_conservative() {
    let _gate = lock_env();
    // 未声明 [ha] 段 → 缺省保守值 = 历史行为（600/30/5）
    let cfg = load_str("empty", "");
    assert_eq!(
        cfg.ha.session_lease_ttl_secs, 600,
        "会话租约 guard 缺省 600s（历史行为）"
    );
    assert_eq!(
        cfg.ha.assignment_ttl_secs, 30,
        "assignment 行 TTL 缺省 30s（历史行为）"
    );
    assert_eq!(
        cfg.ha.node_sync_interval_secs, 5,
        "nodes 表同步间隔缺省 5s（历史行为）"
    );
    assert_eq!(
        cfg.ha.attended_lease_ttl_secs, 60,
        "attended durable 租约缺省 60s（H2 crash 探测窗口）"
    );
    assert_eq!(
        cfg.ha.attended_poll_interval_ms, 2000,
        "attended 恢复轮询缺省 2s（H2）"
    );
    cfg.validate()
        .unwrap_or_else(|e| panic!("缺省档必须通过装配校验：{e}"));
}

#[test]
fn ha_section_tuned_fast_parses() {
    let _gate = lock_env(); // load 读全局 env——与 override 测试串行防泄漏
    // 集群调快档：guard 600→120、assignment 30→10、sync 5→2（任务示例口径），
    // attended 两字段（H2）一并调快
    let cfg = load_str(
        "fast",
        "[ha]\nsession_lease_ttl_secs = 120\nassignment_ttl_secs = 10\nnode_sync_interval_secs = 2\nattended_lease_ttl_secs = 30\nattended_poll_interval_ms = 500\n",
    );
    assert_eq!(cfg.ha.session_lease_ttl_secs, 120, "guard 调快到 120s");
    assert_eq!(cfg.ha.assignment_ttl_secs, 10, "assignment TTL 调快到 10s");
    assert_eq!(cfg.ha.node_sync_interval_secs, 2, "同步间隔调密到 2s");
    assert_eq!(
        cfg.ha.attended_lease_ttl_secs, 30,
        "attended 租约调快到 30s"
    );
    assert_eq!(
        cfg.ha.attended_poll_interval_ms, 500,
        "恢复轮询调密到 500ms"
    );
    cfg.validate()
        .unwrap_or_else(|e| panic!("调快档必须通过装配校验：{e}"));
}

#[test]
fn ha_env_override_applies() {
    let _gate = lock_env();
    // env 覆盖（ADK_ 前缀 + __ 分层）独立生效（默认值 → TOML → env 分层）
    // SAFETY: 单进程测试临时改写 env，断言后即恢复；同键域测试经 ENV_GATE 串行
    unsafe {
        std::env::set_var("ADK_HA__SESSION_LEASE_TTL_SECS", "120");
    }
    let cfg = load_str("env", "");
    unsafe {
        std::env::remove_var("ADK_HA__SESSION_LEASE_TTL_SECS");
    }
    assert_eq!(
        cfg.ha.session_lease_ttl_secs, 120,
        "env 覆盖必须生效（ADK_HA__SESSION_LEASE_TTL_SECS）"
    );
}

#[test]
fn ha_section_validate_rejects_below_floor() {
    let _gate = lock_env(); // validate 先经 load——同上串行防 env 泄漏
    let case = |tag: &str, toml: &str, expect_hint: &str| {
        let cfg = load_str(tag, toml);
        let err = cfg
            .validate()
            .err()
            .unwrap_or_else(|| panic!("{tag} 档必须被装配校验拒绝"));
        assert!(
            err.to_string().contains(expect_hint),
            "错误文案须指明越界字段（期待含 {expect_hint}）：{err}"
        );
    };
    case(
        "low-guard",
        "[ha]\nsession_lease_ttl_secs = 5\n",
        "session_lease_ttl_secs",
    );
    case(
        "low-assignment",
        "[ha]\nassignment_ttl_secs = 3\n",
        "assignment_ttl_secs",
    );
    case(
        "zero-sync",
        "[ha]\nnode_sync_interval_secs = 0\n",
        "node_sync_interval_secs",
    );
    case(
        "low-attended-lease",
        "[ha]\nattended_lease_ttl_secs = 5\n",
        "attended_lease_ttl_secs",
    );
    case(
        "low-attended-poll",
        "[ha]\nattended_poll_interval_ms = 100\n",
        "attended_poll_interval_ms",
    );
}
