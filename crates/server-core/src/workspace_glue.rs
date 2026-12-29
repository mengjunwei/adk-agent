//! worktree 装配 glue（item229 P1 基座·装配面，设计 §2.2/§2.4/§2.5）。
//!
//! server-core 侧的 worktree 会话隔离接线，对齐 cortex `src/server/sse/worktree.rs`
//! 服务层 glue 形态：
//! - **acquire 三态**（run 装配段经 agent::RunWorkspace 钩子进入）：判定与决策同
//!   state 锁原子——建新（惰性主仓 init + worktree add + excluded 种子复制）/
//!   复用（锁内只判 pending-writeback 标记）/ 拒绝（同会话在飞且未全取消）；
//!   在飞已全取消 → 锁外有界等收尾释放后重评估（同会话轮次本就串行）；
//! - **finish 七步**（run 收尾段）：失败语义 crate 内收（commit 失败现场保留、
//!   回写/推进失败标记保留下轮重放）；
//! - **RootResolver**（tools::SessionRootResolver 实现，五注入点 per-call 消费）：
//!   session→project→worktree 每调用解析；writable=会话 worktree，
//!   read_only=项目主仓 + legacy 全局根（旧回执/旧产物只读可达——存量迁移 §9.2.1）；
//! - **后台维护任务**：固定串行序「先淘汰、后收历史」，与 acquire/删除同锁互斥
//!   （淘汰/无主回收/index.lock 清理/收历史/reports 清理）。
//!
//! 全部 git/文件 IO 经 `spawn_blocking`——本模块不得直接阻塞 async 执行器。
//! 目录组织（设计两层五根）：项目主仓 `{data}/projects/{pid}`、会话 worktree
//! `{data}/worktrees/{pid}/{sid}`、legacy 只读根 `{data}/workspace`（原地不搬迁）。
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sea_orm::ActiveModelTrait;
use sea_orm::ColumnTrait;
use sea_orm::EntityTrait;
use sea_orm::QueryFilter;
use tokio_util::sync::CancellationToken;
use util::AppError;
use util::AppResult;
use uuid::Uuid;
use workspace::WorktreeManager;

/// acquire「在飞已全取消 → 等收尾释放」的有界等待（cortex SESSION_SETTLE_TIMEOUT
/// 同语义：取消已到达、收尾是秒级 git IO——超时才按冲突拒绝）。
const SETTLE_TIMEOUT: Duration = Duration::from_secs(15);
/// 等待轮询步长。
const SETTLE_POLL: Duration = Duration::from_millis(100);

/// per-project 状态（acquire 串行锁 + 会话在飞计数）。
struct ProjectEntry {
    /// acquire/维护互斥锁（同 project 并发 acquire 与维护任务串行化——持锁跨
    /// await spawn_blocking 合法：acquire 锁内建新是设计语义，git IO 秒级）。
    lock: tokio::sync::Mutex<()>,
    /// 会话在飞计数与取消令牌（同步锁窗口只取/写值，无跨 await）。
    sessions: std::sync::Mutex<HashMap<String, SessionInflight>>,
}

#[derive(Default)]
struct SessionInflight {
    refs: u32,
    tokens: Vec<CancellationToken>,
}

/// acquire 锁内单步结果。
enum AcquireStep {
    /// 判定完成（建新/复用），在飞计数已登记；`replay` = 复用且发现
    /// pending-writeback 标记（锁外补收尾）。
    Ready { replay: bool },
    /// worktree 在 + 本会话在飞已全取消（收尾中）：锁外等待释放后重评估。
    WaitInflight,
}

/// worktree 装配 glue（恒启用无开关——git 启动自检 fail-closed 在 serve 入口）。
/// 单实例实现两面：[`agent::RunWorkspace`]（run_attempt 钩子）与
/// [`tools::SessionRootResolver`]（五注入点 per-call 解析）。
pub struct WorkspaceGlue {
    cfg: config::WorkspaceSection,
    /// 数据目录（绝对——WorktreeManager 与项目主仓布局的锚）。
    data_dir: PathBuf,
    mgr: WorktreeManager,
    /// legacy 只读根（`{data}/workspace` 原地转只读——§9.2.1 存量迁移第一步）。
    legacy_root: PathBuf,
    db: db_core::Database,
    /// sid → pid 缓存（acquire 刷新；resolver 同步面零 DB 访问，进程级——
    /// 会话项目绑定变更随下一次 acquire 生效）。
    proj_cache: std::sync::Mutex<HashMap<String, Uuid>>,
    state: std::sync::Mutex<HashMap<String, Arc<ProjectEntry>>>,
}

