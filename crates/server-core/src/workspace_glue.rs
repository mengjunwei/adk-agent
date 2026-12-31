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
    /// pid → 上次收历史时刻（P3③ 配额触发器的到期判定面；进程内存态——重启即
    /// 丢，首轮维护恒收历史，保守方向）。配额关时零消费（既有每轮必收语义）。
    last_harvest: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// P2-B1/B2 集群节点身份（cluster 装配注入节点 UUID 字符串；solo/测试 None
    /// ——host_node 写面与亲和读面随之静默跳过，零行为直通）。
    node_identity: Option<String>,
}

impl WorkspaceGlue {
    /// 由配置构造（serve 装配段；测试直接传临时目录）。`node_identity` = cluster
    /// 装配注入的节点 UUID 字符串（None = solo/测试——host_node 写面与 P2-B1
    /// 亲和读面静默跳过）。
    pub fn new(
        cfg: config::WorkspaceSection,
        data_dir: PathBuf,
        db: db_core::Database,
        node_identity: Option<String>,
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
            last_harvest: std::sync::Mutex::new(HashMap::new()),
            node_identity,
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

    /// 项目工作区清理协议面适配器（item229 P3 硬删级联；server-core 装配段直填
    /// http state——同 audit_query 直填惯例）。
    pub fn workspace_cleaner(
        self: &Arc<Self>,
    ) -> Arc<dyn http_api::state::ProjectWorkspaceCleaner> {
        Arc::new(GlueWorkspaceCleaner(Arc::clone(self)))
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

    /// provision 状态 + **宿主登记**落盘（建新路径：主仓首次就绪后；失败仅 warn
    /// ——列是元数据非行为依据，**P2-B1 起升级为亲和宿主登记的事实源**：设计
    /// §2.1①「宿主登记零新表」——原 lease_owner 前缀映射随 finish release_lease
    /// 失效（run_store.rs:137 非 Running 行 lease_owner 置 NULL），主仓建新节点
    /// 身份落 `projects.workspace` JSON `host_node` 是唯一的持久宿主证据；B1 回队
    /// 判定消费（活性仍以 nodes 表心跳新鲜度为准）。失败仅 warn：判定面 fail-open
    /// 回落本地接管，零阻断）。
    async fn mark_provisioned(&self, pid: Uuid) {
        let mut meta = serde_json::json!({
            "kind": "managed",
            "state": "ready",
            "provisioned_at": chrono::Utc::now().to_rfc3339(),
        });
        if let Some(node) = &self.node_identity
            && let Some(obj) = meta.as_object_mut()
        {
            obj.insert("host_node".into(), serde_json::Value::String(node.clone()));
            obj.insert(
                "host_since".into(),
                serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
            );
        }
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
    /// 互斥；周期 = worktree_harvest_interval_hours；配额开时加密巡检密度——
    /// [`maintenance_tick_interval`]）。
    pub fn spawn_maintenance(self: &Arc<Self>, shutdown: CancellationToken) {
        let interval = maintenance_tick_interval(&self.cfg);
        let glue = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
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
            // ② 定期收历史（后；含脏主线收敛兜底）。配额口径（P3③）：配额关 =
            // 每轮必收（既有语义不变）；配额开 = 超配额早触发 ∨ 到期
            //（[`harvest_due`]）——巡检密度由 [`maintenance_tick_interval`] 加密。
            // （reports 清理独立于本闸——收历史跳过不影响 ③）
            let quota_bytes = self.cfg.worktree_git_quota_bytes();
            let quota_on = quota_bytes > 0;
            let git_bytes = if quota_on {
                workspace::git_dir_bytes(&main_dir)
            } else {
                0
            };
            let harvest_interval = Duration::from_secs(self.cfg.worktree_harvest_interval_secs());
            let last = self
                .last_harvest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&pid_str)
                .copied();
            let harvest_skip =
                quota_on && !harvest_due(quota_bytes, git_bytes, last, harvest_interval);
            if harvest_skip {
                tracing::debug!("[worktree] 收历史未到期且未超配额，跳过 project={pid_str}");
            } else {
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
                self.last_harvest
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(pid_str.clone(), std::time::Instant::now());
                // 超配额升级告警（收历史后仍超——gc 已收敛到尽头，运维信号）
                if quota_on {
                    let after = workspace::git_dir_bytes(&main_dir);
                    if after > quota_bytes {
                        tracing::warn!(
                            "[worktree] 对象库超配额（收历史后仍超）project={pid_str}: \
                             {after} B > {quota_bytes} B——活跃分支近期轨迹体积，随淘汰/收压回落；\
                             持续超额请调大 worktree_git_quota_mb 或缩短收历史周期"
                        );
                    }
                }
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

    /// 项目硬删级联（item229 P3·D-2 裁定：目录同批硬删+审计）。删除
    /// `{data}/projects/{pid}` 主仓与 `{data}/worktrees/{pid}` 会话 worktree 层
    /// （含 `{sid}.meta` 元数据区与 `.tmp-writeback` 回写临时区）。
    ///
    /// 防误删三闸（边界：只删受管工作区目录）：
    /// ① pid 段校验（[`workspace::validate_seg`] 拒 `/` `\` `..` `:` 穿越）；
    /// ② 受管根前缀校验（absolute 形态必须落在数据目录两个受管根内——double gate，
    ///    防 join 构造面被未来重构破坏）；
    /// ③ 存在性检查（缺席 = 幂等 no-op，outcome 相应位 false）。
    ///
    /// per-project 串行锁窗口内执行（与 acquire/维护互斥——防「判空闲正要收走时
    /// 新 run 到来」同窗竞态）；会话→项目缓存按 pid 失效（硬删事务内绑定会话已移
    /// 入默认项目——缓存命中旧 pid 会让下轮 acquire 走 ensure_main_repo 复活已删
    /// 主仓）。失败 = Err 上抛（调用方 DB 行已删，只落审计与告警，不阻断删除响应）；
    /// 错误面按锚化纪律只含数据目录相对形态，零宿主绝对路径。
    async fn purge_project_impl(
        &self,
        pid: Uuid,
    ) -> AppResult<http_api::state::WorkspacePurgeOutcome> {
        let pid_str = pid.to_string();
        let entry = self.entry_for(&pid_str);
        let _serial = entry.lock.lock().await;
        // 缓存失效（锁窗口内，与 acquire 的 resolve_project 写窗口互斥）
        self.proj_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, v| *v != pid);

        let projects_root = self.data_dir.join("projects");
        let worktrees_root = self.mgr.root().to_path_buf();
        let session_worktrees = self.mgr.list_session_worktrees(&pid_str).len();
        tokio::task::spawn_blocking(move || {
            purge_managed_paths(&projects_root, &worktrees_root, &pid_str, session_worktrees)
        })
        .await
        .map_err(|e| AppError::Internal(format!("工作区级联任务 join 失败: {e}")))?
    }
}

/// 受管工作区删除核心（同步，[`WorkspaceGlue::purge_project_impl`] 的
/// spawn_blocking 体；独立自由函数便于防误删闸门的单元测试面）。
/// ① pid 段校验（[`workspace::validate_seg`] 拒 `/` `\` `..` `:` 穿越——注意
///    `std::path::absolute` 不归一 `..`，starts_with 词法前缀可被 `projects/..`
///    形态欺骗，段闸必须先行）；② 受管根前缀校验（absolute 复核——结构性
///    double gate，防 join 构造面被未来重构破坏）；③ 存在性检查 + 同批删除
///    （任一失败即 Err 不产出半删谎报；缺席 = 幂等 no-op）。错误面按锚化纪律
///    只含数据目录相对形态，零宿主绝对路径。
fn purge_managed_paths(
    projects_root: &std::path::Path,
    worktrees_root: &std::path::Path,
    pid_str: &str,
    session_worktrees: usize,
) -> AppResult<http_api::state::WorkspacePurgeOutcome> {
    workspace::validate_seg(pid_str)?;
    let main = projects_root.join(pid_str);
    let layer = worktrees_root.join(pid_str);
    for (target, root, rel) in [
        (&main, projects_root, "projects"),
        (&layer, worktrees_root, "worktrees"),
    ] {
        let abs = std::path::absolute(target).unwrap_or_else(|_| target.to_path_buf());
        if !abs.starts_with(root) {
            return Err(AppError::Validation(format!(
                "项目工作区清理拒绝：路径越出受管根（{rel}/{pid_str}）"
            )));
        }
    }
    let main_repo_removed = main.exists();
    if main_repo_removed {
        std::fs::remove_dir_all(&main).map_err(|e| {
            AppError::Internal(format!(
                "主仓层删除失败（projects/{pid_str}）: {}",
                e.kind()
            ))
        })?;
    }
    let worktree_layer_removed = layer.exists();
    if worktree_layer_removed {
        std::fs::remove_dir_all(&layer).map_err(|e| {
            AppError::Internal(format!(
                "会话 worktree 层删除失败（worktrees/{pid_str}）: {}",
                e.kind()
            ))
        })?;
    }
    Ok(http_api::state::WorkspacePurgeOutcome {
        main_repo_removed,
        worktree_layer_removed,
        session_worktrees,
    })
}

/// 项目工作区清理的协议面适配（`BoxFuture<'static>` 需要自有 Arc——WorkspaceGlue
/// 本体的 async 方法借 `&self`；装配经 [`WorkspaceGlue::workspace_cleaner`] 取）。
struct GlueWorkspaceCleaner(Arc<WorkspaceGlue>);

impl http_api::state::ProjectWorkspaceCleaner for GlueWorkspaceCleaner {
    fn purge_project(
        &self,
        project_id: Uuid,
    ) -> futures::future::BoxFuture<'static, util::AppResult<http_api::state::WorkspacePurgeOutcome>>
    {
        let glue = Arc::clone(&self.0);
        Box::pin(async move { glue.purge_project_impl(project_id).await })
    }
}

/// 配额巡检间隔（P3③ tick 加密的下限）：超配额早触发需要比收历史周期更密的
/// 巡检密度（对象库测量每轮仅配额开时执行，配额关零额外 IO）。
const QUOTA_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3600);

/// 维护 tick 周期（P3③）：配额关 = 收历史周期（max 60s 下限——既有语义）；
/// 配额开 = min(收历史周期, 巡检间隔 1h)。
fn maintenance_tick_interval(cfg: &config::WorkspaceSection) -> Duration {
    let interval =
        Duration::from_secs(cfg.worktree_harvest_interval_secs()).max(Duration::from_secs(60));
    if cfg.worktree_git_quota_bytes() > 0 {
        interval.min(QUOTA_CHECK_INTERVAL)
    } else {
        interval
    }
}

/// 收历史到期判定（P3③ 配额口径）：配额关（quota_bytes=0）恒到期（既有每轮
/// 必收语义）；配额开 = 超配额（早触发——squash+收压+gc 提前收敛对象库）∨
/// 距上次收历史到期（None = 进程重启后首轮，保守恒收）。
fn harvest_due(
    quota_bytes: u64,
    git_bytes: u64,
    last: Option<std::time::Instant>,
    interval: Duration,
) -> bool {
    if quota_bytes == 0 {
        return true;
    }
    if git_bytes > quota_bytes {
        return true;
    }
    last.map(|t| t.elapsed() >= interval).unwrap_or(true)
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

    /// P2-B1 亲和读面（executor claim 后回队判定的查询侧，设计 §2.1②）：只读
    /// 三态——本节点 worktree 在盘 → `Local`（零物化命中，绝不回队）；否则读
    /// `projects.workspace` JSON 的 `host_node` 登记（写面=`mark_provisioned`
    /// 建新路径，P2-B1 升级为宿主登记事实源）→ `Host`/`Unregistered`。读失败
    /// fail-open 返回 Unregistered（本地接管方向，零阻断）。
    async fn workspace_affinity(&self, session_id: &str) -> agent::WorkspaceAffinity {
        let Some(sid) = Self::normalize_sid(session_id) else {
            return agent::WorkspaceAffinity::Unregistered;
        };
        let pid = match self.resolve_project(sid).await {
            Ok(pid) => pid,
            Err(_) => return agent::WorkspaceAffinity::Unregistered,
        };
        let pid_str = pid.to_string();
        if self
            .worktree_dir(&pid_str, &sid.to_string())
            .join(".git")
            .exists()
        {
            return agent::WorkspaceAffinity::Local;
        }
        let row = match db_entities::projects::Entity::find_by_id(pid)
            .one(self.db.conn())
            .await
        {
            Ok(row) => row,
            Err(_) => return agent::WorkspaceAffinity::Unregistered,
        };
        let Some(host) = row.and_then(|r| r.workspace).and_then(|meta| {
            meta.get("host_node")
                .and_then(|v| v.as_str())
                .map(String::from)
        }) else {
            return agent::WorkspaceAffinity::Unregistered;
        };
        agent::WorkspaceAffinity::Host(host)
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
    use super::harvest_due;
    use super::maintenance_tick_interval;
    use super::purge_managed_paths;
    use std::time::Duration;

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

    /// 硬删级联防误删闸（item229 P3②）：越段拒绝（穿越/分隔符/冒号——typed Uuid
    /// 调用面不可达，锁的是未来重构面）、存在性幂等、兄弟项目零误伤。
    #[test]
    fn purge_managed_paths_rejects_unsafe_segments_idempotent_no_sibling_damage() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let projects = dir.path().join("projects");
        let worktrees = dir.path().join("worktrees");
        for d in [
            projects.join("p1").join("sub"),
            worktrees.join("p1").join("s1"),
            projects.join("p2"),
        ] {
            std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("mkdir {}: {e}", d.display()));
        }
        std::fs::write(projects.join("p1").join("f.txt"), b"x")
            .unwrap_or_else(|e| panic!("write: {e}"));

        // 越段拒绝矩阵（段校验在 impl 层 workspace::validate_seg；本函数的前缀闸
        // 对越段构造出的目标同样拒绝——双层闸都不放行）
        for bad in ["..", "../p1", "a/b", "a\\b", "a:b", ""] {
            assert!(
                purge_managed_paths(&projects, &worktrees, bad, 0).is_err(),
                "危险段必须拒绝: {bad:?}"
            );
        }
        assert!(
            projects.join("p1").exists() && worktrees.join("p1").exists(),
            "拒绝路径下受管目录零误伤"
        );

        // 幸福路径：受管双层删除 + 计数；兄弟项目 p2 零误伤
        let out = purge_managed_paths(&projects, &worktrees, "p1", 1)
            .unwrap_or_else(|e| panic!("purge p1: {e}"));
        assert!(out.main_repo_removed, "主仓层应报删");
        assert!(out.worktree_layer_removed, "会话层应报删");
        assert_eq!(out.session_worktrees, 1, "会话 worktree 计数");
        assert!(
            !projects.join("p1").exists() && !worktrees.join("p1").exists(),
            "双层目录应消失"
        );
        assert!(projects.join("p2").exists(), "兄弟项目零误伤");

        // 幂等 no-op：已删 pid 复清 = 双 false + 计数 0，不报错
        let out2 = purge_managed_paths(&projects, &worktrees, "p1", 0)
            .unwrap_or_else(|e| panic!("re-purge p1: {e}"));
        assert!(
            !out2.main_repo_removed && !out2.worktree_layer_removed,
            "缺席幂等 no-op"
        );
        assert!(projects.join("p2").exists(), "兄弟项目仍零误伤");
    }

    /// 配额触发判定矩阵（P3③）：配额关恒到期（既有语义不变）；配额开 =
    /// 超阈早触发 ∨ 间隔到期 ∨ 首轮（None 保守恒收）；未超且未到期跳过。
    #[test]
    fn harvest_due_quota_gate_matrix() {
        use std::time::Instant;
        let quota = 1024;
        let interval = Duration::from_secs(24 * 3600);
        // 配额关：任何状态恒到期（既有每轮必收）
        assert!(harvest_due(0, 0, Some(Instant::now()), interval));
        assert!(harvest_due(0, u64::MAX, None, interval));
        // 配额开 + 超阈：早触发（即便刚收过）
        assert!(harvest_due(
            quota,
            quota + 1,
            Some(Instant::now()),
            interval
        ));
        // 配额开 + 未超 + 刚收过：跳过
        assert!(!harvest_due(quota, quota, Some(Instant::now()), interval));
        assert!(!harvest_due(quota, 0, Some(Instant::now()), interval));
        // 配额开 + 未超 + 到期/首轮：到期
        assert!(harvest_due(quota, 0, None, interval));
        let stale = Instant::now() - (interval + Duration::from_secs(1));
        assert!(harvest_due(quota, 0, Some(stale), interval));
    }

    /// 维护 tick 周期（P3③）：配额关 = 收历史周期（既有语义）；配额开 =
    /// min(周期, 1h)（巡检加密）；60s 下限保持。
    #[test]
    fn maintenance_tick_interval_quota_aware() {
        let mut cfg = config::WorkspaceSection::default();
        // 配额关：24h 周期原样
        assert_eq!(
            maintenance_tick_interval(&cfg),
            Duration::from_secs(24 * 3600)
        );
        // 配额开：min(24h, 1h) = 1h
        cfg.worktree_git_quota_mb = 1024;
        assert_eq!(maintenance_tick_interval(&cfg), Duration::from_secs(3600));
        // 配额开 + 短周期（1h 以内）：周期原样不被放大
        cfg.worktree_harvest_interval_hours = 1;
        assert_eq!(maintenance_tick_interval(&cfg), Duration::from_secs(3600));
        cfg.worktree_harvest_interval_hours = 1; // 1h → 合法在界
        cfg.worktree_harvest_interval_hours = 0; // 0 → clamp 回 24h → min = 1h
        assert_eq!(maintenance_tick_interval(&cfg), Duration::from_secs(3600));
    }
}
