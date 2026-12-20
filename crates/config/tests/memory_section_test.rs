//! MemorySection 装载测试：未声明段缺省 / 全段解析 / ADK_MEMORY__* env 分层覆盖。
//!
//! env 改写是进程级全局——defaults 断言与 override 断言经静态互斥串行（同文件
//! 内两组测试并发争抢 ADK_MEMORY__* 会互踩，config_test.rs 先例以字段不相交回避，
//! 本文件两组测试同域，须显式串行）。
// 测试需要临时改写进程环境变量（edition 2024 起 set_var 为 unsafe），仅在本测试 crate 内豁免。
#![allow(unsafe_code)]

use config::{AppConfig, MemoryBackend};
use std::sync::{Mutex, MutexGuard};

static ENV_GATE: Mutex<()> = Mutex::new(());

/// 内联 TOML 写临时文件后走 `load` 分层装载（与既有 config_test.rs 同风格）。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-memory-test-{tag}.toml"));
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
fn memory_section_defaults_when_absent() {
    let _gate = lock_env();
    // 空 toml：未声明 [memory] 段 → 全默认档（kill switch 关 + sqlite 缺省）
    let cfg = load_str("defaults", "");
    let m = &cfg.memory;
    assert!(!m.enabled, "缺省 enabled=false（零泄漏缺省）");
    assert_eq!(m.backend, MemoryBackend::Sqlite, "缺省后端 sqlite");
    assert_eq!(
        m.sqlite.path, "data/adk-memory.db",
        "sqlite 路径缺省 data/adk-memory.db"
    );
    assert_eq!(m.postgres.dsn, "", "postgres dsn 缺省空");
    assert!(cfg.validate().is_ok(), "缺省档必须过 profile 交叉校验");
}

#[test]
fn memory_section_full_parse() {
    let _gate = lock_env();
    let cfg = load_str(
        "full",
        "[memory]\nenabled = true\nbackend = \"postgres\"\n\n\
         [memory.sqlite]\npath = \"data/mem-dev.db\"\n\n\
         [memory.postgres]\ndsn = \"postgres://u:p@db:5432/mem\"\n",
    );
    let m = &cfg.memory;
    assert!(m.enabled);
    assert_eq!(
        m.backend,
        MemoryBackend::Postgres,
        "backend=\"postgres\" 解析"
    );
    assert_eq!(m.sqlite.path, "data/mem-dev.db");
    assert_eq!(m.postgres.dsn, "postgres://u:p@db:5432/mem");
}

#[test]
fn memory_env_override_wins() {
    let _gate = lock_env();
    // SAFETY: 单进程测试临时改写 env，测试末尾即恢复；defaults 测试经 ENV_GATE 串行
    unsafe {
        std::env::set_var("ADK_MEMORY__ENABLED", "true");
        std::env::set_var("ADK_MEMORY__BACKEND", "postgres");
        std::env::set_var("ADK_MEMORY__POSTGRES__DSN", "postgres://env:1/e");
        std::env::set_var("ADK_MEMORY__SQLITE__PATH", "data/env-mem.db");
    }
    // 无 [memory] 段的空配置：env 覆盖独立生效（默认值 → TOML → env 分层）
    let cfg = load_str("env", "");
    let m = &cfg.memory;
    assert!(m.enabled, "ADK_MEMORY__ENABLED 覆盖 enabled");
    assert_eq!(
        m.backend,
        MemoryBackend::Postgres,
        "ADK_MEMORY__BACKEND 覆盖 backend"
    );
    assert_eq!(
        m.postgres.dsn, "postgres://env:1/e",
        "ADK_MEMORY__POSTGRES__DSN 覆盖 dsn"
    );
    assert_eq!(
        m.sqlite.path, "data/env-mem.db",
        "ADK_MEMORY__SQLITE__PATH 覆盖 path"
    );
    unsafe {
        std::env::remove_var("ADK_MEMORY__ENABLED");
        std::env::remove_var("ADK_MEMORY__BACKEND");
        std::env::remove_var("ADK_MEMORY__POSTGRES__DSN");
        std::env::remove_var("ADK_MEMORY__SQLITE__PATH");
    }
}
