//! adk-rust 原生多节点执行内核垂直切片（item 132，`native-kernel` feature，默认关）。
//!
//! 骨干：框架 `adk_server::background::DurableWorker`（claim/心跳/租约/epoch fencing/
//! cancel 心跳传播/wake/prune 生命周期全部交给框架），本模块只提供框架公开的扩展面：
//! - `WorkflowExecutor`（`execute_durable`）：按 run 的 `app_name = tenant_id` 动态解析
//!   模型/团队工具集并组装 per-attempt `Runner`（`app_name` 不变，零会话数据迁移），
//!   经 `Runner::start_with_config` 驱动并读取 `RunnerInvocation::interrupt_token()`
//!   （invocation 级取消令牌，绝不用 `Runner::interrupt(session_id)`）。
//! - `SessionFrameBus`：SSE 帧经共享 pubsub 总线广播（生产为 `bus::EventBus` / Redis
//!   pubsub），跨节点 SSE 订阅不连执行节点本机、不需要 307。
//! - `SliceRunStore`（`DurableRunStore` 薄装饰器）：把 `WorkflowExecutor` 只有
//!   `Result<Value, String>` 无法表达「不可重试失败 / 审批 park / 已取消」三个缺口的
//!   问题，在唯一一次外层 `finish` 前翻译为原生 `RunOutcome::Failed{retryable:false}` /
//!   `set_checkpoint(AwaitingApproval) + wait` / `RunOutcome::Cancelled`。
//!   源码依据（adk-server 3.1.0 worker.rs / adk-session 3.1.0 run_store.rs）：
//!   - workflow 返回 `Err(String)` 被外层硬编码为 `retryable: true`（worker.rs:1391-1396）；
//!   - workflow 返回 `Ok(Value)` 被外层包装成 `RunOutcome::Completed` 后统一调一次
//!     `self.runs.finish(...)`（worker.rs:1156,1183）——自行 finish 再返回 Ok 会造成
//!     二次 finish 并触发外层 stale 告警（`FINISH ... WHERE state='running'` 拒绝第二次
//!     写，run_store.rs:210-222），本装饰器保证 inner.finish 全程只被调用一次；
//!   - workflow 路径永不产生 `Attempt::Parked`（`Attempt::Parked` 只在 `run_agent` 出现），
//!     故审批 park 由装饰器翻译为框架原生 `wait`（状态转 `Waiting`、释放租约、`wake` 后
//!     `claim` 不增 attempt，run_store.rs:19,178,195-206）。
//!
//! 会话写 fencing：原生 `LeaseFence` 只装在 `run_agent`（worker.rs:1544），workflow 路径
//! 不装；本模块自装 `AttemptFenceHook`（before/after model & tool 四钩子检查租约仍有效）
//! 并在 `FencedSessionService` 的每次持久写前核对 `DurableRunStore` 行仍是
//! `Running` 且 `lease_epoch == 本 attempt epoch`（旧主迟醒写不进会话/消息），同时过滤
//! 恢复空 user turn 的落库（保证恢复后业务用户消息行恰 1 条）。

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::run_store::{
    RUN_NOT_FOUND_CODE, RUN_STALE_EPOCH_CODE, RetryBackoff, run_not_found_error,
    run_stale_epoch_error,
};
use adk_core::{
    ActionLedger, AdkError, AdkIdentity, ApprovalScope, ApprovalStore, BeforeModelResult,
    CallbackContext, ClaimedRun, Content, DurableRunStore, Enqueued, ErrorCategory, Event,
    EventTextDeltas, InvocationHooks, LlmRequest, LlmResponse, NewRun, OnConflict, Part,
    RunCheckpointRef, RunFilter, RunOutcome, RunRecord, RunState, SessionId, ToolApproval,
    ToolConfirmationRequest, UserId,
};
use adk_runner::Runner;
use adk_server::background::{
    DurableWorker, DurableWorkerConfig, WorkerHandle, WorkflowExecutor, WorkflowRunContext,
    WorkflowState,
};
use adk_session::{
    AppendEventRequest, CreateRequest, DeleteRequest, GetRequest, ListRequest, Session,
    SessionService,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult, ErrorEnvelope};
use uuid::Uuid;

use crate::builder::{AgentBuildContext, build_agent};
use crate::deps::{AgentDeps, RunInput, TeamTools};
use crate::identity::identity_of;
use crate::translate::{plan, row_lifecycle, sse_of_error};
use transcript::EventKind;

/// attended 原生工作流目标名（区别于框架静态 `target → Runner` 的 agent target）。
pub const NATIVE_TARGET: &str = "adk-native-agent";
/// 默认原生队列名：与既有自研 attended 镜像队列 `attended` 和 goal `tasks` 隔离，
/// 蓝绿灰度期绝不双消费同一队列。
pub const NATIVE_QUEUE: &str = "attended-native";
/// 单次 `finish` 前在 store 装饰器内翻译的内部指令键（不会落库到 result 字段）。
const DIRECTIVE_KEY: &str = "__adk_native_kernel_directive";

/// 内核配置（由 `[ha] native_kernel_enabled` 控制装配，`retain_finished` 恒 None 防跨队列误清）。
#[derive(Debug, Clone)]
pub struct NativeKernelConfig {
    /// 默认 false：配置开关关闭时不启动任何 worker。
    pub enabled: bool,
    /// 消费队列（蓝绿隔离键）。
    pub queue: String,
    /// 租约 TTL（框架心跳周期 = ttl/3）。
    pub lease_ttl: Duration,
    /// 空闲轮询间隔。
    pub poll_interval: Duration,
    /// 单 worker 最大并发 run 数。
    pub max_concurrent_runs: usize,
    /// 单 run 最大 attempt 数（含 crash 恢复；不可重试错误不受此值影响恒 1 次）。
    pub max_attempts: u32,
    /// 可重试模型失败首次退避基数（后续按 RetryBackoff 指数退避，Retry-After 优先）。
    pub retry_initial: Duration,
}

impl Default for NativeKernelConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            queue: NATIVE_QUEUE.to_string(),
            lease_ttl: Duration::from_secs(30),
            poll_interval: Duration::from_millis(200),
            max_concurrent_runs: 4,
            max_attempts: 3,
            retry_initial: Duration::from_secs(5),
        }
    }
}

impl From<&config::HaSection> for NativeKernelConfig {
    fn from(ha: &config::HaSection) -> Self {
        Self {
            enabled: ha.native_kernel_enabled,
            ..Self::default()
        }
    }
}

impl NativeKernelConfig {
    /// 生成框架 `DurableWorkerConfig`：`with_retain_finished(None)` 硬编码——
    /// adk-session 的 `PRUNE` SQL 无 queue 过滤（run_store.rs:232-236），开启自动
    /// prune 会跨队列删 goal/subagent/其他租户的完成行，故原生 attended worker 恒关闭。
    pub fn worker_config(&self, worker_id: impl Into<String>) -> DurableWorkerConfig {
        DurableWorkerConfig::default()
            .with_worker_id(worker_id)
            .with_queue(self.queue.clone())
            .with_lease_ttl(self.lease_ttl)
            .with_poll_interval(self.poll_interval)
            .with_max_concurrent_runs(self.max_concurrent_runs)
            .with_retain_finished(None)
            .with_approval_timeout(None)
    }
}

fn adk_to_app(e: &AdkError) -> AppError {
    AppError::Upstream(format!("{} {}", e.code, e.message))
}

fn lock_track(m: &Mutex<LeaseTrackInner>) -> std::sync::MutexGuard<'_, LeaseTrackInner> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn is_uuid_str(s: &str) -> bool {
    Uuid::parse_str(s).is_ok()
}

// ---------------------------------------------------------------------------
// 帧总线抽象（生产桥接 bus::EventBus，测试桥接共享 PubSub 上的两实例 EventBus）
// ---------------------------------------------------------------------------

/// 会话 SSE 帧总线接口：跨节点实时投递通道（不新建 delta 事件表——transcript 已承载回放）。
pub trait SessionFrameBus: Send + Sync + fmt::Debug {
    fn publish_frame<'a>(
        &'a self,
        session_id: Uuid,
        event: wire::SseEvent,
    ) -> futures::future::BoxFuture<'a, AppResult<()>>;

    fn subscribe_session<'a>(
        &'a self,
        session_id: Uuid,
    ) -> futures::future::BoxFuture<'a, AppResult<mpsc::Receiver<wire::SseEvent>>>;
}

// ---------------------------------------------------------------------------
// SQL 存储装配（SQLite / PG 双后端：框架原生 run/approval/action-ledger store）
// ---------------------------------------------------------------------------

/// 共享持久后端句柄（每个节点可各自打开独立连接池指向同一库文件/DSN）。
pub struct NativeStores {
    pub inner_runs: Arc<dyn DurableRunStore>,
    pub approvals: Arc<dyn ApprovalStore>,
    pub action_ledger: Arc<dyn ActionLedger>,
    pub steer: SteerInboxStore,
}

impl fmt::Debug for NativeStores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeStores").finish_non_exhaustive()
    }
}

