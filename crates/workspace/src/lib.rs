//! 会话级 git worktree 隔离 —— item229 P1 基座：cortex `crates/worktree`
//! （直移 codex `codex-rs/worktree` + cortex 收尾/收历史增强）的本仓移植面。
//!
//! 相对 cortex 的移植适配（其余逐行保留）：
//! - 错误出口 `util::AppError`（本仓唯一错误出口纪律——替代 cortex 的 anyhow）；
//! - 会话分支前缀 `adk/session-`、commit 身份 `adk-agent`（D2）、提交信息族
//!   `adk baseline` / `adk session {sid} run {run}` / `adk sync {sid}`；
//! - 框架文件排除清单 `.adk-gen` / `.adk-tmp` / `.tool-results`（本仓 tool-results
//!   落点约定，P3 迁移挂载前的 git 排除面预置）；
//! - 目录组织对齐终版设计两层五根：项目主仓 `{data}/projects/{pid}`（调用方传入）、
//!   会话 worktree `{root}/{pid}/{sid}`（root=`{data}/worktrees`）——两根分离
//!   （worktree 目录若在主仓工作树内会被主线 `add -A` 吞进 git）。
//! - P2-C1 集群检查点（`checkpoint`，集群批次 2 设计 §2.3）：主仓文件树 tar
//!   打包/恢复（manifest 身份链 + zip-slip 防线）——非 cortex 移植面，本仓新增。
//!
//! 本 crate 全部为**同步** git/文件 IO——调用方负责 `spawn_blocking`（acquire
//! 锁内可 await spawn_blocking，勿直接阻塞 async 执行器）。

mod checkpoint;
mod finish;
mod git;
mod harvest;
mod walk;

use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use util::AppError;
use util::AppResult;

pub use checkpoint::{
    CheckpointManifest, MANIFEST_ENTRY, MANIFEST_VERSION, pack_main_repo_to_tar, read_manifest,
    restore_main_repo_from_tar, tar_digest_hex, verify_manifest_identity,
};
pub use finish::{ReportsPolicy, ReportsPrune, commit_main_changes, prune_reports};
pub use git::ensure_git_available;

use git::GitOperation;
use git::git_output;

/// 主线分支名（`init.defaultBranch=main` 保证恒定）。
pub const MAIN_BRANCH: &str = "main";
/// 会话分支前缀；分支 = 会话在本节点的近期轨迹（收历史会把陈旧轨迹压平）。
pub const SESSION_BRANCH_PREFIX: &str = "adk/session-";

/// 构建产物目录类排除：不进 git、**不回写**（垃圾，送达共享区只会撑爆快照）。
/// 与 `.git/info/exclude` 的目录段和 [`walk`] 的跳过规则三处同源自列。
pub const BUILD_DIR_EXCLUDES: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "bin",
    "obj",
    "__pycache__",
    ".venv",
    "venv",
    ".next",
    ".turbo",
    ".cache",
    "vendor",
];

