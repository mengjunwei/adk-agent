//! workspace crate 全流程集成测试（真实 git，WSL/Windows 均须通过）——
//! cortex `crates/worktree/tests/flow.rs` 16 例全量移植（13 主干例 + 3 reports 例）。
//! 覆盖设计文档 §2.1/§2.4/§2.5 的核心路径：
//! 建仓 → 建 worktree → 收尾三通道（分支/回写/主线）→ 防线（大文件/symlink）→
//! excluded 二进制双通道 → 崩溃重放 → 收历史。
//! 纪律适配：unwrap/expect 全仓 deny——一律 `unwrap_or_else(|e| panic!(…))` 形态。

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use workspace::WorktreeManager;

fn mgr(root: &Path) -> WorktreeManager {
    WorktreeManager::new(root.to_path_buf(), 1024)
        .unwrap_or_else(|e| panic!("manager 构造失败: {e}"))
}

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

/// 无 git 依赖检查（纯环境前置；本机/CI 恒有 git——缺席静默跳过不报红）
fn require_git() {
    let ok = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        std::process::exit(0);
    }
}

fn setup(main: &Path) {
    std::fs::create_dir_all(main.join("src")).unwrap_or_else(|e| panic!("setup mkdir: {e}"));
    std::fs::write(main.join("src/a.txt"), "hello")
        .unwrap_or_else(|e| panic!("setup write a.txt: {e}"));
    std::fs::write(main.join("readme.md"), "doc")
        .unwrap_or_else(|e| panic!("setup write readme: {e}"));
}

/// 残缺 .git（进程被杀/中断留下的碎块，无 HEAD）不得被 exists() 误判「已初始化」
/// 跳过 init——现场：.git 只剩 info/，ensure 返回 Ok 但后续
/// worktree add 全炸「not a git repository」。修复后：HEAD 判有效性，init 幂等
/// 补全 + 走 fresh baseline，自愈且不丢已有文件。
#[test]
fn broken_git_dir_is_reinitialized_not_misjudged() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    // 现场复刻：残缺 .git（只有 write_exclude 建的 info/，无 HEAD/config/refs）
    std::fs::create_dir_all(main.join(".git/info"))
        .unwrap_or_else(|e| panic!("mkdir .git/info: {e}"));
    std::fs::write(main.join(".git/info/exclude"), "")
        .unwrap_or_else(|e| panic!("write exclude: {e}"));
    let m = mgr(&root);

    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    // init 已幂等补全（HEAD 是仓库最小标志）
    assert!(
        main.join(".git/HEAD").is_file(),
        "残缺 .git 应被 reinit 补全"
    );
    // fresh baseline 已提交（残缺仓库无既有提交，不丢内容）
    let commits = git(&main, &["rev-list", "--count", "HEAD"]);
    assert_eq!(commits, "1", "应恰好一个 baseline 提交");
    // 后续链路可正常建副本（旧 bug 在此炸 not a git repository）
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    assert_eq!(
        std::fs::read_to_string(wt.join("src/a.txt"))
            .unwrap_or_else(|e| panic!("read worktree file: {e}")),
        "hello",
        "工作文件经 baseline 进入副本"
    );
}

