//! WebFetchSection 段测试：未声明段默认关闭 / enabled 开关解析（[web_fetch]
//! 无其他参数——管线档位随 ZCode 对齐规格固定）。
use config::AppConfig;

/// 内联 TOML 写临时文件后走 `load` 分层装载（与既有 goal_section_test.rs 同风格）。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-webfetch-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

#[test]
fn web_fetch_section_defaults_closed() {
    let empty = load_str("empty", "");
    assert!(!empty.web_fetch.enabled, "未声明 [web_fetch] 段时默认关闭");
}

#[test]
fn web_fetch_section_enabled_parses() {
    let cfg = load_str("on", "[web_fetch]\nenabled = true\n");
    assert!(cfg.web_fetch.enabled, "enabled=true 解析生效");
    let cfg = load_str("off", "[web_fetch]\nenabled = false\n");
    assert!(!cfg.web_fetch.enabled, "显式 false 生效");
}
