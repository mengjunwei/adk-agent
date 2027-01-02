//! PlatformSubagentHost：adk `SubagentHost` 五方法的平台实现（best-practices §12.4）。
//!
//! ============ 五方法分域语义（scope 校验走 launches 行归属双键） ============
//!
//! trait 契约（锁定源码 subagent.rs）：凡按 id 寻址的方法（get/send/cancel）只应答
//! 本 scope（app/user/parent session 三元组）内登记的子代理——跨 scope id 一律
//! `subagent.not_found`（get 是 None 语义，send/cancel 是错误语义）。
//!
//! 平台实现不信任调用方 scope 自洽：每方法按 launches 行的四键比对裁定归属——
//! `tenant_id`（= scope.app_name，业务租户 UUID 串，identity_of 口径）+
//! `parent_session_id`（= scope.session_id，业务会话 UUID）+ 行内 parent 明细的
//! `app_name`/`user_id`（= scope 其余两元）。任一不匹配即视为异 scope 资产。
//!
//! 状态/result/预算零落库：每方法按 `SubagentRecord::from_runs(launch, runs)` 现算
//! （lib.rs 存储裁定表）；runs 经 `RunFilter.session_id("subagent-{id}")` 取
//! （oldest first），runs 空 = enqueue 前崩溃残条——get/list 不可见、send/cancel
//! not_found，由 Task 5 孤儿 sweeper 清理登记行释放幂等键。
//!
//! ============ Steered / Queued 二分（树内通信，与 board 严格分域） ============
//!
//! `send` 先经 [`SessionSteerer`] 窄 trait 尝试活跃轮注入（Steered 桥——goal worker
//! 活跃注册，Task 3 钩子写 [`SteerRegistry`]；attended 父轮由 Task 5 CompositeSteerer
//! 聚合 `AgentService::steer`）；命中 Delivered → `FollowUp::Steered`（steer_id 来自
//! 框架 receipt，run_id 取该子会话 latest run）；未命中（NoActiveRun/Rejected）统一
//! 转 Queued 兜底——enqueue follow-up run（`concurrency_key = subagent:{id}` 保证前轮
//! 结束才执行），语义兼容锁定源码 send 文档 "as its next run otherwise"（deviations
//! ⑦：两臂均 miss 时 Queued 兜底；guardrail 直拒透出留装配层裁定）。
//!
//! 轮先结束消息退回（`SteerOutcome::Returned`）同样归 NoActiveRun——消息作为下一
//! run 排队，不丢失。follow-up 无幂等键（模型重复调用是行为非重放，deviations ⑤）。
//!
//! ============ start 治理顺序 ============
//!
//! 校验（depth > max_depth 拒 / 未知 target 拒 / scope 事实源 UUID 解析，全部
//! `subagent.refused`/`invalid_argument`）→ **start_key 幂等预检**（crash replay
//! 重放在一切副作用之前短路回读——carve/子会话/复制/登记均在预检未命中之后，
//! 同 start_key 串行重试零重复扣预算、零孤儿子会话、零重复复制）→ 每父会话
//! 活跃上限（`subagent.refused`）→ 预算 carve（tracker Some →
//! `BudgetTracker::carve` 透传 ResourceExhausted；None → ask or unlimited）→
//! 子会话 get-or-create → **fork 复制臂**（mode=Fork 时 [`copy_parent_prefix`]
//! 父会话前缀物理复制到子会话——位置在 ensure_session 之后（append 需子会话
//! 行存在）、launch 登记之前：复制失败（含大小超限 refused）全链中止——此刻
//! 零登记零 enqueue，幂等键未消耗重放安全；残会话行无害（计划 deviations ④：
//! 零可见零寻址，purge 随父）；复制点游标 `ForkCopyStats.src_ordinal` 登记
//! `fork_src_ordinal` 列；fork 与 fresh 共走上方全部治理零豁免；父会话空/
//! 全剪光 = fork 空会话合法，子代理只见 task）→ launch 登记（start_key
//! UNIQUE 冲突回读既有 → 派生返回，兜底并发同 key 双发窗口——deviations 见
//! 修复轮报告）→ 首轮 enqueue（input 内嵌 launch serde + runLimits{budget,
//! allowedTools}；`idempotency_key = subagent-start:{start_key}`）→ sink.on_started
//! → 派生返回 → **blocking 等待臂**（item 338：attended 父轮恒 blocking——
//! await 子 run 终态再返回，终答随回执进父上下文；超时/停靠审批/父轮取消三
//! 降级出口「转后台」说明、子任务不取消；无人值守轮保持异步；幂等重放路径
//! 同样重入等待。详见 [`crate::blocking`]）。
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use adk_core::identity::{AppName, SessionId, UserId};
use adk_core::subagent::{
    FollowUp, SUBAGENT_FINISHED_CODE, SUBAGENT_REFUSED_CODE, SubagentHost, SubagentLaunch,
    SubagentMode, SubagentParent, SubagentRecord, SubagentScope, SubagentStart, subagent_not_found,
    subagent_refused,
};
use adk_core::{
    AdkError, AdkIdentity, Content, DurableRunStore, ErrorCategory, ErrorComponent, NewRun,
    OnConflict, RunBudget, RunFilter, RunLimits, RunRecord, RunState, STEER_NO_ACTIVE_RUN_CODE,
    SteerOutcome,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, SessionService};
use async_trait::async_trait;
use config::SubagentSection;
use serde_json::json;
use transcript::TranscriptStore;
use util::AppError;
use uuid::Uuid;

use crate::blocking::{self, BlockWaitRegistry, BlockingConfig, WaitOutcome};
use crate::fork::copy_parent_prefix;
use crate::store::{LaunchRow, LaunchStore, launch_to_row, row_to_launch};

// ---------------------------------------------------------------------------
// Steered 桥：SessionSteerer 窄 trait + SteerRegistry（ParkedRunWaker 接口反转形态）
// ---------------------------------------------------------------------------

