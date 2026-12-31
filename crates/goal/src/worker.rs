//! goal worker claim 循环（Task 6，spike 原型产品化）。
//!
//! 全链：claim（单赢家，store 侧 epoch fencing）→ 恢复判定三态 → run_with_config
//! （携带 `durable_run_id` 与 narrowed 预算）→ 独立心跳任务（续租 + 感知取消 +
//! 租约失守即停笔）→ pump 事件流 → 停靠（审批 hold）或 finish（终态）。
//! 业务分派经 [`RunOutcomeSink`] 注入（Task 7 实现消费；worker 本体只管 run 生命周期）。
//!
//! 审批无人值守档（Task 8）：两档共用框架同一停靠原语（set_checkpoint
//! (AwaitingApproval) + wait），差异仅在 wait 参数与 checkpoint `expires_at`——
//! pause 默认档（[`GoalWorkerConfig::wait_until_secs`] = None）无时限等人工
//! wake；wait 可配档（Some(secs)）控时，超时 `not_before` 到期自然恢复。
//! 恢复链前提：decide 成功后须 `wake(run_id)`——前置任务节点（http-api 路由层
//! decide 补 wake）合入前，测试以 decide+wake 等价路径先行（spike
//! `approve_and_wake` 模式）。
//!
//! spike → 产品化差异点落地：
//! ① 错误出口 `AppError`/`AppResult`；stale_epoch 以 `RUN_STALE_EPOCH_CODE` 显式
//!    分类后本轮放弃（不写 finish——fencing 语义）；
//! ② 参数经 `config::GoalSection` 换算与硬校验（[`GoalWorkerConfig::from_section`]）；
//! ③ `CancellationToken` 全路径 select（poll / 心跳 / pump / 停靠 wait）；关停放弃
//!    执行中 run 不 finish——租约 30s 内过期由他人接管，这正是租约语义的设计意图
//!    （无需 drain）；
//! ④ 可观测：claim 成功 / 三态判定 / 停靠 / finish / stale 停笔关键路径 tracing；
//! ⑤ Runner 多实例：不可克隆，每 worker 经工厂独建、共享 store/sessions
//!    （spike 风险 #4 实测无碍）。
//!
//! L3-1 连击不对称修正（goal P2 Task 4）：`on_progress` 从「所有分派臂之前
//! 统一发出」移至 shutdown/lease-lost 放弃臂之后——放弃轮（`RunEnd::
//! Abandoned` / `RunEnd::StaleAbandoned`）连击与记账同为空操作（两者本来
//! 都不回调 `on_finished`），恢复「熔断判定与记账同窗」对称；P1 现状放弃轮
//! 已计连击属熔断偏保守方向的无害偏差，本任务归正。
//!
//! 恢复判定三态规则（spike 报告 §3 定稿照抄）：
//!
//! | 判定 | 条件 | 恢复动作 |
//! |---|---|---|
//! | approval_resume | checkpoint 是 `AwaitingApproval` | 空 user turn 重跑，attempt 不增 |
//! | lease_recovered | `attempt > 1` | 空 user turn 重跑 + 回填悬空工具调用 |
//! | 首轮 | 其余 | 以 run input 文本开跑，先记 `Session` 续跑点 |
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::subagent::ToolCeiling;
use adk_core::{
    AdkError, ClaimedRun, Content, DurableRunStore, Part, RunCheckpointRef, RunConfig, RunLimits,
    RunOutcome, SessionId, StrictestPolicy, ToolConfirmationRequest, ToolPolicy, UserId,
};
use adk_runner::Runner;
use adk_session::SessionService;
use chrono::{DateTime, Utc};
use config::GoalSection;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};

/// adk 错误 → `AppError` 出口映射（run store / runner 上游错误统一 Upstream 段；
/// worker 与 lifecycle 编排共用）。
pub(crate) fn upstream(op: &'static str, error: AdkError) -> AppError {
    AppError::Upstream(format!("{op} 失败：{} {}", error.code, error.message))
}

/// 心跳错误是否为租约失守（fencing：本 worker 已失去该 run 的持有权）。
/// `run_store.stale_epoch` 为显式分类；其余 store 错误同视为持有状态不可信，
/// 一律停笔不写结果（原型测试 2 结论防泄漏）。
fn is_lease_lost(error: &AdkError) -> bool {
    error.code == adk_core::run_store::RUN_STALE_EPOCH_CODE
}

/// 一次无人值守 run 的身份三元组（组织基座 Task 3.3）：RunnerProvider 据此
/// 解析当轮 Runner——app_name 即租户（平台身份约定 `app_name = tenant_id`），
/// 会话行定团队归属；租户/团队不同的 run 必须拿到各自的 Runner（模型与
/// 工具集按团队装配，Task 3.2 TeamToolsetSource 同源）。
pub struct RunIdentity<'a> {
    pub app_name: &'a str,
    pub user_id: &'a str,
    pub session_id: &'a str,
}

/// Runner 解析源（组织基座 Task 3.3）：替代固定工厂——run 的租户/团队/会话
/// 身份进参，按 run 上下文解析当轮 Runner（生产面 TeamRunnerProvider 按
/// 租户默认模型 + 团队工具集装配；测试面注入记录型/静态替身）。
#[async_trait::async_trait]
pub trait RunnerProvider: Send + Sync {
    async fn runner_for(&self, run: &RunIdentity<'_>) -> AppResult<Arc<Runner>>;
}

/// 固定工厂适配器：忽略 run 身份，所有 run 经同一工厂新建 Runner 后 Arc 包装
/// （既有"每 worker 独建单租户"测试形态与无多租户装配的最小节点用）。
pub struct FactoryRunnerProvider<F>(pub F);

#[async_trait::async_trait]
impl<F> RunnerProvider for FactoryRunnerProvider<F>
where
    F: Fn() -> AppResult<Runner> + Send + Sync,
{
    async fn runner_for(&self, _run: &RunIdentity<'_>) -> AppResult<Arc<Runner>> {
        Ok(Arc::new((self.0)()?))
    }
}

/// 审批停靠到期时间换算（档位→wait 参数，Task 8 两档共用单一换算点）：
/// `None` = pause 默认档（checkpoint `expires_at=None` + `wait(epoch, None)`——
/// not_before 恒 NULL，claim 的 waiting 候选永不命中，仅 decide 后 wake 置
/// not_before=now 唤醒）；`Some(at)` = wait 可配档（checkpoint 携带到期时间 +
/// `wait(epoch, Some(at))`——not_before 到期自然重新成为 claim 候选）。
/// [`crate::lifecycle::GoalLifecycle::approval_until`] 与 worker 停靠分支同源消费。
pub(crate) fn approval_expiry(wait_until_secs: Option<u64>) -> Option<DateTime<Utc>> {
    // 毫秒换算钳制：i64::MAX 秒会让 chrono::Duration::seconds 溢出 panic——
    // 上限钳到 100 年（u64 秒远超任何真实审批时限）
    let secs = wait_until_secs?.min(100 * 365 * 24 * 3600);
    Some(Utc::now() + chrono::Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX)))
}

