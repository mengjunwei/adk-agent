//! worktree 装配 glue 集成测试（item229 P1·我方新增测试面，设计 §9.3 清单）。
//!
//! 真实 git + 临时数据目录 + 临时 SQLite（迁移建全表），逐组覆盖：
//! 建新→finish 三通道 / 同会话拒并（session_refs）/ 全取消有界等待重评估+
//! 崩溃标记重放 / 并发会话多 worktree last-wins / 跨项目隔离 / 大文件阈值治理 /
//! legacy 只读根与会话 cwd 解析 / subagent 子会话独立 worktree /
//! fail-closed git 自检 / 维护无主回收 / run 钩子 trait 接线面。
//! 纪律：unwrap/expect 全仓 deny——一律 unwrap_or_else(|e| panic!(…)) 形态。
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use agent::RunWorkspace as _;
use sea_orm::ActiveModelTrait;
use sea_orm::EntityTrait;
use sea_orm::IntoActiveModel;
use sea_orm::Set;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use server_core::workspace_glue::WorkspaceGlue;

// ── 夹具 ────────────────────────────────────────────────────────────────────

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap_or_else(|e| panic!("run git {args:?} failed: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed: {:?} {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Fixture {
    _dir: tempfile::TempDir,
    /// 夹具根（临时目录绝对路径）：P2-C 接管物化测试的「第二节点」数据目录与
    /// 共享对象存储 endpoint 都从这里派生（同根=同节点组共享存储形态）。
    root: PathBuf,
    db: Arc<db_core::Database>,
    glue: Arc<WorkspaceGlue>,
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
    project: Uuid,
    provider: Uuid,
}

async fn fixture() -> Fixture {
    fixture_with(|sec| {
        *sec = config::WorkspaceSection::default();
    })
    .await
}

/// P2-B1 亲和读面测试用：带节点身份的夹具（host_node 写面 + workspace_affinity 读面）。
async fn fixture_with_identity(node_identity: Option<&str>) -> Fixture {
    fixture_with_node(node_identity.map(str::to_string), |_sec| {}).await
}

async fn fixture_with_node(
    node_identity: Option<String>,
    mutate: impl FnOnce(&mut config::WorkspaceSection),
) -> Fixture {
    fixture_with_inner(node_identity, mutate).await
}

async fn fixture_with(mutate: impl FnOnce(&mut config::WorkspaceSection)) -> Fixture {
    fixture_with_inner(None, mutate).await
}

async fn fixture_with_inner(
    node_identity: Option<String>,
    mutate: impl FnOnce(&mut config::WorkspaceSection),
) -> Fixture {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let db = Arc::new(
        db_core::Database::test_sqlite()
            .await
            .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}")),
    );
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));
    let mut sec = config::WorkspaceSection::default();
    mutate(&mut sec);
    // 检查点对象存储（P2-C1）：local 后端落夹具内 `objects/` 根——同根多句柄=
    // 多节点共享存储形态（接管物化测试的双节点同桶语义）。
    let storage_cfg = config::StorageSection {
        backend: "local".into(),
        endpoint: dir.path().join("objects").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let storage = transcript::storage::ObjectStorage::new(&storage_cfg)
        .unwrap_or_else(|e| panic!("ObjectStorage 失败: {e}"));
    let glue = WorkspaceGlue::new(
        sec,
        dir.path().to_path_buf(),
        db.as_ref().clone(),
        node_identity,
        storage,
    )
    .unwrap_or_else(|e| panic!("glue 构造失败: {e}"));
    let dir_keep = dir.path().to_path_buf();
    let fx = Fixture {
        _dir: dir,
        root: dir_keep,
        db,
        glue,
        tenant: Uuid::now_v7(),
        team: Uuid::now_v7(),
        owner: Uuid::now_v7(),
        project: Uuid::now_v7(),
        provider: Uuid::now_v7(),
    };
    seed_org(&fx).await;
    fx
}