/// steering 尝试结果（host 消费面三态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteerAttempt {
    /// 已注入活跃轮 steering inbox（携带框架 steer_id——事件 `SteeringMarker` 回放 id）。
    Delivered {
        /// 框架 steering 消息 id。
        steer_id: String,
    },
    /// steering 路径错误（guardrail 拒绝 / 身份非法等）。V1 host 侧转 Queued 兜底
    /// （警告留痕），错误透出语义由装配层裁定。
    Rejected(String),
    /// 无活跃轮可接收（含"轮先结束消息退回"——host 统一走 Queued 臂）。
    NoActiveRun,
}

/// 会话活跃轮注入窄 trait（接口反转——host 只消费 trait，装配层实现聚合
/// goal worker registry 与 AgentService.steer，Task 5 接线）。身份三元组入参：
/// `SteerRegistry::steer`（Runner::steer 按 identity 全匹配定位）与
/// `AgentService::steer`（tenant/owner/session）都消费完整三元组——host/notice
/// 调用点天然持有 launch.parent 三元组透传（Task 5 装配对齐的最小 diff：原
/// session_id 单参签名无法为两臂构造合法 identity，登记 deviations）。
#[async_trait]
pub trait SessionSteerer: Send + Sync {
    /// 尝试把 `message` 注入 (`app_name`, `user_id`, `session_id`) 会话的活跃轮；
    /// 无活跃轮（或消息被退回）返回 [`SteerAttempt::NoActiveRun`]。
    async fn steer_if_active(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: &str,
        message: &str,
    ) -> SteerAttempt;
}

/// goal worker 活跃注册桥：worker 执行 run 期间把 Runner 挂到会话键下（Task 3
/// RunActivityHook 写入；RAII 守卫 Drop 注销）。host 的无人值守 Steered 臂经此触达
/// 正在跑的子轮 steering inbox。
///
/// Mutex 操作零 await（守卫先 clone 再释放——不跨 await 点，await_holding_lock 红线）；
/// 同会话重复 register 以最新覆盖（"most recently started one receives the message"
/// 同款语义）。
#[derive(Default)]
pub struct SteerRegistry {
    active: Mutex<HashMap<String, Arc<Runner>>>,
}

impl SteerRegistry {
    /// 空注册簿。
    pub fn new() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
        }
    }

    /// 注册会话活跃 Runner（覆盖同会话旧条目）。
    pub fn register(&self, session_id: impl Into<String>, runner: Arc<Runner>) {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.into(), runner);
    }

    /// 注销会话活跃 Runner（流终 RAII Drop 调用点）。
    pub fn deregister(&self, session_id: &str) {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
    }

    /// 经注册的 Runner 注入 `message`：identity 按 (app, user, session) 构造——app/user
    /// 由调用方从 launch.parent 取（registry 只认会话键）。
    ///
    /// - Ok(receipt) → 等 outcome：Delivered → [`SteerAttempt::Delivered`]；
    ///   Returned（轮先结束消息退回）→ [`SteerAttempt::NoActiveRun`]（host 转 Queued
    ///   臂，消息不丢）；
    /// - Err(`STEER_NO_ACTIVE_RUN_CODE`) → NoActiveRun（注册簿与 runner 内部状态的
    ///   微小竞态——活跃 run 刚结束）；
    /// - 其余 Err → [`SteerAttempt::Rejected`]。
    pub async fn steer(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: &str,
        message: &str,
    ) -> SteerAttempt {
        // 守卫即刻释放：clone Arc 后不再持锁（不跨 await）
        let runner = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        let Some(runner) = runner else {
            return SteerAttempt::NoActiveRun;
        };
        let identity = match (
            AppName::new(app_name),
            UserId::new(user_id),
            SessionId::new(session_id),
        ) {
            (Ok(app), Ok(user), Ok(session)) => AdkIdentity::new(app, user, session),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                return SteerAttempt::Rejected(format!("steer identity 非法：{e}"));
            }
        };
        match runner
            .steer(
                &identity,
                Content::new("user").with_text(message.to_string()),
            )
            .await
        {
            Ok(receipt) => {
                let steer_id = receipt.steer_id().to_string();
                match receipt.outcome().await {
                    Ok(SteerOutcome::Delivered { .. }) => SteerAttempt::Delivered { steer_id },
                    // 轮先结束消息退回：按"作为下一 run 排队"语义归 NoActiveRun
                    Ok(SteerOutcome::Returned(_)) => SteerAttempt::NoActiveRun,
                    Err(error) => SteerAttempt::Rejected(error.message),
                }
            }
            Err(error) if error.code == STEER_NO_ACTIVE_RUN_CODE => SteerAttempt::NoActiveRun,
            Err(error) => SteerAttempt::Rejected(error.message),
        }
    }
}

// ---------------------------------------------------------------------------
// SubagentEventSink：wire 三变体旁路推送的消费口（Task 4/5 接线，本任务定义 + 假实现）
// ---------------------------------------------------------------------------

/// 子代理生命周期事件旁路 sink（fire-and-forget——失败不中断 host 编排）。
/// 事件频道 = 父会话（record.parent.session_id），Task 5 BusSubagentSink 实现落 wire。
pub trait SubagentEventSink: Send + Sync {
    /// start enqueue 后（返回前）发出。
    fn on_started(&self, record: &SubagentRecord);
    /// 子 run 从队列取出开始执行（goal worker claim——run state Queued→Running
    /// store 转换点）发出：排队卡跳"运行中"的转换事件（running 状态链）。
    /// 协议 v6 `subagent_running` 变体；恢复轮（租约/审批）重复发出同为合法
    /// 转换（快照幂等 upsert）。
    fn on_running(&self, record: &SubagentRecord);
    /// 子 run 停靠审批（Task 3 装饰器 on_approval_held 后置臂）。
    fn on_waiting(&self, record: &SubagentRecord);
    /// 子 run 终态（Task 3 装饰器 on_finished 后置臂）。
    fn on_finished(&self, record: &SubagentRecord);
}

// ---------------------------------------------------------------------------
// PlatformSubagentHost
// ---------------------------------------------------------------------------