/// sink 回调失败不中断 run 生命周期（记账/推送侧问题记 warn，由装配层感知）。
async fn notify(callback: &'static str, fut: impl std::future::Future<Output = AppResult<()>>) {
    if let Err(error) = fut.await {
        tracing::warn!(
            callback,
            error = %error,
            "RunOutcomeSink 回调失败（不影响 run 生命周期）"
        );
    }
}

// ---------------------------------------------------------------------------
// 配置换算（差异点②：config::GoalSection 是装配参数唯一来源）
// ---------------------------------------------------------------------------

/// 单 worker 的运行参数（[`GoalWorkerConfig::from_section`] 换算产物；测试可用
/// 字面量直构——from_section 的硬校验不适用于直构路径）。
#[derive(Clone)]
pub struct GoalWorkerConfig {
    /// DurableRunStore 队列名（claim 目标）。
    pub queue: String,
    /// worker 标识（租约 owner 字段；默认自动生成，可用 [`Self::with_worker_id`] 覆写）。
    pub worker_id: String,
    /// 租约时长：认领后心跳续租窗口，过期即视为失联、他人可接管。
    pub lease_ttl: Duration,
    /// 空队列轮询间隔。
    pub poll_interval: Duration,
    /// 心跳周期：必须小于 `lease_ttl`（建议 ttl/3），否则租约会在两次心跳之间
    /// 过期被误判失联。
    pub heartbeat_interval: Duration,
    /// run 最大尝试次数（租约恢复计入；达上限 store 侧判死）——enqueue 侧
    /// `NewRun::with_max_attempts` 数据源（Task 7 编排消费）。
    pub max_attempts: u32,
    /// 连续零进展轮阈值（达阈值置 blocked 停链）——Task 7 `on_progress` 判定
    /// 数据源。
    pub empty_run_blocked_threshold: u32,
    /// 单轮硬顶默认档（三字段全 None = 不设单轮硬顶）——Task 7
    /// `round_budget` 与 goal 剩余预算取窄后随 runLimits 走。
    pub run_budget: config::GoalRunBudget,
    /// enqueue 的 `NewRun.target`（agent 名；Runner 单 agent 不按 target 路由，
    /// 仅 `adk_runs.target` 记录字段——装配层可用 [`Self::with_target`] 覆写，
    /// from_section 默认 [`DEFAULT_TARGET`]）。
    pub target: String,
    /// 审批停靠时限（秒）：`None` = pause 默认档（`wait(epoch, None)` 无时限，
    /// 仅 decide 后 wake 唤醒——等人工）；`Some(secs)` = wait 可配档
    /// （`wait(epoch, Some(now+secs))` 控时，超时 not_before 到期自然恢复）。
    /// 档位经 [`GoalWorkerConfig::from_section`] 按 `approval_mode` 换算
    /// （Task 8：两档共用框架同一停靠原语，差异仅在平台记录——goals 表）。
    pub wait_until_secs: Option<u64>,
    /// run 活跃注册钩子（subagent P3 Task 3）：Some 时 execute_run ⑤ 注册/
    /// 流终 RAII 注销（notice 投递链 Steered 臂依赖）；None = 零挂钩（既有
    /// 行为不变）。直构路径默认 None。
    pub activity_hook: Option<Arc<dyn RunActivityHook>>,
    /// 无人值守轮事件转发口（登记项 5）：Some 时 pump 每个内核事件旁路转发给
    /// 实现方（装配侧 adapter 翻译成 SSE 推 session 通道——前端实时看到无人值守
    /// 轮的工具过程/审批卡）；None = 不转发（既有行为兼容默认）。直构路径默认
    /// None；from_section 换算面无转发来源，装配侧 [`Self::with_event_forwarder`]
    /// 后置注入。
    pub event_forwarder: Option<Arc<dyn RunEventForwarder>>,
    /// 原生审批服务（审批链原生化对齐）：Some 时每轮 RunConfig 经
    /// `RunConfigBuilder::approval_service` 接入（service 自带的 store 一并装——
    /// governed 停靠自动 submit_call 进收件箱、恢复扫描 has_decision 命中原生
    /// 决策面）。None = 既有形态（runner 级 approval_store 单轨）。直构路径默认
    /// None；装配侧 [`Self::with_approval_service`] 后置注入。
    pub approval_service: Option<Arc<dyn adk_core::ApprovalService>>,
    /// 治理审计挂点（对账裁定项二）：Some 时每轮 RunConfig 经
    /// `RunConfigBuilder::audit` 接入——框架 governed path 自动记录无人值守轮的
    /// 工具决定（Allowed/Denied/ApprovalRequired）与审批决定（Approved/Rejected），
    /// 经审计适配器落 audit_logs 表。None = 审计旁路（audit feature 关闭/测试
    /// 形态）。直构路径默认 None；装配侧 [`Self::with_audit`] 后置注入。
    pub audit: Option<adk_core::audit_log::AuditTrail>,
    /// goal 校验轮间隔（F1，lifecycle 编排消费——worker 本体不判轮次）：每 N 轮
    /// 续跑插入独立校验轮；0 = 禁用。直构路径默认 0（既有行为）；from_section
    /// 按 `GoalSection::verify_every_rounds` 换算。
    pub verify_every_rounds: u32,
}

impl GoalWorkerConfig {
    /// 从 `[goal]` 配置段换算（硬校验：`heartbeat_interval < lease_ttl`、
    /// `workers ≥ 1`、`poll ≥ 50ms`、`max_attempts ≥ 1`）。
    ///
    /// # Errors
    ///
    /// 任一约束不满足返回 [`AppError::Invalid`]（装配期即失败，不带病运行）。
    pub fn from_section(section: &GoalSection) -> AppResult<Self> {
        if section.workers < 1 {
            return Err(AppError::Invalid(format!(
                "goal.workers 必须 ≥ 1，实际 {}",
                section.workers
            )));
        }
        let poll_interval = Duration::from_millis(section.poll_interval_ms);
        if poll_interval < Duration::from_millis(50) {
            return Err(AppError::Invalid(format!(
                "goal.poll_interval_ms 必须 ≥ 50，实际 {}",
                section.poll_interval_ms
            )));
        }
        let lease_ttl = Duration::from_secs(section.lease_ttl_secs);
        let heartbeat_interval = Duration::from_secs(section.heartbeat_interval_secs);
        if heartbeat_interval >= lease_ttl {
            return Err(AppError::Invalid(format!(
                "goal.heartbeat_interval_secs({}) 必须小于 goal.lease_ttl_secs({})，\
                 否则租约会在两次心跳之间过期被误判失联",
                section.heartbeat_interval_secs, section.lease_ttl_secs
            )));
        }
        if section.max_attempts < 1 {
            return Err(AppError::Invalid(format!(
                "goal.max_attempts 必须 ≥ 1，实际 {}",
                section.max_attempts
            )));
        }
        if section.empty_run_blocked_threshold < 1 {
            return Err(AppError::Invalid(format!(
                "goal.empty_run_blocked_threshold 必须 ≥ 1，实际 {}",
                section.empty_run_blocked_threshold
            )));
        }
        // Wait 档零时限会造成"停靠即到期→每 poll 一轮恢复+LLM 调用"的无界成本循环
        //（waiting claim attempt 不增，max_attempts 兜底永不触顶），装配期即拒绝
        if section.approval_mode == config::GoalApprovalMode::Wait && section.wait_expires_secs < 60
        {
            return Err(AppError::Invalid(format!(
                "goal.wait_expires_secs（Wait 档）必须 ≥ 60，实际 {}",
                section.wait_expires_secs
            )));
        }
        Ok(Self {
            queue: section.queue.clone(),
            worker_id: format!("goal-worker-{}", util::id::new_id().simple()),
            activity_hook: None, // from_section 换算面无钩子来源——装配侧
            // with_activity_hook 后置注入（subagent P3 Task 3/5）
            event_forwarder: None, // from_section 换算面无转发来源——装配侧
            // with_event_forwarder 后置注入（登记项 5）
            lease_ttl,
            poll_interval,
            heartbeat_interval,
            max_attempts: section.max_attempts,
            empty_run_blocked_threshold: section.empty_run_blocked_threshold,
            run_budget: section.run_budget,
            target: DEFAULT_TARGET.to_string(),
            // 审批档位换算（Task 8）：Pause→None（无时限等人工）/ Wait→Some
            wait_until_secs: match section.approval_mode {
                config::GoalApprovalMode::Pause => None,
                config::GoalApprovalMode::Wait => Some(section.wait_expires_secs),
            },
            // 原生服务无配置来源——装配侧 with_approval_service 注入（审批链
            // 原生化对齐）
            approval_service: None,
            // 治理审计无配置来源——装配侧 with_audit 注入（对账裁定项二）
            audit: None,
            // 校验轮间隔换算（F1）：0 = 禁用（配置显式关闭）
            verify_every_rounds: section.verify_every_rounds,
        })
    }