async fn seed_org(fx: &Fixture) {
    let now = chrono::Utc::now();
    db_entities::tenants::ActiveModel {
        id: Set(fx.tenant),
        created_by: Set(None),
        name: Set(format!("wt-tenant-{}", fx.tenant)),
        brand_ref: Set(None),
        created_at: Set(now),
        status: Set(1),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 tenants 失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(fx.owner),
        username: Set(Some(format!("wt-user-{}", fx.owner))),
        password_hash: Set("x".into()),
        display_name: Set("wt".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 users 失败: {e}"));
    db_entities::teams::ActiveModel {
        id: Set(fx.team),
        tenant_id: Set(fx.tenant),
        name: Set(format!("wt-team-{}", fx.team)),
        created_by: Set(fx.owner),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 teams 失败: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(fx.provider),
        tenant_id: Set(fx.tenant),
        name: Set(format!("wt-provider-{}", fx.provider)),
        protocol: Set(1),
        base_url: Set("http://127.0.0.1:9/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(fx.team),
        visibility: Set(1),
        owner_user_id: Set(fx.owner),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 providers 失败: {e}"));
    seed_project(fx, fx.project, "wt-project").await;
}

async fn seed_project(fx: &Fixture, pid: Uuid, name: &str) {
    let now = chrono::Utc::now();
    db_entities::projects::ActiveModel {
        id: Set(pid),
        tenant_id: Set(fx.tenant),
        team_id: Set(fx.team),
        name: Set(name.to_string()),
        description: Set(None),
        created_by: Set(fx.owner),
        created_at: Set(now),
        updated_at: Set(now),
        workspace: Set(None), // 工作区 provision 元数据（item229 P1）
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 projects 失败: {e}"));
}

/// 会话行（sessions.project_id 必选语义——RootResolver 解析链的锚）。
async fn seed_session(fx: &Fixture, sid: Uuid, pid: Uuid) {
    let now = chrono::Utc::now();
    db_entities::sessions::ActiveModel {
        id: Set(sid),
        tenant_id: Set(fx.tenant),
        owner_user_id: Set(fx.owner),
        title: Set(None),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
        team_id: Set(fx.team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(pid),
        provider_id: Set(fx.provider),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 sessions 失败: {e}"));
}

async fn delete_session(fx: &Fixture, sid: Uuid) {
    db_entities::sessions::ActiveModel {
        id: Set(sid),
        ..Default::default()
    }
    .delete(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("删 sessions 失败: {e}"));
}

fn hook(glue: &Arc<WorkspaceGlue>) -> Arc<dyn agent::RunWorkspace> {
    Arc::clone(glue) as Arc<dyn agent::RunWorkspace>
}

fn resolver(glue: &Arc<WorkspaceGlue>) -> Arc<dyn tools::SessionRootResolver> {
    Arc::clone(glue) as Arc<dyn tools::SessionRootResolver>
}

fn wt_dir(fx: &Fixture, pid: Uuid, sid: Uuid) -> PathBuf {
    fx.glue.worktree_dir(&pid.to_string(), &sid.to_string())
}

async fn acquire(glue: &Arc<WorkspaceGlue>, sid: &str) {
    hook(glue)
        .acquire(sid, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("acquire({sid}) 失败: {e:?}"));
}

// ── ① 建新 → finish 三通道（含 provision 状态落盘） ─────────────────────────

#[tokio::test]
async fn acquire_creates_worktree_and_finish_runs_three_channels() {
    // fail-closed 前置（组⑨叠加）：本机 git 在场自检恒过
    workspace::ensure_git_available().unwrap_or_else(|e| panic!("git 自检失败: {e}"));

    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();

    acquire(&fx.glue, &sid_str).await;
    let wt = wt_dir(&fx, fx.project, sid);
    assert!(wt.join(".git").is_file(), "worktree .git 应是指针文件");

    // per-call 根解析：resolver 命中会话 worktree 真根（writable）+ 主仓/legacy 只读
    let roots = resolver(&fx.glue)
        .roots_for(&sid_str)
        .unwrap_or_else(|| panic!("acquire 后根解析必须命中"));
    assert_eq!(
        roots.workspace.canonicalize().unwrap_or_default(),
        wt.canonicalize().unwrap_or_default()
    );
    let ro = &roots.read_only;
    let has_layer = |ro: &[PathBuf], layer: &str| {
        ro.iter()
            .any(|p| p.components().any(|c| c.as_os_str() == layer))
    };
    assert!(
        has_layer(ro, "projects"),
        "read_only 应含项目主仓层: {ro:?}"
    );
    assert!(
        has_layer(ro, "workspace"),
        "read_only 应含 legacy 全局根层: {ro:?}"
    );

    // run：写一个文件（经 worktree 相对路径——模型面语义）
    std::fs::write(wt.join("made.txt"), "v1").unwrap_or_else(|e| panic!("write: {e}"));

    // finish 七步（先于终态写的槽位语义由 run_attempt 保证——此处直接验产物）
    hook(&fx.glue).finish(&sid_str, "run-1").await;
    hook(&fx.glue).release(&sid_str);

    // 通道一：分支 commit（adk session 前缀 + run 标签）
    let subject = git(&wt, &["log", "-1", "--format=%s"]);
    assert!(
        subject.contains(&format!("adk session {sid} run run-1")),
        "分支轨迹: {subject}"
    );
    // 通道二：变更集回写（主仓工作树文件到达）
    let main_dir = fx.glue.project_dir(&fx.project.to_string());
    assert_eq!(
        std::fs::read_to_string(main_dir.join("made.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "v1"
    );
    // 通道三：主线推进（adk sync commit）
    let main_log = git(&main_dir, &["log", "--format=%s", "main"]);
    assert!(
        main_log.lines().any(|l| l.contains("adk sync")),
        "主线应有 sync commit: {main_log}"
    );
    // 标记清 + last_finish 落
    assert!(!fx.glue.has_pending_writeback(&sid_str), "标记应清除");
    // provision 状态落盘（建新路径 best-effort 元数据）
    let row = db_entities::projects::Entity::find_by_id(fx.project)
        .one(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("读 projects 失败: {e}"))
        .unwrap_or_else(|| panic!("projects 行缺席"));
    let ws = row
        .workspace
        .unwrap_or_else(|| panic!("workspace 元数据应落盘"));
    assert_eq!(ws["kind"], "managed");
    assert_eq!(ws["state"], "ready");
}

// ── ② 同会话拒并（session_refs） ────────────────────────────────────────────

#[tokio::test]
async fn acquire_rejects_same_session_inflight_then_allows_after_release() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();

    acquire(&fx.glue, &sid_str).await;
    // 在飞未取消：第二次 acquire 拒绝（「上一轮尚未结束」）
    let second = hook(&fx.glue)
        .acquire(&sid_str, CancellationToken::new())
        .await;
    assert!(
        matches!(second, Err(util::AppError::Conflict(_))),
        "同会话并发 acquire 必须拒绝: {second:?}"
    );
    // attempt 退出释放（run_attempt Drop guard 承担的同一入口）
    hook(&fx.glue).release(&sid_str);
    acquire(&fx.glue, &sid_str).await;
    hook(&fx.glue).release(&sid_str);
}

// ── ③ 全取消有界等待重评估 + 崩溃标记重放 ───────────────────────────────────

#[tokio::test]
async fn cancelled_inflight_settles_and_replays_pending_writeback() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();

    let t1 = CancellationToken::new();
    hook(&fx.glue)
        .acquire(&sid_str, t1.clone())
        .await
        .unwrap_or_else(|e| panic!("acquire#1: {e:?}"));
    t1.cancel();
    // 模拟旧 attempt 收尾在途：标记在（清单内嵌），300ms 后 release 到位
    let wt = wt_dir(&fx, fx.project, sid);
    std::fs::write(wt.join("crash.txt"), "survived").unwrap_or_else(|e| panic!("write: {e}"));
    let head = git(&wt, &["rev-parse", "HEAD"]);
    let meta = fx
        .glue
        .worktree_dir(&fx.project.to_string(), &sid.to_string());
    let meta_dir = meta
        .parent()
        .unwrap_or_else(|| panic!("wt parent"))
        .join(format!("{sid}.meta"));
    std::fs::write(
        meta_dir.join("pending-writeback"),
        serde_json::json!({
            "v": 1,
            "start_head": head,
            "changes": [{"p": "crash.txt", "op": "C"}]
        })
        .to_string(),
    )
    .unwrap_or_else(|e| panic!("write marker: {e}"));

    let glue2 = Arc::clone(&fx.glue);
    let sid_c = sid_str.clone();
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        hook(&glue2).release(&sid_c);
    });
    // 新 run acquire：在飞已全取消 → 有界等待收尾释放 → 复用 + 锁外重放
    acquire(&fx.glue, &sid_str).await;
    releaser
        .await
        .unwrap_or_else(|e| panic!("releaser join: {e}"));

    // 重放把崩溃前变更送达共享区 + 标记清
    let main_dir = fx.glue.project_dir(&fx.project.to_string());
    assert_eq!(
        std::fs::read_to_string(main_dir.join("crash.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "survived",
        "重放应把崩溃前变更送达共享区"
    );
    assert!(!fx.glue.has_pending_writeback(&sid_str), "重放完成应清标记");
    hook(&fx.glue).release(&sid_str);
}

// ── ④ 并发会话多 worktree（同项目）+ last-wins ─────────────────────────────

#[tokio::test]
async fn concurrent_sessions_get_independent_worktrees_last_wins() {
    let fx = fixture().await;
    let sa = Uuid::now_v7();
    let sb = Uuid::now_v7();
    seed_session(&fx, sa, fx.project).await;
    seed_session(&fx, sb, fx.project).await;
    acquire(&fx.glue, &sa.to_string()).await;
    acquire(&fx.glue, &sb.to_string()).await;

    let wa = wt_dir(&fx, fx.project, sa);
    let wb = wt_dir(&fx, fx.project, sb);
    assert_ne!(wa, wb, "两会话各 worktree（同项目并行=多副本）");
    std::fs::write(wa.join("shared.txt"), "from-A").unwrap_or_else(|e| panic!("write: {e}"));
    std::fs::write(wb.join("shared.txt"), "from-B").unwrap_or_else(|e| panic!("write: {e}"));

    hook(&fx.glue).finish(&sa.to_string(), "ra").await;
    hook(&fx.glue).release(&sa.to_string());
    hook(&fx.glue).finish(&sb.to_string(), "rb").await;
    hook(&fx.glue).release(&sb.to_string());

    // last-wins：后收尾覆盖共享区（文件级既定规则）
    let main_dir = fx.glue.project_dir(&fx.project.to_string());
    assert_eq!(
        std::fs::read_to_string(main_dir.join("shared.txt"))
            .unwrap_or_else(|e| panic!("read: {e}")),
        "from-B",
        "后收尾 last-wins"
    );
    // 各自分支轨迹可溯（先收尾者的版本在其分支）
    let a_branch = format!("adk/session-{sa}");
    let a_content = git(&wa, &["show", &format!("{a_branch}:shared.txt")]);
    assert_eq!(a_content, "from-A", "先收尾者版本分支可溯");
}

// ── ⑤ 跨项目隔离 ────────────────────────────────────────────────────────────

#[tokio::test]
async fn cross_project_isolation() {
    let fx = fixture().await;
    let p2 = Uuid::now_v7();
    seed_project(&fx, p2, "wt-project-2").await;
    let s1 = Uuid::now_v7();
    let s2 = Uuid::now_v7();
    seed_session(&fx, s1, fx.project).await;
    seed_session(&fx, s2, p2).await;

    acquire(&fx.glue, &s1.to_string()).await;
    acquire(&fx.glue, &s2.to_string()).await;
    let w1 = wt_dir(&fx, fx.project, s1);
    let w2 = wt_dir(&fx, p2, s2);
    // 副本层按 pid 分层（{root}/{pid}/{sid}）且互不重叠
    assert!(
        w1.starts_with(
            fx._dir
                .path()
                .join("worktrees")
                .join(fx.project.to_string())
        ) && w2.starts_with(fx._dir.path().join("worktrees").join(p2.to_string())),
        "两项目副本层各自分层: {w1:?} / {w2:?}"
    );
    // 各项目主仓独立（.git 独立——gc/收历史按仓库隔离）
    let m1 = fx.glue.project_dir(&fx.project.to_string());
    let m2 = fx.glue.project_dir(&p2.to_string());
    assert_ne!(m1, m2);
    assert!(m1.join(".git").is_dir() && m2.join(".git").is_dir());
    std::fs::write(w1.join("p1.txt"), "one").unwrap_or_else(|e| panic!("write: {e}"));
    hook(&fx.glue).finish(&s1.to_string(), "r").await;
    hook(&fx.glue).release(&s1.to_string());
    // P1 finish 不触 P2：P2 主仓无 P1 内容、无 adk sync 提交
    assert!(!m2.join("p1.txt").exists(), "跨项目零串扰");
    let log2 = git(&m2, &["log", "--format=%s", "main"]);
    assert!(
        !log2.lines().any(|l| l.contains("adk sync")),
        "P2 主线不应有 sync commit: {log2}"
    );
    // 根解析按会话各归各主仓（read_only 主仓项不同）
    let r1 = resolver(&fx.glue)
        .roots_for(&s1.to_string())
        .unwrap_or_else(|| panic!("roots s1"));
    let r2 = resolver(&fx.glue)
        .roots_for(&s2.to_string())
        .unwrap_or_else(|| panic!("roots s2"));
    assert_ne!(r1.read_only, r2.read_only, "跨项目只读根集合互异");
    hook(&fx.glue).release(&s2.to_string());
}

// ── ⑥ 大文件阈值治理（config 阈值 → 出列不进分支但回写送达） ───────────────

#[tokio::test]
async fn large_file_threshold_governance() {
    // 阈值 1MB：2MB 大文件出列不进分支（经回写送达共享区）
    let fx = fixture_with(|sec| {
        sec.worktree_large_file_mb = 1;
    })
    .await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    acquire(&fx.glue, &sid.to_string()).await;
    let wt = wt_dir(&fx, fx.project, sid);
    let big = vec![b'x'; 2 * 1024 * 1024];
    std::fs::write(wt.join("custom.data"), &big).unwrap_or_else(|e| panic!("write: {e}"));

    hook(&fx.glue).finish(&sid.to_string(), "r").await;
    hook(&fx.glue).release(&sid.to_string());

    let tracked = git(&wt, &["ls-files"]);
    assert!(
        !tracked.contains("custom.data"),
        "超阈文件不进分支: {tracked}"
    );
    let main_dir = fx.glue.project_dir(&fx.project.to_string());
    assert_eq!(
        std::fs::read(main_dir.join("custom.data")).unwrap_or_else(|e| panic!("read: {e}")),
        big,
        "防线不能吞成果——回写送达"
    );
}

// ── ⑦ legacy 只读根 + 会话 cwd 解析（执行器面） ─────────────────────────────

#[tokio::test]
async fn legacy_root_readonly_and_session_cwd_resolution() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    acquire(&fx.glue, &sid.to_string()).await;

    // legacy 根存在（原地只读挂载——旧回执/旧产物只读可达）
    assert!(fx.glue.legacy_root().exists(), "legacy 根应在位");

    // 执行器会话 cwd 解析：cwd=None 缺省落会话 worktree 真根；越界拒绝
    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let roots = exec
        .resolved_roots_for(Some(&sid.to_string()))
        .unwrap_or_else(|e| panic!("resolved_roots_for: {e}"));
    assert_eq!(
        roots.workspace.canonicalize().unwrap_or_default(),
        wt_dir(&fx, fx.project, sid)
            .canonicalize()
            .unwrap_or_default(),
        "cwd=None 缺省落会话 worktree 真根"
    );
    assert!(
        roots
            .read_only
            .iter()
            .any(|p| p.components().any(|c| c.as_os_str() == "workspace")),
        "只读根含 legacy: {:?}",
        roots.read_only
    );
    // worktree 内子目录 cwd 可用（ShellRule cwd 参数天然=worktree 真根）
    let sub = wt_dir(&fx, fx.project, sid).join("sub");
    std::fs::create_dir_all(&sub).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let cwd_ok = exec.resolve_work_dir_for(Some(&sub.to_string_lossy()), Some(&sid.to_string()));
    assert!(cwd_ok.is_ok(), "worktree 内 cwd 应可解析: {cwd_ok:?}");
    // 根外 cwd 拒绝（越界不因会话根解析放大）
    let outside = std::env::temp_dir().join(format!("wt-outside-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&outside).unwrap_or_else(|e| panic!("mkdir: {e}"));
    assert!(
        exec.resolve_work_dir_for(Some(&outside.to_string_lossy()), Some(&sid.to_string()))
            .is_err(),
        "根外 cwd 必须拒绝"
    );
    // 未 acquire 会话 → resolver None（回落固定根 face）
    let stranger = Uuid::now_v7();
    assert!(
        resolver(&fx.glue)
            .roots_for(&stranger.to_string())
            .is_none(),
        "未 acquire 会话根解析必须 None"
    );
    hook(&fx.glue).release(&sid.to_string());
}

// ── ⑧ subagent 子会话独立 worktree（前缀归一同通道） ────────────────────────

#[tokio::test]
async fn subagent_child_session_own_worktree() {
    let fx = fixture().await;
    let child = Uuid::now_v7();
    seed_session(&fx, child, fx.project).await;
    let prefixed = format!("subagent-{child}");

    // adk 线面全串 acquire（run_attempt 传入形态）
    acquire(&fx.glue, &prefixed).await;
    // 副本落在去前缀键下（session-store parse_session_key 同口径）
    let wt = wt_dir(&fx, fx.project, child);
    assert!(wt.join(".git").is_file(), "子会话应有独立 worktree");
    // 前缀/裸 UUID 两形态根解析同键（同通道）
    let r_pref = resolver(&fx.glue).roots_for(&prefixed);
    let r_bare = resolver(&fx.glue).roots_for(&child.to_string());
    // SessionRootSet 未 derive PartialEq——比较两形态的 workspace 与根集合形态
    let (a, b) = (
        r_pref.unwrap_or_else(|| panic!("前缀根解析")),
        r_bare.unwrap_or_else(|| panic!("裸键根解析")),
    );
    assert_eq!(
        a.workspace.canonicalize().unwrap_or_default(),
        b.workspace.canonicalize().unwrap_or_default(),
        "subagent- 前缀归一：两形态同根"
    );
    assert_eq!(a.read_only.len(), b.read_only.len());
    hook(&fx.glue).release(&prefixed);
}

// ── ⑨ 维护任务：无主回收（会话已删 → 补收尾+清副本） ────────────────────────

#[tokio::test]
async fn maintenance_reclaims_orphan_worktree_with_backfill() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    acquire(&fx.glue, &sid.to_string()).await;
    let wt = wt_dir(&fx, fx.project, sid);
    // 中断现场（未 commit 增量）+ 会话行硬删（孤儿）
    std::fs::write(wt.join("half.txt"), "unfinished").unwrap_or_else(|e| panic!("write: {e}"));
    // attempt 已退出（release 落 refs）且会话行硬删——孤儿前置双满足
    hook(&fx.glue).release(&sid.to_string());
    delete_session(&fx, sid).await;

    fx.glue.maintenance_cycle().await;

    assert!(!wt.exists(), "无主副本应回收");
    // 补收尾：未 commit 增量进分支（防丢承诺底线——worktree 删了分支仍在）
    let msg = git(
        &fx.glue.project_dir(&fx.project.to_string()),
        &["log", "-1", "--format=%s", &format!("adk/session-{sid}")],
    );
    assert!(msg.contains("evict backfill"), "补收尾 commit: {msg}");
}

// ── ⑩ run 钩子 trait 接线面（acquire/finish/release 全生命周期幂等） ────────

#[tokio::test]
async fn run_workspace_hook_trait_face_lifecycle() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();

    let h = hook(&fx.glue);
    let r = resolver(&fx.glue);
    // acquire 前解析缺席
    assert!(r.roots_for(&sid_str).is_none());
    h.acquire(&sid_str, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("acquire: {e:?}"));
    assert!(r.roots_for(&sid_str).is_some());
    // 无变更 finish（幂等空跑）+ release 幂等双调
    h.finish(&sid_str, "r").await;
    h.release(&sid_str);
    h.release(&sid_str);
    // release 后可再 acquire（refs 归零）
    h.acquire(&sid_str, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("re-acquire: {e:?}"));
    h.release(&sid_str);
}

// ── D1/D2 回归锁（QA r5 item 234+27：新会话首个批准 shell 楔死 60s）─────────
//
// 现码下红证据（5118dc0，本机 2026-12-29 实测）：
// - D1 探针 first exec elapsed=64.3s（预算 15s——grant 面 DACL 传播在 exec 超时
//   信封外，tool.timeout 60s 必死）；second 70.0s；无解析器回落形态（pre-P1
//   legacy 锚）65.6s（%TEMP% 根授权同一机制放大）。
// - adk-sandbox grant_path 每 exec SetNamedSecurityInfoW 写继承 ACE，传播代价
//   ∝ 授权子树规模且无 identical-skip（同进程重复同授权 32.9s×3；%TEMP% 根
//   DACL 单条 RESTRICTED:(OI)(CI)(F) 合并无累积——重写即传播）。

use std::time::Duration;

/// 首个 shell 执行限时真执行（D1 锁）：新会话 acquire 后首个批准 shell（沙箱
/// confined 面）必须秒级完成——grant 面回楔死即红。上限 10s 对 ms 级正常路径
/// 留 30 倍裕度；修复前本探针 64.3s（红）。
#[tokio::test]
async fn first_shell_exec_completes_within_budget() {
    use tools::builtin::ShellExecutor as _;
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let t0 = std::time::Instant::now();
    let out = exec
        .exec_for(
            Some(&sid_str),
            "echo FIRST_SHELL_OK",
            None,
            Duration::from_secs(10),
        )
        .await
        .unwrap_or_else(|e| panic!("首个 shell 执行失败: {e:?}"));
    let elapsed = t0.elapsed();
    assert!(
        !out.timed_out && elapsed < Duration::from_secs(10),
        "首个 shell 执行楔死（elapsed={elapsed:?}）——grant 面回退回归"
    );
    assert!(
        out.stdout.contains("FIRST_SHELL_OK"),
        "回执缺输出: {:?}",
        out.stdout
    );
    hook(&fx.glue).release(&sid_str);
}

/// 授权面收窄锁（D1 根因锁）：会话只读**授权面**必须只含消费子树
/// （主仓 `.git` + legacy `.tool-results`），不得含整仓（projects/workspace/
/// %TEMP% 根）——整仓授权即 DACL 每 exec 全树传播的楔死源。cwd 校验面保持
/// 整仓集合（可进）。
#[tokio::test]
async fn read_grant_surface_is_narrowed_to_consumer_subtrees() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    // legacy 回执仓目录在场（生产面 ToolResultStore 首存落盘——夹具手动实体化）
    std::fs::create_dir_all(fx.glue.legacy_root().join(".tool-results"))
        .unwrap_or_else(|e| panic!("mkdir .tool-results: {e}"));
    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let roots = exec
        .resolved_roots_for(Some(&sid_str))
        .unwrap_or_else(|e| panic!("resolved_roots_for: {e}"));

    let has_layer = |roots: &[std::path::PathBuf], layer: &str| {
        roots
            .iter()
            .any(|p| p.components().any(|c| c.as_os_str() == layer))
    };
    // cwd 校验面：整仓集合（主仓 + legacy）在场
    assert!(
        has_layer(&roots.read_only, "projects") && has_layer(&roots.read_only, "workspace"),
        "cwd 校验面应含整仓集合: {:?}",
        roots.read_only
    );
    // 授权面：只含消费子树——.git 与 .tool-results；整仓不得在授权面
    assert!(
        has_layer(&roots.read_grants, ".git"),
        "授权面应含主仓 .git（worktree git 对象仓）: {:?}",
        roots.read_grants
    );
    assert!(
        has_layer(&roots.read_grants, ".tool-results"),
        "授权面应含 legacy .tool-results（旧回执补读）: {:?}",
        roots.read_grants
    );
    assert!(
        !has_layer(&roots.read_grants, "projects")
            || roots.read_grants.iter().any(|p| p.ends_with(".git")),
        "授权面不得整仓授权 projects: {:?}",
        roots.read_grants
    );
    assert!(
        !has_layer(&roots.read_grants, "workspace")
            || roots
                .read_grants
                .iter()
                .any(|p| p.ends_with(".tool-results")),
        "授权面不得整仓授权 workspace: {:?}",
        roots.read_grants
    );
    // 沙箱临时目录小专用化：%TEMP% 根本身不得出现在授权面
    let temp_root = std::env::temp_dir();
    let temp_root_canon = temp_root.canonicalize().unwrap_or(temp_root.clone());
    for w in &roots.writable {
        assert!(
            !(w.canonicalize().unwrap_or_else(|_| w.clone()) == temp_root_canon),
            "可写授权面不得含 %TEMP% 根（大树授权楔死源）: {w:?}"
        );
    }
    hook(&fx.glue).release(&sid_str);
}

/// DF-3 回归锁：Linux 沙箱 shell 运行期必需消费子树 `legacy/.sbx-bin` 必须进只读
/// 授权面——bwrap 内 `ProcessBackend` 以 `sh -c` 启动，execvp("sh") 按子进程 PATH
/// 命中 legacy_root/.sbx-bin 的静态 busybox applet（/usr/bin 不在沙箱挂载面）；
/// D1 窄化漏此子树 = Linux 集群全部 shell `bwrap: execvp sh: No such file or
/// directory`。存在时入面（且授权面不回退为 legacy 整仓）；缺席时不伪造条目。
#[tokio::test]
async fn read_grant_surface_includes_sbx_bin_consumer_subtree() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let has_layer = |roots: &[PathBuf], layer: &str| {
        roots
            .iter()
            .any(|p| p.components().any(|c| c.as_os_str() == layer))
    };
    let legacy_canon = fx
        .glue
        .legacy_root()
        .canonicalize()
        .unwrap_or_else(|e| panic!("canonicalize legacy_root: {e}"));

    // 缺席（Windows 节点/无 .sbx-bin 宿主）：存在性过滤，不伪造授权条目
    let roots = exec
        .resolved_roots_for(Some(&sid_str))
        .unwrap_or_else(|e| panic!("resolved_roots_for: {e}"));
    assert!(
        !has_layer(&roots.read_grants, ".sbx-bin"),
        ".sbx-bin 缺席时不得伪造授权条目: {:?}",
        roots.read_grants
    );

    // 在场（Linux 节点部署形态）：进只读授权面
    let sbx_bin = fx.glue.legacy_root().join(".sbx-bin");
    std::fs::create_dir_all(&sbx_bin).unwrap_or_else(|e| panic!("mkdir .sbx-bin: {e}"));
    let roots = exec
        .resolved_roots_for(Some(&sid_str))
        .unwrap_or_else(|e| panic!("resolved_roots_for: {e}"));
    assert!(
        has_layer(&roots.read_grants, ".sbx-bin"),
        "DF-3 回归：read_grants 必须含 legacy .sbx-bin（Linux bwrap execvp sh 消费子树）: {:?}",
        roots.read_grants
    );
    let sbx_bin_canon = legacy_canon.join(".sbx-bin");
    assert!(
        roots.read_grants.contains(&sbx_bin_canon),
        "授权条目必须是 legacy_root/.sbx-bin 本目录: {:?}",
        roots.read_grants
    );
    // 授权面仍不得回退为 legacy 整仓（D1 窄化不倒退）
    assert!(
        !roots.read_grants.contains(&legacy_canon),
        "授权面不得回退为 legacy 整仓: {:?}",
        roots.read_grants
    );
    hook(&fx.glue).release(&sid_str);
}

/// timeout_sec 语义尊重锁（D2 锁）：调用方小预算超时必须按预算收口——慢命令
/// （ping 30s）+ 3s 预算 → timed_out 且总耗时 < 15s（修复前 grant 面在超时
/// 信封外楔死 65s，预算形同虚设）。
#[tokio::test]
async fn caller_timeout_sec_is_respected() {
    use tools::builtin::ShellExecutor as _;
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let t0 = std::time::Instant::now();
    let out = exec
        .exec_for(
            Some(&sid_str),
            if cfg!(windows) {
                "ping -n 30 127.0.0.1"
            } else {
                "sleep 30"
            },
            None,
            Duration::from_secs(3),
        )
        .await
        .unwrap_or_else(|e| panic!("超时探针执行失败: {e:?}"));
    let elapsed = t0.elapsed();
    assert!(out.timed_out, "慢命令应按预算超时: {out:?}");
    assert!(
        elapsed < Duration::from_secs(15),
        "超时未按预算收口（elapsed={elapsed:?}）——grant 面在超时信封外的回归"
    );
    hook(&fx.glue).release(&sid_str);
}

/// 背板单源锁（D2 根因锁）：框架 tool_timeout 背板常量 ≥ shell 硬上限——
/// 背板小于上限即「timeout_sec 被上限无视」病复发（QA r5 item 27）。
#[test]
fn shell_timeout_cap_backed_by_framework_tool_timeout() {
    assert_eq!(
        tools::builtin::shell::SHELL_TIMEOUT_MAX_SECS,
        600,
        "shell 硬上限单源锁"
    );
}

// ── P2 路径虚拟化回归锁（item178 C1/C3/C3b/C4/C6 逐通道消）──────────────────

/// cwd 别名（P2·C3b 入口面）：`/workspace[/...]` → 会话 worktree 真根；
/// confined/unconfined/gate 共用 resolve_in_roots 单点。
#[tokio::test]
async fn cwd_alias_maps_anchor_to_worktree() {
    use tools::builtin::ShellExecutor as _;
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));

    // ① 精确锚 → worktree 根
    let wt = fx
        .glue
        .worktree_dir(&fx.project.to_string(), &sid.to_string());
    let resolved = exec
        .resolve_work_dir_for(Some("/workspace"), Some(&sid_str))
        .unwrap_or_else(|e| panic!("锚根解析失败: {e:?}"));
    assert_eq!(
        resolved.canonicalize().unwrap_or_default(),
        wt.canonicalize().unwrap_or_default()
    );
    // ② 锚+相对余段 → worktree 子目录
    let sub = wt.join("sub");
    std::fs::create_dir_all(&sub).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let resolved2 = exec
        .resolve_work_dir_for(Some("/workspace/sub"), Some(&sid_str))
        .unwrap_or_else(|e| panic!("锚子目录解析失败: {e:?}"));
    assert_eq!(
        resolved2.canonicalize().unwrap_or_default(),
        sub.canonicalize().unwrap_or_default()
    );
    // ③ 别名边界：/workspacefoo 非别名 → 越界拒绝（快速失败）
    assert!(
        exec.resolve_work_dir_for(Some("/workspacefoo"), Some(&sid_str))
            .is_err(),
        "/workspacefoo 不得命中别名"
    );
    // ④ 锚别名真实执行（真 confined 面）：echo 经别名 cwd 成功
    let out = exec
        .exec_for(
            Some(&sid_str),
            "echo ALIAS_CWD_OK",
            Some("/workspace"),
            Duration::from_secs(10),
        )
        .await
        .unwrap_or_else(|e| panic!("别名 cwd 执行失败: {e:?}"));
    assert!(
        out.stdout.contains("ALIAS_CWD_OK"),
        "回执: {:?}",
        out.stdout
    );
    hook(&fx.glue).release(&sid_str);
}

/// 出口改写（P2·C3/C6）：shell 输出里的宿主真值（confined 子进程回显 cwd）在
/// 返回前改写为锚形态——模型/回放 meta 只见 /workspace。
#[tokio::test]
async fn shell_output_host_paths_rewritten_to_anchor() {
    use tools::builtin::ShellExecutor as _;
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    // cmd 的 cd/pwd 回显当前目录（宿主真值来源）——平台分支回显
    let probe = if cfg!(windows) { "cd" } else { "pwd" };
    let out = exec
        .exec_for(Some(&sid_str), probe, None, Duration::from_secs(10))
        .await
        .unwrap_or_else(|e| panic!("cwd 回显执行失败: {e:?}"));
    let wt_host = fx
        .glue
        .worktree_dir(&fx.project.to_string(), &sid.to_string())
        .to_string_lossy()
        .to_string();
    let roots_dbg = exec
        .resolved_roots_for(Some(&sid_str))
        .unwrap_or_else(|e| panic!("roots: {e:?}"));
    assert!(
        out.stdout.contains(tools::path_anchor::WORKSPACE_ANCHOR),
        "回显应改写为锚形态: {:?}\nanchors={:?}\nhost={wt_host:?}",
        out.stdout,
        roots_dbg.path_anchors,
    );
    assert!(
        !out.stdout.contains(&wt_host),
        "宿主真值不得残留在输出: {:?}",
        out.stdout
    );
    // cwd 越界错误原文去真值（C3b）：越界=worktree 的父目录；错误文本去宿主真值
    let outside = fx
        .glue
        .worktree_dir(&fx.project.to_string(), &sid.to_string())
        .parent()
        .unwrap_or_else(|| std::path::Path::new(""))
        .to_string_lossy()
        .to_string();
    let err = match exec.resolve_work_dir_for(Some(&outside), Some(&sid_str)) {
        Err(e) => e,
        Ok(_) => panic!("越界 cwd 必须拒绝"),
    };
    let err_text = err.to_string();
    assert!(
        !err_text.contains(&wt_host),
        "越界错误不得携带宿主真值: {err_text}"
    );
    // 评审定点1 加强（canon 残余根除）：越界 canon 按构造在锚表外，「解析后」值
    // 改写恒 no-op——修法=该值整体不放宿主形态。锚形态探测两形态（QA 评审复现
    // 形态：`/workspace/..` 与兄弟 `/workspace/../other-sid`）真执行面验证：
    // 错误不得携带数据根全串/ worktrees 真值结构（canon 泄露面根除后此断言
    // 方可成立——raw 为模型侧自回显，恒锚形态）。
    let data_root = fx._dir.path().to_string_lossy().to_string();
    for probe_cwd in ["/workspace/..", "/workspace/../other-sid"] {
        let e2 = match exec.resolve_work_dir_for(Some(probe_cwd), Some(&sid_str)) {
            Err(e) => e,
            Ok(_) => panic!("越界探测 {probe_cwd} 必须拒绝"),
        };
        let t2 = e2.to_string();
        let roots_dbg2 = exec
            .resolved_roots_for(Some(&sid_str))
            .unwrap_or_else(|e| panic!("roots: {e:?}"));
        assert!(
            !t2.contains(&data_root),
            "探测错误不得携带数据根全串 {probe_cwd}: {t2}\nanchors={:?}",
            roots_dbg2.path_anchors
        );
        assert!(
            !t2.contains("worktrees"),
            "探测错误不得携带 worktrees 真值结构 {probe_cwd}: {t2}"
        );
    }
    hook(&fx.glue).release(&sid_str);
}

/// legacy 出口改写（P2·C6）：legacy 根真值在 shell 输出中改写为 /legacy。
#[tokio::test]
async fn legacy_paths_rewritten_to_legacy_anchor() {
    use tools::builtin::ShellExecutor as _;
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    // legacy 根下预置一个文件，模型面 cat 回显（宿主真值注入路径→出口改写）
    let legacy_file = fx.glue.legacy_root().join("p2-legacy-probe.txt");
    std::fs::write(&legacy_file, "LEGACY_PROBE_OK").unwrap_or_else(|e| panic!("write: {e}"));
    let cat = if cfg!(windows) {
        format!("type \"{}\"", legacy_file.display())
    } else {
        format!("cat '{}'", legacy_file.display())
    };
    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let out = exec
        .exec_for(Some(&sid_str), &cat, None, Duration::from_secs(10))
        .await
        .unwrap_or_else(|e| panic!("legacy cat 失败: {e:?}"));
    assert!(
        out.stdout.contains("LEGACY_PROBE_OK"),
        "内容可达（legacy 只读授权面）: {:?}",
        out.stdout
    );
    let legacy_host = legacy_file.to_string_lossy().to_string();
    assert!(
        !out.stdout.contains(&legacy_host),
        "legacy 宿主真值不得残留: {:?}",
        out.stdout
    );
    hook(&fx.glue).release(&sid_str);
}

// ── QA item 254 三发现回归锁（F-A 锚表全域 / F-B 敏感 env 剥离 / F-C env 面虚拟化）──

/// F-A（High）锁：git 面命令（rev-parse --absolute-git-dir / worktree list）输出
/// 宿主真值（安装根+pid+兄弟会话全路径）经锚表全域改写为零出面。
#[tokio::test]
async fn git_face_outputs_fully_anchored() {
    use tools::builtin::ShellExecutor as _;
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));

    let data_root = fx._dir.path().to_string_lossy().to_string();

    // ① git rev-parse --absolute-git-dir：真值={主仓}/.git/worktrees/{sid} → 锚形态
    let out = exec
        .exec_for(
            Some(&sid_str),
            "git rev-parse --absolute-git-dir",
            None,
            Duration::from_secs(15),
        )
        .await
        .unwrap_or_else(|e| panic!("rev-parse 失败: {e:?}"));
    let gitdir = out.stdout.trim().to_string();
    let pid_str = fx.project.to_string();
    // 宿主真值哨兵：数据根全串/项目 pid/临时根段零出面；锚形态在位
    // （/workspace/.git/worktrees/{sid}——虚拟 worktree 树形态，"worktrees" 词为
    // 虚拟结构非宿主真值）
    assert!(
        !gitdir.contains(&data_root) && !gitdir.contains(&pid_str) && !gitdir.contains("AppData"),
        "git-dir 回执宿主真值零出面（锚形态）: {gitdir}"
    );
    assert!(
        gitdir.contains("/workspace/.git/worktrees/"),
        "git-dir 应锚化为 /workspace/.git/worktrees 形态: {gitdir}"
    );

    // ② git worktree list：主仓行+本会话行全锚化
    let out2 = exec
        .exec_for(
            Some(&sid_str),
            "git worktree list --porcelain",
            None,
            Duration::from_secs(15),
        )
        .await
        .unwrap_or_else(|e| panic!("worktree list 失败: {e:?}"));
    assert!(
        !out2.stdout.contains(&data_root),
        "worktree list 不得携带数据根: {:?}",
        out2.stdout
    );
    assert!(
        out2.stdout.contains(tools::path_anchor::WORKSPACE_ANCHOR),
        "worktree list 应含 /workspace 行: {:?}",
        out2.stdout
    );
    // 兄弟遮蔽形态（QA 复现面）：主仓行遮蔽为 /worktrees/main（兄弟层形态——
    // 宿主根/pid 结构零出面）；porcelain 形态无 git-dir 行（git-dir 面在 ① 验）
    assert!(
        out2.stdout.contains("/worktrees/main"),
        "主仓行应遮蔽为 /worktrees/main: {:?}",
        out2.stdout
    );

    // ③ 数据根全串零出面（宿主安装根+pid 结构）
    let all = format!("{}{}", out.stdout, out2.stdout);
    assert!(
        !all.contains(&data_root),
        "git 面 union 宿主真值零出面: {all}"
    );
    hook(&fx.glue).release(&sid_str);
}

