//! adk-rust 原生多节点执行内核（item 132 切片 + P1 生产加固，`native-kernel` feature 默认编入）。
//!
//! 骨干：框架 `adk_server::background::DurableWorker`（claim/心跳/租约/epoch fencing/
//! cancel 心跳传播/wake/prune 生命周期全部交给框架），本模块只通过框架公开扩展面接入：
//! - `WorkflowExecutor`（`execute_durable`）：按 run 的 `app_name = tenant_id` 动态解析
//!   模型/团队工具集并组装 per-attempt `Runner`（`app_name` 不变，零会话数据迁移），
//!   经 `Runner::start_with_config` 驱动并读取 `RunnerInvocation::interrupt_token()`
//!   （invocation 级取消令牌，绝不用 `Runner::interrupt(session_id)`）。
//! - `SliceRunStore`（`DurableRunStore` 薄装饰器）：在唯一一次外层 `finish` 前把
//!   workflow `Result<Value, String>` 无法表达的非重试失败/取消/审批停靠指令翻译为
//!   原生 `RunOutcome` 或 `set_checkpoint + wait`；park 前按 M-1 刷新心跳并读 `cancel_requested`。
//! - `WorkerHooks::on_finish`（M-2）：先核对真实 `run.state`（Failed/Cancelled 绝不发
//!   RunFinished）并以原子终态标记表幂等落终态行/帧（兜底 run_timeout/EXHAUST 无 outbox 场景）；
//!   另有幂等 EXHAUST 对账 sweep 补框架 EXHAUST 静默判死终态。
//! - 会话写 fencing：workflow 路径框架不装原生 `LeaseFence`（`worker.rs:1544`），本模块自装
//!   `AttemptFenceHook` 四边界钩子 + `FencedSessionService` 持久写前核对 `lease_epoch`，
//!   并在会话事件/transcript 持久写时短持独立命名空间 `native-tx-write:{id}` 写锁保护
//!   `MAX(ordinal)` 分配（M-P1-2：不占跨链准入/legacy guard 的 `session:{id}` 锁行）；
//! - 会话硬删防护（High-1）：`ensure_session` 只查不建，`AttemptFence`/`FencedSessionService`
//!   校验会话行存活，终态发射对不存在会话写跳过占位标记后永不写 transcript/bus 且不反复写删。

mod admission;
mod executor;
mod fence;
mod node;
mod stores;
mod workspace_lease;

pub use admission::{
    NativeAdmissionGate, native_policy_supports_approvals, session_admits_native_policy,
};
pub use executor::{
    NativeExecutor, NativeModelProvider, NativeModelSpec, ResolverModelProvider,
    attachment_note_ids, is_attachment_note_line, provider_config_digest,
    strip_attachment_note_lines,
};
pub use fence::{
    user_turn_already_persisted, user_turn_persisted_for_invocation,
    verify_stale_session_write_rejected,
};
pub use node::{
    NativeControlPlane, NativeRunStatus, NativeRuntime, NativeWorker, SubmittedNativeRun,
    spawn_native_reconcile_loop,
};
pub use stores::{
    HeldResponseVerdict, LeaseTrackInner, NativeStores, SliceRunStore, SteerInboxStore,
    classify_held_call_response, native_directive_kind, park_directive_payload,
    requeue_directive_payload,
};

use std::fmt;
use std::time::Duration;

use adk_core::DurableRunStore;
use tokio::sync::mpsc;
use util::{AppError, AppResult};
use uuid::Uuid;

/// attended 原生工作流目标名（区别于框架静态 `target → Runner` 的 agent target）。
pub const NATIVE_TARGET: &str = "adk-native-agent";
/// 默认原生队列名：与既有自研 attended 镜像队列 `attended` 和 goal `tasks` 隔离，
/// 蓝绿灰度期绝不双消费同一队列。
pub const NATIVE_QUEUE: &str = "attended-native";
/// 框架 EXHAUST 判死 error 前缀（`adk-session-3.1.0/src/run_store.rs:553` 与
/// `crates/server-core/src/attended_recovery.rs:65` 已核对一致）。
pub const NATIVE_EXHAUST_ERROR_PREFIX: &str = "attempts exhausted: ";

pub(crate) const DIRECTIVE_KEY: &str = "__adk_native_kernel_directive";
// P4：跨链准入短锁（`session:{id}` guard 15s 临界区）已随 legacy 执行面退役——
// native submit 间由 `concurrency_key` + `OnConflict` 唯一仲裁，跨链互斥不再有
// 对侧；写短锁 `native-tx-write:{id}`（fence.rs WRITE_LOCK_*）保留。

