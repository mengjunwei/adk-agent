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

/// 用例 2：TOML 覆盖全部字段生效（figment 分层回归）。max_depth = 2 仅验证
/// **解析面**（load 接受任意值）——启动校验面 `AppConfig::validate` 对 >1 拒绝，
/// 见下方用例 3（解析/校验分层，与既有分层语义一致）。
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

/// 用例 3：validate 启动校验——max_depth > 1 拒（V1 单层嵌套：host depth 判定是
/// subagent- 前缀二值形态，>1 无表达面属配置死路）；默认档与显式 1 均通过。
#[test]
fn subagent_section_validate_limits_max_depth() {
    // >1：启动报 Invalid，错误消息点名 max_depth
    let bad = load_str("validate-depth2", "[subagent]\nmax_depth = 2\n");
    let err = match bad.validate() {
        Err(e) => e,
        Ok(_) => panic!("max_depth=2 应被 validate 拒绝（V1 单层嵌套）"),
    };
    assert!(
        err.to_string().contains("max_depth"),
        "错误消息应点名 max_depth，实际 {err}"
    );
    // 默认档（无段）与显式 1：通过
    let ok_default = load_str("validate-default", "");
    assert!(
        ok_default.validate().is_ok(),
        "默认 max_depth=1 应通过 validate"
    );
    let ok_one = load_str("validate-depth1", "[subagent]\nmax_depth = 1\n");
    assert!(
        ok_one.validate().is_ok(),
        "显式 max_depth=1 应通过 validate"
    );
}

/// 用例 4：fork 大小上限默认档（复制 codec 行条数上限 2000 / text 累计字节上限
/// 4 MiB——超限 host 拒绝 subagent.refused）。
#[test]
fn subagent_fork_limits_defaults() {
    let cfg = load_str("fork-defaults", "");
    let s = &cfg.subagent;
    assert_eq!(
        s.fork_max_events, 2000,
        "fork 复制 codec 行条数上限默认 2000"
    );
    assert_eq!(
        s.fork_max_text_bytes, 4_194_304,
        "fork 复制 text 累计字节上限默认 4 MiB（4194304）"
    );
}

/// 用例 5：fork 大小上限 TOML 覆盖生效（figment 分层回归）。
#[test]
fn subagent_fork_limits_overrides_from_toml() {
    let cfg = load_str(
        "fork-overrides",
        "[subagent]\n\
         fork_max_events = 100\n\
         fork_max_text_bytes = 65536\n",
    );
    let s = &cfg.subagent;
    assert_eq!(s.fork_max_events, 100, "TOML fork_max_events 覆盖应生效");
    assert_eq!(
        s.fork_max_text_bytes, 65_536,
        "TOML fork_max_text_bytes 覆盖应生效"
    );
}