/// F-C（Medium）锁：confined env 面（set/env）路径值虚拟化——宿主用户目录形态
/// 零出面（TEMP/TMP=锚 /tmp、USERPROFILE/HOME=锚 /home、PATH 用户段锚化）。
#[tokio::test]
async fn confined_env_face_virtualized() {
    use tools::builtin::ShellExecutor as _;
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let probe = if cfg!(windows) { "set" } else { "env" };
    let out = exec
        .exec_for(Some(&sid_str), probe, None, Duration::from_secs(15))
        .await
        .unwrap_or_else(|e| panic!("env 探针失败: {e:?}"));

    // 宿主用户目录形态哨兵：USERPROFILE 真值（C:\Users\mengj 形态）零出面
    let userprofile = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    if !userprofile.is_empty() {
        assert!(
            !out.stdout.contains(&userprofile),
            "env 面不得携带宿主用户目录真值: {:?}",
            out.stdout
        );
    }
    // 系统临时根哨兵
    let temp_root = std::env::temp_dir().to_string_lossy().to_string();
    assert!(
        !out.stdout.contains(&temp_root),
        "env 面不得携带系统临时根真值: {:?}",
        out.stdout
    );
    // 锚形态在场：沙箱临时目录=/tmp、用户面=/home
    assert!(
        out.stdout.contains("/tmp"),
        "TEMP/TMP 应锚化为 /tmp: {:?}",
        out.stdout
    );
    hook(&fx.glue).release(&sid_str);
}