/// adk `SubagentHost` 五方法平台实现：launches 登记存储（身份面）+ DurableRunStore
/// （子 run 本体，共享 goal worker 队列）+ SessionService（子会话 get-or-create）+
/// TranscriptStore（fork 复制臂——父会话前缀物理复制）+ Steered 桥 + 事件旁路 sink +
/// blocking 等待臂（item 338：attended 父轮 start_subagent await 子 run 终态）+
/// notice 抑制登记簿（D-8，与 SubagentOutcomeSink 共享）。
pub struct PlatformSubagentHost {
    runs: Arc<dyn DurableRunStore>,
    transcript: Arc<TranscriptStore>,
    sessions: Arc<dyn SessionService>,
    launches: Arc<LaunchStore>,
    cfg: SubagentSection,
    steerer: Arc<dyn SessionSteerer>,
    sink: Arc<dyn SubagentEventSink>,
    /// blocking 等待策略（D-1/D-3/D-5 + run_timeout 联动参数，装配单点构造）。
    blocking: BlockingConfig,
    /// notice 抑制登记簿（D-8）：blocking 交付后抑制该 run 的 notice 投递。
    block_waits: Arc<BlockWaitRegistry>,
}

impl PlatformSubagentHost {
    /// 全参装配（assemble_subagent 的构造面）。`transcript` 为 fork 复制臂专用
    /// 实例（TranscriptStore 不可 Clone——装配处独立构造，与 sessions 内部实例
    /// 分离）。`blocking`/`block_waits` 为 item 338 blocking 派发臂参数。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runs: Arc<dyn DurableRunStore>,
        transcript: Arc<TranscriptStore>,
        sessions: Arc<dyn SessionService>,
        launches: Arc<LaunchStore>,
        cfg: SubagentSection,
        steerer: Arc<dyn SessionSteerer>,
        sink: Arc<dyn SubagentEventSink>,
        blocking: BlockingConfig,
        block_waits: Arc<BlockWaitRegistry>,
    ) -> Self {
        Self {
            runs,
            transcript,
            sessions,
            launches,
            cfg,
            steerer,
            sink,
            blocking,
            block_waits,
        }
    }

    /// launch 的 runs 派生（Option——runs 空返回 None，残条不可见面）。
    async fn derive(&self, launch: &SubagentLaunch) -> adk_core::Result<Option<SubagentRecord>> {
        let runs = self
            .runs
            .list(RunFilter::default().session_id(launch.session_id()))
            .await?;
        Ok(SubagentRecord::from_runs(launch, &runs))
    }

    /// scope 寻址（send/cancel 共用）：行归属四键校验 + runs 非空，任一不满足即
    /// `subagent.not_found`（trait 契约：跨 scope id 一律 not_found）。
    async fn locate(
        &self,
        scope: &SubagentScope,
        id: &str,
    ) -> adk_core::Result<(SubagentLaunch, Vec<RunRecord>)> {
        let row = self.launches.get(id).await.map_err(store_adk)?;
        let Some(row) = row else {
            return Err(subagent_not_found(id));
        };
        if !row_in_scope(&row, scope, scope_tenant(scope)) {
            return Err(subagent_not_found(id));
        }
        let launch = row_to_launch(&row).map_err(store_adk)?;
        let runs = self
            .runs
            .list(RunFilter::default().session_id(launch.session_id()))
            .await?;
        // enqueue 前崩溃残条（登记在、runs 空）——不可寻址，sweeper 清理对象
        if runs.is_empty() {
            return Err(subagent_not_found(id));
        }
        Ok((launch, runs))
    }

    /// 子会话 get-or-create（goal lifecycle ensure_session 同款：create +
    /// `session.already_exists` 容忍——子会话冲突读回即既有会话）。子会话归入父会话
    /// 的团队：launch 登记晚于建会话，session-store 无法按登记反查，团队经初始
    /// state 的保留键传递；父会话行不存在（无持久父会话的形态）则不携带，由
    /// session-store 按属主团队兜底。
    async fn ensure_session(
        &self,
        parent: &SubagentParent,
        session_id: &str,
    ) -> adk_core::Result<()> {
        let mut state = HashMap::new();
        // QA-DEF-P2-13①（owner 裁定终版：子代理永远用**父会话当前**的供应商）：
        // spawn 双写——
        // ① PARENT_SESSION_STATE_KEY = 父业务会话 UUID（**绑定事实源**）：解析链
        //    执行时按此指针实时读父现 settings.providerId——新派/队列老条目/复用
        //    重跑三条路径全部归到父现绑定，不存在「旧绑定残留」类 bug；
        // ② PROVIDER_STATE_KEY = 父绑定快照：仅填子会话 provider_id 列（NOT NULL
        //    语义）与 legacy 兜底，**不作绑定事实源**（db_source 解析顺序见
        //    db_source.rs 读取注释）；父绑定悬空 → 快照同悬空（列值合法，运行期
        //    解析链显式报错点名重选——显式失败哲学一致）。spawn 路径不再落
        //    first_team_provider 盲选（父列恒 NOT NULL 恒有值）。
        if let (Ok(tenant), Ok(parent_uuid)) = (
            Uuid::parse_str(&parent.app_name),
            Uuid::parse_str(&parent.session_id),
        ) {
            state.insert(
                session::PARENT_SESSION_STATE_KEY.to_string(),
                json!(parent_uuid.to_string()),
            );
            if let Some(provider_id) = self
                .launches
                .session_provider(tenant, parent_uuid)
                .await
                .map_err(store_adk)?
            {
                state.insert(
                    session::PROVIDER_STATE_KEY.to_string(),
                    json!(provider_id.to_string()),
                );
            }
        }
        if let (Ok(tenant), Ok(parent_session)) = (
            Uuid::parse_str(&parent.app_name),
            Uuid::parse_str(&parent.session_id),
        ) && let Some(team) = self
            .launches
            .session_team(tenant, parent_session)
            .await
            .map_err(store_adk)?
        {
            state.insert(session::TEAM_STATE_KEY.to_string(), json!(team));
        }
        match self
            .sessions
            .create(CreateRequest {
                app_name: parent.app_name.clone(),
                user_id: parent.user_id.clone(),
                session_id: Some(session_id.to_string()),
                state,
            })
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.code == "session.already_exists" => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// 每父会话活跃子代理计数（from_runs 派生非终态——含 Queued/Running/Waiting 全部
    /// 在途形态；残条 runs 空不计）。
    async fn active_count(&self, parent_session: Uuid) -> adk_core::Result<u32> {
        let rows = self
            .launches
            .list_by_parent(parent_session)
            .await
            .map_err(store_adk)?;
        let mut count = 0u32;
        for row in &rows {
            let launch = row_to_launch(row).map_err(store_adk)?;
            if let Some(record) = self.derive(&launch).await?
                && !record.status.is_terminal()
            {
                count += 1;
            }
        }
        Ok(count)
    }

    /// 首轮 `NewRun`：input = {text: task, subagent: launch serde, runLimits?}；
    /// runLimits = budget slice（unlimited 省略）+ allowedTools 天花板（None 省略）；
    /// 并发键 `subagent:{id}` + OnConflict::Enqueue；幂等键 `subagent-start:{start_key}`；
    /// principal = 父 acting 的 child_acting 委派链（无 acting 不设）。
    fn first_run_new_run(
        &self,
        launch: &SubagentLaunch,
        task: &str,
        slice: RunBudget,
        allowed_tools: Option<Vec<String>>,
    ) -> adk_core::Result<NewRun> {
        let launch_value = serde_json::to_value(launch).map_err(|e| {
            AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::Internal,
                "internal_error",
                format!("launch 序列化失败：{e}"),
            )
        })?;
        let mut input = json!({ "text": task, "subagent": launch_value });
        let mut limits = RunLimits::new();
        if !slice.is_unlimited() {
            limits = limits.with_budget(slice);
        }
        if let Some(tools) = allowed_tools {
            limits = limits.with_allowed_tools(tools);
        }
        if limits != RunLimits::default() {
            let limits_value = serde_json::to_value(&limits).map_err(|e| {
                AdkError::new(
                    ErrorComponent::Agent,
                    ErrorCategory::Internal,
                    "internal_error",
                    format!("runLimits 序列化失败：{e}"),
                )
            })?;
            input["runLimits"] = limits_value;
        }
        let mut run = NewRun::new(
            self.cfg.queue.clone(),
            launch.parent.app_name.clone(),
            launch.parent.user_id.clone(),
            launch.target.clone(),
            input,
        )
        .with_session_id(launch.session_id())
        .with_concurrency_key(launch.concurrency_key(), OnConflict::Enqueue)
        .with_max_attempts(3);
        if launch.parent.acting.is_some() {
            run = run.with_principal(launch.parent.child_acting(&launch.target));
        }
        if let Some(key) = &launch.start_key {
            run = run.with_idempotency_key(format!("subagent-start:{key}"));
        }
        Ok(run)
    }

    /// follow-up run（Queued 臂）：input 同首轮形态、text = message、runLimits 与首轮
    /// 同量（budget slice + 工具天花板延续）；**无幂等键**（模型重复调用是行为非重放，
    /// deviations ⑤）；并发键保证前轮结束才执行。
    async fn enqueue_follow_up(
        &self,
        launch: &SubagentLaunch,
        runs: &[RunRecord],
        message: &str,
    ) -> adk_core::Result<FollowUp> {
        let first = runs.first().ok_or_else(|| subagent_not_found(&launch.id))?;
        let limits = RunLimits::of_input(&first.input)
            .ok()
            .flatten()
            .unwrap_or_default();
        let launch_value = serde_json::to_value(launch).map_err(|e| {
            AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::Internal,
                "internal_error",
                format!("launch 序列化失败：{e}"),
            )
        })?;
        let mut input = json!({ "text": message, "subagent": launch_value });
        if limits != RunLimits::default() {
            let limits_value = serde_json::to_value(&limits).map_err(|e| {
                AdkError::new(
                    ErrorComponent::Agent,
                    ErrorCategory::Internal,
                    "internal_error",
                    format!("runLimits 序列化失败：{e}"),
                )
            })?;
            input["runLimits"] = limits_value;
        }
        let mut run = NewRun::new(
            self.cfg.queue.clone(),
            launch.parent.app_name.clone(),
            launch.parent.user_id.clone(),
            launch.target.clone(),
            input,
        )
        .with_session_id(launch.session_id())
        .with_concurrency_key(launch.concurrency_key(), OnConflict::Enqueue)
        .with_max_attempts(3);
        if launch.parent.acting.is_some() {
            run = run.with_principal(launch.parent.child_acting(&launch.target));
        }
        match self.runs.enqueue(run).await? {
            adk_core::Enqueued::Created(record) | adk_core::Enqueued::Existing(record) => {
                Ok(FollowUp::Queued {
                    run_id: record.run_id,
                })
            }
            adk_core::Enqueued::Rejected { blocking_run_id } => Err(AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::Conflict,
                "internal_error",
                format!(
                    "子代理 {} 的 follow-up 被并发策略拒绝（占用 run {blocking_run_id}）",
                    launch.id
                ),
            )),
        }
    }

    /// blocking 等待尾段（item 338，D-1 恒 blocking + D-2/D-3/D-4/D-5 降级面）：
    /// start 三条返回路径（幂等预检短路 / insert 冲突兜底 / 正常路径）共用——
    /// **重放路径同样重新等待**（start_key 幂等收敛不重复派发、不丢等待）。
    ///
    /// 判别：父会话当前非终态 run 的 queue == `attended_queue` 才 blocking；
    /// 无人值守（goal/scheduler 共享队列）或判别失败（无非终态 run——含 runs
    /// store 异常的安全向）→ 原样返回 `pre_record`（现状异步语义，零回归）。
    ///
    /// 等待：`wait_child_terminal` 四出口；交付出口滞留抑制登记条目（D-8——
    /// worker on_finished 臂的 notice 投递对此 run 静默），三个降级出口即时
    /// 释放（此后真完成时 notice 正常补报），并把「转后台」说明写进回执
    /// `error` 位（record_json 既有字段，wire 零改动；SubagentRecord
    /// non_exhaustive 仅限构造，字段赋值合法）。子任务在全部出口都不取消（D-4）。
    async fn blocking_tail(
        &self,
        parent: &SubagentParent,
        launch: &SubagentLaunch,
        pre_record: SubagentRecord,
    ) -> adk_core::Result<SubagentRecord> {
        let Some(parent_run) =
            blocking::active_parent_run(self.runs.as_ref(), &parent.session_id).await
        else {
            return Ok(pre_record);
        };
        if parent_run.queue != self.blocking.attended_queue {
            tracing::debug!(
                subagent = %launch.id,
                queue = %parent_run.queue,
                "无人值守父轮（非 attended 队列），start_subagent 保持异步派发（D-5）"
            );
            return Ok(pre_record);
        }
        let child_run_id = pre_record.run_id.clone();
        self.block_waits.begin(child_run_id.clone());
        let deadline =
            blocking::wait_deadline(&self.blocking, Some(&parent_run), chrono::Utc::now());
        tracing::info!(
            subagent = %launch.id,
            child_run = %child_run_id,
            deadline_ms = deadline.as_millis() as u64,
            "blocking 等待子 run 终态（Zed 同款 spawn 语义）"
        );
        let (outcome, runs) = blocking::wait_child_terminal(
            &self.runs,
            launch.session_id().as_str(),
            Some(&parent_run.run_id),
            deadline,
            self.blocking.poll_interval,
        )
        .await;
        // 降级出口的「转后台」说明：写回执 error 位（模型可读；wire 零改动）
        let degraded_note = match outcome {
            WaitOutcome::Delivered => {
                // D-8：交付滞留登记条目（不 release）——该 run 的 notice 投递静默
                let status = SubagentRecord::from_runs(launch, &runs)
                    .map(|r| r.status.as_str().to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                tracing::info!(
                    subagent = %launch.id,
                    child_run = %child_run_id,
                    status = %status,
                    "blocking 交付：子 run 终态随回执返回父模型（notice 抑制登记滞留）"
                );
                None
            }
            WaitOutcome::Timeout => {
                self.block_waits.release(&child_run_id);
                Some(format!(
                    "sub-agent '{}' is still running in the background after a {}s blocking \
                     wait; it was NOT cancelled — its result will be reported to this \
                     conversation when it finishes, and you can check progress with \
                     subagent_status.",
                    launch.id,
                    deadline.as_secs()
                ))
            }
            WaitOutcome::ChildHeldForApproval => {
                self.block_waits.release(&child_run_id);
                Some(format!(
                    "sub-agent '{}' is paused waiting for human approval; it moved to the \
                     background — handle the approval in its session (the parent session \
                     shows it in the sub-agent activity pill) and its result will be \
                     reported here when it finishes.",
                    launch.id
                ))
            }
            WaitOutcome::ParentCancelled => {
                self.block_waits.release(&child_run_id);
                Some(format!(
                    "this turn was cancelled while waiting for sub-agent '{}'; the \
                     sub-agent keeps running in the background and can be stopped with \
                     cancel_subagent.",
                    launch.id
                ))
            }
        };
        let mut record = SubagentRecord::from_runs(launch, &runs).unwrap_or(pre_record);
        if let Some(note) = degraded_note {
            record.error = Some(note);
        }
        Ok(record)
    }
}