impl NativeStores {
    /// 打开独立 SQLite 连接池（WAL + busy_timeout）并迁移框架全部原生表 + steer 表。
    pub async fn connect_sqlite(database_url: &str) -> AppResult<Self> {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
        use std::str::FromStr as _;
        let opts = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| AppError::Database(format!("sqlite url 解析失败：{e}")))?
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(30))
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(30))
            .connect_with(opts)
            .await
            .map_err(|e| AppError::Database(format!("sqlite pool 连接失败：{e}")))?;
        Self::from_sqlite_pool(pool).await
    }

    /// 复用既有 SQLite 池构造（solo 可复用 session/run store 所在池）。
    pub async fn from_sqlite_pool(pool: sqlx::SqlitePool) -> AppResult<Self> {
        let runs = adk_session::SqliteRunStore::from_pool(pool.clone());
        runs.migrate().await.map_err(|e| adk_to_app(&e))?;
        let approvals = adk_session::SqliteApprovalStore::from_pool(pool.clone());
        approvals.migrate().await.map_err(|e| adk_to_app(&e))?;
        let ledger = adk_session::SqliteActionLedger::from_pool(pool.clone());
        ledger.migrate().await.map_err(|e| adk_to_app(&e))?;
        let steer = SteerInboxStore::Sqlite(pool);
        steer.migrate().await?;
        Ok(Self {
            inner_runs: Arc::new(runs),
            approvals: Arc::new(approvals),
            action_ledger: Arc::new(ledger),
            steer,
        })
    }

    /// PostgreSQL 集群后端（共享 PG：框架 PostgresRunStore + PostgresApprovalStore +
    /// PostgresActionLedger；审批与工具账本在 3.1.0 均有现成 SQL 实现，无需自建表）。
    #[cfg(feature = "postgres")]
    pub async fn connect_postgres(dsn: &str) -> AppResult<Self> {
        let pool = sqlx::PgPool::connect(dsn)
            .await
            .map_err(|e| AppError::Database(format!("pg pool 连接失败：{e}")))?;
        let runs = adk_session::PostgresRunStore::from_pool(pool.clone());
        runs.migrate().await.map_err(|e| adk_to_app(&e))?;
        let approvals = adk_session::PostgresApprovalStore::from_pool(pool.clone());
        approvals.migrate().await.map_err(|e| adk_to_app(&e))?;
        let ledger = adk_session::PostgresActionLedger::from_pool(pool.clone());
        ledger.migrate().await.map_err(|e| adk_to_app(&e))?;
        let steer = SteerInboxStore::Postgres(pool);
        steer.migrate().await?;
        Ok(Self {
            inner_runs: Arc::new(runs),
            approvals: Arc::new(approvals),
            action_ledger: Arc::new(ledger),
            steer,
        })
    }
}

// ---------------------------------------------------------------------------
// 跨节点 steer 共享收件箱（adk-core SteeringInbox 为进程内 VecDeque，跨节点须持久层桥接）
// ---------------------------------------------------------------------------

const STEER_DDL: &str = "\
CREATE TABLE IF NOT EXISTS adk_native_steer_inbox (\
    steer_id TEXT PRIMARY KEY, \
    app_name TEXT NOT NULL, \
    user_id TEXT NOT NULL, \
    session_id TEXT NOT NULL, \
    text TEXT NOT NULL, \
    status TEXT NOT NULL, \
    created_at_us BIGINT NOT NULL)";

const STEER_INDEX_DDL: &str = "\
CREATE INDEX IF NOT EXISTS adk_native_steer_session \
    ON adk_native_steer_inbox (app_name, user_id, session_id, status)";

/// steer 收件箱存储池枚举（SQL 均用 `$N` 占位符，SQLite/PG 同形）。
#[derive(Clone)]
pub enum SteerInboxStore {
    Sqlite(sqlx::SqlitePool),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::PgPool),
}

impl fmt::Debug for SteerInboxStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteerInboxStore").finish()
    }
}

struct PendingSteer {
    steer_id: String,
    text: String,
}

impl SteerInboxStore {
    pub fn sqlite_pool(&self) -> Option<&sqlx::SqlitePool> {
        match self {
            Self::Sqlite(pool) => Some(pool),
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => None,
        }
    }

    pub async fn migrate(&self) -> AppResult<()> {
        match self {
            Self::Sqlite(pool) => {
                for sql in [STEER_DDL, STEER_INDEX_DDL] {
                    sqlx::query(sql)
                        .execute(pool)
                        .await
                        .map_err(|e| AppError::Database(format!("steer 表迁移失败：{e}")))?;
                }
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                for sql in [STEER_DDL, STEER_INDEX_DDL] {
                    sqlx::query(sql)
                        .execute(pool)
                        .await
                        .map_err(|e| AppError::Database(format!("steer 表迁移失败：{e}")))?;
                }
            }
        }
        Ok(())
    }

    async fn enqueue(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        session_id: Uuid,
        text: &str,
    ) -> AppResult<String> {
        let steer_id = Uuid::now_v7().to_string();
        let now_us = Utc::now().timestamp_micros();
        let app = tenant_id.to_string();
        let user = user_id.to_string();
        let sid = session_id.to_string();
        match self {
            Self::Sqlite(pool) => {
                sqlx::query(
                    "INSERT INTO adk_native_steer_inbox \
                     (steer_id, app_name, user_id, session_id, text, status, created_at_us) \
                     VALUES ($1, $2, $3, $4, $5, 'pending', $6)",
                )
                .bind(&steer_id)
                .bind(&app)
                .bind(&user)
                .bind(&sid)
                .bind(text)
                .bind(now_us)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 入箱失败：{e}")))?;
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                sqlx::query(
                    "INSERT INTO adk_native_steer_inbox \
                     (steer_id, app_name, user_id, session_id, text, status, created_at_us) \
                     VALUES ($1, $2, $3, $4, $5, 'pending', $6)",
                )
                .bind(&steer_id)
                .bind(&app)
                .bind(&user)
                .bind(&sid)
                .bind(text)
                .bind(now_us)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 入箱失败：{e}")))?;
            }
        }
        Ok(steer_id)
    }

    async fn set_status_if(&self, steer_id: &str, next: &str, expect: &str) -> AppResult<bool> {
        const SQL: &str = "UPDATE adk_native_steer_inbox SET status = $1 \
                           WHERE steer_id = $2 AND status = $3";
        let n = match self {
            Self::Sqlite(pool) => sqlx::query(SQL)
                .bind(next)
                .bind(steer_id)
                .bind(expect)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 状态更新失败：{e}")))?
                .rows_affected(),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query(SQL)
                .bind(next)
                .bind(steer_id)
                .bind(expect)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 状态更新失败：{e}")))?
                .rows_affected(),
        };
        Ok(n > 0)
    }

    async fn take_pending(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: &str,
    ) -> AppResult<Vec<PendingSteer>> {
        const SELECT_SQL: &str = "\
            SELECT steer_id, text FROM adk_native_steer_inbox \
            WHERE app_name = $1 AND user_id = $2 AND session_id = $3 AND status = 'pending' \
            ORDER BY created_at_us LIMIT 16";
        let rows: Vec<(String, String)> = match self {
            Self::Sqlite(pool) => sqlx::query_as(SELECT_SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(session_id)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 读取失败：{e}")))?,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_as(SELECT_SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(session_id)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 读取失败：{e}")))?,
        };
        let mut out = Vec::with_capacity(rows.len());
        for (steer_id, text) in rows {
            if self
                .set_status_if(&steer_id, "dispatched", "pending")
                .await?
            {
                out.push(PendingSteer { steer_id, text });
            }
        }
        Ok(out)
    }

    async fn finish_status(&self, steer_id: &str, next: &str) -> AppResult<()> {
        const SQL: &str = "UPDATE adk_native_steer_inbox SET status = $1 \
                           WHERE steer_id = $2 AND status = 'dispatched'";
        match self {
            Self::Sqlite(pool) => {
                sqlx::query(SQL)
                    .bind(next)
                    .bind(steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 状态更新失败：{e}")))?;
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                sqlx::query(SQL)
                    .bind(next)
                    .bind(steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 状态更新失败：{e}")))?;
            }
        }
        Ok(())
    }

    async fn requeue(&self, steer_id: &str) -> AppResult<()> {
        self.finish_status(steer_id, "pending").await
    }
}

// ---------------------------------------------------------------------------
// SliceRunStore：epoch/心跳跟踪 + directive 终态单次翻译
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct LeaseTrackInner {
    epoch: u64,
    valid_until: tokio::time::Instant,
    lost: bool,
}

impl LeaseTrackInner {
    fn is_valid(&self) -> bool {
        !self.lost && tokio::time::Instant::now() < self.valid_until
    }
}

/// 包装内层 `DurableRunStore`，挂给 `DurableWorker`（worker 的 claim/heartbeat/finish
/// 全部流经它，保证装饰器视角与 worker 完全一致）。不同模拟节点各持独立 wrapper
/// 实例（各自独立内存 map），只共享底层 SQL store，逼近跨进程语义。
pub struct SliceRunStore {
    inner: Arc<dyn DurableRunStore>,
    tracks: DashMap<String, Arc<Mutex<LeaseTrackInner>>>,
}

impl fmt::Debug for SliceRunStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SliceRunStore").finish_non_exhaustive()
    }
}