/// 大二进制后缀类排除：不进 git、**回写照常**（用户成果，经变更集回写送达；
/// 不进 git 故分支轨迹查不到其版本史，容灾由集群 checkpoint + 产物对象存储
/// 承担——设计 ADR-04 缺口条）。匹配为文件名小写后缀（`foo.TAR.GZ` 命中 `.tar.gz`）。
pub const BINARY_SUFFIX_EXCLUDES: &[&str] = &[
    // 压缩包/镜像
    ".zip",
    ".tar",
    ".tar.gz",
    ".tgz",
    ".tar.bz2",
    ".tbz2",
    ".tar.xz",
    ".txz",
    ".7z",
    ".rar",
    ".zst",
    ".gz",
    ".bz2",
    ".xz",
    ".iso",
    ".img",
    ".dmg",
    // 模型/权重/数据集
    ".bin",
    ".dat",
    ".model",
    ".onnx",
    ".pt",
    ".pth",
    ".ckpt",
    ".safetensors",
    ".gguf",
    ".ggml",
    ".parquet",
    ".arrow",
    ".feather",
    ".h5",
    ".hdf5",
    ".npy",
    ".npz",
    ".idx",
    // 媒体/图片（二进制 blob，git 存原字节会快速膨胀）
    ".mp4",
    ".mov",
    ".avi",
    ".mkv",
    ".webm",
    ".wmv",
    ".flv",
    ".mp3",
    ".wav",
    ".flac",
    ".aac",
    ".ogg",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".webp",
    ".bmp",
    ".tiff",
    ".ico",
    ".heic",
    ".avif",
    ".psd",
    ".ai",
    // 可执行/库/包
    ".exe",
    ".msi",
    ".dll",
    ".so",
    ".dylib",
    ".jar",
    ".war",
    ".class",
    ".pyc",
    ".whl",
    ".gem",
    ".deb",
    ".rpm",
    ".apk",
    ".ipa",
    // 数据库/大文档
    ".db",
    ".sqlite",
    ".sqlite3",
    ".mdb",
    ".bak",
];

/// 框架自身文件：不进 git、不回写。`.tool-results` 是本仓工具结果落盘约定
/// （`{wt}/.tool-results/{session}/`，P3 迁移挂载——设计 §四）；`.adk-tmp` 为
/// 会话临时区约定（收尾清理保留其下 `tool-results/`，见 finish.rs）。
pub const FRAMEWORK_EXCLUDES: &[&str] = &[".adk-gen", ".adk-tmp", ".tool-results"];

/// 一次收尾的报告（失败不硬抛——逐条 warn 由调用方决定中断与否）。
#[derive(Debug, Default)]
pub struct FinishReport {
    /// 本轮是否产生了分支 commit（无跟踪文件变更时为 false，回写仍照常）。
    pub committed: bool,
    /// 回写共享区的文件数。
    pub written_back: usize,
    /// 大文件防线/symlink 出列的条目（不进分支，经回写送达）。
    pub evicted: Vec<String>,
    /// 共享区 `reports/` 本次被清理的子目录名（配额/保留策略，见 `prune_reports`）。
    pub reports_pruned: Vec<String>,
    /// 非致命告警（逐文件失败等）。
    pub warned: Vec<String>,
}

/// 会话 worktree 管理器（每 project 一个主仓库，每会话一个 worktree + 元数据区）。
#[derive(Clone, Debug)]
pub struct WorktreeManager {
    /// 受管根：`{data}/worktrees`（绝对路径）。
    root: PathBuf,
    /// 大文件防线阈值（单文件字节数，staged 中超阈者出列不进分支）。
    pub(crate) large_file_bytes: u64,
}

impl WorktreeManager {
    /// 由数据目录构造：受管根 = `{data_dir}/worktrees`（设计两层五根的会话层根）。
    pub fn under_data_dir(data_dir: &Path, large_file_bytes: u64) -> AppResult<Self> {
        Self::new(data_dir.join("worktrees"), large_file_bytes)
    }