/// `SubagentHost` 五方法实现（targets() 不覆盖——V1 单默认 target root，trait 默认
/// 空 vec 使 SubagentTools 的工具 description 走无 targets 分支，deviations ⑥）。
#[async_trait]
impl SubagentHost for PlatformSubagentHost {
    /// 启动子代理：校验 → 幂等预检 → carve → 子会话 → fork 复制臂 → 登记幂等
    /// → 首轮 enqueue → on_started → blocking 等待臂（attended 父轮 await 子 run
    /// 终态再返回——终答随回执进父上下文；超时/停靠审批/父轮取消三出口降级转
    /// 后台不取消子任务；无人值守轮保持异步，D-1..D-5）。
    ///
    /// # Errors
    /// `subagent.refused`（depth/target/活跃上限/并发拒绝/fork 大小超限）、预算
    /// ResourceExhausted（carve 透传）、`invalid_argument`（scope 事实源非 UUID——
    /// 平台口径 parent 三元组须为业务库 UUID 串）、store 错误。
    async fn start(&self, start: SubagentStart) -> adk_core::Result<SubagentRecord> {
        let parent = start.parent;
        let request = start.request;
        // —— 校验段（fork 与 fresh 共走全部治理零豁免；全部 subagent.refused 码面）——
        // depth：父会话本身是子会话（subagent- 前缀）→ 嵌套请求（V1 默认 max_depth=1
        // 直接拒绝多级树；顶层父 depth=1 恒允许）
        let depth: u32 = if parent.session_id.starts_with("subagent-") {
            2
        } else {
            1
        };
        if depth > self.cfg.max_depth {
            return Err(subagent_refused(format!(
                "nested sub-agents beyond depth {} are refused (asked depth {depth})",
                self.cfg.max_depth
            )));
        }
        // target：V1 单默认 root——非 None 且 != "root" 一律拒（deviations ⑥）。
        // QA-DEF-P2-12（owner 实测 glm-5.3-flash 把 mode 值 "fresh" 填进 agent）：
        // 拒绝文案点名字段混淆 + 双出路（填 root/留空 或 mode 字段），模型一步自纠
        if let Some(target) = &request.target
            && target != "root"
        {
            return Err(subagent_refused(format!(
                "unknown target '{target}': the `agent` field only accepts 'root' or being omitted (default agent); \
                 if you meant the start mode, put \"fresh\" (new session) or \"fork\" (copy parent context) \
                 in the `mode` field instead — start_subagent 参数归位指引"
            )));
        }
        // scope 事实源：parent.session_id 须为业务库会话 UUID（launches 表查询键）
        let parent_session = Uuid::parse_str(&parent.session_id).map_err(|_| {
            AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::InvalidInput,
                "invalid_argument",
                format!(
                    "parent.session_id '{}' 非业务会话 UUID（平台 scope 事实源口径）",
                    parent.session_id
                ),
            )
        })?;
        let tenant = Uuid::parse_str(&parent.app_name).map_err(|_| {
            AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::InvalidInput,
                "invalid_argument",
                format!(
                    "parent.app_name '{}' 非业务租户 UUID（平台 identity_of 口径）",
                    parent.app_name
                ),
            )
        })?;
        // —— start_key 幂等预检（重放路径短路）：crash replay 的串行重试在一切
        // 副作用（carve / 子会话 ensure_session / 登记 / enqueue）之前回读既有
        // 登记派生返回。若无此预检，重放会走到下方 insert 冲突才检出——途中已
        // (a) 重复扣父预算（tracker 在场时每次重试吞一份 slice）(b) 用新
        // Uuid::now_v7() 建永不被引用的孤儿子会话行。derive None（首次尚未
        // enqueue 的残条）→ not_found，与 insert 冲突兜底路径同语义（sweeper
        // 清理残条释放幂等键）。并发同 key 双发窗口由 insert UNIQUE 冲突兜底
        //（串行 crash replay 是主场景，双发时后到者仍会在 insert 前多 carve
        // 一份——病态场景留痕，见修复轮报告 deviations）。
        if let Some(key) = &start.idempotency_key {
            let existing = self.launches.by_start_key(key).await.map_err(store_adk)?;
            if let Some(row) = existing {
                let launch = row_to_launch(&row).map_err(store_adk)?;
                // 幂等短路 + blocking 重入（item 338：重放不丢等待——子任务未
                // 终态时重新进入等待；终态则即时交付）
                let pre = self
                    .derive(&launch)
                    .await?
                    .ok_or_else(|| subagent_not_found(&row.id))?;
                return self.blocking_tail(&parent, &launch, pre).await;
            }
        }
        // 每父会话活跃上限（登记序遍历派生，非终态计数）
        let active = self.active_count(parent_session).await?;
        if active >= self.cfg.max_running {
            return Err(subagent_refused(format!(
                "session already runs {active} sub-agents (limit {})",
                self.cfg.max_running
            )));
        }
        // —— carve 段：tracker Some → carve 透传 BudgetExceeded（ResourceExhausted）；
        // None → ask or unlimited ——
        let mut ask = request.budget.clone().unwrap_or_default();
        // 无定价模型兜底（真机 01a25504 实证）：模型按 start_subagent schema 可传
        // maxCostUsd——carve 后子预算带 cost cap，而框架 PricingCatalog（编译期内置
        // standard 表）无 glm/zhipu 条目 → cost unknown + cap 硬拒
        // （agent.resource_exhausted，子代理 spawn 即败、模型 v2 自愈但用户不可懂）。
        // 本部署主力模型 glm-5.3-flash 免费开放——成本上限语义无实际损失，剥
        // max_cost + 开 unpriced（调用数/工具数/token 上限全部保留，预算仍有约束）；
        // PricingCatalog 外部注入面若后续可用，此兜底可改为补价。登记：行为取舍。
        if ask.max_cost_micro_usd.is_some() {
            ask.max_cost_micro_usd = None;
            ask.allow_unpriced_models = true;
        }
        let slice = match &start.tracker {
            Some(tracker) => tracker.carve(&ask).map_err(AdkError::from)?,
            None => ask,
        };
        // —— 子会话 get-or-create（subagent-{id}）——
        let child = Uuid::now_v7();
        let id = child.to_string();
        let session_id = format!("subagent-{id}");
        self.ensure_session(&parent, &session_id).await?;
        // —— launch 构造（non_exhaustive：serde 通道注入 depth/notify_parent/start_key）
        // + 登记幂等 ——
        let name = request.name.clone().unwrap_or_else(|| id.clone());
        let target = request.target.clone().unwrap_or_else(|| "root".to_string());
        let base = SubagentLaunch::new(
            id.clone(),
            name,
            target.clone(),
            parent.clone(),
            request.task.clone(),
        );
        let launch = with_launch_fields(
            &base,
            request.mode,
            depth,
            request.notify_parent,
            start.idempotency_key.clone(),
        )?;
        // —— fork 复制臂（mode=Fork）：父会话前缀物理复制到子会话——位置在
        // ensure_session 之后（append 需子会话行存在）、launch 登记之前：失败
        // （含大小超限 refused）全链中止，此刻零登记零 enqueue——幂等键未消耗
        // 重放安全；残会话行无害（计划 deviations ④：零可见零寻址，purge 随父）。
        // 复制点游标经 ForkCopyStats.src_ordinal 回传登记 `fork_src_ordinal`。
        // 父会话空/全剪光 → Ok 零统计——fork 空会话合法，子代理只见 task。
        let mut row = launch_to_row(&launch, tenant).map_err(store_adk)?;
        if request.mode == SubagentMode::Fork {
            let stats = copy_parent_prefix(
                &self.transcript,
                parent_session,
                child,
                (self.cfg.fork_max_events, self.cfg.fork_max_text_bytes),
            )
            .await?;
            row.fork_src_ordinal = Some(stats.src_ordinal);
        }
        let stored_id = self.launches.insert(&row).await.map_err(store_adk)?;
        if stored_id != launch.id {
            // start_key 冲突：crash replay——返回既有登记派生记录（不重复 enqueue、
            // 不重复 on_started）；blocking 重入同幂等预检臂（不丢等待）
            let existing = self.launches.get(&stored_id).await.map_err(store_adk)?;
            let existing = existing.ok_or_else(|| subagent_not_found(&stored_id))?;
            let existing_launch = row_to_launch(&existing).map_err(store_adk)?;
            let pre = self
                .derive(&existing_launch)
                .await?
                .ok_or_else(|| subagent_not_found(&stored_id))?;
            return self.blocking_tail(&parent, &existing_launch, pre).await;
        }
        // —— 首轮 enqueue ——
        let run = self.first_run_new_run(&launch, &request.task, slice, start.allowed_tools)?;
        match self.runs.enqueue(run).await? {
            adk_core::Enqueued::Created(_) | adk_core::Enqueued::Existing(_) => {}
            adk_core::Enqueued::Rejected { blocking_run_id } => {
                return Err(AdkError::new(
                    ErrorComponent::Agent,
                    ErrorCategory::Conflict,
                    SUBAGENT_REFUSED_CODE,
                    format!("子代理 {id} 首轮被并发策略拒绝（占用 run {blocking_run_id}）"),
                ));
            }
        }
        // —— 派生 + on_started（enqueue 后返回前）——
        let record = self
            .derive(&launch)
            .await?
            .ok_or_else(|| subagent_not_found(&id))?;
        self.sink.on_started(&record);
        // —— blocking 等待臂（item 338）：attended 父轮 await 子 run 终态再返回
        // （终答随回执进父上下文，父 run 完成时点=交付时点）；降级/无人值守出口
        // 见 blocking_tail ——
        self.blocking_tail(&parent, &launch, record).await
    }

    /// 子代理 `id`，或 `None`（含跨 scope——trait 契约 None 语义）。
    ///
    /// # Errors
    /// store 错误。
    async fn get(
        &self,
        scope: &SubagentScope,
        id: &str,
    ) -> adk_core::Result<Option<SubagentRecord>> {
        let Some(row) = self.launches.get(id).await.map_err(store_adk)? else {
            return Ok(None);
        };
        if !row_in_scope(&row, scope, scope_tenant(scope)) {
            return Ok(None);
        }
        let launch = row_to_launch(&row).map_err(store_adk)?;
        self.derive(&launch).await
    }

    /// scope 内全部子代理，登记序（created_at 升序——trait "oldest first" 语义）。
    ///
    /// # Errors
    /// store 错误。
    async fn list(&self, scope: &SubagentScope) -> adk_core::Result<Vec<SubagentRecord>> {
        let parent_session = Uuid::parse_str(&scope.session_id).map_err(|_| {
            AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::InvalidInput,
                "invalid_argument",
                format!("scope.session_id '{}' 非业务会话 UUID", scope.session_id),
            )
        })?;
        let rows = self
            .launches
            .list_by_parent(parent_session)
            .await
            .map_err(store_adk)?;
        let mut out = Vec::new();
        let tenant = scope_tenant(scope);
        for row in &rows {
            if !row_in_scope(row, scope, tenant) {
                continue;
            }
            let launch = row_to_launch(row).map_err(store_adk)?;
            if let Some(record) = self.derive(&launch).await? {
                out.push(record);
            }
        }
        Ok(out)
    }

    /// 发送消息：活跃轮 Steered 注入 / 否则 Queued follow-up（模块头注二分图）。
    ///
    /// # Errors
    /// `subagent.not_found`（含跨 scope 与残条）、`subagent.finished`（cancelled 拒续）、
    /// store 错误。
    async fn send(
        &self,
        scope: &SubagentScope,
        id: &str,
        message: &str,
    ) -> adk_core::Result<FollowUp> {
        let (launch, runs) = self.locate(scope, id).await?;
        let latest = runs.last().ok_or_else(|| subagent_not_found(id))?;
        // cancelled 拒续（锁定源码 send 文档：finished 的错误面单列 cancelled——
        // completed/failed 允许续会话）
        if latest.state == RunState::Cancelled {
            return Err(AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::Conflict,
                SUBAGENT_FINISHED_CODE,
                format!("sub-agent '{id}' was cancelled and takes no more messages"),
            ));
        }
        match self
            .steerer
            .steer_if_active(
                &launch.parent.app_name,
                &launch.parent.user_id,
                &launch.session_id(),
                message,
            )
            .await
        {
            SteerAttempt::Delivered { steer_id } => Ok(FollowUp::Steered {
                steer_id,
                // run_id 取 locate 时点的 latest——错位窗口留痕：旧轮 Running 且新
                // follow-up 已排队的间隙中 latest 可能指向排队新 run 而非实际注入
                // 的活跃旧轮；事件回放的稳定键是 steer_id（框架 SteeringMarker），
                // run_id 仅最佳努力指向，不作为回放依据。
                run_id: latest.run_id.clone(),
            }),
            // NoActiveRun / Rejected 统一 Queued 兜底（deviations ⑦）；Rejected 警告留痕
            other => {
                if let SteerAttempt::Rejected(reason) = &other {
                    tracing::warn!(
                        subagent = id,
                        reason = reason.as_str(),
                        "steering 未命中，follow-up 转排队兜底"
                    );
                }
                self.enqueue_follow_up(&launch, &runs, message).await
            }
        }
    }

    /// 取消：子会话全部未完结 runs 逐个 request_cancel（queued/waiting store 侧直接
    /// 终态、running 打标由 worker 下一 checkpoint 收尾——DurableRunStore 既有语义）；
    /// 重查派生返回。
    ///
    /// # Errors
    /// `subagent.not_found`（含跨 scope 与残条）、store 错误。
    async fn cancel(&self, scope: &SubagentScope, id: &str) -> adk_core::Result<SubagentRecord> {
        let (launch, runs) = self.locate(scope, id).await?;
        for run in &runs {
            if matches!(
                run.state,
                RunState::Queued | RunState::Running | RunState::Waiting
            ) {
                self.runs.request_cancel(&run.run_id).await?;
            }
        }
        let fresh = self
            .runs
            .list(RunFilter::default().session_id(launch.session_id()))
            .await?;
        SubagentRecord::from_runs(&launch, &fresh).ok_or_else(|| subagent_not_found(id))
    }
}