impl SliceRunStore {
    pub fn new(inner: Arc<dyn DurableRunStore>) -> Self {
        Self {
            inner,
            tracks: DashMap::new(),
        }
    }

    pub fn inner(&self) -> &Arc<dyn DurableRunStore> {
        &self.inner
    }

    fn track_for(&self, run_id: &str, epoch: u64) -> Option<Arc<Mutex<LeaseTrackInner>>> {
        let track = self
            .tracks
            .get(run_id)
            .map(|entry| Arc::clone(entry.value()))?;
        if lock_track(&track).epoch == epoch {
            Some(track)
        } else {
            None
        }
    }

    /// 构造一个指定 epoch 的测试/诊断 track（T5 旧主迟醒直验用；不放进在线 map）。
    pub fn detached_track(&self, epoch: u64, ttl: Duration) -> Arc<Mutex<LeaseTrackInner>> {
        Arc::new(Mutex::new(LeaseTrackInner {
            epoch,
            valid_until: tokio::time::Instant::now() + ttl,
            lost: false,
        }))
    }
}

#[derive(Deserialize)]
struct Directive {
    kind: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    retryable: bool,
    #[serde(default)]
    backoff_ms: Option<u64>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    invocation_id: Option<String>,
    #[serde(default)]
    fingerprints: Option<Vec<String>>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
}

fn directive_of(outcome: &RunOutcome) -> Option<Directive> {
    let RunOutcome::Completed(value) = outcome else {
        return None;
    };
    let raw = value.get(DIRECTIVE_KEY)?.clone();
    serde_json::from_value(raw).ok()
}

fn directive_value(payload: Value) -> Value {
    json!({ DIRECTIVE_KEY: payload })
}

#[async_trait]
impl DurableRunStore for SliceRunStore {
    async fn enqueue(&self, run: NewRun) -> adk_core::Result<Enqueued> {
        self.inner.enqueue(run).await
    }

    async fn claim(
        &self,
        queue: &str,
        worker: &str,
        ttl: Duration,
    ) -> adk_core::Result<Option<ClaimedRun>> {
        let claimed = self.inner.claim(queue, worker, ttl).await?;
        if let Some(c) = &claimed {
            self.tracks.insert(
                c.record.run_id.clone(),
                Arc::new(Mutex::new(LeaseTrackInner {
                    epoch: c.epoch,
                    valid_until: tokio::time::Instant::now() + ttl,
                    lost: false,
                })),
            );
        }
        Ok(claimed)
    }

    async fn heartbeat(&self, run_id: &str, epoch: u64, ttl: Duration) -> adk_core::Result<bool> {
        let sent = tokio::time::Instant::now();
        match self.inner.heartbeat(run_id, epoch, ttl).await {
            Ok(cancel) => {
                if let Some(track) = self.track_for(run_id, epoch) {
                    let mut g = lock_track(&track);
                    g.valid_until = sent + ttl;
                    g.lost = false;
                }
                Ok(cancel)
            }
            Err(e) => {
                if (e.code == RUN_STALE_EPOCH_CODE || e.code == RUN_NOT_FOUND_CODE)
                    && let Some(track) = self.track_for(run_id, epoch)
                {
                    lock_track(&track).lost = true;
                }
                Err(e)
            }
        }
    }

    async fn set_checkpoint(
        &self,
        run_id: &str,
        epoch: u64,
        checkpoint: RunCheckpointRef,
    ) -> adk_core::Result<()> {
        self.inner.set_checkpoint(run_id, epoch, checkpoint).await
    }

    async fn wait(
        &self,
        run_id: &str,
        epoch: u64,
        until: Option<DateTime<Utc>>,
    ) -> adk_core::Result<()> {
        let r = self.inner.wait(run_id, epoch, until).await;
        if r.is_ok() {
            self.tracks.remove(run_id);
        }
        r
    }

    async fn wake(&self, run_id: &str) -> adk_core::Result<()> {
        self.inner.wake(run_id).await
    }

    async fn finish(
        &self,
        run_id: &str,
        epoch: u64,
        outcome: RunOutcome,
    ) -> adk_core::Result<RunRecord> {
        let res = match directive_of(&outcome) {
            Some(d) if d.kind == "cancelled" => {
                self.inner
                    .finish(run_id, epoch, RunOutcome::Cancelled)
                    .await
            }
            Some(d) if d.kind == "failed" => {
                self.inner
                    .finish(
                        run_id,
                        epoch,
                        RunOutcome::Failed {
                            error: d.error.unwrap_or_else(|| "attempt failed".to_string()),
                            retryable: d.retryable,
                            backoff: d.backoff_ms.map(Duration::from_millis),
                        },
                    )
                    .await
            }
            Some(d) if d.kind == "park" => {
                let session_id = d.session_id.unwrap_or_default();
                let fingerprints = d.fingerprints.unwrap_or_default();
                self.inner
                    .set_checkpoint(
                        run_id,
                        epoch,
                        RunCheckpointRef::AwaitingApproval {
                            session_id,
                            invocation_id: d.invocation_id,
                            fingerprints,
                            expires_at: d.expires_at,
                        },
                    )
                    .await?;
                self.inner.wait(run_id, epoch, d.expires_at).await?;
                self.tracks.remove(run_id);
                return match self.inner.get(run_id).await? {
                    Some(record) => Ok(record),
                    None => Err(run_not_found_error(run_id)),
                };
            }
            _ => self.inner.finish(run_id, epoch, outcome).await,
        };
        if let Ok(rec) = &res
            && rec.state != RunState::Running
        {
            self.tracks.remove(run_id);
        }
        res
    }

    async fn request_cancel(&self, run_id: &str) -> adk_core::Result<()> {
        self.inner.request_cancel(run_id).await
    }

    async fn get(&self, run_id: &str) -> adk_core::Result<Option<RunRecord>> {
        self.inner.get(run_id).await
    }

    async fn list(&self, filter: RunFilter) -> adk_core::Result<Vec<RunRecord>> {
        self.inner.list(filter).await
    }

    async fn prune(&self, finished_before: DateTime<Utc>) -> adk_core::Result<u64> {
        self.inner.prune(finished_before).await
    }
}

// ---------------------------------------------------------------------------
// AttemptFence + FencedSessionService：workflow 路径补齐原生 LeaseFence 等价物
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct AttemptFence {
    inner: Arc<dyn DurableRunStore>,
    track: Arc<Mutex<LeaseTrackInner>>,
    run_id: String,
    epoch: u64,
}

impl fmt::Debug for AttemptFence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttemptFence")
            .field("run_id", &self.run_id)
            .field("epoch", &self.epoch)
            .finish()
    }
}

impl AttemptFence {
    fn is_locally_valid(&self) -> bool {
        let g = lock_track(&self.track);
        g.epoch == self.epoch && g.is_valid()
    }

    async fn verify(&self) -> adk_core::Result<()> {
        if !self.is_locally_valid() {
            return Err(run_stale_epoch_error(&self.run_id, self.epoch));
        }
        match self.inner.get(&self.run_id).await {
            Ok(Some(r)) if r.state == RunState::Running && r.lease_epoch == self.epoch => Ok(()),
            Ok(Some(_)) => Err(run_stale_epoch_error(&self.run_id, self.epoch)),
            Ok(None) => Err(run_not_found_error(&self.run_id)),
            Err(e) => Err(e),
        }
    }
}

/// `RunConfig.invocation_hooks`：模型/工具调用四边界 fence（对标原生 worker.rs:2236-2283
/// `LeaseFence`——workflow 路径框架不装它，本模块补上）。
#[derive(Debug)]
struct AttemptFenceHook {
    fence: AttemptFence,
}

#[async_trait]
impl InvocationHooks for AttemptFenceHook {
    async fn before_model(
        &self,
        _ctx: Arc<dyn CallbackContext>,
        request: LlmRequest,
    ) -> adk_core::Result<BeforeModelResult> {
        self.fence.verify().await?;
        Ok(BeforeModelResult::Continue(request))
    }

    async fn after_model(
        &self,
        _ctx: Arc<dyn CallbackContext>,
        _response: LlmResponse,
    ) -> adk_core::Result<Option<LlmResponse>> {
        self.fence.verify().await?;
        Ok(None)
    }

    async fn before_tool(
        &self,
        _ctx: Arc<dyn CallbackContext>,
    ) -> adk_core::Result<Option<Content>> {
        self.fence.verify().await?;
        Ok(None)
    }

    async fn after_tool(
        &self,
        _ctx: Arc<dyn CallbackContext>,
    ) -> adk_core::Result<Option<Content>> {
        self.fence.verify().await?;
        Ok(None)
    }
}