impl WorkspaceGlue {
    /// 由配置构造（serve 装配段；测试直接传临时目录）。
    pub fn new(
        cfg: config::WorkspaceSection,
        data_dir: PathBuf,
        db: db_core::Database,
    ) -> AppResult<Arc<Self>> {
        // 绝对化（WorktreeManager 要求绝对根；canonicalize 需目录在——先行实体化）。
        // **刻意不 canonicalize**：Windows 下 canonicalize 产出 verbatim 形态
        // `\\?\C:\…`，git CLI 对该前缀报「could not create leading directories of
        // '//?/C:/…'」——git 子进程吃不得 verbatim 前缀（worktree add 实证）。
        // std::path::absolute 只补全不解析，恒产出常规绝对路径。
        std::fs::create_dir_all(&data_dir).map_err(|e| {
            AppError::Internal(format!("数据目录创建失败 {}: {e}", data_dir.display()))
        })?;
        let data_dir = std::path::absolute(&data_dir).unwrap_or(data_dir);
        let legacy_root = data_dir.join("workspace");
        std::fs::create_dir_all(&legacy_root).map_err(|e| {
            AppError::Internal(format!("legacy 根创建失败 {}: {e}", legacy_root.display()))
        })?;
        let legacy_root = std::path::absolute(&legacy_root).unwrap_or(legacy_root);
        let mgr = WorktreeManager::under_data_dir(&data_dir, cfg.worktree_large_file_bytes())?;
        Ok(Arc::new(Self {
            cfg,
            data_dir,
            mgr,
            legacy_root,
            db,
            proj_cache: std::sync::Mutex::new(HashMap::new()),
            state: std::sync::Mutex::new(HashMap::new()),
        }))
    }

    /// 项目主仓目录：`{data}/projects/{pid}`（设计两层五根的共享权威态根）。
    pub fn project_dir(&self, pid: &str) -> PathBuf {
        self.data_dir.join("projects").join(pid)
    }

    /// 会话 worktree 目录（per-call 根解析的产物）。
    pub fn worktree_dir(&self, pid: &str, sid: &str) -> PathBuf {
        self.mgr.worktree_dir(pid, sid)
    }

    /// legacy 只读根（改写器 `/legacy` 映射为 P2；P1 先作为只读根集合成员）。
    pub fn legacy_root(&self) -> &std::path::Path {
        &self.legacy_root
    }

    /// 会话键归一化：裸 UUID 直取；`subagent-{uuid}` 去前缀（子会话 sessions 行以
    /// launch id 为存储键，session-store parse_session_key 同口径）；其余 None。
    fn normalize_sid(session_id: &str) -> Option<Uuid> {
        if let Ok(sid) = Uuid::parse_str(session_id) {
            return Some(sid);
        }
        session_id
            .strip_prefix("subagent-")
            .and_then(|rest| Uuid::parse_str(rest).ok())
    }