// ---------------------------------------------------------------------------
// 辅助
// ---------------------------------------------------------------------------

/// serde 通道注入 launch 非 builder 字段（`SubagentLaunch` non_exhaustive——mode/
/// depth/notifyParent/startKey 经 JSON 重组，字段名 camelCase 与锁定源码 serde
/// 形态一致）。mode 随 request 落 launch（登记行 mode 列 + wire 快照透出源）。
fn with_launch_fields(
    base: &SubagentLaunch,
    mode: SubagentMode,
    depth: u32,
    notify_parent: bool,
    start_key: Option<String>,
) -> adk_core::Result<SubagentLaunch> {
    let mut value = serde_json::to_value(base).map_err(|e| {
        AdkError::new(
            ErrorComponent::Agent,
            ErrorCategory::Internal,
            "internal_error",
            format!("launch 序列化失败：{e}"),
        )
    })?;
    value["mode"] = json!(mode.as_str());
    value["depth"] = json!(depth);
    value["notifyParent"] = json!(notify_parent);
    if let Some(key) = start_key {
        value["startKey"] = json!(key);
    }
    serde_json::from_value(value).map_err(|e| {
        AdkError::new(
            ErrorComponent::Agent,
            ErrorCategory::Internal,
            "internal_error",
            format!("launch 字段注入失败：{e}"),
        )
    })
}