/// 空目录项目必须留下可解析的 HEAD：旧实现无内容可提交时跳过 baseline commit，
/// 留下 unborn HEAD → worktree add 报「fatal: invalid reference: HEAD」整条 run
/// 起不来。存量空仓（.git 已存在、无提交——旧版本残留）
/// fresh=false 永不进 baseline 分支，判定键必须换「HEAD 可解析」一并自愈。
/// （托管目录形态：空项目是合法输入，只能自己保证 HEAD 恒有效。）
#[test]
fn empty_project_and_legacy_unborn_repo_get_valid_head() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let m = mgr(&base.join("wt-root"));

    // ── 全新空项目：init 后无内容可提交，也要有有效 HEAD + 可建副本 ──
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap_or_else(|e| panic!("mkdir empty: {e}"));
    m.ensure_main_repo(&empty)
        .unwrap_or_else(|e| panic!("ensure_main_repo(empty): {e}"));
    let commits = git(&empty, &["rev-list", "--count", "HEAD"]);
    assert_eq!(commits, "1", "空目录项目应落空树基线提交");
    m.create_worktree(&empty, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree(empty): {e}"));
    assert!(m.worktree_dir("p1", "s1").join(".git").is_file());

    // ── 存量空仓（手工 init 不提交 = 旧版本残留现场）：ensure 自愈后可建副本 ──
    let legacy = base.join("legacy");
    std::fs::create_dir_all(&legacy).unwrap_or_else(|e| panic!("mkdir legacy: {e}"));
    git(&legacy, &["init", "--quiet"]);
    m.ensure_main_repo(&legacy)
        .unwrap_or_else(|e| panic!("ensure_main_repo(legacy): {e}"));
    let commits = git(&legacy, &["rev-list", "--count", "HEAD"]);
    assert_eq!(commits, "1", "存量 unborn 仓应被自愈");
    m.create_worktree(&legacy, "p2", "s2")
        .unwrap_or_else(|e| panic!("create_worktree(legacy): {e}"));
    assert!(m.worktree_dir("p2", "s2").join(".git").is_file());
}