    pub fn new(root: PathBuf, large_file_bytes: u64) -> AppResult<Self> {
        if !root.is_absolute() {
            return Err(AppError::Internal(
                "managed worktree root must be an absolute path".into(),
            ));
        }
        Ok(Self {
            root,
            large_file_bytes,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 会话 worktree 目录：`{root}/{pid}/{sid}`。
    pub fn worktree_dir(&self, pid: &str, sid: &str) -> PathBuf {
        self.root.join(pid).join(sid)
    }

    /// 会话元数据区：`{root}/{pid}/{sid}.meta`（worktree 的兄弟目录——
    /// **刻意不放 worktree 内**：`git add -A` 会把它提交进分支；放外面天然
    /// 免提交、免快照，且随 `{pid}/` 整层级联消亡）。
    pub fn meta_dir(&self, pid: &str, sid: &str) -> PathBuf {
        self.root.join(pid).join(format!("{sid}.meta"))
    }

    /// project 的 worktree 层：`{root}/{pid}`（project 删除时整层级联删）。
    pub fn project_layer(&self, pid: &str) -> PathBuf {
        self.root.join(pid)
    }

    /// 回写临时区（`{root}/{pid}/.tmp-writeback`）：单文件「临时文件 + rename」
    /// 原子落盘的暂存位——放主仓库外，重拉/清理互不干扰，crash 残留不污染 git。
    pub(crate) fn writeback_tmp_dir(&self, pid: &str) -> PathBuf {
        self.root.join(pid).join(".tmp-writeback")
    }

    /// 列出 project 下全部会话 worktree（sid 列表）——后台维护任务扫描用。
    /// 仅返回「目录且非元数据/非临时区」的条目名。
    pub fn list_session_worktrees(&self, pid: &str) -> Vec<String> {
        let dir = self.project_layer(pid);
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        rd.flatten()
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                e.file_type().is_ok_and(|ft| ft.is_dir())
                    && !name.ends_with(".meta")
                    && name != ".tmp-writeback"
            })
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// 列出受管根下全部 project id（目录且非文件）。
    pub fn list_projects(&self) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        rd.flatten()
            .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// 主仓库惰性就绪——**acquire 的 state 锁内调用**（同节点并发被锁串行化）。
    /// 幂等：.git 缺失 → init；HEAD 无提交 → baseline commit（空目录项目用
    /// --allow-empty 落空树基线）；已就绪 → 仅刷新 exclude。
    pub fn ensure_main_repo(&self, main_dir: &Path) -> AppResult<()> {
        std::fs::create_dir_all(main_dir).map_err(|e| {
            AppError::Internal(format!("创建 project 目录失败 {}: {e}", main_dir.display()))
        })?;
        let git_dir = main_dir.join(".git");
        // HEAD 是 git 仓库的最小标志：进程被杀/清理中断留下的**残缺 .git**（空目录
        // 或碎块）会被 exists() 误判「已初始化」而跳过 init——后续 worktree add 等
        // 全部炸「not a git repository」（cortex 2026-11-22 现场：.git 只剩 info/ 无
        // HEAD）。判 HEAD 缺失即视为未就绪：git init 对残缺 .git 是幂等补全（reinit
        // 语义，不动已有内容）。
        let fresh = !git_dir.join("HEAD").exists();
        if fresh {
            // 非 git 项目自动成立（无感兜底）；init.defaultBranch=main 由卫生层 -c
            // 注入，基线分支名跨版本恒定。
            git_output(main_dir, GitOperation::Metadata, ["init", "--quiet"])?;
        }
        write_exclude(&git_dir)?;
        // baseline 判定键必须是「HEAD 是否可解析」而非「.git 是否 fresh」：unborn
        // HEAD（仓库无任何提交）会让 worktree add 报「fatal: invalid reference:
        // HEAD」整条 run 起不来（cortex 2026-11-24 现场）。两个来源一并自愈：
        // ① 旧实现空目录项目跳过 baseline 留下的存量空仓（.git 已存在，fresh=false
        //    永远不再进 baseline 分支）；② 全新空仓（add -A 后无内容可提交）。
        // 无内容时 --allow-empty 落空树基线——后续 worktree add 从空树分叉，正常工作。
        if git_output(
            main_dir,
            GitOperation::Metadata,
            ["rev-parse", "--verify", "--quiet", "HEAD"],
        )
        .is_err()
        {
            git_output(main_dir, GitOperation::WorkingTree, ["add", "-A"])?;
            let has_staged = git_output(
                main_dir,
                GitOperation::WorkingTree,
                ["diff", "--cached", "--quiet"],
            )
            .is_err();
            if has_staged {
                git_output(
                    main_dir,
                    GitOperation::WorkingTree,
                    ["commit", "--quiet", "-m", "adk baseline"],
                )?;
            } else {
                git_output(
                    main_dir,
                    GitOperation::WorkingTree,
                    ["commit", "--quiet", "--allow-empty", "-m", "adk baseline"],
                )?;
            }
        }
        Ok(())
    }

    /// 三态之「建新」（worktree 不在：首 run / 跨节点漂移 / 空闲淘汰后）。
    /// 调用方须已持 acquire state 锁（同 project 并发串行化）。幂等防御：
    /// 先 prune（手动裸删的残留注册会占住分支导致 add 报 branch already checked out）。
    pub fn create_worktree(&self, main_dir: &Path, pid: &str, sid: &str) -> AppResult<PathBuf> {
        validate_seg(pid)?;
        validate_seg(sid)?;
        let wt = self.worktree_dir(pid, sid);
        // 自愈合：半成品/crash 残留目录（无 .git 指针）会让 worktree add 报
        // 「already exists」——先清再建
        if wt.exists() && !wt.join(".git").exists() {
            let _ = std::fs::remove_dir_all(&wt);
        }
        self.prune(main_dir)?;
        let branch = session_branch(sid);
        let branch_exists = git_output(
            main_dir,
            GitOperation::Metadata,
            [
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_ok();
        let result = if branch_exists {
            // 分支在（本节点既有会话续跑）：checkout 自己的分支，commit 直接落对地方
            git_output(
                main_dir,
                GitOperation::WorkingTree,
                [
                    "worktree",
                    "add",
                    "--quiet",
                    wt.to_string_lossy().as_ref(),
                    branch.as_str(),
                ],
            )
        } else {
            // 新会话：从主线 tip 分叉——主线已被每次收尾推进，含全部已收尾成果
            match git_output(
                main_dir,
                GitOperation::WorkingTree,
                [
                    "worktree",
                    "add",
                    "--quiet",
                    "-b",
                    branch.as_str(),
                    wt.to_string_lossy().as_ref(),
                ],
            ) {
                Ok(o) => Ok(o),
                Err(e) => {
                    // 撞名兜底（上一刻被并发/残留创建）：改为 checkout 既有分支
                    if git_output(
                        main_dir,
                        GitOperation::Metadata,
                        [
                            "show-ref",
                            "--verify",
                            "--quiet",
                            &format!("refs/heads/{branch}"),
                        ],
                    )
                    .is_ok()
                    {
                        git_output(
                            main_dir,
                            GitOperation::WorkingTree,
                            [
                                "worktree",
                                "add",
                                "--quiet",
                                wt.to_string_lossy().as_ref(),
                                branch.as_str(),
                            ],
                        )
                    } else {
                        Err(e)
                    }
                }
            }
        };
        result.map_err(|e| AppError::Internal(format!("创建会话 worktree 失败 {sid}: {e}")))?;
        // excluded 大二进制不在 git 内，checkout 物化不出——从共享区种子复制，
        // 新会话才看得到既有二进制成果（种子步骤；构建产物目录不复制）。
        walk::seed_excluded_files(main_dir, &wt)?;
        std::fs::create_dir_all(self.meta_dir(pid, sid))
            .map_err(|e| AppError::Internal(format!("创建会话元数据区失败 {}: {e}", sid)))?;
        // 种子后即写 excluded 基线：否则首个 finish 会把全部种子二进制当「新增」
        // 重复回写共享区（大文件无谓 IO）——基线 = 建仓时刻的 worktree 实况
        let meta = self.meta_dir(pid, sid);
        let seeded = walk::collect_excluded_entries(&wt);
        finish::write_baseline(&meta.join("excluded-baseline.json"), &seeded);
        Ok(wt)
    }

    /// 清理失效注册（目录被裸删的残留等）。
    pub fn prune(&self, main_dir: &Path) -> AppResult<()> {
        git_output(main_dir, GitOperation::WorkingTree, ["worktree", "prune"]).map(|_| ())
    }

    /// worktree 是否有未 commit 内容（中断现场/收尾失败现场）。
    /// untracked 非排除文件算脏（remove 的补收尾要 add -A 兜住它们）；
    /// excluded 文件是 ignored，天然不出现。
    pub fn worktree_dirty(&self, wt_dir: &Path) -> bool {
        git_output(wt_dir, GitOperation::WorkingTree, ["status", "--porcelain"])
            .map(|o| !o.stdout.is_empty())
            .unwrap_or(false)
    }

    /// 回收：补收尾 commit（未 commit 增量进分支防丢——淘汰后会话续跑
    /// 从分支 tip 重建即恢复）+ `git worktree remove --force` + 清元数据。
    /// 大文件防线同样生效（backfill 也不让超大文件/链接进分支）。
    pub fn remove_worktree(&self, main_dir: &Path, pid: &str, sid: &str) -> AppResult<()> {
        let wt = self.worktree_dir(pid, sid);
        if wt.join(".git").exists() {
            if self.worktree_dirty(&wt) {
                // 补收尾：未 commit 增量进分支防丢——commit 失败须**中止移除**
                // （worktree 是该增量的唯一副本，删了即真丢），交由下轮重试；
                // 这是「防丢」承诺的底线，不可用「仍移除 + warn」放过
                if let Err(e) = (|| -> AppResult<()> {
                    let evicted = stage_with_guard(&wt, self.large_file_bytes)?;
                    if !evicted.is_empty() {
                        tracing::warn!(
                            "[worktree] 淘汰补收尾出列 {} 项(大文件/链接不进分支,经回写通道已送达)",
                            evicted.len()
                        );
                    }
                    if !git_output(
                        &wt,
                        GitOperation::WorkingTree,
                        ["diff", "--cached", "--quiet"],
                    )
                    .is_ok()
                    {
                        git_output(
                            &wt,
                            GitOperation::WorkingTree,
                            [
                                "commit",
                                "--quiet",
                                "-m",
                                &format!("adk session {sid} (evict backfill)"),
                            ],
                        )?;
                    }
                    Ok(())
                })() {
                    return Err(AppError::Internal(format!(
                        "淘汰补收尾 commit 失败，中止移除以保住未送达增量（下轮重试）{sid}: {e}"
                    )));
                }
            }
            git_output(
                main_dir,
                GitOperation::WorkingTree,
                [
                    "worktree",
                    "remove",
                    "--force",
                    wt.to_string_lossy().as_ref(),
                ],
            )
            .map_err(|e| AppError::Internal(format!("git worktree remove 失败 {sid}: {e}")))?;
        } else if wt.exists() {
            // 无 .git 指针的残留目录（半成品/crash 残留）：直接清
            let _ = std::fs::remove_dir_all(&wt);
        }
        let _ = std::fs::remove_dir_all(self.meta_dir(pid, sid));
        Ok(())
    }

    /// 空闲判定数据源：上次收尾完成时刻（元数据区文件，unix 秒）。
    /// 不依赖 DB 会话表、不依赖目录 mtime（不可靠）。
    pub fn last_finish_at(&self, pid: &str, sid: &str) -> Option<SystemTime> {
        let raw = std::fs::read_to_string(self.meta_dir(pid, sid).join("last_finish")).ok()?;
        let secs: u64 = raw.trim().parse().ok()?;
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn write_last_finish(&self, pid: &str, sid: &str) {
        let meta = self.meta_dir(pid, sid);
        let _ = std::fs::create_dir_all(&meta);
        let tmp = meta.join("last_finish.part");
        let secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if std::fs::write(&tmp, secs.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, meta.join("last_finish"));
        }
    }

    // ── 收尾 / 收历史在 finish.rs / harvest.rs，经 finish_run / harvest 暴露 ──

    /// 收尾（同步，调用方 spawn_blocking）。失败语义见设计：
    /// commit 失败 → 删标记、不回写、现场保留（Err 上抛由调用方 warn）；
    /// 回写/主线推进失败 → 保留标记，下次 acquire 重放补齐。
    /// 不清理共享区 `reports/`（策略为禁用）；生产路径用 [`Self::finish_run_with_policy`]。
    pub fn finish_run(
        &self,
        main_dir: &Path,
        pid: &str,
        sid: &str,
        run_label: &str,
    ) -> AppResult<FinishReport> {
        finish::finish_run(
            self,
            main_dir,
            pid,
            sid,
            run_label,
            ReportsPolicy::default(),
        )
    }

    /// [`Self::finish_run`] + 共享区 `reports/` 配额/保留策略（回写后、主线推进前执行，
    /// 删除随 sync commit 进主线）。
    pub fn finish_run_with_policy(
        &self,
        main_dir: &Path,
        pid: &str,
        sid: &str,
        run_label: &str,
        reports: ReportsPolicy,
    ) -> AppResult<FinishReport> {
        finish::finish_run(self, main_dir, pid, sid, run_label, reports)
    }

    /// 失败语义：复用分支时发现 pending-writeback 标记 → 按记录清单
    /// 补回写 + 主线推进（锁外执行——本会话已被在飞计数挡住并发，无竞争面）。
    /// 返回是否实际执行了补收尾。
    pub fn replay_pending_writeback(
        &self,
        main_dir: &Path,
        pid: &str,
        sid: &str,
    ) -> AppResult<bool> {
        finish::replay_pending_writeback(self, main_dir, pid, sid)
    }

    /// 锁内只做判定（检测动作在锁内，补收尾在锁外）。
    pub fn has_pending_writeback(&self, pid: &str, sid: &str) -> bool {
        finish::has_marker(&self.meta_dir(pid, sid))
    }

    /// 定期收历史（同步；调用方保证 project 无在飞 run + 持 state 锁）。
    pub fn harvest(
        &self,
        main_dir: &Path,
        pid: &str,
        live_sessions: &std::collections::HashSet<String>,
        branch_retain: Duration,
        stale_after: Duration,
    ) -> AppResult<()> {
        harvest::harvest(
            self,
            main_dir,
            pid,
            live_sessions,
            branch_retain,
            stale_after,
        )
    }
}

/// 会话分支名（`adk/session-{sid}`）。
pub fn session_branch(sid: &str) -> String {
    format!("{SESSION_BRANCH_PREFIX}{sid}")
}

/// 主仓 git 对象库体积（`{main_dir}/.git` 递归文件字节和，不跟 symlink）——
/// P3③ 配额的测量面。worktree 对象存储与主仓共享（`.git` 下的 worktrees/{sid}
/// admin 子目录也在内），会话 worktree 目录本体是检出文件不算对象库。
pub fn git_dir_bytes(main_dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![main_dir.join(".git")];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// 分支名还原 sid；非会话分支 → None。
pub fn sid_from_branch(name: &str) -> Option<&str> {
    name.strip_prefix(SESSION_BRANCH_PREFIX)
}

/// pid/sid 路径段校验（拒 / \ .. :——uuid v7 正常恒通过，防 DB 脏数据路径穿越）。
pub fn validate_seg(s: &str) -> AppResult<()> {
    if s.is_empty()
        || s.len() > 128
        || s.contains('/')
        || s.contains('\\')
        || s.contains("..")
        || s.contains(':')
        || s.contains('\0')
    {
        return Err(AppError::Validation(format!("unsafe path segment: {s:?}")));
    }
    Ok(())
}

/// 写仓库级内置排除 `.git/info/exclude`（幂等全量重写；两类对象回写语义相反，
/// 实现靠 walk 的清单区分）。
fn write_exclude(git_dir: &Path) -> AppResult<()> {
    let info = git_dir.join("info");
    std::fs::create_dir_all(&info)
        .map_err(|e| AppError::Internal(format!("创建 .git/info 失败: {e}")))?;
    let mut content = String::from(
        "# adk-agent worktree 隔离：内置排除（框架维护，勿手改）\n\
         # 框架自身文件：不进 git、不回写\n",
    );
    for f in FRAMEWORK_EXCLUDES {
        if *f == ".adk-tmp" || *f == ".tool-results" {
            content.push_str(f);
            content.push_str("/\n");
        } else {
            content.push_str(f);
            content.push('\n');
        }
    }
    content.push_str("\n# 构建产物目录：不进 git、不回写\n");
    for d in BUILD_DIR_EXCLUDES {
        content.push_str(d);
        content.push_str("/\n");
    }
    content.push_str("\n# 大二进制后缀：不进 git，经变更集回写送达\n");
    for s in BINARY_SUFFIX_EXCLUDES {
        content.push('*');
        content.push_str(s);
        content.push('\n');
    }
    std::fs::write(info.join("exclude"), content)
        .map_err(|e| AppError::Internal(format!("写 .git/info/exclude 失败: {e}")))?;
    Ok(())
}

/// stage（add -A）+ 大文件防线 + symlink 出列（finish 与淘汰补收尾共用）。
/// 返回被出列的条目路径（不进分支；文件本体留在 worktree，经回写送达）。
pub(crate) fn stage_with_guard(wt_dir: &Path, large_file_bytes: u64) -> AppResult<Vec<String>> {
    git_output(wt_dir, GitOperation::WorkingTree, ["add", "-A"])?;
    let out = git_output(
        wt_dir,
        GitOperation::WorkingTree,
        ["ls-files", "--cached", "--stage", "-z"],
    )?;
    let mut evicted = Vec::new();
    let mut evicted_paths: Vec<PathBuf> = Vec::new();
    for field in out.stdout.split(|b| *b == 0).filter(|f| !f.is_empty()) {
        // 格式："{mode} {sha} {stage}\t{path}"
        let tab = match field.iter().position(|b| *b == b'\t') {
            Some(i) => i,
            None => continue,
        };
        let meta = std::str::from_utf8(&field[..tab]).unwrap_or("");
        let path_bytes = &field[tab + 1..];
        let mut parts = meta.split(' ');
        let mode = parts.next().unwrap_or("");
        let is_symlink = mode == "120000";
        // ls-files 的输出相对命令 cwd（wt_dir）——stat/reset 一律转绝对，
        // 防相对路径落到服务进程自身 cwd
        let path = wt_dir.join(git::git_path_from_bytes(path_bytes)?);
        let oversized = std::fs::symlink_metadata(&path)
            .map(|m| m.is_file() && m.len() > large_file_bytes)
            .unwrap_or(false);
        if is_symlink || oversized {
            evicted_paths.push(path.clone());
            evicted.push(path.to_string_lossy().into_owned());
        }
    }
    // reset 出列（无输出即成功；条目多时分批防命令行过长）
    for chunk in evicted_paths.chunks(200) {
        let mut args: Vec<std::ffi::OsString> = vec!["reset".into(), "-q".into(), "--".into()];
        args.extend(chunk.iter().map(|p| p.as_os_str().to_os_string()));
        git_output(wt_dir, GitOperation::WorkingTree, args)?;
    }
    Ok(evicted)
}

#[cfg(test)]
mod quota_tests {
    use super::git_dir_bytes;

    /// 对象库测量面（P3③）：递归字节和 + 缺席根零值 + symlink 不计。
    #[test]
    fn git_dir_bytes_sums_files_recursively_and_skips_missing_root() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        assert_eq!(git_dir_bytes(dir.path()), 0, "无 .git 根 = 零值");
        let git = dir.path().join(".git");
        std::fs::create_dir_all(git.join("objects").join("ab"))
            .unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(git.join("HEAD"), vec![b'x'; 100]).unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::write(git.join("objects").join("ab").join("cdef"), vec![b'y'; 50])
            .unwrap_or_else(|e| panic!("write: {e}"));
        // 主仓工作树内的非 .git 文件不计（对象库只有 .git 子树）
        std::fs::write(dir.path().join("workspace-file.txt"), vec![b'z'; 4096])
            .unwrap_or_else(|e| panic!("write: {e}"));
        assert_eq!(git_dir_bytes(dir.path()), 150, "递归字节和");
    }
}
