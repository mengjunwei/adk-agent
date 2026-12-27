#![cfg(feature = "sandbox")]

use approval::sandbox::{SandboxExecutor, can_sandbox};

#[test]
fn can_sandbox_whitelist_and_denylist() {
    for cmd in [
        "git status",
        "git log --oneline",
        "ls -la",
        "cat README.md",
        "cargo test -p sandbox",
    ] {
        assert!(can_sandbox(cmd), "可入箱：{cmd}");
    }
    for cmd in [
        "curl http://evil.example",
        "rm -rf /",
        "sudo reboot",
        "ssh host",
    ] {
        assert!(!can_sandbox(cmd), "不可入箱：{cmd}");
    }
}

#[test]
fn executor_routes_to_adk_sandbox_enforcer() {
    // 执行层委托 adk-sandbox 后：探测成功 → 平台 enforcer 名；失败 → unavailable
    //（旧三平台占位名 windows-restricted/bwrap/landlock/macos-seatbelt 形态已移除）
    let ex = SandboxExecutor::current();
    let name = ex.backend_name();
    assert_eq!(
        ex.available(),
        name != "unavailable",
        "探测与后端名必须一致"
    );
    if ex.available() {
        assert!(
            matches!(name, "bubblewrap" | "seatbelt" | "restricted-token"),
            "可用后端必须是 adk-sandbox enforcer 名：{name}"
        );
    }
}