    /// 覆写原生审批服务（审批链原生化对齐——装配侧注入面）。
    #[must_use]
    pub fn with_approval_service(mut self, service: Arc<dyn adk_core::ApprovalService>) -> Self {
        self.approval_service = Some(service);
        self
    }

    /// 覆写治理审计挂点（对账裁定项二——装配侧注入面）。
    #[must_use]
    pub fn with_audit(mut self, trail: adk_core::audit_log::AuditTrail) -> Self {
        self.audit = Some(trail);
        self
    }

    /// 覆写 run 活跃注册钩子（subagent P3 Task 3——notice 投递链装配入口）。
    #[must_use]
    pub fn with_activity_hook(mut self, hook: Arc<dyn RunActivityHook>) -> Self {
        self.activity_hook = Some(hook);
        self
    }

    /// 覆写无人值守轮事件转发口（登记项 5——SSE 转发装配入口）。
    #[must_use]
    pub fn with_event_forwarder(mut self, forwarder: Arc<dyn RunEventForwarder>) -> Self {
        self.event_forwarder = Some(forwarder);
        self
    }

    /// 覆写 worker 标识（多 worker 并发装配时区分租约持有者）。
    #[must_use]
    pub fn with_worker_id(mut self, worker_id: impl Into<String>) -> Self {
        self.worker_id = worker_id.into();
        self
    }

    /// 覆写 enqueue 的 `NewRun.target`（装配层的 agent 名）。
    #[must_use]
    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = target.into();
        self
    }
}

impl std::fmt::Debug for GoalWorkerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // activity_hook 不参与 Debug（函数对象无有意义形态）
        f.debug_struct("GoalWorkerConfig")
            .field("queue", &self.queue)
            .field("worker_id", &self.worker_id)
            .field("lease_ttl", &self.lease_ttl)
            .field("poll_interval", &self.poll_interval)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("max_attempts", &self.max_attempts)
            .field(
                "empty_run_blocked_threshold",
                &self.empty_run_blocked_threshold,
            )
            .field("run_budget", &self.run_budget)
            .field("target", &self.target)
            .field("wait_until_secs", &self.wait_until_secs)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// 业务分派注入口（Task 7 实现）
// ---------------------------------------------------------------------------

/// enqueue 默认 target（Runner 单 agent 不按 target 路由，仅 `adk_runs.target`
/// 记录字段——装配层经 [`GoalWorkerConfig::with_target`] 覆写为真实 agent 名）。
pub(crate) const DEFAULT_TARGET: &str = "goal";

/// run 的 goal 定位（Task 7 enqueue 侧把 `goal_id`/`tenant_id` 写入 run.input；
/// `session_id` 取 record）。
#[derive(Debug, Clone)]
pub struct RunContext {
    /// store 分配的 run 标识。
    pub run_id: String,
    /// 归属 goal（enqueue 侧写入 input；本任务测试不写即为 None）。
    pub goal_id: Option<String>,
    /// 归属租户（enqueue 侧写入 input）。
    pub tenant_id: Option<String>,
    /// run 属主用户。
    pub user_id: String,
    /// 绑定会话（无人值守 run 必绑）。
    pub session_id: Option<String>,
    /// run 来源判别（consume run input 契约，goal P2 Task 5）：`input.source`
    /// 解析——`None` = goal 既有形态（缺省兼容）；`Some("board")` = board
    /// consume run。仅可观测与对齐节落地：业务分派按 `goal_id` 判别不变
    /// （无 `goal_id` 的 run 全跳过业务分派），source 不参与路由。
    pub source: Option<String>,
}