#[test]
fn full_finish_flow_three_channels() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);

    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    assert!(main.join(".git").is_dir(), "主仓库应已 init");
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    assert!(wt.join(".git").is_file(), "worktree .git 应是指针文件");
    assert_eq!(
        std::fs::read_to_string(wt.join("src/a.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "hello"
    );

    // run：改一个、增一个、删一个
    std::fs::write(wt.join("src/a.txt"), "hello v2").unwrap_or_else(|e| panic!("write: {e}"));
    std::fs::write(wt.join("new.txt"), "brand new").unwrap_or_else(|e| panic!("write: {e}"));
    std::fs::remove_file(wt.join("readme.md")).unwrap_or_else(|e| panic!("remove: {e}"));

    let report = m
        .finish_run(&main, "p1", "s1", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));
    assert!(report.committed);
    assert!(!m.has_pending_writeback("p1", "s1"), "收尾完成标记应清除");
    assert!(m.last_finish_at("p1", "s1").is_some());

    // 通道一：分支 commit
    let subject = git(&wt, &["log", "-1", "--format=%s"]);
    assert!(
        subject.contains("adk session s1 run r1"),
        "分支轨迹: {subject}"
    );
    // 通道二：变更集回写（含删除同步）
    assert_eq!(
        std::fs::read_to_string(main.join("src/a.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "hello v2"
    );
    assert_eq!(
        std::fs::read_to_string(main.join("new.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "brand new"
    );
    assert!(!main.join("readme.md").exists(), "删除须同步到共享区");
    // 通道三：主线推进
    let main_log = git(&main, &["log", "--format=%s", "main"]);
    assert!(
        main_log.lines().any(|l| l.contains("adk sync")),
        "主线应有 sync commit: {main_log}"
    );
    assert_eq!(
        std::fs::read_to_string(main.join("src/a.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "hello v2",
        "主线工作树应与共享区一致"
    );
}

#[test]
fn finish_keeps_tool_results_and_drops_other_tmp() {
    // run 收尾清 `.adk-tmp` 但保留 `tool-results/`：工具结果原文要跨轮可 `cp`
    // （查值/同比/归因/出报告各是一轮）；其余会话临时区照清，且保留的文件
    // 不进提交与共享区。
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    std::fs::create_dir_all(wt.join(".adk-tmp/s1/tmp")).unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(wt.join(".adk-tmp/s1/tmp/scratch"), "x")
        .unwrap_or_else(|e| panic!("write: {e}"));
    std::fs::create_dir_all(wt.join(".adk-tmp/tool-results"))
        .unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(wt.join(".adk-tmp/tool-results/call_1.json"), "{}")
        .unwrap_or_else(|e| panic!("write: {e}"));

    m.finish_run(&main, "p1", "s1", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));

    assert!(
        wt.join(".adk-tmp/tool-results/call_1.json").exists(),
        "tool-results 应跨 run 保留"
    );
    assert!(!wt.join(".adk-tmp/s1").exists(), "会话临时区其余条目应清掉");
    let tracked = git(&wt, &["ls-files", ".adk-tmp"]);
    assert!(tracked.trim().is_empty(), "落盘文件不得被提交: {tracked}");
    assert!(!main.join(".adk-tmp").exists(), "落盘文件不得回写共享区");
}

#[test]
fn excluded_binary_not_in_branch_but_delivered_and_seeded() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    std::fs::write(main.join("model.bin"), "weights-v1").unwrap_or_else(|e| panic!("write: {e}"));
    let m = mgr(&root);

    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    // 基线 commit 不含二进制（exclude 后缀）
    let tracked = git(&main, &["ls-files"]);
    assert!(
        !tracked.contains("model.bin"),
        "二进制不应入 git:\n{tracked}"
    );

    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    // 种子复制：新会话可见既有二进制
    assert_eq!(
        std::fs::read_to_string(wt.join("model.bin")).unwrap_or_else(|e| panic!("read: {e}")),
        "weights-v1",
        "excluded 二进制应从共享区种子复制进新 worktree"
    );

    // run：修改二进制（长度不同——同刻同尺寸写入撞 mtime 粒度是基线法的
    // 已知残留（设计 §8.2）；测试走确定性路径）
    std::fs::write(wt.join("model.bin"), "weights-v2!").unwrap_or_else(|e| panic!("write: {e}"));
    let report = m
        .finish_run(&main, "p1", "s1", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));
    assert!(report.written_back >= 1);
    // 二进制不进分支
    let tracked = git(&wt, &["ls-files"]);
    assert!(
        !tracked.contains("model.bin"),
        "二进制不应入分支:\n{tracked}"
    );
    // 但回写送达共享区
    assert_eq!(
        std::fs::read_to_string(main.join("model.bin")).unwrap_or_else(|e| panic!("read: {e}")),
        "weights-v2!"
    );

    // 新会话 s2：种子拿到 v2
    m.create_worktree(&main, "p1", "s2")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt2 = m.worktree_dir("p1", "s2");
    assert_eq!(
        std::fs::read_to_string(wt2.join("model.bin")).unwrap_or_else(|e| panic!("read: {e}")),
        "weights-v2!"
    );
}

#[test]
fn large_file_and_symlink_evicted_but_not_exfiltrated() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root); // 阈值 1024 字节
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");

    // 大文件（>1024B，自定义后缀，exclude 拦不住）+ 指向墙外 secret 的 symlink
    let big = vec![b'x'; 4096];
    std::fs::write(wt.join("custom.data"), &big).unwrap_or_else(|e| panic!("write: {e}"));
    let secret = base.join("secret.txt");
    std::fs::write(&secret, "TOP-SECRET").unwrap_or_else(|e| panic!("write: {e}"));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, wt.join("link.out"))
        .unwrap_or_else(|e| panic!("symlink: {e}"));
    #[cfg(windows)]
    {
        // Windows 需特权建 symlink；跳过链接断言（出列逻辑在 unix CI 覆盖）
        std::fs::write(wt.join("link.out"), "plain").unwrap_or_else(|e| panic!("write: {e}"));
    }

    let report = m
        .finish_run(&main, "p1", "s1", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));
    // 出列清单非空（至少大文件）
    assert!(
        report.evicted.iter().any(|p| p.contains("custom.data")),
        "大文件应被出列: {:?}",
        report.evicted
    );
    // 不进分支
    let tracked = git(&wt, &["ls-files"]);
    assert!(!tracked.contains("custom.data"), "出列文件不应入分支");
    #[cfg(unix)]
    assert!(!tracked.contains("link.out"), "symlink 不应入分支");
    // 大文件仍送达共享区（防线不能吞成果）
    assert_eq!(
        std::fs::read(main.join("custom.data")).unwrap_or_else(|e| panic!("read: {e}")),
        big
    );
    // symlink 不回写（防外泄：共享区不得出现 secret 内容或链接）
    #[cfg(unix)]
    {
        assert!(!main.join("link.out").exists(), "symlink 不得回写落地");
        let dst_is_secret = std::fs::read_to_string(main.join("link.out"))
            .map(|c| c.contains("TOP-SECRET"))
            .unwrap_or(false);
        assert!(!dst_is_secret, "外泄通道必须关闭");
    }
}