    /// sid → pid 解析（缓存优先；miss 查 sessions 表——project_id 必选语义保证
    /// 行在即有绑定；子会话行按自身行解析，天然各自 worktree）。
    async fn resolve_project(&self, sid: Uuid) -> AppResult<Uuid> {
        if let Some(pid) = self
            .proj_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&sid.to_string())
        {
            return Ok(*pid);
        }
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("会话项目解析失败: {e}")))?
            .ok_or(AppError::NotFound)?;
        let mut cache = self.proj_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert(sid.to_string(), row.project_id);
        Ok(row.project_id)
    }

    /// 缓存读取（resolver 同步面；miss = 会话未 acquire 过 → None 回落固定根）。
    fn cached_pid(&self, sid: Uuid) -> Option<Uuid> {
        self.proj_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&sid.to_string())
            .copied()
    }

    /// pending-writeback 标记判定（adk 线面会话键——acquire 复用态的锁内判定
    /// 与测试/排障面同源单出口）。
    pub fn has_pending_writeback(&self, session_id: &str) -> bool {
        let Some(sid) = Self::normalize_sid(session_id) else {
            return false;
        };
        let Some(pid) = self.cached_pid(sid) else {
            return false;
        };
        self.mgr
            .has_pending_writeback(&pid.to_string(), &sid.to_string())
    }

    fn entry_for(&self, pid: &str) -> Arc<ProjectEntry> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .entry(pid.to_owned())
            .or_insert_with(|| {
                Arc::new(ProjectEntry {
                    lock: tokio::sync::Mutex::new(()),
                    sessions: std::sync::Mutex::new(HashMap::new()),
                })
            })
            .clone()
    }

    /// provision 状态 best-effort 落盘（建新路径：主仓首次就绪后；失败仅 warn——
    /// 列是元数据非行为依据，P4 集群 claim 才升级为占位事实源）。
    async fn mark_provisioned(&self, pid: Uuid) {
        let meta = serde_json::json!({
            "kind": "managed",
            "state": "ready",
            "provisioned_at": chrono::Utc::now().to_rfc3339(),
        });
        let active = db_entities::projects::ActiveModel {
            id: sea_orm::Set(pid),
            workspace: sea_orm::Set(Some(meta)),
            ..Default::default()
        };
        if let Err(e) = active.update(self.db.conn()).await {
            tracing::warn!(project = %pid, error = ?e, "workspace provision 状态落盘失败（元数据列，不阻断）");
        }
    }

    /// run 装配段 acquire 三态（设计 §2.2）。判定与决策同 state 锁原子：三态
    /// 判定、建新动作与在飞计数 +1 全部在 per-project 串行锁窗口内完成（防「判
    /// 空闲正要收走时新 run 到来」与「两会话同窗通过复用判定」两竞态）；补收尾
    /// 重放锁外执行（秒级 git IO 不阻塞同 project 其他会话 acquire）。
    async fn acquire(&self, session_id: &str, cancel: CancellationToken) -> AppResult<()> {
        let Some(sid) = Self::normalize_sid(session_id) else {
            return Err(AppError::Invalid(format!(
                "会话键非法（UUID 或 subagent-{{uuid}}）：{session_id}"
            )));
        };
        let pid = self.resolve_project(sid).await?;
        let pid_str = pid.to_string();
        let entry = self.entry_for(&pid_str);
        let main_dir = self.project_dir(&pid_str);
        let needs_replay = loop {
            match self
                .try_acquire(&entry, &pid_str, sid, &main_dir, &cancel)
                .await?
            {
                AcquireStep::Ready { replay } => break replay,
                // 在飞已全取消（正在收尾）：锁外有界等收尾释放后重评估
                AcquireStep::WaitInflight => {
                    let settled = self.wait_session_settle(&entry, sid).await;
                    if !settled {
                        return Err(AppError::Conflict(
                            "上一轮已取消但收尾未完成，请稍后重试".into(),
                        ));
                    }
                }
            }
        };
        // 锁外补收尾重放（设计 §2.2：检测在锁内、动作在锁外——本会话已被在飞
        // 计数挡住并发，无竞争面）
        if needs_replay {
            let mgr = self.mgr.clone();
            let main = main_dir.clone();
            let pid_c = pid_str.clone();
            let sid_c = sid.to_string();
            match tokio::task::spawn_blocking(move || {
                mgr.replay_pending_writeback(&main, &pid_c, &sid_c)
            })
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    tracing::warn!("[worktree] 补收尾失败(标记保留,下轮重试) session={sid}: {e}")
                }
                Err(e) => tracing::warn!("[worktree] 补收尾任务 join 失败 session={sid}: {e}"),
            }
        }
        Ok(())
    }

    /// 锁内单步：三态判定 +（建新/复用成功时）在飞计数登记。
    async fn try_acquire(
        &self,
        entry: &Arc<ProjectEntry>,
        pid_str: &str,
        sid: Uuid,
        main_dir: &std::path::Path,
        cancel: &CancellationToken,
    ) -> AppResult<AcquireStep> {
        let _serial = entry.lock.lock().await;
        let sid_str = sid.to_string();
        let wt = self.mgr.worktree_dir(pid_str, &sid_str);
        if wt.join(".git").exists() {
            let (busy, held) = {
                let sessions = entry.sessions.lock().unwrap_or_else(|e| e.into_inner());
                match sessions.get(&sid_str) {
                    Some(s) => (
                        s.refs > 0 && !s.tokens.iter().all(|t| t.is_cancelled()),
                        s.refs > 0,
                    ),
                    None => (false, false),
                }
            };
            if busy {
                // 拒绝：同会话并发共用目录=回到互踩（设计 §2.2 三态之「拒绝」）
                return Err(AppError::Conflict(format!(
                    "上一轮尚未结束：会话 {sid} 有在飞 run，新 run 拒绝启动（会话轮次串行）"
                )));
            }
            if held {
                return Ok(AcquireStep::WaitInflight);
            }
            // 复用：锁内只判 pending-writeback 标记（补收尾动作锁外执行）
            let replay = self.mgr.has_pending_writeback(pid_str, &sid_str);
            self.register_inflight(entry, &sid_str, cancel);
            return Ok(AcquireStep::Ready { replay });
        }
        // 建新：主仓惰性 init + worktree add + 种子复制（锁内 spawn_blocking——
        // 同 project 并发 acquire 串行等待，设计 §2.2）
        let mgr = self.mgr.clone();
        let main = main_dir.to_path_buf();
        let pid_c = pid_str.to_owned();
        let sid_c = sid_str.clone();
        tokio::task::spawn_blocking(move || {
            mgr.ensure_main_repo(&main)
                .and_then(|_| mgr.create_worktree(&main, &pid_c, &sid_c))
        })
        .await
        .map_err(|e| AppError::Internal(format!("worktree 创建任务 join 失败: {e}")))?
        .map_err(|e| AppError::Internal(format!("创建会话工作副本失败: {e}")))?;
        if let Ok(pid) = Uuid::parse_str(pid_str) {
            self.mark_provisioned(pid).await;
        }
        self.register_inflight(entry, &sid_str, cancel);
        Ok(AcquireStep::Ready { replay: false })
    }

    /// 在飞计数 +1（串行锁窗口内调用；取消令牌登记供「全取消」判定）。
    fn register_inflight(
        &self,
        entry: &Arc<ProjectEntry>,
        sid_str: &str,
        cancel: &CancellationToken,
    ) {
        let mut sessions = entry.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let infl = sessions.entry(sid_str.to_owned()).or_default();
        infl.refs += 1;
        infl.tokens.push(cancel.clone());
    }

    /// 「在飞已全取消 → 等收尾释放」的有界等待（不持锁——持锁会卡住同 project
    /// 其他会话 acquire 与 release 自身）。
    async fn wait_session_settle(&self, entry: &Arc<ProjectEntry>, sid: Uuid) -> bool {
        let key = sid.to_string();
        let deadline = tokio::time::Instant::now() + SETTLE_TIMEOUT;
        loop {
            let settled = {
                let sessions = entry.sessions.lock().unwrap_or_else(|e| e.into_inner());
                sessions.get(&key).map(|s| s.refs == 0).unwrap_or(true)
            };
            if settled {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(SETTLE_POLL).await;
        }
    }

    /// run 收尾段 finish 七步（失败 crate 内收——收尾失败不改变 run 终态）。
    async fn finish(&self, session_id: &str, run_label: &str) {
        let Some(sid) = Self::normalize_sid(session_id) else {
            return;
        };
        let Some(pid) = self.cached_pid(sid) else {
            tracing::warn!("[worktree] 收尾跳过：会话项目缓存缺席 session={sid}");
            return;
        };
        let pid_str = pid.to_string();
        let sid_str = sid.to_string();
        let mgr = self.mgr.clone();
        let main_dir = self.project_dir(&pid_str);
        let label = run_label.to_owned();
        let reports = workspace::ReportsPolicy {
            max_bytes: self.cfg.reports_max_bytes(),
            retention_secs: self.cfg.reports_retention_secs(),
        };
        match tokio::task::spawn_blocking(move || {
            mgr.finish_run_with_policy(&main_dir, &pid_str, &sid_str, &label, reports)
        })
        .await
        {
            Ok(Ok(report)) => {
                tracing::info!(
                    session = %sid,
                    committed = report.committed,
                    "worktree 收尾完成：回写 {} 项",
                    report.written_back
                );
                for p in &report.evicted {
                    tracing::warn!("[worktree] 大文件/链接出列(不进分支,经回写送达): {p}");
                }
                for w in &report.warned {
                    tracing::warn!("[worktree] 收尾告警 session={sid}: {w}");
                }
            }
            Ok(Err(e)) => {
                tracing::warn!("[worktree] 收尾失败(半成品现场保留,不回写) session={sid}: {e}");
            }
            Err(e) => tracing::warn!("[worktree] 收尾任务 join 失败 session={sid}: {e}"),
        }
    }

    /// attempt 退出释放在飞计数（同步内存操作——Drop guard 直接调，幂等）。
    fn release(&self, session_id: &str) {
        let Some(sid) = Self::normalize_sid(session_id) else {
            return;
        };
        let key = sid.to_string();
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for entry in state.values() {
            let mut sessions = entry.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(infl) = sessions.get_mut(&key) {
                infl.refs = infl.refs.saturating_sub(1);
                infl.tokens.retain(|t| !t.is_cancelled());
                if infl.refs == 0 {
                    sessions.remove(&key);
                }
                return;
            }
        }
    }

    /// 后台维护任务（设计 §2.5：固定串行序「先淘汰、后收历史」，与 acquire 同锁
    /// 互斥；周期 = worktree_harvest_interval_hours）。
    pub fn spawn_maintenance(self: &Arc<Self>, shutdown: CancellationToken) {
        let interval = self.cfg.worktree_harvest_interval_secs().max(60);
        let glue = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => glue.maintenance_cycle().await,
                }
            }
        });
    }

    /// 单轮维护（逐 project：淘汰/无主回收 → index.lock 清理 → 收历史 → reports）。
    /// pub 面：spawn 循环消费 + 编排/测试面直驱（单轮可显式触发）。
    pub async fn maintenance_cycle(&self) {
        for pid_str in self.mgr.list_projects() {
            let entry = self.entry_for(&pid_str);
            // 无在飞前置：entry 在 → 锁内查；entry 不在 → 本节点无在飞。
            // 锁内完成本 project 全部维护动作（git IO 秒级，接受阻塞同 project
            // acquire 的概率成本——正确性要求串行）。
            let Some(_serial) = self.project_maintenance_lock(&entry).await else {
                continue; // 有在飞 run：本轮跳过（下轮再来）
            };
            let live = match self.live_sessions_of(&pid_str).await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("[worktree] 维护任务查会话失败 project={pid_str}(跳过): {e}");
                    continue;
                }
            };
            let main_dir = self.project_dir(&pid_str);
            // ① 淘汰/无主回收（先；删走的副本/分支不浪费收压动作）
            let idle_secs = self.cfg.worktree_idle_evict_secs();
            let now = std::time::SystemTime::now();
            for sid in self.mgr.list_session_worktrees(&pid_str) {
                let wt = self.mgr.worktree_dir(&pid_str, &sid);
                if !wt.join(".git").exists() {
                    // 半成品/crash 残留（无 .git 指针）：直接清
                    let _ = std::fs::remove_dir_all(&wt);
                    continue;
                }
                let orphan = !live.contains(&sid);
                let idle = !orphan
                    && self
                        .mgr
                        .last_finish_at(&pid_str, &sid)
                        .and_then(|t| now.duration_since(t).ok())
                        .map(|d| d.as_secs() >= idle_secs)
                        .unwrap_or(false);
                if orphan || idle {
                    if orphan {
                        tracing::info!("[worktree] 无主副本回收 session={sid}");
                    } else {
                        tracing::info!(
                            "[worktree] 空闲淘汰 session={sid}（超 {idle_secs}s 未收尾）"
                        );
                    }
                    let mgr = self.mgr.clone();
                    let main = main_dir.clone();
                    let pid_c = pid_str.clone();
                    let sid_c = sid.clone();
                    match tokio::task::spawn_blocking(move || {
                        mgr.remove_worktree(&main, &pid_c, &sid_c)
                    })
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!("[worktree] 回收失败 session={sid}: {e}")
                        }
                        Err(e) => tracing::warn!("[worktree] 回收 join 失败 session={sid}: {e}"),
                    }
                }
            }
            // crash 死锁清理：残留 index.lock 会让该仓库后续 git 操作全部失败
            clean_stale_index_locks(&main_dir).await;
            // ② 定期收历史（后；含脏主线收敛兜底）
            let mgr = self.mgr.clone();
            let main = main_dir.clone();
            let pid_c = pid_str.clone();
            let live2: std::collections::HashSet<String> = live.iter().cloned().collect();
            let retain = Duration::from_secs(self.cfg.worktree_branch_retain_secs());
            match tokio::task::spawn_blocking(move || {
                mgr.harvest(&main, &pid_c, &live2, retain, retain)
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!("[worktree] 收历史失败 project={pid_str}: {e}"),
                Err(e) => tracing::warn!("[worktree] 收历史 join 失败 project={pid_str}: {e}"),
            }
            // ③ 共享区 reports/ 配额与保留（D9 v1 默认关=策略 0,0 早退；删除随
            // sync commit 进主线）
            let policy = workspace::ReportsPolicy {
                max_bytes: self.cfg.reports_max_bytes(),
                retention_secs: self.cfg.reports_retention_secs(),
            };
            let main2 = main_dir.clone();
            match tokio::task::spawn_blocking(move || -> Result<(usize, u64), String> {
                let pruned = workspace::prune_reports(&main2, policy, std::time::SystemTime::now());
                if pruned.removed.is_empty() {
                    return Ok((0, 0));
                }
                workspace::commit_main_changes(&main2, "adk reports prune")?;
                Ok((pruned.removed.len(), pruned.freed_bytes))
            })
            .await
            {
                Ok(Ok((0, _))) => {}
                Ok(Ok((n, freed))) => tracing::info!(
                    "[worktree] 共享区 reports 清理 project={pid_str}: {n} 个目录, 释放 {freed} B"
                ),
                Ok(Err(e)) => {
                    tracing::warn!("[worktree] reports 清理提交失败 project={pid_str}: {e}")
                }
                Err(e) => {
                    tracing::warn!("[worktree] reports 清理 join 失败 project={pid_str}: {e}")
                }
            }
        }
    }

    /// project 维护锁：在飞计数 >0 → None（本轮跳过）；否则 Some（持锁执行）。
    async fn project_maintenance_lock<'a>(
        &self,
        entry: &'a Arc<ProjectEntry>,
    ) -> Option<tokio::sync::MutexGuard<'a, ()>> {
        {
            let sessions = entry.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if sessions.values().any(|s| s.refs > 0) {
                return None;
            }
        }
        Some(entry.lock.lock().await)
    }

    /// 项目存活会话 id 集（授权维度无需——回收只看存在性）。
    async fn live_sessions_of(&self, pid_str: &str) -> AppResult<Vec<String>> {
        let Ok(pid) = Uuid::parse_str(pid_str) else {
            return Ok(Vec::new());
        };
        let rows = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::ProjectId.eq(pid))
            .all(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("存活会话查询失败: {e}")))?;
        Ok(rows.into_iter().map(|r| r.id.to_string()).collect())
    }
}