/// 从 run record 解析 goal 定位。
fn run_context(record: &adk_core::RunRecord) -> RunContext {
    RunContext {
        run_id: record.run_id.clone(),
        goal_id: record
            .input
            .get("goal_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        tenant_id: record
            .input
            .get("tenant_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        user_id: record.user_id.clone(),
        session_id: record.session_id.clone(),
        source: record
            .input
            .get("source")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// 一轮执行结束的方式（分派判定与测试断言用）。
#[derive(Debug, Clone, PartialEq)]
pub enum RunEnd {
    /// finish(Completed)，携带最终文本结果。
    Completed(Value),
    /// set_checkpoint(AwaitingApproval) + wait 停靠，携带 held calls 指纹。
    ParkedForApproval(Vec<String>),
    /// finish(Failed)——坏 runLimits 不可重试；流错误可重试带退避。
    Failed(String),
    /// finish(Cancelled)：心跳感知 request_cancel。
    Cancelled,
    /// 心跳被拒（stale_epoch 等 fencing 失守）：停笔放弃，不写 finish。
    StaleAbandoned,
    /// 关停放弃执行中 run（不 finish，租约过期由他人接管——无需 drain）。
    /// 计划枚举五变体之外的显式关停形态：节点关停与 fencing 停笔是不同事实，
    /// 混用会让 Task 7 记账侧无法区分「租约竞争」与「节点关停」。
    Abandoned,
}

/// run 活跃注册钩子（subagent P3 Task 3，goal crate 定义、subagent 域实现注入）：
/// execute_run ⑤（RunConfig 构建后、run_with_config 前）注册、流终全路径 RAII
/// Drop 统一注销——notice 投递链的 Steered 臂依赖此注册（活跃注册桥）。同步方法
/// （registry Mutex 操作零 await）；钩子失败由实现方自吞，不中断 run 生命周期。
pub trait RunActivityHook: Send + Sync {
    /// run 认领进入执行（source 为 run input 的 `source` 判别串透传——notice run
    /// 识别用）。
    fn on_run_active(&self, session_id: &str, source: Option<&str>, runner: Arc<Runner>);
    /// run 流终（全部 return 路径 RAII Drop 触发——七臂零遗漏）。
    fn on_run_inactive(&self, session_id: &str);
}

/// [`RunActivityHook`] 的 RAII 守卫：构造即 on_run_active、Drop 即 on_run_inactive
/// ——execute_run 的全部流终 return 路径（Abandoned/StaleAbandoned/
/// ParkedForApproval/Cancelled/Failed/Completed/reject_run 七臂）由 Drop 统一
/// 覆盖，注销零遗漏。
struct RunActivityGuard {
    hook: Option<Arc<dyn RunActivityHook>>,
    session_id: String,
    _runner: Arc<Runner>,
}

impl RunActivityGuard {
    fn new(
        hook: Option<Arc<dyn RunActivityHook>>,
        session_id: &str,
        source: Option<&str>,
        runner: Arc<Runner>,
    ) -> Self {
        if let Some(h) = &hook {
            h.on_run_active(session_id, source, runner.clone());
        }
        Self {
            hook,
            session_id: session_id.to_string(),
            _runner: runner,
        }
    }
}

impl Drop for RunActivityGuard {
    fn drop(&mut self) {
        if let Some(h) = &self.hook {
            h.on_run_inactive(&self.session_id);
        }
    }
}

/// 业务分派注入口（Task 7 实现消费；worker 本体只管 run 生命周期）。
/// 回调为 async（Task 7 编排实现是持久化写：记账/连击/续跑入队——同步签名
/// 无法承载，Task 6 的同步形态按 Task 7 消费面裁决改 async_trait，偏差已登记）。
/// 回调失败不中断 run 生命周期（worker 侧 warn 不崩）。
#[async_trait::async_trait]
pub trait RunOutcomeSink: Send + Sync {
    /// 一轮执行开始（claim 后、三态判定后）。
    async fn on_started(&self, goal_ctx: &RunContext) -> AppResult<()>;
    /// 事件流 usage 累计更新（`total_tokens` 为本轮至今累计，记账数据源）。
    async fn on_usage(&self, goal_ctx: &RunContext, total_tokens: i64) -> AppResult<()>;
    /// 流终前的进展判定（连击计数数据源，Task 7 消费）。
    async fn on_progress(&self, goal_ctx: &RunContext, made_progress: bool) -> AppResult<()>;
    /// 审批 hold 停靠前回调（held calls 指纹）。
    async fn on_approval_held(
        &self,
        goal_ctx: &RunContext,
        fingerprints: Vec<String>,
    ) -> AppResult<()>;
    /// 终态分派后回调（`usage` 为本轮累计）。
    async fn on_finished(&self, goal_ctx: &RunContext, end: &RunEnd, usage: i64) -> AppResult<()>;
}

/// 无人值守轮事件转发口（登记项 5）：pump 事件流逐事件旁路转发，修补 SSE 实时
/// 面缺口——此前无人值守轮只有 goal 五态推送，工具过程/审批卡前端不可见。
/// goal 域不依赖翻译/bus：原始内核 [`adk_core::Event`] 全量（user/model、含
/// partial 增量）交实现方自行筛选翻译（装配侧 server-core adapter 翻译成 SSE
/// 推 session 通道）。与 [`RunOutcomeSink`] 同款纪律：转发失败不中断 run 生命
/// 周期（worker 侧 notify warn 兜底）；`None`（默认）= 不转发，既有行为零变化。
#[async_trait::async_trait]
pub trait RunEventForwarder: Send + Sync {
    /// pump 每个内核事件（含工具调用/响应/审批确认/文本/用量）交由实现方。
    async fn on_event(&self, goal_ctx: &RunContext, event: &adk_core::Event) -> AppResult<()>;
}

// ---------------------------------------------------------------------------
// worker 本体
// ---------------------------------------------------------------------------

/// 心跳停笔原因（pump 退出后的分派依据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum RunStopReason {
    /// 流自然结束或流错误（未受 run_cancel 影响）。
    #[default]
    None,
    /// 有人 request_cancel（心跳 Ok(true)）。
    CancelRequested,
    /// 心跳被拒——租约持有状态失守，必须停笔不写结果。
    LeaseLost,
}

/// goal worker：单队列 claim 消费循环。
pub struct GoalWorker {
    store: Arc<dyn DurableRunStore>,
    sessions: Arc<dyn SessionService>,
    /// Runner 解析源（组织基座 Task 3.3）：按 run 的 (租户, 团队, 会话) 身份
    /// 解析当轮 Runner——worker 内按 (app_name, session_id) 缓存句柄（会话行
    /// 定团队归属，同会话即同团队 → 复用同一 Runner；缓存 miss 才走 provider）。
    provider: Arc<dyn RunnerProvider>,
    /// 已解析 Runner 缓存：(app_name, session_id) → Runner（provider 惰性装配
    /// 有真实成本——模型客户端/工具集装载，同身份复用；跨 worker 不共享）。
    runner_cache: Mutex<std::collections::HashMap<(String, String), Arc<Runner>>>,
    outcome: Arc<dyn RunOutcomeSink>,
    cfg: GoalWorkerConfig,
}

impl GoalWorker {
    /// 构造 worker（Runner 惰性解析——首轮 execute_run 按 run 身份走 provider，
    /// 构造期零 IO；原"立即独建"语义由 [`FactoryRunnerProvider`] 首轮等价达成）。
    pub fn new(
        store: Arc<dyn DurableRunStore>,
        sessions: Arc<dyn SessionService>,
        provider: Arc<dyn RunnerProvider>,
        outcome: Arc<dyn RunOutcomeSink>,
        cfg: GoalWorkerConfig,
    ) -> AppResult<Self> {
        Ok(Self {
            store,
            sessions,
            provider,
            runner_cache: Mutex::new(std::collections::HashMap::new()),
            outcome,
            cfg,
        })
    }

    /// 按 run 身份解析当轮 Runner（缓存优先——(app_name, session_id) 命中即
    /// 复用；miss 走 provider 并回填）。
    async fn runner_for(&self, run: &RunIdentity<'_>) -> AppResult<Arc<Runner>> {
        let key = (run.app_name.to_string(), run.session_id.to_string());
        if let Ok(cache) = self.runner_cache.lock()
            && let Some(hit) = cache.get(&key)
        {
            return Ok(Arc::clone(hit));
        }
        let runner = self.provider.runner_for(run).await?;
        if let Ok(mut cache) = self.runner_cache.lock() {
            cache.insert(key, Arc::clone(&runner));
        }
        Ok(runner)
    }

    /// 循环主体：select shutdown 即退；claim 成功连续吞吐；空轮 sleep(poll) 与
    /// shutdown 竞；Err 退避 warn 不崩循环。
    ///
    /// # Errors
    ///
    /// 正常关停返回 `Ok(())`；循环内错误只退避重试，不向外传播。
    pub async fn run_loop(&self, shutdown: CancellationToken) -> AppResult<()> {
        tracing::info!(
            worker = %self.cfg.worker_id,
            queue = %self.cfg.queue,
            "goal worker 循环启动"
        );
        loop {
            match self.claim_once(&shutdown).await {
                Ok(true) => {} // 吞吐成功，立即下一轮 claim（连续吞吐）
                Ok(false) => {
                    // 空队列：sleep(poll) 与 shutdown 竞
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        _ = tokio::time::sleep(self.cfg.poll_interval) => {}
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        worker = %self.cfg.worker_id,
                        error = %error,
                        "claim 循环错误，退避重试"
                    );
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        _ = tokio::time::sleep(self.cfg.poll_interval) => {}
                    }
                }
            }
        }
        tracing::info!(worker = %self.cfg.worker_id, "goal worker 循环退出");
        Ok(())
    }

    /// claim 一次并执行到终态或停靠（可测单元）。
    ///
    /// # Errors
    ///
    /// claim 或执行失败透出（[`AppError::Upstream`]）；空队列返回 `Ok(false)`。
    pub async fn claim_once(&self, shutdown: &CancellationToken) -> AppResult<bool> {
        let claimed = tokio::select! {
            _ = shutdown.cancelled() => return Ok(false),
            claimed = self.store.claim(&self.cfg.queue, &self.cfg.worker_id, self.cfg.lease_ttl) => {
                claimed.map_err(|error| upstream("claim", error))?
            }
        };
        let Some(claimed) = claimed else {
            return Ok(false);
        };
        tracing::info!(
            worker = %self.cfg.worker_id,
            run_id = %claimed.record.run_id,
            epoch = claimed.epoch,
            attempt = claimed.record.attempt,
            "claim 成功"
        );
        self.execute_run(&claimed, shutdown).await?;
        Ok(true)
    }

    /// 执行一个已 claim 的 run：三态恢复判定 → run_with_config（独立心跳）→
    /// pump 事件流 → 停靠（审批）或 finish（终态）。分派顺序：关停 → 租约失守 →
    /// 审批停靠 → 取消 → 流错误 → 正常完成；进展判定回调（`on_progress`，连击
    /// 计数数据源）在放弃轮两臂（关停/租约失守）之后统一发出——放弃轮不计连击
    /// （L3-1 修正：连击与记账同窗对称）。
    ///
    /// # Errors
    ///
    /// store 写回失败（非停笔路径）透出；停笔路径（失守/关停）不写 store。
    pub async fn execute_run(
        &self,
        claimed: &ClaimedRun,
        shutdown: &CancellationToken,
    ) -> AppResult<RunEnd> {
        let record = &claimed.record;
        let run_id = record.run_id.clone();
        let epoch = claimed.epoch;
        let ctx = run_context(record);

        // ① 会话定位：无人值守 run 必绑会话（enqueue 侧预建并写入 NewRun）。
        let Some(session_id) = record.session_id.clone() else {
            return self
                .reject_run(
                    &run_id,
                    epoch,
                    &ctx,
                    "run 未绑定会话（无人值守 run 必须携带 session_id）",
                )
                .await;
        };

        // QA-DEF-P2-13④（W-OWNER-02 定案）：subagent 域入队的 run 携带
        // `subagent-{uuid}` 会话键（框架子代理 spawn 形态，host.rs launch
        // session_id 口径）——**单点归一**：认领即剥前缀落业务会话 UUID，其后
        // 全部消费方（lifecycle ensure_session / runner_for 会话级模型绑定 /
        // checkpoint / SessionId）同键。此前只在执行位 SessionId::try_from 前
        // 剥——runner_for 仍持前缀身份解析会话级模型绑定失败 → 静默落团队默认
        // 模型（本地CC代理 503 实锤——session 级 cccccc 绑定被绕过）。非前缀
        // 形态原样保留（goal/scheduler 自有 run 契约不变）。
        let session_id = session_id
            .strip_prefix("subagent-")
            .map(str::to_string)
            .unwrap_or(session_id);

        // ② 恢复判定三态（spike §3 规则照抄）。
        let approval_resume = matches!(
            &record.checkpoint,
            Some(RunCheckpointRef::AwaitingApproval { .. })
        );
        let lease_recovered = record.attempt > 1;
        tracing::info!(
            run_id = %run_id,
            epoch,
            attempt = record.attempt,
            approval_resume,
            lease_recovered,
            "三态恢复判定"
        );

        // 确保会话存在（enqueue 侧已建则冲突复用；真失败才放弃本轮）。
        crate::lifecycle::ensure_session(
            self.sessions.as_ref(),
            &record.app_name,
            &record.user_id,
            &session_id,
        )
        .await?;

        // Runner 按 run 身份解析（组织基座 Task 3.3）：租户/团队/会话进参，
        // 缓存复用同身份句柄；解析失败本轮放弃（Upstream 透出退避重试）。
        let identity = RunIdentity {
            app_name: &record.app_name,
            user_id: &record.user_id,
            session_id: &session_id,
        };
        let runner = self.runner_for(&identity).await?;

        // 首轮记录续跑点（checkpoint 是恢复轮的执行上下文指针）。
        if !lease_recovered && !approval_resume {
            self.store
                .set_checkpoint(
                    &run_id,
                    epoch,
                    RunCheckpointRef::Session {
                        session_id: session_id.clone(),
                        invocation_id: None,
                    },
                )
                .await
                .map_err(|error| upstream("set_checkpoint", error))?;
        }

        // ③ 坏 runLimits 防线：拒跑不裸跑（不可重试——input 是持久事实）。
        let limits = match RunLimits::of_input(&record.input) {
            Ok(limits) => limits,
            Err(desc) => {
                let msg = format!("runLimits 无法读取，拒绝执行：{desc}");
                return self.reject_run(&run_id, epoch, &ctx, &msg).await;
            }
        };

        // ④ 租约恢复轮先回填悬空工具调用（attempt>1；ledger 由 Runner 装配侧保证，
        // 缺失则 runner 跳过不回填）。
        if lease_recovered {
            match runner
                .recover_unanswered_calls(&record.user_id, &session_id)
                .await
            {
                Ok(recovered) => {
                    tracing::info!(run_id = %run_id, recovered, "恢复轮回填悬空工具调用");
                }
                Err(error) => return Err(upstream("recover_unanswered_calls", error)),
            }
        }

        // ⑤ RunConfig：durable_run_id + 预算（runner 预算 narrowed(input 携带)，
        // 只窄不宽；任一侧 None 即用另一侧）。
        let runner_budget = runner.run_config().budget.clone();
        let budget = match limits.as_ref().and_then(|l| l.budget.clone()) {
            Some(run_budget) => Some(match runner_budget {
                Some(base) => base.narrowed(&run_budget),
                None => run_budget,
            }),
            None => runner_budget,
        };
        let mut config_builder = RunConfig::builder().durable_run_id(run_id.clone());
        if let Some(budget) = budget {
            config_builder = config_builder.budget(budget);
        }
        // 工具天花板（subagent P3 Task 6 e2e 暴露的装配面缺口）：input
        // runLimits.allowedTools 携带时（子 run 首轮/follow-up 形态）以 ToolCeiling
        // 层装进 run 级 policy——StrictestPolicy 叠 runner 既有 policy（锁定源码
        // ToolCeiling 文档语义：deny is final，子 run 永不可调父工具集外的工具；
        // ToolCeiling::POLICY_REF == "subagent-tool-ceiling" 进审计）
        if let Some(allowed) = limits.as_ref().and_then(|l| l.allowed_tools.clone()) {
            let mut layers: Vec<Arc<dyn ToolPolicy>> = runner
                .run_config()
                .tool_policy
                .clone()
                .into_iter()
                .collect();
            layers.push(Arc::new(ToolCeiling::new(allowed)));
            config_builder = config_builder.tool_policy(Arc::new(StrictestPolicy::new(layers)));
        }
        // 原生审批服务接入（审批链原生化对齐）：RunConfigBuilder::approval_service
        // 一并装 store（service 自带）——governed 停靠自动 submit_call 进收件箱、
        // 恢复扫描 has_decision 命中原生决策面（取代窄视图镜像桥的等价覆盖）。
        // 注意 runner 级 approval_store 只在 run_config 缺 store 时兜底（runner.rs
        // start_with_config 补丁列表不含 approval_service）——本处显式装配优先。
        if let Some(service) = &self.cfg.approval_service {
            config_builder = config_builder.approval_service(service.clone());
        }
        // 治理审计接线（对账裁定项二）：RunConfigBuilder::audit 挂框架 AuditTrail
        // ——governed path 自动记录工具/审批决定，经适配器落 audit_logs 表。
        if let Some(trail) = &self.cfg.audit {
            config_builder = config_builder.audit(trail.clone());
        }
        let run_config = config_builder.build();

        // activity hook RAII（subagent P3 Task 3）：⑤ RunConfig 构建后注册、
        // 流终全部 return 路径由 Drop 统一注销（七臂零遗漏——注销不依赖各臂
        // 显式调用）。source 从 RunContext 透传（notice run 识别）。
        let _activity = RunActivityGuard::new(
            self.cfg.activity_hook.clone(),
            ctx.session_id.as_deref().unwrap_or(""),
            ctx.source.as_deref(),
            runner.clone(),
        );

        // ⑥ content：恢复轮（租约恢复/审批恢复）空 user turn 由框架从历史接续；
        // 首轮用 input 文本。
        let content = if lease_recovered || approval_resume {
            Content::new("user")
        } else {
            let text = record
                .input
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("(空输入)")
                .to_string();
            Content::new("user").with_text(text)
        };

        notify("on_started", self.outcome.on_started(&ctx)).await;

        let user_id = match UserId::try_from(record.user_id.as_str()) {
            Ok(id) => id,
            Err(error) => {
                return Err(AppError::Invalid(format!("run user_id 非法：{error}")));
            }
        };
        let session = match SessionId::try_from(session_id.as_str()) {
            Ok(id) => id,
            Err(error) => {
                return Err(AppError::Invalid(format!("run session_id 非法：{error}")));
            }
        };
        let mut stream = match runner
            .run_with_config(user_id, session, content, Some(run_config))
            .await
        {
            Ok(stream) => stream,
            Err(error) => return Err(upstream("run_with_config", error)),
        };

        // ⑦ 独立心跳任务：续租 + 感知取消 + 租约失守停笔；与 stop/shutdown select。
        let stop_heartbeat = CancellationToken::new();
        let run_cancel = CancellationToken::new();
        let stop_reason = Arc::new(Mutex::new(RunStopReason::None));
        let heartbeat_task = {
            let store = self.store.clone();
            let run_cancel = run_cancel.clone();
            let stop_reason = stop_reason.clone();
            let stop = stop_heartbeat.clone();
            let shutdown = shutdown.clone();
            let run_id = run_id.clone();
            let ttl = self.cfg.lease_ttl;
            let interval = self.cfg.heartbeat_interval;
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(interval);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = tick.tick() => {
                            match store.heartbeat(&run_id, epoch, ttl).await {
                                // 返回值 = 是否有人 request_cancel
                                Ok(false) => {}
                                Ok(true) => {
                                    tracing::info!(run_id = %run_id, "心跳发现取消请求，停止 run");
                                    *stop_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                                        RunStopReason::CancelRequested;
                                    run_cancel.cancel();
                                }
                                // stale_epoch 及其他错误：租约持有状态失守，必须停笔
                                Err(error) => {
                                    let kind = if is_lease_lost(&error) { "stale_epoch" } else { "store_error" };
                                    tracing::warn!(
                                        run_id = %run_id,
                                        kind,
                                        code = error.code,
                                        "心跳被拒（租约失守），停笔放弃本轮"
                                    );
                                    *stop_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                                        RunStopReason::LeaseLost;
                                    run_cancel.cancel();
                                    break;
                                }
                            }
                        }
                        _ = stop.cancelled() => break,
                        _ = shutdown.cancelled() => break,
                    }
                }
            })
        };

        // ⑧ pump 事件流：与 run_cancel、shutdown 三方 select。收集审批 hold 指纹、
        // usage 累计、进展判定与最终文本。无人值守轮 SSE 转发（登记项 5）：cfg 带
        // event_forwarder 时每个内核事件旁路转发（装配侧 adapter 翻译工具过程/
        // 审批类 SSE 推 session 通道）；None = 既有行为（可视化承载 = goals 表
        // 推送 + 审批域等待表）。runner 自身仍按会话历史语义持久化 user/model
        // 事件到 session_events——transcript 回放两种形态下都完整。
        let mut pending_confirmation: Option<ToolConfirmationRequest> = None;
        let mut final_text = FinalTextAccumulator::default();
        let mut made_progress = false;
        let mut usage_total: i64 = 0;
        let mut stream_error: Option<String> = None;
        let mut shutdown_hit = false;
        loop {
            let next = tokio::select! {
                item = stream.next() => item,
                _ = run_cancel.cancelled() => break,
                _ = shutdown.cancelled() => {
                    shutdown_hit = true;
                    break;
                }
            };
            match next {
                Some(Ok(event)) => {
                    collect_event(
                        &event,
                        &mut final_text,
                        &mut pending_confirmation,
                        &mut made_progress,
                    );
                    if let Some(usage) = &event.llm_response.usage_metadata {
                        usage_total += i64::from(usage.total_token_count);
                        notify("on_usage", self.outcome.on_usage(&ctx, usage_total)).await;
                    }
                    // 登记项 5：无人值守轮 SSE 转发——每个内核事件旁路交 forwarder
                    // （实现方筛选翻译推 session 通道）；转发失败 notify warn 不中断
                    // pump（与 RunOutcomeSink 回调同款旁路纪律）。
                    if let Some(forwarder) = &self.cfg.event_forwarder {
                        notify("on_event", forwarder.on_event(&ctx, &event)).await;
                    }
                }
                Some(Err(error)) => {
                    stream_error = Some(format!("{error}"));
                    break;
                }
                None => break,
            }
        }

        // 停心跳并收割任务（关停时任务经 shutdown 臂自退）。
        stop_heartbeat.cancel();
        let _ = heartbeat_task.await;

        // 流终分派：关停优先——放弃执行中 run 不 finish；若审批 hold 已发生，
        // 尽力记 AwaitingApproval checkpoint 让恢复走审批恢复路径（attempt 不增）。
        if shutdown_hit {
            if let Some(request) = pending_confirmation {
                let fingerprints = vec![request.fingerprint()];
                let checkpoint = RunCheckpointRef::AwaitingApproval {
                    session_id: session_id.clone(),
                    invocation_id: None,
                    fingerprints: fingerprints.clone(),
                    expires_at: None,
                };
                if let Err(error) = self.store.set_checkpoint(&run_id, epoch, checkpoint).await {
                    tracing::warn!(
                        run_id = %run_id,
                        code = error.code,
                        "关停路径记审批 checkpoint 失败（恢复轮将走租约恢复）"
                    );
                }
                notify(
                    "on_approval_held",
                    self.outcome.on_approval_held(&ctx, fingerprints.clone()),
                )
                .await;
            }
            tracing::info!(
                run_id = %run_id,
                "关停：放弃执行中 run（不 finish，租约过期由他人接管）"
            );
            return Ok(RunEnd::Abandoned);
        }

        // 租约失守优先于停靠：接管方已在跑，本 worker 的任何写都必须放弃（fencing）。
        if *stop_reason.lock().unwrap_or_else(|e| e.into_inner()) == RunStopReason::LeaseLost {
            tracing::warn!(run_id = %run_id, "租约失守：停笔放弃，不写 finish");
            return Ok(RunEnd::StaleAbandoned);
        }

        // 进展判定回调（连击计数数据源）：置于放弃轮两臂（shutdown / lease-lost）
        // 之后、审批停靠臂之前——L3-1 修正（P1 Task 7 审查遗留「登记不修」转「已修」）：
        // 放弃轮（Abandoned/StaleAbandoned）连击与记账同为空操作，恢复「熔断判定
        // 与记账同窗」对称（P1 现状放弃轮已计连击，熔断偏保守方向）；正常轮
        // （停靠/取消/流错误/完成）连击照旧。
        notify("on_progress", self.outcome.on_progress(&ctx, made_progress)).await;

        // 审批 hold：先记 checkpoint 再停靠（wait 与 shutdown 竞——关停打断时
        // run 已 Waiting+checkpoint，恢复走审批恢复路径，停靠本身是安全态）。
        // 档位差异（Task 8）：pause 默认档 expires_at=None + wait(None) 无时限等
        // 人工 wake；wait 可配档 expires_at=now+secs + wait(Some) 控时自然恢复。
        if let Some(request) = pending_confirmation {
            let fingerprints = vec![request.fingerprint()];
            let expires_at = approval_expiry(self.cfg.wait_until_secs);
            let checkpoint = RunCheckpointRef::AwaitingApproval {
                session_id: session_id.clone(),
                invocation_id: None,
                fingerprints: fingerprints.clone(),
                expires_at,
            };
            self.store
                .set_checkpoint(&run_id, epoch, checkpoint)
                .await
                .map_err(|error| upstream("set_checkpoint(AwaitingApproval)", error))?;
            notify(
                "on_approval_held",
                self.outcome.on_approval_held(&ctx, fingerprints.clone()),
            )
            .await;
            tracing::info!(
                run_id = %run_id,
                fingerprints = fingerprints.len(),
                wait_until_secs = ?self.cfg.wait_until_secs,
                "审批 hold：停靠等待决定"
            );
            // wait 是非阻塞单条 UPDATE（置 waiting + not_before=until）：pause 档
            // not_before 恒 NULL 只能被 wake 唤醒；wait 档到期自然恢复。select 仅
            // 防御关停打断的写窗口。
            tokio::select! {
                waited = self.store.wait(&run_id, epoch, expires_at) => {
                    waited.map_err(|error| upstream("wait", error))?;
                }
                _ = shutdown.cancelled() => {}
            }
            return Ok(RunEnd::ParkedForApproval(fingerprints));
        }

        // 取消：finish(Cancelled)。
        if *stop_reason.lock().unwrap_or_else(|e| e.into_inner()) == RunStopReason::CancelRequested
        {
            self.store
                .finish(&run_id, epoch, RunOutcome::Cancelled)
                .await
                .map_err(|error| upstream("finish(Cancelled)", error))?;
            tracing::info!(run_id = %run_id, "run 已取消，finish(Cancelled)");
            notify(
                "on_finished",
                self.outcome
                    .on_finished(&ctx, &RunEnd::Cancelled, usage_total),
            )
            .await;
            return Ok(RunEnd::Cancelled);
        }

        // 流错误：finish(Failed{retryable:true, backoff})（store 侧 attempts 未尽时重排队）。
        // Debug 形态携带内层细节（AdkError Display 只见 code——日志面可读 source 链）
        if let Some(error) = stream_error {
            let end = RunEnd::Failed(error.clone());
            tracing::warn!(run_id = %run_id, error = ?error, "run 流错误，finish(Failed{{retryable}})");
            self.store
                .finish(
                    &run_id,
                    epoch,
                    RunOutcome::Failed {
                        error,
                        retryable: true,
                        backoff: Some(Duration::from_secs(1)),
                    },
                )
                .await
                .map_err(|store_error| upstream("finish(Failed)", store_error))?;
            notify(
                "on_finished",
                self.outcome.on_finished(&ctx, &end, usage_total),
            )
            .await;
            return Ok(end);
        }

        // 正常完成：finish(Completed)。verify 标记透传（F1 校验轮）：input 携带的
        // verify=true 经 result 传 on_finished 编排侧判定校验轮分支（RunContext
        // 不扩字段——标记只在 Completed 结果面有意义，单面收敛）。
        let is_verify_round = record
            .input
            .get("verify")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let result = json!({ "text": final_text.finish(), "verify": is_verify_round });
        self.store
            .finish(&run_id, epoch, RunOutcome::Completed(result.clone()))
            .await
            .map_err(|error| upstream("finish(Completed)", error))?;
        tracing::info!(run_id = %run_id, "run 完成，finish(Completed)");
        let end = RunEnd::Completed(result);
        notify(
            "on_finished",
            self.outcome.on_finished(&ctx, &end, usage_total),
        )
        .await;
        Ok(end)
    }

    /// 拒跑不裸跑：finish(Failed{retryable:false})（input 侧持久缺陷，重试无意义）。
    async fn reject_run(
        &self,
        run_id: &str,
        epoch: u64,
        ctx: &RunContext,
        reason: &str,
    ) -> AppResult<RunEnd> {
        tracing::warn!(run_id = %run_id, reason, "拒跑：finish(Failed{{retryable:false}})");
        self.store
            .finish(
                run_id,
                epoch,
                RunOutcome::Failed {
                    error: reason.to_string(),
                    retryable: false,
                    backoff: None,
                },
            )
            .await
            .map_err(|error| upstream("finish(reject)", error))?;
        let end = RunEnd::Failed(reason.to_string());
        notify("on_finished", self.outcome.on_finished(ctx, &end, 0)).await;
        Ok(end)
    }
}