#[test]
fn pending_writeback_replay_recovers_crash_window() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");

    // 模拟 run 改动后、收尾半途崩溃：标记在（含清单），commit 未发生
    std::fs::write(wt.join("crash.txt"), "survived").unwrap_or_else(|e| panic!("write: {e}"));
    let head = git(&wt, &["rev-parse", "HEAD"]);
    let meta = m.meta_dir("p1", "s1");
    std::fs::create_dir_all(&meta).unwrap_or_else(|e| panic!("mkdir meta: {e}"));
    std::fs::write(
        meta.join("pending-writeback"),
        serde_json::json!({
            "v": 1,
            "start_head": head,
            "changes": [{"p": "crash.txt", "op": "C"}]
        })
        .to_string(),
    )
    .unwrap_or_else(|e| panic!("write marker: {e}"));

    assert!(m.has_pending_writeback("p1", "s1"));
    assert!(
        m.replay_pending_writeback(&main, "p1", "s1")
            .unwrap_or_else(|e| panic!("replay: {e}"))
    );
    assert_eq!(
        std::fs::read_to_string(main.join("crash.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "survived",
        "重放应把崩溃前变更送达共享区"
    );
    assert!(!m.has_pending_writeback("p1", "s1"), "重放完成应清标记");
    // 主线推进也应由重放补齐
    let main_log = git(&main, &["log", "--format=%s", "main"]);
    assert!(main_log.lines().any(|l| l.contains("adk sync")));
}

#[test]
fn harvest_squashes_main_compresses_stale_and_drops_deleted() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "alive")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    m.create_worktree(&main, "p1", "ghost")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt_alive = m.worktree_dir("p1", "alive");
    let wt_ghost = m.worktree_dir("p1", "ghost");

    std::fs::write(wt_alive.join("f.txt"), "alive work").unwrap_or_else(|e| panic!("write: {e}"));
    m.finish_run(&main, "p1", "alive", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));
    std::fs::write(wt_ghost.join("g.txt"), "ghost work").unwrap_or_else(|e| panic!("write: {e}"));
    m.finish_run(&main, "p1", "ghost", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));

    // 主线历史 >1（baseline + sync×2）
    let count: u32 = git(&main, &["rev-list", "main", "--count"])
        .parse()
        .unwrap_or_else(|e| panic!("parse rev-list count: {e}"));
    assert!(count > 1, "收历史前主线应有多提交: {count}");

    // 固定串行序「先淘汰、后收历史」：ghost 会话删除走淘汰路径
    // 收走副本，分支才删得掉（git 拒绝删仍被 worktree checkout 的分支）
    m.remove_worktree(&main, "p1", "ghost")
        .unwrap_or_else(|e| panic!("remove_worktree: {e}"));

    // ghost 会话删除（保留 alive）→ 收历史：ghost 分支立即删（retain=0），
    // alive 分支陈旧（stale=0 且 last_finish 在）→ 压成无父单提交
    let live: HashSet<String> = ["alive".to_owned()].into_iter().collect();
    m.harvest(
        &main,
        "p1",
        &live,
        std::time::Duration::ZERO,
        std::time::Duration::ZERO,
    )
    .unwrap_or_else(|e| panic!("harvest: {e}"));

    assert_eq!(
        git(&main, &["rev-list", "main", "--count"]),
        "1",
        "主线应收成单提交: {}",
        git(&main, &["log", "--format=%s", "main"])
    );
    let branches = git(&main, &["branch", "--format=%(refname:short)"]);
    assert!(
        branches.contains("adk/session-alive"),
        "活会话分支保留: {branches}"
    );
    assert!(
        !branches.contains("ghost"),
        "已删会话分支应清除: {branches}"
    );
    // 压缩后的 alive 分支 = 无父单提交（引用链断开，gc 才有效）
    assert_eq!(
        git(&main, &["rev-list", "adk/session-alive", "--count"]),
        "1",
        "陈旧分支应收成无父单提交"
    );
    // 工作树成果不受影响
    assert_eq!(
        std::fs::read_to_string(wt_alive.join("f.txt")).unwrap_or_else(|e| panic!("read: {e}")),
        "alive work"
    );
}