/// 内核配置（P5 起无总开关/灰度面——native 是唯一执行路径，legacy 残留与
/// `native_kernel_enabled`/`native_kernel_rollout_percent` 配置项已随 P5 清零；
/// 紧急回退 = 回滚部署 P5- 更早版本二进制，见蓝图 §5 P4「开关口径声明」P5 补记）。
#[derive(Debug, Clone)]
pub struct NativeKernelConfig {
    /// 消费队列（固定/默认 `attended-native`，蓝绿隔离键）。
    pub queue: String,
    /// 租约 TTL（F2 item234 四轮复验定点：**30s→300s；语义=真崩溃检测阈值，
    /// 非执行预算**——执行期间由框架并发心跳任务持续续租（ttl/3 节奏），
    /// 恢复轮跨 TTL 存活靠续租（回归：heartbeat_renewal_survives_ttl_crossing_
    /// rounds）；TTL 只在心跳停止（真 crash/进程死亡）后判死接管）。
    ///
    /// 机制叙述（与框架代码一致，adk-server background/worker.rs:1086-1090
    /// execute 的 select 并发心跳任务 + :1283-1291 heartbeat 循环 sleep ttl/3 调
    /// runs.heartbeat + adk-session run_store.rs:184 续租 UPDATE——续租路径显式
    /// 存在）：心跳周期 = ttl/3。**TTL 30s/节奏 10s 对审批恢复轮容忍不足**：
    /// 恢复轮含 glm 分钟级模型调用与 SQLite 写竞争（心跳 UPDATE 的 busy 重试，
    /// worker.rs:1308「heartbeat failed; retrying」），任一 ≥TTL 的心跳空窗即令
    /// RUNNING 行租约过期、被 claim 循环以 epoch+1 重 claim（单机下「另一
    /// worker」=claim 循环自身下一迭代，QA r4 实证 epoch 2→6、lease lost 30s
    /// 周期）→ 旧 attempt 以 LeaseLost 中止、执行进度丢弃 → 恢复重入重跑 →
    /// wrapper 再停靠（同 callId 重挂新卡循环）→ max_attempts 烧尽。TTL 300s
    /// 把容忍窗放宽到分钟级恢复轮（心跳节奏随 ttl/3 自动放宽至 ~100s）。代价：
    /// 真 crash 后同队列接管等待=TTL（单机部署无多节点接管面，可接受）；
    /// Waiting 停靠行不受 TTL 影响（claim_candidate 的 waiting 分支仅
    /// not_before 到期命中，停靠无 not_before 永不重claim）。
    pub lease_ttl: Duration,
    /// 空闲轮询间隔。
    pub poll_interval: Duration,
    /// 单 worker 最大并发 run 数。
    pub max_concurrent_runs: usize,
    /// 单 run 最大 attempt 数（含 crash 恢复；不可重试错误不受此值影响恒 1 次）。
    pub max_attempts: u32,
    /// 可重试模型失败首次退避基数（后续按 RetryBackoff 指数退避，Retry-After 优先）。
    pub retry_initial: Duration,
    /// 单 attempt 超时（默认 600s，P1 M-2）：超时框架以 `Failed{retryable:false}` 收口，
    /// 由 `on_finish` 兜底发 `RunError` 行/帧。
    pub run_timeout: Duration,
    /// `LlmAgent` 装配缓存最大容量（默认 256，LRU 淘汰）。
    pub agent_cache_max_entries: usize,
    /// steer `dispatched` 超时回收窗口（默认 30s；只在原 attempt 非 Running 时回收）。
    pub steer_reclaim_after: Duration,
    /// 后台 reconcile（approve wake 对账 + EXHAUST sweep + 周期 GC）轮询周期（默认 5s；
    /// 替代早期 500ms 密集空转，`list` 均带 `queue`/`states`/`limit` 服务端过滤）。
    pub reconcile_interval: Duration,
    /// 原生终态 run 行保留期（默认 7 天）：GC 只删 `queue = self.queue` 且 state 为
    /// completed/failed/cancelled 且 `updated_at_us` 早于保留期的行，每批 `LIMIT 500`
    /// 循环到删完或达单轮上限。**绝不碰 legacy `attended` 与 goal/subagent `tasks`**
    /// 队列，也绝不调用框架无 queue 过滤的 `.prune()`。
    pub finished_retain: Duration,
    /// 反思注入配置段（`[retry_reflect]`，item193 一档采纳）：executor 构建
    /// AgentBuildContext 时经 `retry_reflect::build_plugin` 换算——默认关（kill
    /// switch），开启时 build_agent 注册反思注入插件。装配侧覆盖赋值
    ///（`NativeKernelConfig::from(&HaSection)` 看不到顶层段，见 server-core 装配）。
    pub retry_reflect: config::RetryReflectSection,
    /// P2-B1/B2 集群节点身份（cluster 装配注入节点 UUID 字符串；solo/测试 None
    /// = 亲和判定与工作区租约整域跳过——单进程在飞计数已保证串行，设计 §2.2⑤）。
    /// 双消费：① B1 亲和判定（宿主=本节点即本地执行，绝不回队）；② B2 工作区
    /// 租约 owner（`workspace-project:{pid}` 的持有者标识）。
    pub node_identity: Option<String>,
    /// P2-B2 工作区租约 TTL（D-B2-2 owner 裁定缺省 300s=cortex 生产缺省）。
    /// guard Drop 未及 release 的崩溃窗内租约按本值过期自愈。
    pub workspace_lease_ttl: Duration,
    /// P2-B2 工作区租约心跳续租周期（D-B2-2 缺省 60s；独立 task，stale epoch
    /// 即 LeaseLost 收口）。
    pub workspace_lease_heartbeat: Duration,
}