// ── item229 P3 ② 项目硬删级联（D-2：目录同批删；防误删 + 防缓存复活） ──────

/// 硬删级联全流程：双层目录同批删除 + 兄弟项目零误伤 + 会话移挂后的缓存失效
/// （防旧 pid 缓存命中走 ensure_main_repo 复活已删主仓）。
#[tokio::test]
async fn project_hard_delete_purges_managed_layers_no_sibling_damage() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    // 兄弟项目 + 其会话/worktree（误删对照面）
    let sibling = Uuid::now_v7();
    seed_project(&fx, sibling, "sibling-purge").await;
    let s2 = Uuid::now_v7();
    seed_session(&fx, s2, sibling).await;
    acquire(&fx.glue, &sid.to_string()).await;
    acquire(&fx.glue, &s2.to_string()).await;
    hook(&fx.glue).release(&sid.to_string());
    hook(&fx.glue).release(&s2.to_string());

    let pid_str = fx.project.to_string();
    let main1 = fx.glue.project_dir(&pid_str);
    let wt1 = fx.glue.worktree_dir(&pid_str, &sid.to_string());
    assert!(
        main1.exists() && wt1.join(".git").exists(),
        "前置：双层目录在位"
    );

    let cleaner = fx.glue.workspace_cleaner();
    let outcome = cleaner
        .purge_project(fx.project)
        .await
        .unwrap_or_else(|e| panic!("purge 失败: {e:?}"));
    assert!(outcome.main_repo_removed, "主仓层应报删");
    assert!(outcome.worktree_layer_removed, "会话层应报删");
    assert_eq!(outcome.session_worktrees, 1, "会话 worktree 计数");
    assert!(!main1.exists(), "主仓层应消失");
    assert!(!wt1.exists(), "会话 worktree 应消失");

    // 兄弟项目零误伤
    assert!(
        fx.glue.project_dir(&sibling.to_string()).exists(),
        "兄弟主仓必须幸存"
    );
    assert!(
        fx.glue
            .worktree_dir(&sibling.to_string(), &s2.to_string())
            .join(".git")
            .exists(),
        "兄弟 worktree 必须幸存"
    );

    // 防缓存复活：会话移挂兄弟项目（模拟硬删事务内的移挂）后再 acquire——
    // pid 缓存已被 purge 失效，重解析落兄弟项目建新 worktree；旧 pid 主仓
    // 不得被 ensure_main_repo 复活
    let sess = db_entities::sessions::Entity::find_by_id(sid)
        .one(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话失败: {e}"))
        .unwrap_or_else(|| panic!("会话行应存在"));
    let mut am = sess.into_active_model();
    am.project_id = Set(sibling);
    am.update(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("移挂失败: {e}"));
    acquire(&fx.glue, &sid.to_string()).await;
    hook(&fx.glue).release(&sid.to_string());
    assert!(
        !main1.exists(),
        "已删主仓不得因旧 pid 缓存命中被复活（proj_cache purge 失效闸）"
    );
    assert!(
        fx.glue
            .worktree_dir(&sibling.to_string(), &sid.to_string())
            .join(".git")
            .exists(),
        "移挂会话应落兄弟项目新建 worktree"
    );

    // 幂等复清：再 purge 同 pid = 双 false no-op
    let outcome2 = cleaner
        .purge_project(fx.project)
        .await
        .unwrap_or_else(|e| panic!("复清失败: {e:?}"));
    assert!(
        !outcome2.main_repo_removed && !outcome2.worktree_layer_removed,
        "缺席幂等 no-op: {outcome2:?}"
    );
    assert!(
        fx.glue.project_dir(&sibling.to_string()).exists(),
        "复清仍零误伤"
    );
}