/// 终答文本累积器（O-S1 修复）：按框架 SSE 流契约 `(invocation_id, event.id)`
/// 归并同一模型调用的文本——同一次调用先吐 `partial=true` 增量帧（delta 求和
/// = 全文），再吐 `partial=false` 终态帧（content 为该调用 `accumulated_content`
/// 全文快照；工具调用轮还可能连吐多个非 partial 快照帧，见 adk-agent
/// `llm_agent.rs` 5430-5438 与 adk-runner `runner.rs:1924-1940`）。逐帧无差别
/// 累加会把增量总和与终态全量叠加成双份（QA 实证
/// 「集群稳态响应OK。集群稳态响应OK。」）；本结构按调用首次出现顺序建条目：
/// partial 帧累入、非 partial 帧全量替换（终态快照权威），收尾按序拼接——与
/// 框架 `EventTextDeltas`（adk-core `event_stream.rs`）同口径。
#[derive(Default)]
struct FinalTextAccumulator {
    /// 按模型调用首次出现顺序排列的 `((invocation_id, event.id), 文本)`。
    calls: Vec<((String, String), String)>,
}

impl FinalTextAccumulator {
    /// 记录一帧事件贡献的文本（已剔除停靠占位句）：partial 帧累入当前调用
    /// 缓冲；非 partial 帧以快照全文替换该调用缓冲（不叠加）。
    fn observe(&mut self, event: &adk_core::Event, text: &str) {
        let key = (event.invocation_id.clone(), event.id.clone());
        if let Some((_, current)) = self
            .calls
            .iter_mut()
            .find(|(known, _)| known.0 == key.0 && known.1 == key.1)
        {
            if event.llm_response.partial {
                current.push_str(text);
            } else {
                current.clear();
                current.push_str(text);
            }
        } else {
            self.calls.push((key, text.to_string()));
        }
    }

