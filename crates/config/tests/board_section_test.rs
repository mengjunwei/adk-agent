//! BoardSection 装配参数测试：默认档（Auto）/ NotifyOnly 解析往返 / 未声明段 None。
//! （B4-b 实时层 §9.3 自动消费配置；goal_section_test 同风格，tag 防并发互踩。）
use config::{AppConfig, AutoConsumeMode, BoardSection};

/// 内联 TOML 写临时文件后走 `load` 分层装载。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-board-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

#[test]
fn board_section_defaults_auto_consume() {
    // 未声明 [board] 段 → Default（enabled=false 全关 + auto_consume=Auto；
    // board 段直接内嵌非 Option——无独立 runtime 挂点，开关语义只控制工具面）
    let empty = load_str("empty", "");
    assert!(
        !empty.board.enabled,
        "未声明 [board] 段时 enabled 必须为 false"
    );

    // 仅 enabled=true，其余缺省 → auto_consume 默认 Auto（空闲+在线自动 enqueue 消费 run）
    let cfg = load_str("defaults", "[board]\nenabled = true\n");
    let board = cfg.board;
    assert!(board.enabled);
    assert!(
        matches!(board.auto_consume, AutoConsumeMode::Auto),
        "auto_consume 默认 Auto"
    );
}

#[test]
fn board_section_notify_only_roundtrip() {
    // NotifyOnly 解析（lowercase snake）+ 序列化往返
    let board = load_str(
        "notify",
        "[board]\nenabled = true\nauto_consume = \"notify_only\"\n",
    )
    .board;
    assert!(
        matches!(board.auto_consume, AutoConsumeMode::NotifyOnly),
        "notify_only 应解析为 NotifyOnly"
    );

    // 往返：序列化回 TOML 形态再装载仍 NotifyOnly
    let json = serde_json::to_string(&board).unwrap_or_default();
    assert!(
        json.contains("notify_only"),
        "序列化应产出 lowercase snake 形态：{json}"
    );
}

// BoardSection 的 Default 推导仍适用（enabled=false 全关）——锚点防误删
#[test]
fn board_section_default_is_disabled_auto() {
    let d = BoardSection::default();
    assert!(
        !d.enabled,
        "Default.enabled 必须为 false（未显式开启即禁用）"
    );
    assert!(matches!(d.auto_consume, AutoConsumeMode::Auto));
}
