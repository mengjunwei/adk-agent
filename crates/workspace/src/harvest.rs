//! 定期收历史：主线 squash + 会话分支收压 + gc——防 `.git` 无限膨胀。
//! 只 squash 不 gc 等于白做（旧对象只是「不可达」仍占磁盘）；
//! 只压主线不压分支也等于白做（分支的分叉 parent 链引用着旧主线 commit，
//! 旧历史仍「可达」，gc 清不掉）。
//!
//! 触发约束（调用方保证）：project 无任何在飞 run（prune 与并发写入有经典竞态，
//! 本设计按 project 仓库隔离 + 无在飞前置约束消除之），且与「会话删除」路径
//! 同锁互斥（删除的补 commit/删 worktree 与收压的 update-ref 竞争同一分支）。
//! cortex `crates/worktree/src/harvest.rs` 的移植面：错误出口 util::AppError、
//! 提交信息族 `adk …`。

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;
use std::time::SystemTime;

use util::AppError;
use util::AppResult;

use crate::GitOperation;
use crate::WorktreeManager;
use crate::git::git_output;
use crate::git::git_stdout_metadata;
use crate::sid_from_branch;

/// 对单个主仓库执行收历史三步。`live_sessions` = 仍存在的会话 id 集合
/// （调用方查库；已删除会话的分支留 `branch_retain` 后悔窗后删除）。
pub(crate) fn harvest(
    mgr: &WorktreeManager,
    main_dir: &Path,
    pid: &str,
    live_sessions: &HashSet<String>,
    branch_retain: Duration,
    stale_after: Duration,
) -> AppResult<()> {
    if !main_dir.join(".git").exists() {
        return Ok(()); // 从未跑过 worktree run 的 project：无事可做
    }
    // 0. 脏主线收敛：finish 半途崩溃的「已回写未推进」兜底（失败语义
    //    最后一条——主仓库脏状态补 commit 收敛）
    if let Ok(out) = git_output(
        main_dir,
        GitOperation::WorkingTree,
        ["status", "--porcelain", "--untracked-files=no"],
    ) && !out.stdout.is_empty()
    {
        let mut warned = Vec::new();
        crate::finish::advance_main(main_dir, "harvest", &mut warned);
        for w in &warned {
            tracing::warn!("[worktree] 收历史脏主线收敛告警 project={pid}: {w}");
        }
    }

    // 1. 主线 squash：整条 sync commit 历史压成单个「当前状态」无父提交——
    //    主线只承载共享区权威状态，轨迹价值在会话分支。用底层命令
    //    （commit-tree + update-ref）而非 checkout --orphan：零接触工作树与
    //    index（与并发收尾无交错面），且无 parent = 引用链真正断开，gc 才清得掉。
    let head_branch = git_stdout_metadata(main_dir, ["rev-parse", "--abbrev-ref", "HEAD"])?;
    if head_branch == "HEAD" {
        tracing::warn!("[worktree] 主仓库 HEAD 游离，跳过主线 squash project={pid}");
    } else {
        git_output(main_dir, GitOperation::WorkingTree, ["add", "-A"])?;
        let tree = git_stdout_metadata(main_dir, ["write-tree"])?;
        let new = git_stdout_metadata(
            main_dir,
            [
                "commit-tree",
                tree.as_str(),
                "-m",
                "adk baseline (history squashed)",
            ],
        )?;
        git_output(
            main_dir,
            GitOperation::Metadata,
            [
                "update-ref",
                &format!("refs/heads/{head_branch}"),
                new.as_str(),
            ],
        )
        .map_err(|e| {
            AppError::Internal(format!("主线 squash update-ref 失败 project={pid}: {e}"))
        })?;
    }

    // 2. 会话分支收压（枚举全部 heads 后前缀过滤——for-each-ref 的 pattern
    //    前缀匹配要求结尾在 `/` 处，`adk/session-` 以 `-` 结尾会匹配不到）
    let refs_out = git_output(
        main_dir,
        GitOperation::Metadata,
        [
            "for-each-ref",
            "refs/heads/",
            "--format=%(refname:short)%09%(committerdate:unix)",
        ],
    )?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stdout = String::from_utf8_lossy(&refs_out.stdout);
    for line in stdout.lines() {
        let Some((name, ts)) = line.split_once('\t') else {
            continue;
        };
        let Ok(ts) = ts.trim().parse::<u64>() else {
            continue;
        };
        let Some(sid) = sid_from_branch(name) else {
            continue;
        };
        if live_sessions.contains(sid) {
            // 活跃会话分支陈旧化压缩：近期轨迹保留，陈旧轨迹压平
            // （「完整轨迹」承诺收窄为「近期轨迹」——设计 §8.2 已知取舍）。
            let stale = mgr
                .last_finish_at(pid, sid)
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| now.saturating_sub(d.as_secs()) >= stale_after.as_secs())
                .unwrap_or(false);
            if !stale {
                continue;
            }
            let wt = mgr.worktree_dir(pid, sid);
            if !wt.join(".git").exists() || mgr.worktree_dirty(&wt) {
                continue; // 副本不在本节点（漂移）或中断现场：跳过不压也不阻塞其余
            }
            let tree = match git_stdout_metadata(
                main_dir,
                ["rev-parse", &format!("refs/heads/{name}^{{tree}}")],
            ) {
                Ok(t) => t,
                Err(_) => continue,
            };
            let new = match git_stdout_metadata(
                main_dir,
                [
                    "commit-tree",
                    tree.as_str(),
                    "-m",
                    &format!("adk session {sid} (compressed)"),
                ],
            ) {
                Ok(n) => n,
                Err(_) => continue,
            };
            if let Err(e) = git_output(
                main_dir,
                GitOperation::Metadata,
                ["update-ref", &format!("refs/heads/{name}"), new.as_str()],
            ) {
                tracing::warn!("[worktree] 分支收压失败 {name}: {e}");
            }
        } else if now.saturating_sub(ts) >= branch_retain.as_secs() {
            // 已删除会话的分支：后悔窗过后删除（工作区删除路径已先收走副本）
            if let Err(e) = git_output(main_dir, GitOperation::Metadata, ["branch", "-D", name]) {
                tracing::warn!("[worktree] 删已删会话分支失败 {name}: {e}");
            }
        }
    }

    // 3. gc 收尾：不可达对象真正释放
    let _ = git_output(
        main_dir,
        GitOperation::Metadata,
        ["reflog", "expire", "--expire=now", "--all"],
    );
    if let Err(e) = git_output(
        main_dir,
        GitOperation::Metadata,
        ["gc", "--prune=now", "--quiet"],
    ) {
        tracing::warn!("[worktree] gc 失败 project={pid}: {e}");
    }
    Ok(())
}