/// 会话服务装饰器：每次持久写前验证 `lease_epoch`（fencing 会话行/消息写入）；
/// 跳过框架为恢复空 user turn 写入的空用户事件（runner.rs:1660-1674 对空 turn 仍
/// 无条件 append），保证崩溃恢复后业务 user 消息行恰 1 条、无空白用户气泡。
struct FencedSessionService {
    inner: Arc<dyn SessionService>,
    fence: AttemptFence,
}

impl FencedSessionService {
    fn skip_event(ev: &Event) -> bool {
        if ev.author != "user" || ev.actions.steering.is_some() {
            return false;
        }
        match &ev.llm_response.content {
            None => true,
            Some(c) => c
                .parts
                .iter()
                .all(|p| matches!(p, Part::Text { text } if text.trim().is_empty())),
        }
    }

    async fn append_checked(
        &self,
        event: Event,
        identity: Option<&AdkIdentity>,
        sid: &str,
    ) -> adk_core::Result<()> {
        if Self::skip_event(&event) {
            return Ok(());
        }
        self.fence.verify().await?;
        match identity {
            Some(identity) => {
                self.inner
                    .append_event_for_identity(AppendEventRequest {
                        identity: identity.clone(),
                        event,
                    })
                    .await
            }
            None => self.inner.append_event(sid, event).await,
        }
    }
}

#[async_trait]
impl SessionService for FencedSessionService {
    async fn create(&self, req: CreateRequest) -> adk_core::Result<Box<dyn Session>> {
        self.inner.create(req).await
    }

    async fn get(&self, req: GetRequest) -> adk_core::Result<Box<dyn Session>> {
        self.inner.get(req).await
    }

    async fn get_for_identity(&self, identity: &AdkIdentity) -> adk_core::Result<Box<dyn Session>> {
        self.inner.get_for_identity(identity).await
    }

    async fn list(&self, req: ListRequest) -> adk_core::Result<Vec<Box<dyn Session>>> {
        self.inner.list(req).await
    }

    async fn delete(&self, req: DeleteRequest) -> adk_core::Result<()> {
        self.inner.delete(req).await
    }

    async fn append_event(&self, session_id: &str, event: Event) -> adk_core::Result<()> {
        self.append_checked(event, None, session_id).await
    }

    async fn append_event_for_identity(&self, req: AppendEventRequest) -> adk_core::Result<()> {
        self.append_checked(
            req.event,
            Some(&req.identity),
            req.identity.session_id.as_ref(),
        )
        .await
    }

    async fn delete_all_sessions(&self, app_name: &str, user_id: &str) -> adk_core::Result<()> {
        self.inner.delete_all_sessions(app_name, user_id).await
    }
}

/// 显式验证「旧 epoch 尝试写会话」的公开探针（T5 迟醒旧主直验；不在正常执行路径调用）。
#[allow(clippy::too_many_arguments)] // 显式 fencing 探针参数面
pub async fn verify_stale_session_write_rejected(
    sessions: Arc<dyn SessionService>,
    inner: Arc<dyn DurableRunStore>,
    track: Arc<Mutex<LeaseTrackInner>>,
    tenant_id: Uuid,
    owner_user_id: Uuid,
    session_id: Uuid,
    run_id: &str,
    old_epoch: u64,
    event: Event,
) -> adk_core::Result<()> {
    lock_track(&track).epoch = old_epoch;
    let fenced = FencedSessionService {
        inner: sessions,
        fence: AttemptFence {
            inner,
            track,
            run_id: run_id.to_string(),
            epoch: old_epoch,
        },
    };
    fenced
        .append_event_for_identity(AppendEventRequest {
            identity: identity_of(tenant_id, owner_user_id, session_id).map_err(|e| {
                AdkError::new(
                    adk_core::ErrorComponent::Session,
                    adk_core::ErrorCategory::InvalidInput,
                    "native.invalid_identity",
                    e.to_string(),
                )
            })?,
            event,
        })
        .await
}

// ---------------------------------------------------------------------------
// 模型解析抽象（生产走 ModelResolver/ProviderFactory；测试注入脚本假模型，零外部 API）
// ---------------------------------------------------------------------------

pub struct NativeModelSpec {
    pub model: Arc<dyn adk_core::Llm>,
    pub model_id: Uuid,
    pub context_window: u64,
    pub thinking_effort: Option<adk_core::Effort>,
}

#[async_trait]
pub trait NativeModelProvider: Send + Sync + fmt::Debug {
    async fn resolve_model(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        model_override: Option<Uuid>,
    ) -> AppResult<NativeModelSpec>;
}

/// 生产模型解析实现（与 `AgentService::assemble` 同源的 ModelResolver + ProviderFactory
/// + 会话 thinkingLevel）。
pub struct ResolverModelProvider {
    pub resolver: Arc<llm::ModelResolver>,
    pub db: db_core::Database,
}

impl fmt::Debug for ResolverModelProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolverModelProvider").finish()
    }
}

#[async_trait]
impl NativeModelProvider for ResolverModelProvider {
    async fn resolve_model(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        model_override: Option<Uuid>,
    ) -> AppResult<NativeModelSpec> {
        let resolved = self
            .resolver
            .resolve(tenant_id, model_override, session_id)
            .await
            .map_err(|e| match e {
                AppError::ModelUnavailable(_) => e,
                other => AppError::ModelUnavailable(other.to_string()),
            })?;
        let thinking_plan =
            crate::thinking::session_thinking_plan_from_db(&self.db, tenant_id, session_id).await;
        let model = llm::ProviderFactory::build_with_thinking_plan(&resolved, thinking_plan)
            .map_err(|_| AppError::ModelUnavailable("模型不可用".into()))?;
        Ok(NativeModelSpec {
            model,
            model_id: resolved.model_id,
            context_window: resolved.context_window,
            thinking_effort: thinking_plan.request_effort(),
        })
    }
}

// ---------------------------------------------------------------------------
// 终态帧 outbox + 框架原生 WorkerHooks::on_finish（保证先落 store 终态、后发终态 SSE）
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct PendingTerminal {
    epoch: u64,
    session_id: Uuid,
    row: transcript::NewSessionEvent,
    sse: wire::SseEvent,
}

/// 框架 `WorkerHooks`：外层 `finish` 成功落库（含装饰器翻译为 wait 的 park 分支返回
/// `Waiting` 行）后才回调（worker.rs:1183-1188）。在此落终态 transcript 行并发布终态
/// 帧到共享 bus，杜绝「客户端已收到 RunFinished，但 DurableRunStore 仍是 Running」
/// 的倒挂窗口（客户端收终态后立即查 run_status 必见 running:false）。
struct NativeWorkerHooks {
    deps: Arc<AgentDeps>,
    frames: Arc<dyn SessionFrameBus>,
    outbox: Arc<DashMap<String, PendingTerminal>>,
}