impl Default for NativeKernelConfig {
    fn default() -> Self {
        Self {
            queue: NATIVE_QUEUE.to_string(),
            lease_ttl: Duration::from_secs(300),
            poll_interval: Duration::from_millis(200),
            max_concurrent_runs: 4,
            max_attempts: 3,
            retry_initial: Duration::from_secs(5),
            run_timeout: Duration::from_secs(600),
            agent_cache_max_entries: 256,
            steer_reclaim_after: Duration::from_secs(30),
            reconcile_interval: Duration::from_secs(5),
            finished_retain: Duration::from_secs(7 * 24 * 3600),
            retry_reflect: config::RetryReflectSection::default(),
            node_identity: None,
            workspace_lease_ttl: Duration::from_secs(300),
            workspace_lease_heartbeat: Duration::from_secs(60),
        }
    }
}

impl From<&config::HaSection> for NativeKernelConfig {
    fn from(ha: &config::HaSection) -> Self {
        Self {
            run_timeout: Duration::from_secs(ha.native_kernel_run_timeout_secs.max(1)),
            agent_cache_max_entries: (ha.native_agent_cache_max_entries as usize).max(1),
            steer_reclaim_after: Duration::from_secs(ha.native_steer_reclaim_secs.max(1)),
            reconcile_interval: Duration::from_secs(
                ha.native_kernel_reconcile_interval_secs.max(1),
            ),
            finished_retain: Duration::from_secs(ha.native_kernel_finished_retain_secs.max(3600)),
            workspace_lease_ttl: Duration::from_secs(ha.workspace_lease_ttl_secs.max(1)),
            workspace_lease_heartbeat: Duration::from_secs(
                ha.workspace_lease_heartbeat_secs.max(1),
            ),
            ..Self::default()
        }
    }
}

impl NativeKernelConfig {
    /// 生成框架 `DurableWorkerConfig`：`with_retain_finished(None)` 硬编码（`PRUNE` SQL
    /// 无 queue 过滤，`adk-session/src/run_store.rs:232-236`），并配置 `run_timeout`。
    pub fn worker_config(
        &self,
        worker_id: impl Into<String>,
    ) -> adk_server::background::DurableWorkerConfig {
        adk_server::background::DurableWorkerConfig::default()
            .with_worker_id(worker_id)
            .with_queue(self.queue.clone())
            .with_lease_ttl(self.lease_ttl)
            .with_poll_interval(self.poll_interval)
            .with_max_concurrent_runs(self.max_concurrent_runs)
            .with_run_timeout(self.run_timeout)
            .with_retain_finished(None)
            .with_approval_timeout(None)
    }
}

pub(crate) fn adk_to_app(e: &adk_core::AdkError) -> AppError {
    AppError::Upstream(format!("{} {}", e.code, e.message))
}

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

/// 供后台 sweep 取 run store 句柄的小辅助（消除 `Arc<dyn DurableRunStore>` 类型签名重复）。
pub(crate) type DynRunStore = std::sync::Arc<dyn DurableRunStore>;
