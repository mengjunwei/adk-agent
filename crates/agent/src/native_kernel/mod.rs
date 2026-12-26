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

pub use admission::{
    NativeAdmissionGate, NativeLegacyCrossGuard, NativeRoutePredicate,
    native_policy_supports_approvals, session_admits_native_policy,
};
pub use executor::{
    NativeExecutor, NativeModelProvider, NativeModelSpec, ResolverModelProvider,
    provider_config_digest,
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
    LeaseTrackInner, NativeStores, SliceRunStore, SteerInboxStore, park_directive_payload,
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
/// 跨链准入临界区/会话写锁短 TTL（秒）：正常临界区仅数次 SQL 往返（毫秒级），
/// 崩溃残留最长 15s 过期自愈，不用 600s 长 TTL 防锁死。
pub(crate) const ADMISSION_LOCK_TTL_SECS: u64 = 15;

/// 内核配置（`[ha] native_kernel_enabled` 控制运行时是否装配；**P4 起默认 true**——
/// native 是唯一默认执行路径，legacy attended 执行面已随 P4 退役，开关语义为
/// 「紧急逃生口 = 回滚部署 P3- 旧二进制」，见蓝图 §5 P4 开关口径声明）。
#[derive(Debug, Clone)]
pub struct NativeKernelConfig {
    /// 运行时总开关（默认 true：native 唯一默认路径；false 时 serve 装配段拒绝
    /// 启动——进程内无 legacy 执行面可回退，`assemble_native_kernel` 仅测试形态
    /// 返回 None）。
    pub enabled: bool,
    /// 新会话准入百分比 0..=100（**默认 100 = 全量放行**）；只影响「无 native 非终态
    /// 行的新会话」命中率，白名单机制保留但默认为空不产生收窄。P4 起 legacy 执行面
    /// 已退役，调低本值不再切回 legacy——仅作显式流量整形保留位。
    pub rollout_percent: u8,
    /// 显式灰度白名单会话集合（优先于百分比，仍需免确认策略准入）。
    pub whitelist: Vec<Uuid>,
    /// 消费队列（固定/默认 `attended-native`，蓝绿隔离键）。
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
}

impl Default for NativeKernelConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            rollout_percent: 100,
            whitelist: Vec::new(),
            queue: NATIVE_QUEUE.to_string(),
            lease_ttl: Duration::from_secs(30),
            poll_interval: Duration::from_millis(200),
            max_concurrent_runs: 4,
            max_attempts: 3,
            retry_initial: Duration::from_secs(5),
            run_timeout: Duration::from_secs(600),
            agent_cache_max_entries: 256,
            steer_reclaim_after: Duration::from_secs(30),
            reconcile_interval: Duration::from_secs(5),
            finished_retain: Duration::from_secs(7 * 24 * 3600),
        }
    }
}

impl From<&config::HaSection> for NativeKernelConfig {
    fn from(ha: &config::HaSection) -> Self {
        let whitelist = std::env::var("ADK_HA__NATIVE_KERNEL_WHITELIST")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .filter_map(|s| Uuid::parse_str(s.trim()).ok())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            enabled: ha.native_kernel_enabled,
            rollout_percent: ha.native_kernel_rollout_percent.min(100),
            whitelist,
            run_timeout: Duration::from_secs(ha.native_kernel_run_timeout_secs.max(1)),
            agent_cache_max_entries: (ha.native_agent_cache_max_entries as usize).max(1),
            steer_reclaim_after: Duration::from_secs(ha.native_steer_reclaim_secs.max(1)),
            reconcile_interval: Duration::from_secs(
                ha.native_kernel_reconcile_interval_secs.max(1),
            ),
            finished_retain: Duration::from_secs(ha.native_kernel_finished_retain_secs.max(3600)),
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