#[async_trait]
impl adk_server::background::WorkerHooks for NativeWorkerHooks {
    async fn on_finish(&self, run: &RunRecord) {
        if run.state == RunState::Queued {
            return; // 可重试失败被框架重排队：非本次终态
        }
        if let Some((_, term)) = self
            .outbox
            .remove_if(&run.run_id, |_, v| v.epoch == run.lease_epoch)
        {
            if let Err(e) = self.deps.transcript_append(term.session_id, term.row).await {
                tracing::warn!(session_id = %term.session_id, error = ?e, "native 终态行落库失败");
            }
            if let Err(e) = self.frames.publish_frame(term.session_id, term.sse).await {
                tracing::warn!(session_id = %term.session_id, error = ?e, "native 终态帧 bus 发布失败");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// NativeExecutor：WorkflowExecutor 实现（跨租户、跨会话动态 Runner 解析）
// ---------------------------------------------------------------------------

#[derive(PartialEq, Eq, Hash)]
struct AgentCacheKey {
    tenant_id: Uuid,
    team_id: Uuid,
    model_id: Uuid,
    model_name: String,
    thinking: String,
    tool_name: String,
    skill_chars: u64,
}

/// 原生执行体：经框架 `WorkflowExecutor` 扩展点驱动 adk `Runner`。
pub struct NativeExecutor {
    config: NativeKernelConfig,
    deps: Arc<AgentDeps>,
    models: Arc<dyn NativeModelProvider>,
    stores: Arc<NativeStores>,
    slice_runs: Arc<SliceRunStore>,
    frames: Arc<dyn SessionFrameBus>,
    outbox: Arc<DashMap<String, PendingTerminal>>,
    agent_cache: DashMap<AgentCacheKey, Arc<dyn adk_core::Agent>>,
}

impl fmt::Debug for NativeExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeExecutor")
            .field("queue", &self.config.queue)
            .finish_non_exhaustive()
    }
}

impl NativeExecutor {
    pub fn new(
        config: NativeKernelConfig,
        deps: Arc<AgentDeps>,
        models: Arc<dyn NativeModelProvider>,
        stores: Arc<NativeStores>,
        slice_runs: Arc<SliceRunStore>,
        frames: Arc<dyn SessionFrameBus>,
    ) -> Self {
        Self {
            config,
            deps,
            models,
            stores,
            slice_runs,
            frames,
            outbox: Arc::new(DashMap::new()),
            agent_cache: DashMap::new(),
        }
    }

    pub fn run_store(&self) -> Arc<SliceRunStore> {
        Arc::clone(&self.slice_runs)
    }

    async fn emit_sse(&self, session_id: Uuid, ev: wire::SseEvent) {
        if let Err(e) = self.frames.publish_frame(session_id, ev).await {
            tracing::warn!(session_id = %session_id, error = ?e, "native SSE 帧 bus 发布失败");
        }
    }

    async fn emit_lifecycle(
        &self,
        session_id: Uuid,
        kind: i16,
        biz_run_id: &str,
        sse: wire::SseEvent,
        text: Option<String>,
    ) {
        if let Err(e) = self
            .deps
            .transcript_append(session_id, row_lifecycle(kind, biz_run_id, text))
            .await
        {
            tracing::warn!(session_id = %session_id, error = ?e, "native lifecycle 落库失败");
        }
        self.emit_sse(session_id, sse).await;
    }

    /// 以 durable run_id 为 outbox 键入队终态帧（防同 session 不同 run 串扰）。
    #[allow(clippy::too_many_arguments)] // 终态行/SSE 字段一一对应
    fn queue_terminal_for_run(
        &self,
        durable_run_id: &str,
        epoch: u64,
        session_id: Uuid,
        kind: i16,
        biz_run_id: &str,
        sse: wire::SseEvent,
        text: Option<String>,
    ) {
        self.outbox.insert(
            durable_run_id.to_string(),
            PendingTerminal {
                epoch,
                session_id,
                row: row_lifecycle(kind, biz_run_id, text),
                sse,
            },
        );
    }

    fn queue_early_error(
        &self,
        durable_run_id: &str,
        epoch: u64,
        session_id: Uuid,
        input: &RunInput,
        err: &AppError,
    ) -> String {
        let mut envelope = ErrorEnvelope::from(err);
        envelope.trace_id = input.trace_id.clone();
        let message = envelope.message.clone();
        self.queue_terminal_for_run(
            durable_run_id,
            epoch,
            session_id,
            EventKind::RUN_ERROR,
            &input.run_id,
            wire::SseEvent::RunError {
                run_id: input.run_id.clone(),
                envelope,
            },
            Some(message.clone()),
        );
        message
    }

    fn fail_directive(message: String, retryable: bool, backoff_ms: Option<u64>) -> Value {
        directive_value(json!({
            "kind": "failed",
            "error": message,
            "retryable": retryable,
            "backoff_ms": backoff_ms,
        }))
    }

    async fn ensure_session(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        identity: &AdkIdentity,
    ) -> adk_core::Result<()> {
        let svc: &dyn SessionService = self.deps.sessions.as_ref();
        match svc.get_for_identity(identity).await {
            Ok(_) => Ok(()),
            Err(e) if e.is_not_found() || e.code == "session.not_found" => {
                match svc
                    .create(CreateRequest {
                        app_name: tenant_id.to_string(),
                        user_id: owner_user_id.to_string(),
                        session_id: Some(session_id.to_string()),
                        state: HashMap::new(),
                    })
                    .await
                {
                    Ok(_) => Ok(()),
                    Err(err)
                        if err.code == "session.already_exists"
                            || err.category == ErrorCategory::Conflict =>
                    {
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn team_id_for(
        &self,
        record: &RunRecord,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<Uuid> {
        if let Some(t) = record
            .input
            .get("team_id")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            return Ok(t);
        }
        let row = self
            .deps
            .db
            .tenant_scope(tenant_id)
            .find_by_id::<db_entities::sessions::Entity>(session_id)
            .await
            .map_err(|e| AppError::Database(format!("读取会话 team_id 失败：{e}")))?;
        row.map(|r| r.team_id)
            .ok_or_else(|| AppError::Invalid("会话行不存在，无法解析 team_id".into()))
    }

    async fn cached_agent(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        spec: &NativeModelSpec,
        team_tools: &TeamTools,
    ) -> AppResult<Arc<dyn adk_core::Agent>> {
        let thinking = spec
            .thinking_effort
            .map(|e| format!("{e:?}"))
            .unwrap_or_default();
        let key = AgentCacheKey {
            tenant_id,
            team_id,
            model_id: spec.model_id,
            model_name: spec.model.name().to_string(),
            thinking,
            tool_name: team_tools.toolset.name().to_string(),
            skill_chars: team_tools.skill_prompt_chars,
        };
        if let Some(hit) = self.agent_cache.get(&key) {
            return Ok(Arc::clone(hit.value()));
        }
        let instruction =
            crate::prompts::assemble_base_instruction(self.deps.subagent.get().is_some());
        let agent_ctx = AgentBuildContext {
            app_name: tenant_id.to_string(),
            agent_name: "root".into(),
            instruction,
            model: spec.model.clone(),
            tools: team_tools.toolset.clone(),
            max_iterations: 8,
            tool_timeout: Duration::from_secs(60),
            intra: Some(crate::compaction::build_intra(10, 3)),
            events_compaction: None,
            context_compaction: None,
            summarizing_history_compactor: None,
            // 原生执行路径不挂 Runner.durable_run_store：取消只走 DurableRunStore
            // request_cancel（精确 run_id）+ invocation.interrupt_token()，绝不触发
            // Runner::interrupt 对同 session 跨 queue durable 行的批量 request_cancel。
            durable_runs: None,
            memory: None,
            thinking_effort: spec.thinking_effort,
        };
        let agent = build_agent(agent_ctx).await?;
        let arc: Arc<dyn adk_core::Agent> = Arc::new(agent);
        self.agent_cache.insert(key, Arc::clone(&arc));
        Ok(arc)
    }

    #[allow(clippy::too_many_arguments)] // Runner 每 attempt 装配输入（同 service::assemble 惯例）
    async fn build_runner_for_attempt(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        spec: &NativeModelSpec,
        agent: Arc<dyn adk_core::Agent>,
        session_service: Arc<dyn SessionService>,
    ) -> AppResult<Runner> {
        // LlmAgent 本体按 (tenant, team, model_id, thinking, toolset 名/skill 指纹) 缓存；
        // 每会话/每 attempt 不同的 runtime_toolsets、审批/账本/审计、RunConfig 与 memory
        // 适配器均每次新鲜装配，跨 attempt 不错用旧 RunConfig 或旧审批桥。
        let memory = match self.deps.memory.as_ref() {
            Some(svc) => {
                let mem_project =
                    crate::memory::session_project_id(&self.deps.db, tenant_id, session_id).await;
                let mid = crate::memory::memory_identity(
                    tenant_id,
                    owner_user_id,
                    Some(team_id),
                    mem_project,
                );
                let adapter = adk_memory::MemoryServiceAdapter::new(
                    svc.clone(),
                    mid.app_name.clone(),
                    mid.user_id,
                );
                let adapter = match mid.project_id {
                    Some(pid) => adapter.with_project_id(pid),
                    None => adapter,
                };
                Some(Arc::new(adapter) as Arc<dyn adk_core::Memory>)
            }
            None => None,
        };
        // 不装 PlatformHooks.on_model_error：hooks.rs:95-108 会把非重试 LLM 400 也改写
        // 成「兜底文本终答」让持久层误判 Completed；原生持久执行保留真实 AdkError 分类。
        let base_rc = adk_core::RunConfig::default();
        let mut b = Runner::builder()
            .app_name(tenant_id.to_string())
            .agent(agent)
            .session_service(session_service)
            .run_config(base_rc)
            .intra_compaction_config(crate::compaction::build_intra(10, 3))
            .context_compaction(crate::compaction::build_context(
                (spec.context_window as usize) * 9 / 10,
                3,
            ))
            .approval_store(self.stores.approvals.clone())
            .action_ledger(self.stores.action_ledger.clone());
        if let Some(mem) = memory {
            b = b.memory_service(mem);
        }
        b.build().map_err(|e| {
            AppError::Internal(format!("原生 Runner 构造失败：{} {}", e.code, e.message))
        })
    }

    fn user_content_of(input: &RunInput) -> Content {
        let parts: Vec<Part> = input
            .messages
            .iter()
            .filter(|m| !m.text.trim().is_empty())
            .map(|m| Part::Text {
                text: m.text.clone(),
            })
            .collect();
        Content {
            role: "user".into(),
            parts,
        }
    }

    async fn run_attempt(
        &self,
        record: &RunRecord,
        run: WorkflowRunContext,
    ) -> Result<Value, String> {
        let epoch = record.lease_epoch;
        let tenant_id = match Uuid::parse_str(&record.app_name) {
            Ok(v) => v,
            Err(e) => {
                return Ok(Self::fail_directive(
                    format!("app_name 非租户 UUID：{e}"),
                    false,
                    None,
                ));
            }
        };
        let owner_user_id = match Uuid::parse_str(&record.user_id) {
            Ok(v) => v,
            Err(e) => {
                return Ok(Self::fail_directive(
                    format!("user_id 非 UUID：{e}"),
                    false,
                    None,
                ));
            }
        };
        let session_id = match record
            .session_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            Some(v) => v,
            None => {
                return Ok(Self::fail_directive(
                    "session_id 缺失或非 UUID".into(),
                    false,
                    None,
                ));
            }
        };
        let input = match crate::durable::restore_run_input(record) {
            Some(i) => i,
            None => {
                return Ok(Self::fail_directive(
                    "durable input 无法复原 RunInput".into(),
                    false,
                    None,
                ));
            }
        };
        let Some(track) = self.slice_runs.track_for(&record.run_id, epoch) else {
            return Ok(Self::fail_directive(
                "attempt 租约跟踪缺失（fail-closed）".into(),
                false,
                None,
            ));
        };
        let fence = AttemptFence {
            inner: self.slice_runs.inner().clone(),
            track,
            run_id: record.run_id.clone(),
            epoch,
        };
        let identity = match identity_of(tenant_id, owner_user_id, session_id) {
            Ok(i) => i,
            Err(e) => return Ok(Self::fail_directive(e.to_string(), false, None)),
        };
        let cancel = run.cancel.clone();

        if let Err(e) = self
            .ensure_session(tenant_id, owner_user_id, session_id, &identity)
            .await
        {
            let retryable = e.is_retryable();
            if !retryable || record.attempt >= record.max_attempts {
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    session_id,
                    &input,
                    &AppError::Database(format!("会话准备失败：{} {}", e.code, e.message)),
                );
            }
            return Ok(Self::fail_directive(
                format!("会话准备失败：{} {}", e.code, e.message),
                retryable,
                None,
            ));
        }

        let spec = match self
            .models
            .resolve_model(tenant_id, session_id, input.model_override)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                let message = self.queue_early_error(&record.run_id, epoch, session_id, &input, &e);
                // 模型解析失败（未配置模型/供应商不可用）对同一入参重试无益：判死不重跑。
                return Ok(Self::fail_directive(message, false, None));
            }
        };
        let team_id = match self.team_id_for(record, tenant_id, session_id).await {
            Ok(t) => t,
            Err(e) => {
                let msg = e.to_string();
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    session_id,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };
        let team_tools = match self.deps.tools.tools_for(team_id, tenant_id).await {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("工具集解析失败：{e}");
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    session_id,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };
        let agent = match self
            .cached_agent(tenant_id, team_id, &spec, &team_tools)
            .await
        {
            Ok(a) => a,
            Err(e) => {
                let msg = format!("LlmAgent 装配失败：{e}");
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    session_id,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };
        let fenced_sessions: Arc<dyn SessionService> = Arc::new(FencedSessionService {
            inner: self.deps.sessions.clone() as Arc<dyn SessionService>,
            fence: fence.clone(),
        });
        let runner = match self
            .build_runner_for_attempt(
                tenant_id,
                team_id,
                owner_user_id,
                session_id,
                &spec,
                agent,
                fenced_sessions,
            )
            .await
        {
            Ok(r) => Arc::new(r),
            Err(e) => {
                let msg = format!("Runner 构造失败：{e}");
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    session_id,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };

        let mut run_config = adk_core::RunConfig {
            audit: self.deps.audit.clone(),
            approval_store: Some(self.stores.approvals.clone()),
            action_ledger: Some(self.stores.action_ledger.clone()),
            durable_run_id: Some(record.run_id.clone()),
            deny_on_confirmation_timeout: false,
            // 原生 governed path：handler=None 时 resolve_confirmation 立即返回
            // Undecided（governance.rs:4496-4498）→ record_held_call 落 SQL
            // ApprovalStore 并产出 confirmation_event，内联零等待直接 park。
            tool_confirmation_handler: None,
            invocation_hooks: vec![Arc::new(AttemptFenceHook {
                fence: fence.clone(),
            })],
            ..adk_core::RunConfig::default()
        };
        if let Some(store) = &self.deps.board {
            let identity_b = board::BoardIdentity {
                tenant_id,
                user_id: owner_user_id,
                session_id,
            };
            let mut reg = tools::ToolRegistry::new().with_name("board");
            for t in board::tools::create_board_tools(store.clone(), identity_b) {
                reg.register(t);
            }
            run_config
                .runtime_toolsets
                .push(adk_core::RuntimeToolset::new(Arc::new(reg)));
        }
        crate::service::push_subagent_toolsets(
            &mut run_config,
            self.deps.subagent.get(),
            self.deps.approvals.clone(),
        );

        let sid_str = session_id.to_string();
        let approval_resume = matches!(
            record.checkpoint,
            Some(RunCheckpointRef::AwaitingApproval { .. })
        );
        let lease_resume = matches!(record.checkpoint, Some(RunCheckpointRef::Session { .. }));
        let events_before = match self.deps.sessions.get_for_identity(&identity).await {
            Ok(s) => s.events().all(),
            Err(e) => {
                return Ok(Self::fail_directive(
                    format!("读取会话历史失败：{} {}", e.code, e.message),
                    e.is_retryable(),
                    None,
                ));
            }
        };
        // 模型上下文完整性：Runner 从共享 SessionService 重新加载全部会话事件
        //（DbSessionService 按 tenant/user/session 读出事件历史喂模型，跨节点恢复同库同表）。

        let content = if lease_resume || approval_resume {
            if lease_resume {
                match runner
                    .recover_unanswered_calls_with_config(
                        &record.user_id,
                        &sid_str,
                        Some(run_config.clone()),
                    )
                    .await
                {
                    Ok(_) => {}
                    Err(e) if e.code == RUN_STALE_EPOCH_CODE => {
                        return Err("lease lost during recover_unanswered_calls".into());
                    }
                    Err(e) => {
                        return Ok(Self::fail_directive(
                            format!("recover_unanswered_calls 失败：{} {}", e.code, e.message),
                            e.is_retryable(),
                            None,
                        ));
                    }
                }
            }
            // approval_resume 绝不调 recover_unanswered_calls（held 调用由 LlmAgent 从
            // approval_store 的 decision 恢复，不经 outcome_unknown 回填）。
            let user_turn_persisted = events_before.iter().any(|ev| {
                ev.author == "user"
                    && ev.timestamp >= record.created_at
                    && ev.llm_response.content.as_ref().is_some_and(|c| {
                        c.parts
                            .iter()
                            .any(|p| matches!(p, Part::Text { text } if !text.trim().is_empty()))
                    })
            });
            if user_turn_persisted {
                Content::new("user")
            } else {
                Self::user_content_of(&input)
            }
        } else {
            Self::user_content_of(&input)
        };

        let typed_user = match UserId::try_from(record.user_id.as_str()) {
            Ok(u) => u,
            Err(e) => return Ok(Self::fail_directive(e.to_string(), false, None)),
        };
        let typed_session = match SessionId::try_from(sid_str.as_str()) {
            Ok(s) => s,
            Err(e) => return Ok(Self::fail_directive(e.to_string(), false, None)),
        };
        let invocation = match runner
            .start_with_config(typed_user, typed_session, content, Some(run_config))
            .await
        {
            Ok(inv) => inv,
            Err(e) if e.code == RUN_STALE_EPOCH_CODE => {
                return Err("lease lost at start_with_config".into());
            }
            Err(e) => {
                let retryable = e.is_retryable();
                if !retryable || record.attempt >= record.max_attempts {
                    self.queue_terminal_for_run(
                        &record.run_id,
                        epoch,
                        session_id,
                        EventKind::RUN_ERROR,
                        &input.run_id,
                        sse_of_error(&e, &input.run_id, &input.trace_id),
                        Some(e.message.clone()),
                    );
                }
                let backoff = retryable.then(|| {
                    RetryBackoff::new(self.config.retry_initial, Duration::from_secs(600))
                        .delay(record.attempt, e.retry.retry_after())
                        .as_millis() as u64
                });
                return Ok(Self::fail_directive(
                    format!("{} {}", e.code, e.message),
                    retryable,
                    backoff,
                ));
            }
        };
        let invocation_id = invocation.invocation_id().to_string();
        let interrupt = invocation.interrupt_token();
        let mut events = invocation.into_events();

        // 进展前落 Session checkpoint（set_checkpoint 带 epoch fencing；不用
        // WorkflowRunContext::record_checkpoint，因其固定写 Graph checkpoint，mod.rs:430-439）。
        if let Err(e) = self
            .slice_runs
            .set_checkpoint(
                &record.run_id,
                epoch,
                RunCheckpointRef::Session {
                    session_id: sid_str.clone(),
                    invocation_id: Some(invocation_id.clone()),
                },
            )
            .await
        {
            return Err(format!("set_checkpoint 失败：{} {}", e.code, e.message));
        }

        self.emit_lifecycle(
            session_id,
            EventKind::RUN_STARTED,
            &input.run_id,
            wire::SseEvent::RunStarted {
                run_id: input.run_id.clone(),
            },
            None,
        )
        .await;

        // 跨节点 steer 桥：执行节点每 40ms 拉共享 steer 收件箱调本机 Runner::steer。
        let bridge_stop = CancellationToken::new();
        let bridge_task = {
            let stop = bridge_stop.clone();
            let steer_store = self.stores.steer.clone();
            let bridge_runner = Arc::clone(&runner);
            let bridge_identity = identity.clone();
            let app_s = record.app_name.clone();
            let user_s = record.user_id.clone();
            let sid_b = sid_str.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(40)) => {
                            let Ok(items) = steer_store.take_pending(&app_s, &user_s, &sid_b).await else {
                                continue;
                            };
                            for item in items {
                                match bridge_runner
                                    .steer(
                                        &bridge_identity,
                                        Content::new("user").with_text(item.text.clone()),
                                    )
                                    .await
                                {
                                    Ok(_receipt) => {
                                        let _ = steer_store.finish_status(&item.steer_id, "queued").await;
                                    }
                                    Err(e) if e.code == "agent.steer.no_active_run" => {
                                        let _ = steer_store.finish_status(&item.steer_id, "returned").await;
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, "steer 投递暂败，回 pending 下拍重试");
                                        let _ = steer_store.requeue(&item.steer_id).await;
                                    }
                                }
                            }
                        }
                    }
                }
            })
        };

        let mut deltas = EventTextDeltas::default();
        let mut held: Vec<ToolConfirmationRequest> = Vec::new();
        let mut seen_held: BTreeSet<String> = BTreeSet::new();
        let mut interrupted = false;
        let mut interrupt_sent = false;
        let mut stream_err: Option<AdkError> = None;
        let mut final_text = String::new();
        let mut lease_lost = false;

        loop {
            let next = tokio::select! {
                next = events.next() => next,
                _ = cancel.cancelled(), if !interrupt_sent => {
                    interrupt_sent = true;
                    interrupt.cancel();
                    continue;
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {
                    if !fence.is_locally_valid() {
                        lease_lost = true;
                        break;
                    }
                    continue;
                }
            };
            let Some(item) = next else { break };
            match item {
                Ok(ev) => {
                    if let Some(req) = &ev.actions.tool_confirmation {
                        let fp = req.fingerprint();
                        if seen_held.insert(fp) {
                            held.push(req.clone());
                        }
                    }
                    if ev.llm_response.interrupted {
                        interrupted = true;
                    }
                    if !ev.llm_response.partial
                        && ev.author != "user"
                        && ev.is_final_response()
                        && let Some(content) = &ev.llm_response.content
                    {
                        final_text = content
                            .parts
                            .iter()
                            .filter_map(Part::text)
                            .collect::<Vec<_>>()
                            .join("");
                    }
                    for o in plan(&ev, &input.run_id, &mut deltas, spec.context_window, None) {
                        if let Some(row) = o.row
                            && let Err(e) = self.deps.transcript_append(session_id, row).await
                        {
                            tracing::warn!(session_id = %session_id, error = ?e, "native transcript 落库失败");
                        }
                        if let Some(sse) = o.sse {
                            self.emit_sse(session_id, sse).await;
                        }
                    }
                }
                Err(e) => {
                    stream_err = Some(e);
                    break;
                }
            }
        }
        drop(events);
        bridge_stop.cancel();
        let _ = bridge_task.await;

        if lease_lost
            || !fence.is_locally_valid()
            || stream_err
                .as_ref()
                .is_some_and(|e| e.code == RUN_STALE_EPOCH_CODE)
        {
            // 租约已失守：不写任何终态（外层 finish 带旧 epoch 也会被 SQL WHERE epoch/state 拒绝）。
            return Err("lease lost; attempt dropped without outcome".into());
        }

        if cancel.is_cancelled() {
            self.queue_terminal_for_run(
                &record.run_id,
                epoch,
                session_id,
                EventKind::RUN_INTERRUPTED,
                &input.run_id,
                wire::SseEvent::RunInterrupted {
                    run_id: input.run_id.clone(),
                    reason: "用户取消".to_string(),
                },
                Some("用户取消".to_string()),
            );
            return Ok(directive_value(json!({ "kind": "cancelled" })));
        }

        if let Some(e) = stream_err {
            let retryable = e.is_retryable();
            let exhausted = record.attempt >= record.max_attempts;
            if !retryable || exhausted {
                self.queue_terminal_for_run(
                    &record.run_id,
                    epoch,
                    session_id,
                    EventKind::RUN_ERROR,
                    &input.run_id,
                    sse_of_error(&e, &input.run_id, &input.trace_id),
                    Some(e.message.clone()),
                );
            }
            let backoff = retryable.then(|| {
                RetryBackoff::new(self.config.retry_initial, Duration::from_secs(600))
                    .delay(record.attempt, e.retry.retry_after())
                    .as_millis() as u64
            });
            return Ok(Self::fail_directive(
                format!("{} {}", e.code, e.message),
                retryable,
                backoff,
            ));
        }

        if !held.is_empty() {
            let fingerprints: Vec<String> = held
                .iter()
                .map(ToolConfirmationRequest::fingerprint)
                .collect();
            let reason = wire::RUN_HELD_REASON.to_string();
            self.queue_terminal_for_run(
                &record.run_id,
                epoch,
                session_id,
                EventKind::RUN_INTERRUPTED,
                &input.run_id,
                wire::SseEvent::RunInterrupted {
                    run_id: input.run_id.clone(),
                    reason: reason.clone(),
                },
                Some(reason),
            );
            return Ok(directive_value(json!({
                "kind": "park",
                "session_id": sid_str,
                "invocation_id": invocation_id,
                "fingerprints": fingerprints,
                "expires_at": null,
            })));
        }

        if interrupted {
            self.queue_terminal_for_run(
                &record.run_id,
                epoch,
                session_id,
                EventKind::RUN_INTERRUPTED,
                &input.run_id,
                wire::SseEvent::RunInterrupted {
                    run_id: input.run_id.clone(),
                    reason: "上游中断".to_string(),
                },
                Some("上游中断".to_string()),
            );
            return Ok(directive_value(json!({ "kind": "cancelled" })));
        }

        self.queue_terminal_for_run(
            &record.run_id,
            epoch,
            session_id,
            EventKind::RUN_FINISHED,
            &input.run_id,
            wire::SseEvent::RunFinished {
                run_id: input.run_id.clone(),
            },
            None,
        );
        Ok(json!({
            "run_id": input.run_id,
            "durable_run_id": record.run_id,
            "text": final_text,
        }))
    }
}

#[async_trait]
impl WorkflowExecutor for NativeExecutor {
    fn has_workflow(&self, workflow_id: &str) -> bool {
        workflow_id == NATIVE_TARGET
    }