    /// 收尾拼接：各模型调用按首次出现顺序单份拼接（不插分隔符，与既有
    /// 多轮 `push_str` 口径一致）。
    fn finish(self) -> String {
        self.calls.into_iter().map(|(_, text)| text).collect()
    }
}

/// 从事件中收集：审批确认请求（hold 唯一信号）、最终文本与进展判定。
fn collect_event(
    event: &adk_core::Event,
    final_text: &mut FinalTextAccumulator,
    pending: &mut Option<ToolConfirmationRequest>,
    made_progress: &mut bool,
) {
    // confirmation_event：run 因审批 hold 而结束的唯一信号。
    if let Some(request) = event.actions.tool_confirmation.clone() {
        *pending = Some(request);
    }
    let Some(content) = &event.llm_response.content else {
        return;
    };
    let mut event_text = String::new();
    let mut has_text = false;
    for part in &content.parts {
        match part {
            // confirmation_event 也带提示文本，跳过不计进展与最终文本。
            Part::Text { text } => {
                if !text.starts_with("Tool confirmation required") {
                    event_text.push_str(text);
                    has_text = true;
                    *made_progress = true;
                }
            }
            // 工具调用/响应都算进展（连击计数以「零进展轮」为准）。
            Part::FunctionCall { .. } | Part::FunctionResponse { .. } => {
                *made_progress = true;
            }
            _ => {}
        }
    }
    // 有文本才建条目；非 partial 终态快照即使文本为空也走 observe——它是该次
    // 模型调用文本的权威快照（如出站防线清空正文时须覆盖此前增量）。
    if has_text || !event.llm_response.partial {
        final_text.observe(event, &event_text);
    }
}