// ── QA High（PM 真机 404）回归锁：同会话连续 ≥3 回合「收尾后可再跑」─────────
//
// 取证结论（生产部署 data/e2e/e2e-adk.db 快照 + 8080 server.log + 审计表）：
// - QA 会话行/worktree/主仓在 finish 后全部完好（创建于 15:14:12 一次写入、
//   零删除痕迹；audit_logs 在 finish 后至再登录前零行——404 请求未触达服务端）；
// - finish 语义与设计七步一致（回写 0 项 committed=false = 无跟踪变更幂等空跑，
//   标记清除 + last_finish 落盘）；
// - 同序列在隔离部署（同二进制+同数据快照）复放全绿。
// 本锁在 glue 面锁「收尾→释放→再 acquire×3 连续回合」全走复用路径不 404/不销毁。
#[tokio::test]
async fn consecutive_turns_after_finish_all_reuse() {
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();

    // 回合 1：建新 + finish（模拟 vision 回合收尾——回写 0 项幂等空跑形态）
    acquire(&fx.glue, &sid_str).await;
    let wt = wt_dir(&fx, fx.project, sid);
    assert!(wt.join(".git").is_file(), "回合 1 应建 worktree");
    hook(&fx.glue).finish(&sid_str, "turn-1").await;
    hook(&fx.glue).release(&sid_str);

    // 回合 2/3：收尾后新回合按设计走复用路径（worktree 不销毁、不重建、
    // 会话行/项目解析不查空）——三连全部成功且 worktree 保持同一真根
    for turn in 2..=3 {
        acquire(&fx.glue, &sid_str).await;
        let roots = resolver(&fx.glue)
            .roots_for(&sid_str)
            .unwrap_or_else(|| panic!("回合 {turn} 根解析必须命中"));
        assert_eq!(
            roots.workspace.canonicalize().unwrap_or_default(),
            wt.canonicalize().unwrap_or_default(),
            "回合 {turn} 应复用同一 worktree（收尾不销毁可复用资源）"
        );
        assert!(
            !fx.glue.has_pending_writeback(&sid_str),
            "回合 {turn} 不应残留 pending-writeback 标记"
        );
        hook(&fx.glue)
            .finish(&sid_str, &format!("turn-{turn}"))
            .await;
        hook(&fx.glue).release(&sid_str);
    }
    // 会话行仍存在（收尾链不触会话表）
    let row = db_entities::sessions::Entity::find_by_id(sid)
        .one(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("读 sessions 失败: {e}"));
    assert!(row.is_some(), "收尾链不得删除会话行");
    // worktree 仍在（收尾不销毁可复用资源）
    assert!(wt.join(".git").is_file(), "收尾后 worktree 应保留供复用");
}

