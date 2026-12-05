use sandbox::{SandboxExecutor, can_sandbox};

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
fn executor_routes_to_platform_backend() {
    let ex = SandboxExecutor::current();
    let name = ex.backend_name();
    assert!(
        matches!(
            name,
            "bwrap" | "landlock" | "windows-restricted" | "macos-seatbelt"
        ),
        "三平台薄路由必须命中已知后端：{name}"
    );
}

#[test]
fn wrapped_command_preserves_target() {
    let ex = SandboxExecutor::current();
    let args = vec!["status".to_string(), "--short".to_string()];
    match ex.wrap_command("git", &args) {
        Ok(w) => {
            // 参数包可能前置平台包装参数，但原命令与参数必须完整保留
            let joined = format!("{} {}", w.program, w.args.join(" "));
            assert!(joined.contains("git"), "目标命令保留：{joined}");
            assert!(joined.contains("status --short"), "目标参数保留：{joined}");
        }
        Err(e) => {
            // 后端不可用（如无 bwrap 且未启用 landlock）必须显式错误而非 panic
            assert!(!format!("{e}").is_empty());
        }
    }
}

#[test]
fn wrap_unknown_target_is_rejected() {
    let ex = SandboxExecutor::current();
    assert!(ex.wrap_command("", &[]).is_err(), "空命令必须拒绝");
}