#[test]
fn harvest_converges_dirty_main() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    // 模拟「回写完成、主线推进半途崩溃」：共享区文件变了但无 commit
    std::fs::write(main.join("stray.txt"), "drift").unwrap_or_else(|e| panic!("write: {e}"));
    let live: HashSet<String> = HashSet::new();
    m.harvest(
        &main,
        "p1",
        &live,
        std::time::Duration::ZERO,
        std::time::Duration::ZERO,
    )
    .unwrap_or_else(|e| panic!("harvest: {e}"));
    let status = git(&main, &["status", "--porcelain", "--untracked-files=no"]);
    assert!(status.is_empty(), "脏主线应收敛: {status}");
    assert!(main.join("stray.txt").exists());
}

#[test]
fn remove_worktree_backfills_dirty_scene() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    // 中断现场（未 commit 增量）
    std::fs::write(wt.join("half.txt"), "unfinished").unwrap_or_else(|e| panic!("write: {e}"));

    m.remove_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("remove_worktree: {e}"));
    assert!(!wt.exists(), "worktree 应已移除");
    assert!(!m.meta_dir("p1", "s1").exists(), "元数据应已清理");
    // 增量进分支（续跑从分支 tip 重建可恢复）
    let msg = git(&main, &["log", "-1", "--format=%s", "adk/session-s1"]);
    assert!(msg.contains("evict backfill"), "补收尾 commit: {msg}");
}

#[test]
fn idle_eviction_marker_and_prune_defense() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    // 手动裸删目录（残留注册）→ prune 后重建应成功
    std::fs::remove_dir_all(&wt).unwrap_or_else(|e| panic!("rmdir: {e}"));
    m.prune(&main).unwrap_or_else(|e| panic!("prune: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    assert!(m.worktree_dir("p1", "s1").join(".git").exists());
}

/// 无变更收尾：committed=false 但标记/主线/last_finish 语义完好（幂等空跑）。
#[test]
fn no_change_finish_is_noop_clean() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let report = m
        .finish_run(&main, "p1", "s1", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));
    assert!(!report.committed, "无 tracked 变更不应产生 commit");
    assert!(!m.has_pending_writeback("p1", "s1"));
    assert!(m.last_finish_at("p1", "s1").is_some());
    let log = git(&main, &["log", "--format=%s", "main"]);
    assert!(
        !log.lines().any(|l| l.contains("adk sync")),
        "无变更不推主线: {log}"
    );
}

#[test]
fn newline_filename_writeback() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    // 特殊字符文件名（-z 解析的关键回归）：换行名是 NUL 分隔最锐利的形态，
    // 但 Windows 文件名语法不收换行（os error 123）——unix 走换行名原样，
    // Windows 走空格+Unicode+引号的合法怪名（同为非 -z 解析必错乱形态）
    let name = if cfg!(windows) {
        "line1 中文 spaced name.txt"
    } else {
        "line1\nline2.txt"
    };
    std::fs::write(wt.join(name), "weird").unwrap_or_else(|e| panic!("write: {e}"));
    let report = m
        .finish_run(&main, "p1", "s1", "r1")
        .unwrap_or_else(|e| panic!("finish_run: {e}"));
    assert!(report.committed);
    assert_eq!(
        std::fs::read_to_string(main.join(name)).unwrap_or_else(|e| panic!("read: {e}")),
        "weird"
    );
}

// ── 共享区 reports/ 配额与保留 ──────────────────────────────────────────────

fn mk_report_dir(main: &Path, name: &str, bytes: usize, age_secs: u64) {
    let d = main.join("reports").join(name);
    std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let f = d.join("report.html");
    std::fs::write(&f, vec![b'x'; bytes]).unwrap_or_else(|e| panic!("write: {e}"));
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap_or_else(|e| panic!("open: {e}"))
        .set_modified(t)
        .unwrap_or_else(|e| panic!("set_modified: {e}"));
}

