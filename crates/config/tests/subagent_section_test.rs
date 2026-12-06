//! SubagentSection 装配参数测试：默认档（kill switch 默认关）/ TOML 覆盖生效
//! （figment 分层回归；board_section_test 同风格，tag 防并发互踩）。
use config::AppConfig;

/// 内联 TOML 写临时文件后走 `load` 分层装载。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-subagent-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

/// 用例 1：未声明 [subagent] 段 → 全默认（kill switch 默认关；无 default_budget 字段——
/// 预算 carve 缺省 = 框架对半分 BudgetTracker::carve，不另设默认）。
#[test]
fn subagent_section_defaults() {
    let cfg = load_str("defaults", "");
    let s = &cfg.subagent;
    assert!(
        !s.enabled,
        "未声明段时 enabled 必须为 false（kill switch 默认关）"
    );
    assert_eq!(
        s.queue, "tasks",
        "队列名默认中性 tasks（goal/scheduler 共享同一 worker）"
    );
    assert_eq!(s.max_depth, 1, "V1 默认禁嵌套（树深度 1）");
    assert_eq!(s.max_running, 8, "每父会话并发活跃子代理默认 8");
    assert_eq!(s.notice_max_chars, 4000, "notice 文本上限默认 4000 字符");
    assert_eq!(s.orphan_ttl_secs, 600, "孤儿登记清理窗口默认 600 秒");
    assert_eq!(s.sweep_interval_secs, 60, "sweep 周期默认 60 秒");
}

/// 用例 2：TOML 覆盖全部字段生效（figment 分层回归）。
#[test]
fn subagent_section_overrides_from_toml() {
    let cfg = load_str(
        "overrides",
        "[subagent]\n\
         enabled = true\n\
         queue = \"sub-tasks\"\n\
         max_depth = 2\n\
         max_running = 4\n\
         notice_max_chars = 800\n\
         orphan_ttl_secs = 300\n\
         sweep_interval_secs = 30\n",
    );
    let s = &cfg.subagent;
    assert!(s.enabled, "TOML enabled=true 应生效");
    assert_eq!(s.queue, "sub-tasks");
    assert_eq!(s.max_depth, 2);
    assert_eq!(s.max_running, 4);
    assert_eq!(s.notice_max_chars, 800);
    assert_eq!(s.orphan_ttl_secs, 300);
    assert_eq!(s.sweep_interval_secs, 30);
}