#[cfg(test)]
mod tests {
    use super::{FinalTextAccumulator, collect_event};
    use adk_core::{Content, Event, Part};
    use serde_json::json;

    /// 构造单帧模型事件（同一 event.id 的 partial/非 partial 帧即一次模型调用）。
    fn model_event(id: &str, invocation: &str, partial: bool, parts: Vec<Part>) -> Event {
        let mut event = Event::with_id(id, invocation);
        event.author = "test_agent".to_string();
        let mut content = Content::new("model");
        content.parts = parts;
        event.llm_response.content = Some(content);
        event.llm_response.partial = partial;
        event
    }

    fn text_part(text: &str) -> Part {
        Part::Text {
            text: text.to_string(),
        }
    }

    /// 经 collect_event 喂入若干事件，返回收尾拼接后的终答文本。
    fn drain(events: &[Event]) -> String {
        let mut final_text = FinalTextAccumulator::default();
        let mut pending = None;
        let mut made_progress = false;
        for event in events {
            collect_event(event, &mut final_text, &mut pending, &mut made_progress);
        }
        final_text.finish()
    }

    /// O-S1 主形态：同一模型调用 partial 增量帧（delta 求和=全文）+ 非 partial
    /// 终态快照帧（accumulated_content 全文）——只计一份，不得叠加成双份。
    #[test]
    fn partial_deltas_and_terminal_snapshot_count_once() {
        let events = [
            model_event("call-1", "inv-1", true, vec![text_part("集群稳态")]),
            model_event("call-1", "inv-1", true, vec![text_part("响应OK。")]),
            model_event(
                "call-1",
                "inv-1",
                false,
                vec![text_part("集群稳态响应OK。")],
            ),
        ];
        assert_eq!(drain(&events), "集群稳态响应OK。");
    }