/// 清残留 index.lock（进程崩溃在 git 操作中会留死锁文件）。
/// 只清 1 小时前的（活跃锁绝不动——在飞已由前置约束排除，这是双保险）。
async fn clean_stale_index_locks(main_dir: &std::path::Path) {
    let mut locks = vec![main_dir.join(".git/index.lock")];
    let wt_admin = main_dir.join(".git/worktrees");
    if let Ok(rd) = std::fs::read_dir(&wt_admin) {
        for e in rd.flatten() {
            locks.push(e.path().join("index.lock"));
        }
    }
    let cutoff = std::time::SystemTime::now() - Duration::from_secs(3600);
    for lock in locks {
        let Ok(meta) = std::fs::metadata(&lock) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified < cutoff {
            let _ = std::fs::remove_file(&lock);
            tracing::warn!("[worktree] 清理残留 index.lock: {}", lock.display());
        }
    }
}

/// run 工作区钩子面（agent::RunWorkspace——run_attempt 装配段/收尾段挂点）。
#[async_trait::async_trait]
impl agent::RunWorkspace for WorkspaceGlue {
    async fn acquire(&self, session_id: &str, cancel: CancellationToken) -> AppResult<()> {
        WorkspaceGlue::acquire(self, session_id, cancel).await
    }

