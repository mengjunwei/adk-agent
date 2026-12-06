//! GoalSection 装配参数测试：未声明段缺省 / 全默认档 / wait 档解析 / 预算字段往返。
use config::{AppConfig, GoalApprovalMode, GoalSection};

/// 内联 TOML 写临时文件后走 `load` 分层装载（与既有 config_test.rs 同风格；tag 防并发互踩）。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-goal-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

#[test]
fn goal_section_defaults() {
    // 空 toml：未声明 [goal] 段 → None（全链零装配语义）
    let empty = load_str("empty", "");
    assert!(empty.goal.is_none(), "未声明 [goal] 段时 goal 必须为 None");

    // 仅 enabled=true，其余缺省 → 全默认档
    let cfg = load_str("defaults", "[goal]\nenabled = true\n");
    let Some(goal) = cfg.goal else {
        panic!("[goal] 段存在时必须解析出 GoalSection");
    };
    assert!(goal.enabled);
    assert_eq!(
        goal.queue, "tasks",
        "队列名默认中性 tasks（goal/scheduler 对齐）"
    );
    assert_eq!(goal.workers, 1, "worker 数默认 1");
    assert_eq!(goal.lease_ttl_secs, 30, "租约时长默认 30s");
    assert_eq!(goal.poll_interval_ms, 500, "空队列轮询默认 500ms");
    assert_eq!(
        goal.heartbeat_interval_secs, 10,
        "心跳间隔默认 10s（ttl/3）"
    );
    assert_eq!(goal.max_attempts, 3, "最大尝试默认 3（租约恢复计入）");
    assert!(
        matches!(goal.approval_mode, GoalApprovalMode::Pause),
        "审批档默认 Pause"
    );
    assert_eq!(goal.wait_expires_secs, 3600, "Wait 档停靠时限默认 1 小时");
    assert_eq!(
        goal.empty_run_blocked_threshold, 3,
        "连续空转置 blocked 阈值默认 3"
    );
    assert!(
        goal.run_budget.max_model_calls.is_none()
            && goal.run_budget.max_total_tokens.is_none()
            && goal.run_budget.max_wall_time_secs.is_none(),
        "单轮硬顶默认档三字段全 None（不设硬顶）"
    );
}

#[test]
fn goal_section_wait_mode_parses() {
    let cfg = load_str("wait", "[goal]\nenabled = true\napproval_mode = \"wait\"\n");
    let Some(goal) = cfg.goal else {
        panic!("[goal] 段存在时必须解析出 GoalSection");
    };
    assert!(
        matches!(goal.approval_mode, GoalApprovalMode::Wait),
        "approval_mode=\"wait\" 必须解析为 Wait 档"
    );
}

#[test]
fn goal_budget_fields_roundtrip() {
    let cfg = load_str(
        "budget",
        "[goal]\nenabled = true\n\n[goal.run_budget]\nmax_model_calls = 20\nmax_total_tokens = 100000\nmax_wall_time_secs = 600\n",
    );
    let Some(goal) = cfg.goal else {
        panic!("[goal] 段存在时必须解析出 GoalSection");
    };
    assert_eq!(goal.run_budget.max_model_calls, Some(20));
    assert_eq!(goal.run_budget.max_total_tokens, Some(100_000));
    assert_eq!(goal.run_budget.max_wall_time_secs, Some(600));

    // 往返：Serialize → Deserialize 还原一致
    let encoded = match serde_json::to_value(&goal) {
        Ok(v) => v,
        Err(e) => panic!("GoalSection 序列化失败：{e}"),
    };
    let back: GoalSection = match serde_json::from_value(encoded) {
        Ok(g) => g,
        Err(e) => panic!("GoalSection 反序列化失败：{e}"),
    };
    assert_eq!(back.run_budget.max_model_calls, Some(20));
    assert_eq!(back.run_budget.max_total_tokens, Some(100_000));
    assert_eq!(back.run_budget.max_wall_time_secs, Some(600));
    assert!(
        matches!(back.approval_mode, GoalApprovalMode::Pause),
        "档位缺省在往返后保持 Pause"
    );
}