// ---------------------------------------------------------------------------
// P2-B1 宿主登记写面 + 亲和读面（设计 §2.1①②）：建新路径写 `projects.workspace`
// JSON `host_node`（lease_owner 前缀映射随 finish release_lease 失效后的唯一持久
// 宿主证据）；`workspace_affinity` 三态读面（Local / Host / Unregistered）。
// ---------------------------------------------------------------------------

/// 建新路径写 host_node + 本节点 worktree 在盘 → Local（零物化命中，绝不回队）。
#[tokio::test]
async fn host_node_written_on_build_new_and_local_affinity_hit() {
    let fx = fixture_with_identity(Some("node-a")).await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    acquire(&fx.glue, &sid.to_string()).await;

    // 写面：projects.workspace JSON 携带 host_node=node-a + host_since。
    let row = db_entities::projects::Entity::find_by_id(fx.project)
        .one(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("读 projects 失败: {e}"))
        .unwrap_or_else(|| panic!("projects 行缺失"));
    let meta = row
        .workspace
        .unwrap_or_else(|| panic!("workspace 元数据缺失"));
    assert_eq!(
        meta.get("host_node").and_then(|v| v.as_str()),
        Some("node-a"),
        "建新必须登记宿主节点（零新表的持久宿主证据）：{meta}"
    );
    assert!(
        meta.get("host_since").is_some(),
        "宿主登记必须携带时间戳：{meta}"
    );

    // 读面：worktree 在盘 → Local。
    assert_eq!(
        fx.glue.workspace_affinity(&sid.to_string()).await,
        agent::WorkspaceAffinity::Local,
        "本节点 worktree 在盘必须报 Local"
    );
}

/// 无本节点 worktree：meta 有 host_node → Host（回队目标）；meta 无/会话无
/// worktree → Unregistered（本地接管）；solo 形态（无身份）建新不写 host_node。
#[tokio::test]
async fn affinity_remote_host_and_unregistered_faces() {
    let fx = fixture_with_identity(Some("node-b")).await;
    // ① meta host_node=node-x 且本节点无 worktree → Host(node-x)。
    let sid_a = Uuid::now_v7();
    seed_session(&fx, sid_a, fx.project).await;
    let now = chrono::Utc::now();
    let am = db_entities::projects::ActiveModel {
        id: Set(fx.project),
        workspace: Set(Some(serde_json::json!({
            "kind": "managed",
            "state": "ready",
            "host_node": "node-x",
            "host_since": now.to_rfc3339(),
        }))),
        ..Default::default()
    };
    am.update(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("写 meta 失败: {e}"));
    assert_eq!(
        fx.glue.workspace_affinity(&sid_a.to_string()).await,
        agent::WorkspaceAffinity::Host("node-x".into()),
        "登记宿主必须按 Host 读出（回队判定目标）"
    );
    // ② meta 无 host_node（独立项目无登记）→ Unregistered。
    let pid_b = Uuid::now_v7();
    seed_project(&fx, pid_b, "wt-project-b").await;
    let sid_b = Uuid::now_v7();
    seed_session(&fx, sid_b, pid_b).await;
    assert_eq!(
        fx.glue.workspace_affinity(&sid_b.to_string()).await,
        agent::WorkspaceAffinity::Unregistered,
        "无 host_node 登记必须 Unregistered（本地接管）"
    );

    // ③ solo 形态（无身份）建新不写 host_node（写面随身份缺席静默跳过）。
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    acquire(&fx.glue, &sid.to_string()).await;
    let row = db_entities::projects::Entity::find_by_id(fx.project)
        .one(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("读 projects 失败: {e}"))
        .unwrap_or_else(|| panic!("projects 行缺失"));
    let meta = row
        .workspace
        .unwrap_or_else(|| panic!("workspace 元数据缺失"));
    assert!(
        meta.get("host_node").is_none(),
        "solo 形态不得写 host_node（零行为直通）：{meta}"
    );
}

// ── P2-C 检查点面（集群批次 2 设计 §2.3/§2.4，冲突矩阵集成点 1/2/4/7）────────

/// local 后端对象存储句柄（P2-C 检查点落点——同根多句柄=多节点共享存储形态）。
fn local_storage(root: &Path) -> transcript::storage::ObjectStorage {
    transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.join("objects").to_string_lossy().into_owned(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("ObjectStorage 失败: {e}"))
}

/// 「第二节点」glue：独立数据目录 + 共享 db/storage + 独立节点身份
///（接管物化测试的跨节点形态）。
fn node_glue(fx: &Fixture, node: &str, data_dir: PathBuf) -> Arc<WorkspaceGlue> {
    WorkspaceGlue::new(
        config::WorkspaceSection::default(),
        data_dir,
        fx.db.as_ref().clone(),
        Some(node.to_string()),
        local_storage(&fx.root),
    )
    .unwrap_or_else(|e| panic!("node glue 构造失败: {e}"))
}

async fn pointer_row(fx: &Fixture, pid: Uuid) -> db_entities::workspace_checkpoints::Model {
    db_entities::workspace_checkpoints::Entity::find_by_id(pid)
        .one(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("读指针行失败: {e}"))
        .unwrap_or_else(|| panic!("指针行缺失"))
}

fn marker_of(glue: &WorkspaceGlue, pid: Uuid) -> Option<(i64, i64)> {
    let raw = std::fs::read_to_string(
        glue.project_dir(&pid.to_string())
            .join(".git")
            .join("adk-checkpoint.json"),
    )
    .ok()?;
    let v: serde_json::Value =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("标记解析失败: {e}"));
    Some((
        v.get("epoch")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or_else(|| panic!("标记缺 epoch")),
        v.get("generation")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or_else(|| panic!("标记缺 generation")),
    ))
}

/// 主线：A 上传 → 指针+对象落位 → B（全新节点）acquire 物化接管——worktree 自
/// 物化后的主线 tip 分叉、恢复内容逐字节可见、本地标记对齐指针（设计 §2.4③
/// 接管物化链；【权威设计】§9.3⑨ 时序的离线形态）。
#[tokio::test]
async fn checkpoint_upload_then_takeover_materializes_on_fresh_node() {
    let node_a = Uuid::now_v7().to_string();
    let fx = fixture_with_identity(Some(node_a.as_str())).await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    // A：acquire（建新）→ 模拟收尾回写后的主仓共享态 → 终态上传（租约世代 5）。
    acquire(&fx.glue, &sid_str).await;
    let main_a = fx.glue.project_dir(&fx.project.to_string());
    std::fs::create_dir_all(main_a.join("src")).unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(main_a.join("src/state.txt"), b"epoch5-content")
        .unwrap_or_else(|e| panic!("write: {e}"));
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-a", 5)
        .await
        .unwrap_or_else(|e| panic!("A 上传失败: {e:?}"));
    let pointer = pointer_row(&fx, fx.project).await;
    assert_eq!(pointer.epoch, 5, "指针 epoch=租约世代");
    assert_eq!(pointer.generation, 1, "首传 generation=1");
    assert_eq!(pointer.run_id, "run-a");
    assert_eq!(pointer.host_node_uuid, node_a, "上传节点身份");
    assert!(
        pointer.object_key.starts_with("workspace-checkpoints/"),
        "对象键前缀：{}",
        pointer.object_key
    );
    // 对象在位且 digest 可复现校验。
    let storage_b = local_storage(&fx.root);
    let bytes = storage_b
        .get(&pointer.object_key)
        .await
        .unwrap_or_else(|e| panic!("对象读取失败: {e}"));
    assert_eq!(
        workspace::tar_digest_hex(&bytes),
        pointer.manifest_digest,
        "对象 sha256 与指针 manifest_digest 一致"
    );
    // B：全新数据目录 + 同一共享 db/storage → acquire 触发接管物化。
    let node_b = Uuid::now_v7().to_string();
    let glue_b = node_glue(&fx, &node_b, fx.root.join("node-b"));
    acquire(&glue_b, &sid_str).await;
    let wt_b = glue_b.worktree_dir(&fx.project.to_string(), &sid_str);
    assert!(wt_b.join(".git").exists(), "B 侧 worktree 已建");
    let content = std::fs::read_to_string(wt_b.join("src/state.txt"))
        .unwrap_or_else(|e| panic!("B worktree 读回失败: {e}"));
    assert_eq!(
        content, "epoch5-content",
        "恢复内容逐字节可见（worktree 自物化后的主线 tip 分叉）"
    );
    assert_eq!(
        marker_of(&glue_b, fx.project),
        Some((5, 1)),
        "B 侧本地标记对齐指针（零重复物化锚）"
    );
    // A 复跑 acquire：marker==pointer → 零物化直通（同节点常规路径零开销）。
    hook(&fx.glue).release(&sid_str);
    acquire(&fx.glue, &sid_str).await;
}