    async fn execute(
        &self,
        workflow_id: &str,
        input: WorkflowState,
        cancel_token: CancellationToken,
    ) -> Result<Value, String> {
        self.execute_durable(
            workflow_id,
            input,
            WorkflowRunContext::detached(Uuid::new_v4().to_string(), cancel_token),
        )
        .await
    }

    async fn execute_durable(
        &self,
        _workflow_id: &str,
        _input: WorkflowState,
        run: WorkflowRunContext,
    ) -> Result<Value, String> {
        let record = match self.slice_runs.inner.get(&run.run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(Self::fail_directive("run 不存在".into(), false, None)),
            Err(e) => return Err(format!("get run 失败：{} {}", e.code, e.message)),
        };
        self.run_attempt(&record, run).await
    }
}

// ---------------------------------------------------------------------------
// NativeWorker 节点封装
// ---------------------------------------------------------------------------

/// 原生 worker 节点句柄（`DurableWorker` spawn 产物 + 本机加速句柄）。
pub struct NativeWorker {
    handle: WorkerHandle,
}

impl NativeWorker {
    pub fn spawn(executor: &Arc<NativeExecutor>) -> Self {
        Self::spawn_with_config(
            executor,
            executor
                .config
                .worker_config(format!("native-worker-{}", Uuid::now_v7().simple())),
        )
    }