#[test]
fn reports_quota_evicts_oldest_first_and_keeps_newest() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let main = tmp.path().join("main");
    mk_report_dir(&main, "oldest", 1000, 3 * 86400);
    mk_report_dir(&main, "middle", 1000, 2 * 86400);
    mk_report_dir(&main, "newest", 1000, 0);
    // 上限 2500：总 3000 → 只淘汰最旧的 1 个
    let p = workspace::prune_reports(
        &main,
        workspace::ReportsPolicy {
            max_bytes: 2500,
            retention_secs: 0,
        },
        std::time::SystemTime::now(),
    );
    assert_eq!(p.removed, vec!["oldest".to_string()]);
    assert_eq!(p.freed_bytes, 1000);
    assert_eq!(p.kept_bytes, 2000);
    assert!(!main.join("reports/oldest").exists());
    assert!(main.join("reports/middle").exists() && main.join("reports/newest").exists());
    // 上限 1500：仍超 → 再淘汰 middle，但最新一个恒保留（不再往下删）
    let p = workspace::prune_reports(
        &main,
        workspace::ReportsPolicy {
            max_bytes: 1500,
            retention_secs: 0,
        },
        std::time::SystemTime::now(),
    );
    assert_eq!(p.removed, vec!["middle".to_string()]);
    assert!(main.join("reports/newest").exists(), "最新一个恒保留");
    // 不设上限 + 不设保留：什么都不动
    let p = workspace::prune_reports(
        &main,
        workspace::ReportsPolicy::default(),
        std::time::SystemTime::now(),
    );
    assert!(p.removed.is_empty());
}

#[test]
fn reports_retention_removes_only_expired() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let main = tmp.path().join("main");
    mk_report_dir(&main, "old", 10, 3 * 86400);
    mk_report_dir(&main, "fresh", 10, 0);
    let p = workspace::prune_reports(
        &main,
        workspace::ReportsPolicy {
            max_bytes: 0,
            retention_secs: 86400,
        },
        std::time::SystemTime::now(),
    );
    assert_eq!(p.removed, vec!["old".to_string()]);
    assert!(main.join("reports/fresh").exists());
    // 只剩一个目录且已过期：仍不删（恒保留最新一个）
    let p = workspace::prune_reports(
        &main,
        workspace::ReportsPolicy {
            max_bytes: 0,
            retention_secs: 1,
        },
        std::time::SystemTime::now() + std::time::Duration::from_secs(86400 * 10),
    );
    assert!(p.removed.is_empty(), "{p:?}");
}

/// 收尾路径：回写后、主线推进前执行清理，删除随 sync commit 进主线
#[test]
fn finish_run_commits_reports_prune_to_main() {
    require_git();
    let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let base = tmp.path();
    let main = base.join("main");
    let root = base.join("wt-root");
    setup(&main);
    let m = mgr(&root);
    m.ensure_main_repo(&main)
        .unwrap_or_else(|e| panic!("ensure_main_repo: {e}"));
    m.create_worktree(&main, "p1", "s1")
        .unwrap_or_else(|e| panic!("create_worktree: {e}"));
    let wt = m.worktree_dir("p1", "s1");
    mk_report_dir(&main, "stale-a", 1000, 86400);
    mk_report_dir(&main, "stale-b", 1000, 3600);
    // 本轮产出 reports/new/（1000 B）：总 3000 > 上限 1500 → 淘汰 stale-a、stale-b，保留 new
    std::fs::create_dir_all(wt.join("reports/new")).unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(wt.join("reports/new/report.html"), vec![b'y'; 1000])
        .unwrap_or_else(|e| panic!("write: {e}"));

    let report = m
        .finish_run_with_policy(
            &main,
            "p1",
            "s1",
            "r1",
            workspace::ReportsPolicy {
                max_bytes: 1500,
                retention_secs: 0,
            },
        )
        .unwrap_or_else(|e| panic!("finish_run_with_policy: {e}"));
    assert_eq!(
        report.reports_pruned,
        vec!["stale-a".to_string(), "stale-b".to_string()]
    );
    assert!(!main.join("reports/stale-a").exists());
    assert!(
        main.join("reports/new/report.html").exists(),
        "本轮产出恒保留"
    );
    let tracked = git(&main, &["ls-files", "reports"]);
    assert!(tracked.contains("reports/new/report.html"), "{tracked}");
    assert!(
        !tracked.contains("stale"),
        "被淘汰的不得仍被主线跟踪: {tracked}"
    );
}