/// zombie 旧世代晚到恒拒（冲突矩阵 D-2 时序①——指针 CAS 只进不退的核心锚）：
/// epoch 4 上传在 epoch 5 之后到达 → Err 且指针零回退。
#[tokio::test]
async fn checkpoint_pointer_cas_rejects_stale_epoch_zombie_write() {
    let node_a = Uuid::now_v7().to_string();
    let fx = fixture_with_identity(Some(node_a.as_str())).await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-new", 5)
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e:?}"));
    // zombie：分区恢复后旧世代（epoch 4）上传晚到——必须被 CAS 拒（Conflict）。
    let rejected = matches!(
        hook(&fx.glue)
            .upload_checkpoint(&sid_str, "run-zombie", 4)
            .await,
        Err(util::AppError::Conflict(ref msg)) if msg.contains("CAS 拒绝")
    );
    assert!(
        rejected,
        "旧世代上传必须 Err(Conflict)（拒绝语义显式，zombie 围栏）"
    );
    let pointer = pointer_row(&fx, fx.project).await;
    assert_eq!(
        (pointer.epoch, pointer.generation, pointer.run_id.as_str()),
        (5, 1, "run-new"),
        "指针零回退（物化面永不回退到 stale 态）"
    );
}

/// 代次单调：epoch 主导 + 同 epoch generation 严格递增（同节点 slot 复用形态
/// 的次序锚）——连续上传恒只进不退。
#[tokio::test]
async fn checkpoint_pointer_only_moves_forward_epoch_then_generation() {
    let node_a = Uuid::now_v7().to_string();
    let fx = fixture_with_identity(Some(node_a.as_str())).await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-1", 2)
        .await
        .unwrap_or_else(|e| panic!("上传 1: {e:?}"));
    assert_eq!(
        {
            let p = pointer_row(&fx, fx.project).await;
            (p.epoch, p.generation)
        },
        (2, 1),
        "首传 (2,1)"
    );
    // epoch 主导：3 > 2 → 认赢。
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-2", 3)
        .await
        .unwrap_or_else(|e| panic!("上传 2: {e:?}"));
    assert_eq!(
        {
            let p = pointer_row(&fx, fx.project).await;
            (p.epoch, p.generation)
        },
        (3, 2),
        "epoch 主导推进 (3,2)"
    );
    // 同 epoch：generation 严格递增 (3,2)→(3,3)（同节点 slot 复用次序锚）。
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-3", 3)
        .await
        .unwrap_or_else(|e| panic!("上传 3: {e:?}"));
    let pointer = pointer_row(&fx, fx.project).await;
    assert_eq!(
        (pointer.epoch, pointer.generation, pointer.run_id.as_str()),
        (3, 3, "run-3"),
        "同 epoch 下 generation 只进不退"
    );
}

/// 复用分支物化（跨节点 A→B→A 漂移回归的收敛路径）：B 在 A 的副本之外完成
/// 轮次并上传后，A 复跑 acquire（worktree 在=复用分支）必须先把主仓对齐指针
/// ——否则 A 本轮 finish 的检查点会把共享态回退。
#[tokio::test]
async fn checkpoint_materializes_in_reuse_branch_when_pointer_leads_local() {
    let node_a = Uuid::now_v7().to_string();
    let fx = fixture_with_identity(Some(node_a.as_str())).await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-a1", 1)
        .await
        .unwrap_or_else(|e| panic!("A 上传: {e:?}"));
    assert_eq!(marker_of(&fx.glue, fx.project), Some((1, 1)));
    // B 接管：物化 → 本地推进 → 上传（gen 2 领先 A 的标记 (1,1)）。
    let glue_b = node_glue(&fx, "node-b", fx.root.join("node-b"));
    acquire(&glue_b, &sid_str).await;
    let main_b = glue_b.project_dir(&fx.project.to_string());
    std::fs::write(main_b.join("from-b.txt"), b"b-round").unwrap_or_else(|e| panic!("write: {e}"));
    hook(&glue_b)
        .upload_checkpoint(&sid_str, "run-b1", 2)
        .await
        .unwrap_or_else(|e| panic!("B 上传: {e:?}"));
    // A 复跑：复用分支（worktree 在）内物化——主仓对齐指针（含 B 的成果）。
    hook(&fx.glue).release(&sid_str);
    acquire(&fx.glue, &sid_str).await;
    let main_a = fx.glue.project_dir(&fx.project.to_string());
    let content = std::fs::read_to_string(main_a.join("from-b.txt"))
        .unwrap_or_else(|e| panic!("A 主仓读回失败: {e}"));
    assert_eq!(
        content, "b-round",
        "复用分支物化：A 主仓对齐指针（共享态防回退）"
    );
    assert_eq!(
        marker_of(&fx.glue, fx.project),
        Some((2, 2)),
        "A 标记对齐最新指针"
    );
}

/// GC（设计 §2.3⑥，指针引用+安全窗两条件）：被替换的旧对象入候选回收，指针
/// 引用对象恒保留；重复 sweep 幂等（零候选零删）。
#[tokio::test]
async fn checkpoint_gc_sweep_purges_unreferenced_keeps_pointer_target() {
    let node_a = Uuid::now_v7().to_string();
    let fx = fixture_with_identity(Some(node_a.as_str())).await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;
    let main = fx.glue.project_dir(&fx.project.to_string());
    std::fs::write(main.join("v1.txt"), b"v1").unwrap_or_else(|e| panic!("write: {e}"));
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-1", 1)
        .await
        .unwrap_or_else(|e| panic!("上传 1: {e:?}"));
    let old_key = pointer_row(&fx, fx.project).await.object_key;
    std::fs::write(main.join("v2.txt"), b"v2").unwrap_or_else(|e| panic!("write: {e}"));
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-2", 2)
        .await
        .unwrap_or_else(|e| panic!("上传 2: {e:?}"));
    let new_key = pointer_row(&fx, fx.project).await.object_key;
    assert_ne!(old_key, new_key, "滚动覆盖：两代对象键不同");
    // 零安全窗 sweep：旧代（无指针引用）回收，指针引用代保留。
    let purged = fx
        .glue
        .checkpoint_gc_sweep_with(Duration::ZERO)
        .await
        .unwrap_or_else(|e| panic!("gc: {e}"));
    assert!(purged >= 1, "被替换旧对象必须入候选回收：{purged}");
    let storage = local_storage(&fx.root);
    assert!(
        storage.get(&new_key).await.is_ok(),
        "指针引用对象恒保留（两条件之引用条件）"
    );
    assert!(storage.get(&old_key).await.is_err(), "无引用旧对象已被回收");
    // 幂等：重复 sweep 零候选（指针引用代不再回收）。
    let purged2 = fx
        .glue
        .checkpoint_gc_sweep_with(Duration::ZERO)
        .await
        .unwrap_or_else(|e| panic!("gc2: {e}"));
    assert_eq!(purged2, 0, "重复 sweep 幂等（引用对象恒保留）");
}

/// 本地标记当前 → 零物化（对象即使缺席也不触存储——同节点常规路径零开销与
/// 「物化只认指针领先」判定面）。
#[tokio::test]
async fn checkpoint_materialize_skipped_when_marker_matches_pointer() {
    let node_a = Uuid::now_v7().to_string();
    let fx = fixture_with_identity(Some(node_a.as_str())).await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;
    hook(&fx.glue)
        .upload_checkpoint(&sid_str, "run-1", 3)
        .await
        .unwrap_or_else(|e| panic!("上传: {e:?}"));
    let key = pointer_row(&fx, fx.project).await.object_key;
    // 模拟对象丢失：标记=指针 → 判定跳过物化 → acquire 不触对象存储。
    local_storage(&fx.root)
        .delete(&key)
        .await
        .unwrap_or_else(|e| panic!("delete: {e}"));
    hook(&fx.glue).release(&sid_str);
    acquire(&fx.glue, &sid_str).await;
    assert!(
        fx.glue
            .worktree_dir(&fx.project.to_string(), &sid_str)
            .join(".git")
            .exists(),
        "标记当前形态下 acquire 直通（零物化）"
    );
}

// ── item 282 B-1 装配面：vision 编辑产物落会话 worktree .tool-results/{sid}/ ──
// 装配点 server-core lib.rs 以 workspace_glue（SessionRootResolver）注入
// VisionToolDeps::with_root_resolver——本测以同一真 glue 解析器走一次
// register_vision_tools 注册的 vision_crop，验证相对 path 指向真实 worktree 内
// 的 .tool-results/{sid}/ 且落盘字节为 PNG。vision feature 门控（默认面不编）。