    pub fn spawn_with_config(
        executor: &Arc<NativeExecutor>,
        worker_config: DurableWorkerConfig,
    ) -> Self {
        let store: Arc<dyn DurableRunStore> = executor.slice_runs.clone();
        let hooks = Arc::new(NativeWorkerHooks {
            deps: executor.deps.clone(),
            frames: executor.frames.clone(),
            outbox: executor.outbox.clone(),
        });
        let worker = DurableWorker::new(store)
            .with_workflows(executor.clone())
            .with_hooks(hooks)
            .with_config(worker_config);
        Self {
            handle: worker.spawn(),
        }
    }

    /// 本机加速心跳（同节点取消 request_cancel 后立即触发本机心跳；跨节点 cancel
    /// 不依赖本句柄，靠周期心跳 ttl/3 内传播）。
    pub fn heartbeat_now(&self) {
        self.handle.heartbeat_now();
    }

    /// 崩溃模拟：直接 abort worker 循环（JoinSet drop 同时取消全部 in-flight attempt，
    /// 不写 finish，租约自然过期后由他节点接管——worker.rs:2013-2017 语义）。
    pub fn abort(&self) {
        self.handle.abort();
    }

    pub fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }

    pub async fn shutdown(self) {
        self.handle.shutdown().await;
    }
}