    async fn finish(&self, session_id: &str, run_label: &str) {
        WorkspaceGlue::finish(self, session_id, run_label).await;
    }

    fn release(&self, session_id: &str) {
        WorkspaceGlue::release(self, session_id);
    }
}

/// 五注入点 per-call 根解析面（tools::SessionRootResolver）。None = 会话未
/// acquire 过/worktree 缺席（调用方回落固定根 legacy 语义；正常 run 链 acquire
/// 先于一切工具调用，恒命中）。
impl tools::SessionRootResolver for WorkspaceGlue {
    fn roots_for(&self, session_id: &str) -> Option<tools::SessionRootSet> {
        let sid = Self::normalize_sid(session_id)?;
        let pid = self.cached_pid(sid)?;
        let sid_str = sid.to_string();
        let wt = self.mgr.worktree_dir(&pid.to_string(), &sid_str);
        if !wt.join(".git").exists() {
            return None; // 未建/已淘汰（空窗回落固定根，不伪造可写根）
        }
        let main = self.project_dir(&pid.to_string());
        // 授权面收窄（item229 D1 修复）：受限令牌 ACL grant 每 exec 写继承 ACE 且
        // 传播代价 ∝ 子树规模（SetNamedSecurityInfoW 无 identical-skip，实测大树
        // 30s+ / exec）——只读授权只下放到**消费子树**：主仓 `.git`（worktree git
        // 读对象仓/refs 的唯一需要）与 legacy `.tool-results`（旧回执补读通道）；
        // cwd 校验面仍是整仓集合（resolve_in_roots 可 cd 进主仓/legacy——子树外
        // 文件读=受限令牌 access denied 快速失败，非楔死）。
        let read_grants = [main.join(".git"), self.legacy_root.join(".tool-results")]
            .into_iter()
            .filter(|p| p.exists())
            .collect::<Vec<_>>();
        // 出口改写锚表（item229 P2 + QA item 254 F-A 全域补齐）：
        // - worktree→/workspace（会话执行区）
        // - 主仓→/workspace/.git（F-A：git rev-parse --absolute-git-dir/worktree
        //   list 透出主仓根+pid——git 目录虚拟视角落位 /workspace/.git，其下
        //   worktrees/{sid} 自然锚化）
        // - worktrees 层→/worktrees（F-A 兄弟遮蔽决断：会话 worktree 目录的兄弟
        //   路径遮蔽为 /worktrees/{other-sid} 形态——宿主根/pid 结构零出面；兄弟
        //   会话 UUID 为不透明标识符保留，模型协同面 worktree list 可读性所需）
        // - legacy→/legacy
        let project_layer = self.mgr.project_layer(&pid.to_string());
        let main_git = main.join(".git");
        let anchor_table: tools::path_anchor::AnchorTable = vec![
            (wt.clone(), tools::path_anchor::WORKSPACE_ANCHOR.to_string()),
            // 主仓 .git 子树（git rev-parse --absolute-git-dir/worktree list 的
            // git-dir 载体）→ /workspace/.git（worktree 虚拟视角的 git 目录）
            (
                main_git,
                format!("{}/.git", tools::path_anchor::WORKSPACE_ANCHOR),
            ),
            // 主仓工作树根（worktree list 主行）→ /worktrees/main（兄弟层同形态）
            (main.clone(), "/worktrees/main".to_string()),
            // worktrees 层（F-A 兄弟遮蔽：兄弟会话真路径 → /worktrees/{other-sid}）
            (project_layer, "/worktrees".to_string()),
            (
                self.legacy_root.clone(),
                tools::path_anchor::LEGACY_ANCHOR.to_string(),
            ),
        ];
        Some(tools::SessionRootSet {
            workspace: wt.clone(),
            writable: vec![wt],
            read_only: vec![main, self.legacy_root.clone()],
            read_grant_roots: Some(read_grants),
            anchor_table: Some(anchor_table),
        })
    }
}

#[cfg(test)]
mod glue_unit_tests {
    use super::WorkspaceGlue;

    /// 会话键归一化口径（裸 UUID 直取 / subagent-{uuid} 去前缀 / 其余拒）。
    #[test]
    fn normalize_sid_accepts_uuid_and_subagent_prefix() {
        let id = uuid::Uuid::now_v7();
        assert_eq!(
            WorkspaceGlue::normalize_sid(&id.to_string()),
            Some(id),
            "裸 UUID 直取"
        );
        assert_eq!(
            WorkspaceGlue::normalize_sid(&format!("subagent-{id}")),
            Some(id),
            "子会话前缀去前缀同键（session-store parse_session_key 同口径）"
        );
        assert_eq!(WorkspaceGlue::normalize_sid("junk"), None);
        assert_eq!(WorkspaceGlue::normalize_sid(""), None);
    }
}