/// scope 租户 UUID 预解析（identity_of 口径；None = scope.app_name 非 UUID 串——
/// 全部行均不命中）。get/locate 单行调用就地取用；list 在循环外解析一次传入，
/// 避免逐行重复 parse。
fn scope_tenant(scope: &SubagentScope) -> Option<Uuid> {
    Uuid::parse_str(&scope.app_name).ok()
}

/// launches 行归属四键校验（模块头注"分域语义"表）：tenant + parent session +
/// 行内 parent 明细 app/user 三元组比对 scope。`tenant` 为 [`scope_tenant`]
/// 预解析结果。
fn row_in_scope(row: &LaunchRow, scope: &SubagentScope, tenant: Option<Uuid>) -> bool {
    row.parent.app_name == scope.app_name
        && row.parent.user_id == scope.user_id
        && row.parent_session_id.to_string() == scope.session_id
        && tenant.is_some_and(|tenant| tenant == row.tenant_id)
}

/// LaunchStore（util AppError 出口）→ adk 错误收敛：Invalid → InvalidInput，
/// 其余 → Internal。subagent 域协议码面只透 refused/not_found/finished 三码
/// （Global Constraints：adk 错误经 upstream 同款映射收敛）。
///
/// 错误链保全律：message 保持 `to_string()`（Database/Internal 类 Display 脱敏，
/// 用户面不变），完整错误经 `with_source` 挂 source 链——`err.source()` 下钻或
/// `{:?}` Debug 形态（日志/内部排障）可读出 PoolTimedOut/SQLITE_BUSY 等真实细节
/// （与 session-store `app_err` 同款口径，池批先例）。
pub(crate) fn store_adk(error: AppError) -> AdkError {
    let (category, code) = match &error {
        AppError::Invalid(_) => (ErrorCategory::InvalidInput, "invalid_argument"),
        _ => (ErrorCategory::Internal, "internal_error"),
    };
    let message = match &error {
        AppError::Invalid(msg) => msg.clone(),
        other => other.to_string(),
    };
    AdkError::new(ErrorComponent::Agent, category, code, message).with_source(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// row_in_scope 四键：同 scope 命中；任一键不同即不命中（tenant/session/app/user）。
    #[test]
    fn row_in_scope_checks_all_four_keys() {
        let tenant = Uuid::now_v7();
        let session = Uuid::now_v7();
        let parent = SubagentParent::new(tenant.to_string(), "u-1", session.to_string(), "lead");
        let row = LaunchRow {
            id: "sa-1".into(),
            tenant_id: tenant,
            parent_session_id: session,
            name: "n".into(),
            target: "root".into(),
            parent,
            mode: SubagentMode::Fresh,
            depth: 1,
            notify_parent: true,
            task: "t".into(),
            start_key: None,
            created_at: chrono::Utc::now(),
            fork_src_ordinal: None,
        };
        let scope = SubagentScope::new(tenant.to_string(), "u-1", session.to_string());
        assert!(row_in_scope(&row, &scope, scope_tenant(&scope)));
        // 跨 tenant 的 scope（app 非 UUID 串 / 不同 UUID）
        assert!(!row_in_scope(
            &row,
            &SubagentScope::new("app", "u-1", session.to_string()),
            Some(tenant)
        ));
        let other_tenant_scope =
            SubagentScope::new(Uuid::now_v7().to_string(), "u-1", session.to_string());
        assert!(!row_in_scope(
            &row,
            &other_tenant_scope,
            scope_tenant(&other_tenant_scope)
        ));
        // 跨 user / 跨 session
        assert!(!row_in_scope(
            &row,
            &SubagentScope::new(tenant.to_string(), "u-2", session.to_string()),
            Some(tenant)
        ));
        let other_session_scope =
            SubagentScope::new(tenant.to_string(), "u-1", Uuid::now_v7().to_string());
        assert!(!row_in_scope(&row, &other_session_scope, Some(tenant)));
    }

    /// with_launch_fields：mode/depth/notifyParent/startKey 注入后 serde 往返保真。
    #[test]
    fn launch_field_injection_roundtrip() {
        let parent = SubagentParent::new("app", "u", "s", "lead");
        let base = SubagentLaunch::new("sa-x", "n", "root", parent, "task");
        let launch = with_launch_fields(&base, SubagentMode::Fork, 2, false, Some("key-1".into()))
            .unwrap_or_else(|e| {
                panic!("注入失败：{} {}", e.code, e.message);
            });
        assert_eq!(launch.mode, SubagentMode::Fork, "mode 随注入落 launch");
        assert_eq!(launch.depth, 2);
        assert!(!launch.notify_parent);
        assert_eq!(launch.start_key.as_deref(), Some("key-1"));
        // base 不受影响（注入产新值）
        assert_eq!(base.mode, SubagentMode::Fresh);
        assert_eq!(base.depth, 1);
        assert!(base.notify_parent);
    }

    /// 错误链保全律守卫（防回归）：AppError::Database 的细节（如 "sqlite locked at X"）
    /// 经 store_adk 映射后——用户面（Display/message）保持脱敏不变，但可从 source 链
    /// 下钻取回完整细节。若回归为裸 `to_string()` 映射（Display 脱敏后细节蒸发），
    /// 此测试必须失败（真机排障"法医取证"的历史不允许重演）。
    #[test]
    fn store_adk_preserves_detail_in_source_chain() {
        use std::error::Error as _;
        let err = store_adk(AppError::Database(
            "sqlite locked at 03:42, PoolTimedOut".into(),
        ));
        // 用户面不变：Display 与 message 均为脱敏文案，不含内层细节
        assert_eq!(err.message, "数据库错误");
        assert_eq!(err.to_string(), "agent.internal: 数据库错误");
        // 细节可从错误链取回：source() 的 Debug 形态（AppError derive Debug）含原文
        let source = err
            .source()
            .map(|s| format!("{s:?}"))
            .unwrap_or_else(|| panic!("source 链缺失——映射断链回归"));
        assert!(
            source.contains("sqlite locked at 03:42, PoolTimedOut"),
            "source 链必须可读出内层细节，实际：{source}"
        );
        // Invalid 分支语义保持：message 原文透出（用户输入类 Display 本就不脱敏）
        let invalid = store_adk(AppError::Invalid("bad session key".into()));
        assert_eq!(invalid.message, "bad session key");
        assert_eq!(invalid.code, "invalid_argument");
    }
}