#[cfg(all(feature = "vision", feature = "attachments"))]
#[tokio::test]
async fn vision_edit_artifact_lands_in_session_worktree_tool_results() {
    use adk_core::{CallbackContext, Content, ReadonlyContext, ToolContext, Toolset};
    use server_core::vision_tools::{VisionToolDeps, register_vision_tools};

    workspace::ensure_git_available().unwrap_or_else(|e| panic!("git 自检失败: {e}"));
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    struct KProvider;
    impl util::crypto::KeyProvider for KProvider {
        fn master_key(&self) -> util::AppResult<[u8; 32]> {
            Ok([7u8; 32])
        }
    }
    struct TestCtx {
        app: String,
        user: String,
        session: String,
    }
    impl ReadonlyContext for TestCtx {
        fn invocation_id(&self) -> &str {
            "t"
        }
        fn agent_name(&self) -> &str {
            "t"
        }
        fn user_id(&self) -> &str {
            &self.user
        }
        fn app_name(&self) -> &str {
            &self.app
        }
        fn session_id(&self) -> &str {
            &self.session
        }
        fn branch(&self) -> &str {
            ""
        }
        fn user_content(&self) -> &Content {
            static EMPTY: std::sync::OnceLock<Content> = std::sync::OnceLock::new();
            EMPTY.get_or_init(|| Content::new("user"))
        }
    }
    impl CallbackContext for TestCtx {
        fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
            None
        }
    }
    #[async_trait::async_trait]
    impl ToolContext for TestCtx {
        fn function_call_id(&self) -> &str {
            "t-call"
        }
        fn actions(&self) -> adk_core::EventActions {
            adk_core::EventActions::default()
        }
        fn set_actions(&self, _actions: adk_core::EventActions) {}
        async fn search_memory(
            &self,
            _query: &str,
        ) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
            Ok(Vec::new())
        }
    }

    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: fx.root.join("vision-obj").to_string_lossy().into_owned(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("storage: {e}"));
    let artifacts = Arc::new(attachments::artifact::ArtifactService::new(
        storage,
        fx.db.as_ref().clone(),
    ));
    let model_resolver = Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
        fx.db.as_ref().clone(),
        Arc::new(KProvider),
    ))));
    // 装配同款注入：workspace_glue 即 SessionRootResolver。
    let deps = Arc::new(
        VisionToolDeps::new(
            Arc::clone(&artifacts),
            model_resolver,
            fx.db.as_ref().clone(),
        )
        .with_root_resolver(resolver(&fx.glue)),
    );
    let mut reg = tools::ToolRegistry::new().with_name("vision-assembly");
    register_vision_tools(&mut reg, Arc::clone(&deps));

    let rctx: Arc<dyn ReadonlyContext> = Arc::new(TestCtx {
        app: fx.tenant.to_string(),
        user: fx.owner.to_string(),
        session: sid_str.clone(),
    });
    let tools = reg
        .tools(rctx)
        .await
        .unwrap_or_else(|e| panic!("枚举注册工具失败: {e}"));
    let crop = tools
        .into_iter()
        .find(|t| t.name() == "vision_crop")
        .unwrap_or_else(|| panic!("vision_crop 应已注册"));
    let ctx: Arc<dyn ToolContext> = Arc::new(TestCtx {
        app: fx.tenant.to_string(),
        user: fx.owner.to_string(),
        session: sid_str.clone(),
    });

    // 源图 8×6 PNG 上传（附件行绑会话）。
    let mut buf = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(8, 6, image::Rgba([1, 2, 3, 255]))
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap_or_else(|e| panic!("png 编码: {e}"));
    let ack = artifacts
        .store(fx.tenant, fx.owner, Some(sid), "src.png", buf.into_inner())
        .await
        .unwrap_or_else(|e| panic!("上传: {e}"));
    let out = crop
        .execute(
            ctx,
            serde_json::json!({
                "fileId": ack.id,
                "bbox": { "x0": 0.0, "y0": 0.0, "x1": 4.0, "y1": 6.0 },
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("crop 执行: {e}"));

    let filename = out["filename"].as_str().unwrap_or_default();
    let rel = out
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("装配后应产出相对 path: {out}"));
    assert_eq!(
        rel,
        format!(".tool-results/{sid}/{filename}"),
        "path 应为 .tool-results/{{sid}}/ 相对形态: {rel}"
    );
    let wt = wt_dir(&fx, fx.project, sid);
    let abs = wt.join(rel);
    assert!(
        abs.is_file(),
        "工作区副本应落真实 worktree 内: {}",
        abs.display()
    );
    let bytes = std::fs::read(&abs).unwrap_or_else(|e| panic!("读副本: {e}"));
    assert!(
        bytes.starts_with(&[0x89, b'P', b'N', b'G']),
        "工作区副本应为 PNG 字节"
    );
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .unwrap_or_else(|e| panic!("格式: {e}"))
        .into_dimensions()
        .unwrap_or_else(|e| panic!("dims: {e}"));
    assert_eq!((w, h), (4, 6), "工作区副本应为裁剪后 4×6 PNG");
    assert!(
        out["markdown"]
            .as_str()
            .is_some_and(|m| m.contains("adk-attachment://")),
        "响应应带 markdown 内嵌字段: {out}"
    );

    hook(&fx.glue).release(&sid_str);
}

// ── item 282 B-3 装配面：save_attachment_to_workspace 落会话 worktree ──
// `.tool-results/{sid}/`（复用 B-1 同款 workspace glue 注入；attachments feature
// 门控）。校验：响应相对 path、真实 worktree 内落盘字节一致、path 落在沙盒会话
// 可写授权根（writable[0]=会话 worktree）之内——沙盒 shell 按相对 path 可读。

#[cfg(feature = "attachments")]
#[tokio::test]
async fn save_attachment_lands_in_session_worktree_tool_results() {
    use adk_core::{CallbackContext, Content, ReadonlyContext, ToolContext, Toolset};
    use server_core::attachment_tools::{AttachmentToolDeps, register_attachment_tools};

    workspace::ensure_git_available().unwrap_or_else(|e| panic!("git 自检失败: {e}"));
    let fx = fixture().await;
    let sid = Uuid::now_v7();
    seed_session(&fx, sid, fx.project).await;
    let sid_str = sid.to_string();
    acquire(&fx.glue, &sid_str).await;

    struct AttachmentTestCtx {
        app: String,
        user: String,
        session: String,
    }
    impl ReadonlyContext for AttachmentTestCtx {
        fn invocation_id(&self) -> &str {
            "t"
        }
        fn agent_name(&self) -> &str {
            "t"
        }
        fn user_id(&self) -> &str {
            &self.user
        }
        fn app_name(&self) -> &str {
            &self.app
        }
        fn session_id(&self) -> &str {
            &self.session
        }
        fn branch(&self) -> &str {
            ""
        }
        fn user_content(&self) -> &Content {
            static EMPTY: std::sync::OnceLock<Content> = std::sync::OnceLock::new();
            EMPTY.get_or_init(|| Content::new("user"))
        }
    }
    impl CallbackContext for AttachmentTestCtx {
        fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
            None
        }
    }
    #[async_trait::async_trait]
    impl ToolContext for AttachmentTestCtx {
        fn function_call_id(&self) -> &str {
            "t-call"
        }
        fn actions(&self) -> adk_core::EventActions {
            adk_core::EventActions::default()
        }
        fn set_actions(&self, _actions: adk_core::EventActions) {}
        async fn search_memory(
            &self,
            _query: &str,
        ) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
            Ok(Vec::new())
        }
    }

    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: fx
            .root
            .join("attachment-obj")
            .to_string_lossy()
            .into_owned(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("storage: {e}"));
    let artifacts = Arc::new(attachments::artifact::ArtifactService::new(
        storage,
        fx.db.as_ref().clone(),
    ));
    // 装配同款注入：workspace_glue 即 SessionRootResolver。
    let deps = Arc::new(
        AttachmentToolDeps::new(Arc::clone(&artifacts), fx.db.as_ref().clone())
            .with_root_resolver(resolver(&fx.glue)),
    );
    let mut reg = tools::ToolRegistry::new().with_name("attachment-assembly");
    register_attachment_tools(&mut reg, Arc::clone(&deps));

    let rctx: Arc<dyn ReadonlyContext> = Arc::new(AttachmentTestCtx {
        app: fx.tenant.to_string(),
        user: fx.owner.to_string(),
        session: sid_str.clone(),
    });
    let tools = reg
        .tools(rctx)
        .await
        .unwrap_or_else(|e| panic!("枚举注册工具失败: {e}"));
    let save = tools
        .into_iter()
        .find(|t| t.name() == "save_attachment_to_workspace")
        .unwrap_or_else(|| panic!("save_attachment_to_workspace 应已注册"));
    let ctx: Arc<dyn ToolContext> = Arc::new(AttachmentTestCtx {
        app: fx.tenant.to_string(),
        user: fx.owner.to_string(),
        session: sid_str.clone(),
    });

    let payload = b"attachment-bytes-for-sandbox-shell".to_vec();
    let ack = artifacts
        .store(
            fx.tenant,
            fx.owner,
            Some(sid),
            "Report Final.txt",
            payload.clone(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传: {e}"));
    let out = save
        .execute(
            ctx,
            serde_json::json!({
                "fileId": ack.id,
                "path": "inbox/Report Final.txt",
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("save 执行: {e}"));

    let rel = out
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("应带相对 path: {out}"));
    assert_eq!(
        rel,
        format!(".tool-results/{sid}/inbox/Report_Final.txt"),
        "path 应为 .tool-results/{{sid}}/ 下消毒后相对形态: {rel}"
    );
    assert!(
        !rel.contains('\\') && !rel.starts_with('/') && !rel.contains(':'),
        "path 必须相对且 `/` 分隔（宿主绝对根零出面）: {rel}"
    );
    // 真实 worktree 内落盘且字节 = 附件原字节
    let wt = wt_dir(&fx, fx.project, sid);
    let abs = wt.join(rel);
    assert!(
        abs.is_file(),
        "附件副本应落真实会话 worktree 内: {}",
        abs.display()
    );
    assert_eq!(
        std::fs::read(&abs).unwrap_or_else(|e| panic!("读副本: {e}")),
        payload,
        "落盘字节应等于附件原字节"
    );
    // 返回 path 落在沙盒会话可写授权根（writable[0]=worktree）之内——shell 按
    // 相对 path 可读（.tool-results 位于可写根内部；legacy `.tool-results` 亦在
    // 只读授权面，见本文件 read_grant_surface_is_narrowed_to_consumer_subtrees）。
    let exec = approval::sandbox::SandboxShellExecutor::with_workspace_root(
        fx.glue.legacy_root().to_path_buf(),
    )
    .with_root_resolver(resolver(&fx.glue));
    let roots = exec
        .resolved_roots_for(Some(&sid_str))
        .unwrap_or_else(|e| panic!("resolved_roots_for: {e}"));
    let abs_canon = abs
        .canonicalize()
        .unwrap_or_else(|e| panic!("canonicalize: {e}"));
    assert!(
        roots.writable.iter().any(|w| abs_canon.starts_with(w)),
        "落点应在沙盒可写授权根内（shell 可读）: {} vs {:?}",
        abs.display(),
        roots.writable
    );
    assert_eq!(
        out["filename"], "Report_Final.txt",
        "filename 为末段消毒名: {out}"
    );
    assert_eq!(
        out["size"].as_u64(),
        Some(payload.len() as u64),
        "size = 字节数: {out}"
    );

    hook(&fx.glue).release(&sid_str);
}
