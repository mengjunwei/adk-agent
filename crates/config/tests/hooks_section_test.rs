//! HooksSection 段测试：缺省关闭 / [[hooks.rules]] 解析 / 词表校验。
use config::AppConfig;

fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-hooks-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

#[test]
fn hooks_section_defaults() {
    let cfg = load_str("empty", "");
    assert!(!cfg.hooks.enabled, "未声明 [hooks] 段时默认关闭");
    assert!(cfg.hooks.rules.is_empty(), "缺省无规则");
}

#[test]
fn hooks_rules_parse() {
    let cfg = load_str(
        "rules",
        "[hooks]\nenabled = true\n\n[[hooks.rules]]\nevent = \"pre_tool\"\ncommand = \"audit.cmd\"\nmatch = \"shell*\"\ntimeout_sec = 5\nfail_closed = true\n\n[[hooks.rules]]\nevent = \"post_tool\"\ncommand = \"log.cmd\"\n",
    );
    assert!(cfg.hooks.enabled);
    assert_eq!(cfg.hooks.rules.len(), 2, "两条规则");
    let r0 = &cfg.hooks.rules[0];
    assert_eq!(r0.event, "pre_tool");
    assert_eq!(r0.command, "audit.cmd");
    assert_eq!(r0.match_glob.as_deref(), Some("shell*"), "serde 键名 match");
    assert_eq!(r0.timeout_sec, 5);
    assert!(r0.fail_closed);
    let r1 = &cfg.hooks.rules[1];
    assert_eq!(r1.event, "post_tool");
    assert_eq!(r1.timeout_sec, 10, "超时缺省 10s");
    assert!(!r1.fail_closed);
}

#[test]
fn hooks_validate_rejects_bad_rules() {
    let bad = load_str(
        "bad1",
        "[[hooks.rules]]\nevent = \"pre\"\ncommand = \"x\"\n",
    );
    assert!(bad.hooks.validate().is_err(), "非法 event 须拒");
    let bad = load_str(
        "bad2",
        "[[hooks.rules]]\nevent = \"pre_tool\"\ncommand = \"\"\n",
    );
    assert!(bad.hooks.validate().is_err(), "空 command 须拒");
    let bad = load_str(
        "bad3",
        "[[hooks.rules]]\nevent = \"pre_tool\"\ncommand = \"x\"\ntimeout_sec = 0\n",
    );
    assert!(bad.hooks.validate().is_err(), "超时 0 须拒");
}