// ---------------------------------------------------------------------------
// NativeControlPlane：控制面无状态（run_status/cancel/approve/steer/submit 全走共享存储）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeRunStatus {
    /// 正在排队或执行（Queued/Running）——驱动前端执行态 spinner；park 等人工时为 false。
    pub running: bool,
    /// 会话存在未完结 run（含 Waiting 挂起审批）——并发提交守卫与 cancel 目标判定。
    pub unfinished: bool,
    pub business_run_id: Option<String>,
    pub durable_run_id: Option<String>,
    pub state: Option<RunState>,
    pub attempt: u32,
    pub cancel_requested: bool,
}

#[derive(Debug, Clone)]
pub struct SubmittedNativeRun {
    pub durable_run_id: String,
    pub business_run_id: String,
    pub state: RunState,
}

/// 无状态控制面：任意节点构造一份（不共享任何本机 map）即可服务活跃查询、取消、
/// 审批决定 + wake、跨节点 steer 与任务入队。
pub struct NativeControlPlane {
    config: NativeKernelConfig,
    deps: Arc<AgentDeps>,
    runs: Arc<SliceRunStore>,
    stores: Arc<NativeStores>,
    frames: Arc<dyn SessionFrameBus>,
    local_heartbeat: Option<std::sync::Weak<NativeWorker>>,
}

impl NativeControlPlane {
    pub fn new(
        config: NativeKernelConfig,
        deps: Arc<AgentDeps>,
        runs: Arc<SliceRunStore>,
        stores: Arc<NativeStores>,
        frames: Arc<dyn SessionFrameBus>,
    ) -> Self {
        Self {
            config,
            deps,
            runs,
            stores,
            frames,
            local_heartbeat: None,
        }
    }

    pub fn with_local_worker(mut self, worker: &Arc<NativeWorker>) -> Self {
        self.local_heartbeat = Some(Arc::downgrade(worker));
        self
    }

    fn active_filter(&self, tenant_id: Uuid, session_id: Uuid) -> RunFilter {
        RunFilter::default()
            .queue(self.config.queue.clone())
            .app_name(tenant_id.to_string())
            .session_id(session_id.to_string())
            .states([RunState::Queued, RunState::Running, RunState::Waiting])
    }

    pub async fn submit(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        input: &RunInput,
        on_conflict: OnConflict,
    ) -> AppResult<SubmittedNativeRun> {
        self.deps
            .sessions
            .get_for_identity(&identity_of(tenant_id, owner_user_id, session_id)?)
            .await
            .map_err(|e| AppError::Invalid(format!("会话归属校验失败：{}", e.message)))?;
        let stored = json!({
            "run_id": input.run_id,
            "trace_id": input.trace_id,
            "model_override": input.model_override,
            "thinking": input.thinking,
            "messages": input.messages,
            "team_id": team_id,
        });
        let new_run = NewRun::new(
            self.config.queue.clone(),
            tenant_id.to_string(),
            owner_user_id.to_string(),
            NATIVE_TARGET,
            stored,
        )
        .with_session_id(session_id.to_string())
        .with_idempotency_key(input.run_id.clone())
        .with_concurrency_key(format!("session:{session_id}"), on_conflict)
        .with_max_attempts(self.config.max_attempts);
        let enqueued = self
            .runs
            .enqueue(new_run)
            .await
            .map_err(|e| adk_to_app(&e))?;
        match enqueued {
            Enqueued::Created(record) | Enqueued::Existing(record) => Ok(SubmittedNativeRun {
                durable_run_id: record.run_id,
                business_run_id: input.run_id.clone(),
                state: record.state,
            }),
            Enqueued::Rejected { blocking_run_id } => Err(AppError::Conflict(format!(
                "会话已有进行中的 run（durable {blocking_run_id}）"
            ))),
        }
    }

    pub async fn run_status(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<NativeRunStatus> {
        let mut list = self
            .runs
            .list(self.active_filter(tenant_id, session_id))
            .await
            .map_err(|e| adk_to_app(&e))?;
        let chosen = list
            .iter()
            .find(|r| r.state == RunState::Running)
            .cloned()
            .or_else(|| list.drain(..).next());
        match chosen {
            Some(r) => {
                let business = r
                    .input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let is_running = matches!(r.state, RunState::Queued | RunState::Running);
                Ok(NativeRunStatus {
                    running: is_running,
                    unfinished: true,
                    business_run_id: business,
                    durable_run_id: Some(r.run_id),
                    state: Some(r.state),
                    attempt: r.attempt,
                    cancel_requested: r.cancel_requested,
                })
            }
            None => Ok(NativeRunStatus {
                running: false,
                unfinished: false,
                business_run_id: None,
                durable_run_id: None,
                state: None,
                attempt: 0,
                cancel_requested: false,
            }),
        }
    }

    /// 跨节点取消：按精确 `run_id` 调 `DurableRunStore::request_cancel`（Queued/Waiting
    /// 直接 Cancelled；Running 置 `cancel_requested`，由框架 DurableWorker 心跳在
    /// ttl/3 内读到并触发 `WorkflowRunContext.cancel` -> 本模块 interrupt_token 协作停流）。
    pub async fn cancel(&self, tenant_id: Uuid, session_id: Uuid) -> AppResult<bool> {
        let list = self
            .runs
            .list(self.active_filter(tenant_id, session_id))
            .await
            .map_err(|e| adk_to_app(&e))?;
        if list.is_empty() {
            return Ok(false);
        }
        for r in &list {
            self.runs
                .request_cancel(&r.run_id)
                .await
                .map_err(|e| adk_to_app(&e))?;
        }
        if let Some(w) = self
            .local_heartbeat
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            w.heartbeat_now();
        }
        Ok(true)
    }

    /// 跨节点审批决定：写框架 SQL `ApprovalStore`（原生 decide 清 pending + 落决定），
    /// 再对挂起该指纹的 run 触发 `DurableRunStore::wake`（park 期 `wake` 使 Waiting 立即
    /// 可认领；Running 期提前到达的 wake 记 `wake_pending` 防丢，run_store.rs:30-32）。
    pub async fn approve(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
        approval: ToolApproval,
    ) -> AppResult<bool> {
        self.stores
            .approvals
            .decide(scope, fingerprint, approval)
            .await
            .map_err(|e| adk_to_app(&e))?;
        if !is_uuid_str(&scope.user_id)
            || !is_uuid_str(&scope.session_id)
            || !is_uuid_str(&scope.app_name)
        {
            return Err(AppError::Invalid("ApprovalScope 非 UUID 三元组".into()));
        }
        let filter = self
            .active_filter(
                Uuid::parse_str(&scope.app_name).map_err(|e| AppError::Invalid(e.to_string()))?,
                Uuid::parse_str(&scope.session_id).map_err(|e| AppError::Invalid(e.to_string()))?,
            )
            .user_id(scope.user_id.clone());
        let list = self.runs.list(filter).await.map_err(|e| adk_to_app(&e))?;
        let mut woken = 0usize;
        for r in &list {
            let matches = match &r.checkpoint {
                Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. }) => {
                    fingerprints.iter().any(|fp| fp == fingerprint)
                }
                _ => false,
            };
            // Running 且 checkpoint 尚未写成 AwaitingApproval 的窗口：若该 run 在
            // 决定后才 park，decide 已落库（resume 前 has_decision 必命中）+ 对
            // Running 也发 wake 保 wake_pending 不丢（对本次同会话刚 hold 的运行安全）。
            if matches || r.state == RunState::Running {
                self.runs
                    .wake(&r.run_id)
                    .await
                    .map_err(|e| adk_to_app(&e))?;
                woken += 1;
            }
        }
        Ok(woken > 0)
    }

    /// 跨节点 steer：写入共享 `adk_native_steer_inbox`（不读本地 RuntimeTable）；
    /// 执行节点桥接任务拉取后调本机 `Runner::steer`，由框架在安全点注入带
    /// `SteeringMarker` 的 user 事件并落会话 + 经 pump 推 `SteerAccepted` 到 bus。
    pub async fn steer(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        text: String,
    ) -> AppResult<String> {
        if text.trim().is_empty() {
            return Err(AppError::Invalid("steer 内容为空".into()));
        }
        let filter = self
            .active_filter(tenant_id, session_id)
            .user_id(owner_user_id.to_string())
            .states([RunState::Running]);
        let active = self.runs.list(filter).await.map_err(|e| adk_to_app(&e))?;
        if active.is_empty() {
            return Err(AppError::RunNotActive("会话无活跃 run".into()));
        }
        self.stores
            .steer
            .enqueue(tenant_id, owner_user_id, session_id, &text)
            .await
    }

    pub async fn subscribe_session(
        &self,
        session_id: Uuid,
    ) -> AppResult<mpsc::Receiver<wire::SseEvent>> {
        self.frames.subscribe_session(session_id).await
    }
}