    /// 非流式形态（无 partial 前置，仅单个终态帧）：原样一份。
    #[test]
    fn single_terminal_event_without_stream_counts_once() {
        let events = [model_event(
            "call-1",
            "inv-1",
            false,
            vec![text_part("首次回答")],
        )];
        assert_eq!(drain(&events), "首次回答");
    }

    /// 多轮工具调用：每轮模型调用各一份；工具调用轮同一次调用可连吐多个
    /// 非 partial 快照帧（同一 accumulated_content）——按调用 id 替换而非叠加。
    #[test]
    fn multi_turn_tool_call_snapshots_each_count_once() {
        let call_part = Part::FunctionCall {
            name: "lookup".to_string(),
            args: json!({ "q": "42" }),
            id: Some("tc-1".to_string()),
            thought_signature: None,
        };
        let events = [
            // 第 1 次模型调用：增量 + 工具调用快照帧 ×2（同 id 同内容）
            model_event("call-1", "inv-1", true, vec![text_part("我先")]),
            model_event("call-1", "inv-1", true, vec![text_part("查下。")]),
            model_event(
                "call-1",
                "inv-1",
                false,
                vec![text_part("我先查下。"), call_part.clone()],
            ),
            model_event(
                "call-1",
                "inv-1",
                false,
                vec![text_part("我先查下。"), call_part],
            ),
            // 第 2 次模型调用：增量 + 终态全量
            model_event("call-2", "inv-1", true, vec![text_part("结果")]),
            model_event("call-2", "inv-1", true, vec![text_part("是42")]),
            model_event("call-2", "inv-1", false, vec![text_part("结果是42")]),
        ];
        assert_eq!(drain(&events), "我先查下。结果是42");
    }

    /// 停靠占位句不计终答文本也不计进展；同帧正常文本照常计入。
    #[test]
    fn confirmation_placeholder_is_excluded_from_final_text() {
        let placeholder = model_event(
            "call-hold",
            "inv-1",
            false,
            vec![text_part("Tool confirmation required for 'slow_tool'.")],
        );
        let mut final_text = FinalTextAccumulator::default();
        let mut pending = None;
        let mut made_progress = false;
        collect_event(
            &placeholder,
            &mut final_text,
            &mut pending,
            &mut made_progress,
        );
        assert!(!made_progress);
        assert_eq!(final_text.finish(), "");

        let normal = model_event("call-2", "inv-1", false, vec![text_part("正常终答")]);
        assert_eq!(drain(&[normal]), "正常终答");
    }
}
