//! BrowserSection 段测试：未声明段默认关闭 / 全默认档 / 连接参数解析。
use config::AppConfig;

/// 内联 TOML 写临时文件后走 `load` 分层装载（与既有 goal_section_test.rs 同风格）。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-browser-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

#[test]
fn browser_section_defaults() {
    let empty = load_str("empty", "");
    assert!(!empty.browser.enabled, "未声明 [browser] 段时默认关闭");
    assert!(empty.browser.headless, "无头默认开（服务器场景）");
    assert_eq!(empty.browser.browser_type, "chrome", "引擎默认 Chrome");
    assert_eq!(
        empty.browser.webdriver_url, "http://localhost:4444",
        "WebDriver 端点默认 Selenium 惯例（BrowserConfig 同款）"
    );
    assert!(empty.browser.user_agent.is_none(), "UA 默认用浏览器原生");
}

#[test]
fn browser_section_parses() {
    let cfg = load_str(
        "on",
        "[browser]\nenabled = true\nbrowser_type = \"edge\"\nheadless = false\nwebdriver_url = \"http://127.0.0.1:9515\"\nuser_agent = \"MyUA/1.0\"\n",
    );
    assert!(cfg.browser.enabled);
    assert_eq!(cfg.browser.browser_type, "edge", "引擎显式生效");
    assert!(!cfg.browser.headless, "headed 显式生效");
    assert_eq!(cfg.browser.webdriver_url, "http://127.0.0.1:9515");
    assert_eq!(cfg.browser.user_agent.as_deref(), Some("MyUA/1.0"));
}

#[test]
fn browser_section_rejects_unknown_engine() {
    let cfg = load_str("bad", "[browser]\nbrowser_type = \"ie6\"\n");
    assert!(
        cfg.browser.validate().is_err(),
        "非法引擎名必须被 validate 拒绝"
    );
}
