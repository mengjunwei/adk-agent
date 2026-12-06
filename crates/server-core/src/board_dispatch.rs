//! board 实时通知三态分派器（board P4 B4-b §9.1，计划校准版 2026-12-06）。
//!
//! 投递方 post/append 落板 + enqueue_pending（board store 恒做）后，分派器按
//! 接收方 durable run 状态分派（判定源 = `adk_runs` list by concurrency_key）：
//! - **Running**：bus publish `BoardMessageArrived` 通知——接收 run 活跃，收尾/
//!   适当点 drain（enqueue 已落板，pump 不被打断）；不 wake。
//! - **Waiting（停靠轮）**：`ParkedRunWaker::wake_session_parked` 唤醒——审批
//!   decide 钩子同款原语（approval 域与 board 域共用，GoalLifecycle 委托实现）；
//!   pause 档 not_before=NULL 只能被 wake 唤醒，wait 档提前于自然到期。
//! - **空闲**：按 `auto_consume` 档分派——NotifyOnly 只推通知；Auto 应 enqueue
//!   board-consume 消费 run（身份绑定目标会话），**当前降级 NotifyOnly 行为**
//!   （consume run 需 worker target→runner 路由就绪，第二批接线，deviations
//!   登记）——publish 提示恒做，消费由用户发起下一 run 时 drain 兜底（§4 形态 1）。
//!
//! 分派是加速器不是事实源：任何失败仅 log，pending 表兜底恒在。
use std::sync::Arc;

use adk_core::{DurableRunStore, RunFilter, RunState};
use bus::EventBus;
use config::AutoConsumeMode;
use goal::GoalLifecycle;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;
use wire::SseEvent;

/// 停靠轮唤醒原语（接口反转：分派器不绑死 goal 类型，测试可注入假实现；
/// GoalLifecycle 委托实现见下方 impl——与审批 decide 钩子共用同一唤醒语义）。
#[async_trait::async_trait]
pub trait ParkedRunWaker: Send + Sync {
    /// 按会话并发键唤醒 Waiting 停靠轮，返回成功 wake 的轮数（无停靠轮 = 0）。
    async fn wake_session_parked(&self, session_id: &str) -> util::AppResult<usize>;
}

#[async_trait::async_trait]
impl ParkedRunWaker for GoalLifecycle {
    async fn wake_session_parked(&self, session_id: &str) -> util::AppResult<usize> {
        GoalLifecycle::wake_session_parked(self, session_id).await
    }
}

/// 一条待分派的板通知（board store 投递钩子逐目标构造）。
#[derive(Debug, Clone)]
pub struct BoardDispatchNotice {
    /// 接收方会话（分派判定与 bus 频道键）。
    pub target_session: Uuid,
    /// 发帖方会话（SSE 事件字段）。
    pub from_session: Uuid,
    /// 频道名（SSE 事件字段）。
    pub channel: String,
    /// 预览（board store 已 clip——SSE 不透原文）。
    pub preview: String,
    /// 唤醒环链路深度（§9.2：自动消费链路累加；订阅投递恒 0）。
    pub chain_depth: u8,
}

/// 分派结果（可观测性枚举——tracing/audit 消费）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchAction {
    /// bus 通知已发布（Running/NotifyOnly/降级路径）。
    Notified,
    /// 停靠轮已唤醒（wake 原语命中 ≥0 轮）。
    Woken,
    /// Auto 档 consume run 已入队（空闲 + 身份解析成功）。
    AutoConsumed,
    /// 唤醒环深度达 MAX_AUTO_WAKE_CHAIN，转纯落板等人工（§9.2）。
    ChainCapped,
}

/// board 三态分派器（server-core 装配层构造——全句柄在手：bus/runs/waker）。
pub struct BoardDispatcher {
    runs: Arc<dyn DurableRunStore>,
    bus: EventBus,
    waker: Arc<dyn ParkedRunWaker>,
    auto_consume: AutoConsumeMode,
    /// consume run 入队队列（互审契约：共享 "tasks"，goal worker claim）。
    consume_queue: String,
    /// consume 身份解析源（sessions 表；None = Auto 档降级 NotifyOnly——
    /// 测试/未接业务库的装配形态）。
    db: Option<db_core::Database>,
}

/// [`board::PostDispatchHook`] 适配层（装配接线形态）：板投递同步回调 → 三态
/// 分派 fire-and-forget（BusGoalSink 同款 spawn 形态——分派是加速器，pending
/// 表事实源兜底恒在；失败仅 log 不影响投递结果）。
pub struct DispatcherHook {
    dispatcher: Arc<BoardDispatcher>,
}

impl DispatcherHook {
    pub fn new(dispatcher: Arc<BoardDispatcher>) -> Self {
        Self { dispatcher }
    }
}

impl board::PostDispatchHook for DispatcherHook {
    fn after_post(
        &self,
        target_session: &str,
        from_session: &str,
        channel: &str,
        preview: &str,
        chain_depth: u8,
    ) {
        let (Ok(target), Ok(from)) = (
            Uuid::parse_str(target_session),
            Uuid::parse_str(from_session),
        ) else {
            tracing::warn!(
                target = %target_session,
                "板投递目标身份非法 UUID（分派跳过，落板兜底）"
            );
            return;
        };
        let dispatcher = self.dispatcher.clone();
        let channel = channel.to_string();
        let preview = preview.to_string();
        tokio::spawn(async move {
            let action = dispatcher
                .dispatch(BoardDispatchNotice {
                    target_session: target,
                    from_session: from,
                    channel,
                    preview,
                    chain_depth,
                })
                .await;
            tracing::debug!(target = %target, ?action, "板投递分派完成");
        });
    }
}

impl BoardDispatcher {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runs: Arc<dyn DurableRunStore>,
        bus: EventBus,
        waker: Arc<dyn ParkedRunWaker>,
        auto_consume: AutoConsumeMode,
        consume_queue: impl Into<String>,
        db: Option<db_core::Database>,
    ) -> Self {
        Self {
            runs,
            bus,
            waker,
            auto_consume,
            consume_queue: consume_queue.into(),
            db,
        }
    }

    /// 三态分派（§9.1）。判定源 = `adk_runs` list by 会话并发键——与 goal
    /// enqueue_round 的 concurrency_key 同键（session:{id}）。
    pub async fn dispatch(&self, n: BoardDispatchNotice) -> DispatchAction {
        let filter = RunFilter::default().concurrency_key(format!("session:{}", n.target_session));
        let active = self.runs.list(filter).await.unwrap_or_default();
        let running = active.iter().any(|r| r.state == RunState::Running);
        let parked = active.iter().any(|r| r.state == RunState::Waiting);

        if running {
            // run 活跃：bus only，pump 不被打断（enqueue 已落板，收尾 drain）
            self.publish(&n).await;
            return DispatchAction::Notified;
        }
        if parked {
            // 停靠轮：wake 原语（Queued 本就可认领，wake 对其 no-op——同函数
            // 语义覆盖计划原 Queued/Waiting 两态行）
            match self
                .waker
                .wake_session_parked(&n.target_session.to_string())
                .await
            {
                Ok(k) => {
                    tracing::info!(
                        target = %n.target_session,
                        woken = k,
                        depth = n.chain_depth,
                        "board 通知唤醒停靠轮"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, target = %n.target_session, "停靠轮唤醒失败（落板兜底）");
                }
            }
            return DispatchAction::Woken;
        }

        // 空闲：按 auto_consume 档分派
        match self.auto_consume {
            AutoConsumeMode::Auto => {
                // 唤醒环防护（§9.2）：同对话对链路深度达上限不再自动触发
                //（转纯落板等人工——publish 提示保留，consume run 不 enqueue）
                if n.chain_depth >= MAX_AUTO_WAKE_CHAIN {
                    tracing::warn!(
                        target = %n.target_session,
                        depth = n.chain_depth,
                        cap = MAX_AUTO_WAKE_CHAIN,
                        "唤醒环深度达上限，转纯落板等人工（§9.2）"
                    );
                    self.publish(&n).await;
                    return DispatchAction::ChainCapped;
                }
                self.enqueue_consume_run(&n).await
            }
            AutoConsumeMode::NotifyOnly => {
                self.publish(&n).await;
                DispatchAction::Notified
            }
        }
    }

    /// Auto 档 consume run 入队（互审契约 2026-12-06 六条）：
    /// - 共享队列 [`Self::consume_queue`]（中性 "tasks"——goal/scheduler/board
    ///   共用，goal worker claim；不建 per-session 队列）；
    /// - 身份绑定 `NewRun { app_name: tenant, user_id: owner, session_id }`——
    ///   回帖以目标会话身份执行（审计记账归属正确；身份经 sessions 表解析，
    ///   失败降级 NotifyOnly——落板兜底）；
    /// - `concurrency_key = "session:{id}"` 同键——同会话 goal 轮与 consume 轮
    ///   天然串行；
    /// - input envelope 按互审契约键名：`source="board"`（判别键）+
    ///   `chain_depth`（顶层内嵌位，goal worker 只透传不解释）+ `text` 消费
    ///   指令（goal run 不带 runLimits——runner 级预算兜底，不 carve 新预算）。
    ///   worker 侧 source 解析与记账分派归 goal P2 Task 5（对方任务面）。
    async fn enqueue_consume_run(&self, n: &BoardDispatchNotice) -> DispatchAction {
        let Some(db) = self.db.as_ref() else {
            tracing::info!(
                target = %n.target_session,
                "consume 身份解析源未装配，按 NotifyOnly 降级（落板兜底）"
            );
            self.publish(n).await;
            return DispatchAction::Notified;
        };
        let Some((tenant, owner)) = session_identity(db, n.target_session).await else {
            tracing::warn!(
                target = %n.target_session,
                "consume 身份解析失败（会话不存在/库不可达），按 NotifyOnly 降级"
            );
            self.publish(n).await;
            return DispatchAction::Notified;
        };
        let run = adk_core::NewRun::new(
            self.consume_queue.clone(),
            tenant.to_string(),
            owner,
            CONSUME_TARGET,
            serde_json::json!({
                // 消费指令信封（模型面英文——提示词语言策略拍板）：引导 drain
                // 与回复，不复制通知原文（preview 已在 SSE/pending 两面携带）
                "text": format!(
                    "You have unread board notices in channel '{}' from another \
                     session. Use the board tools (get_channels/read_thread/\
                     search_posts) to review them, then reply via post if a \
                     response is warranted.",
                    n.channel
                ),
                "source": "board",
                "chain_depth": n.chain_depth,
            }),
        )
        .with_session_id(n.target_session.to_string())
        .with_concurrency_key(
            format!("session:{}", n.target_session),
            adk_core::OnConflict::Enqueue,
        );
        match self.runs.enqueue(run).await {
            Ok(adk_core::Enqueued::Created(_)) | Ok(adk_core::Enqueued::Existing(_)) => {
                tracing::info!(
                    target = %n.target_session,
                    depth = n.chain_depth,
                    queue = %self.consume_queue,
                    "board 通知自动消费 run 已入队"
                );
                self.publish(n).await;
                DispatchAction::AutoConsumed
            }
            Ok(adk_core::Enqueued::Rejected { blocking_run_id }) => {
                // 同会话 run 在途被并发键拒绝（分派判定与 enqueue 间的窄窗口）——
                // 落板兜底，在途 run 收尾时 drain
                tracing::info!(
                    %blocking_run_id,
                    target = %n.target_session,
                    "同会话 run 在途，consume 轮拒绝入队（串行语义）"
                );
                self.publish(n).await;
                DispatchAction::Notified
            }
            Err(e) => {
                tracing::warn!(error = %e, target = %n.target_session, "consume run 入队失败（落板兜底）");
                self.publish(n).await;
                DispatchAction::Notified
            }
        }
    }

    /// 发布 BoardMessageArrived 到接收方会话频道（§9.4 SSE 变体；preview 已在
    /// board store clip——SSE 不透板消息原文）。
    async fn publish(&self, n: &BoardDispatchNotice) {
        let event = SseEvent::BoardMessageArrived {
            from_session: n.from_session.to_string(),
            channel: n.channel.clone(),
            preview: n.preview.clone(),
        };
        if let Err(e) = self
            .bus
            .publish_session_event(n.target_session, event)
            .await
        {
            tracing::warn!(error = %e, target = %n.target_session, "BoardMessageArrived 发布失败（落板兜底）");
        }
    }
}

/// 唤醒环防护上限（§9.2：同一对话对链路深度达此值不再自动触发——建议值落地
/// 为常量；计数在 consume 轮的回复投递时 +1，由对方 enqueue 侧传递）。
pub const MAX_AUTO_WAKE_CHAIN: u8 = 8;

/// consume run 的 target 记录值（互审契约规则 5：Runner 单 agent 不按 target
/// 路由——仅记录字段，观测/审计面用）。
pub const CONSUME_TARGET: &str = "board-consume";

/// 会话身份解析（sessions 表：session → (tenant, owner)）——consume run 身份
/// 绑定的事实源；查询失败/不存在返回 None（调用方降级 NotifyOnly）。
async fn session_identity(db: &db_core::Database, session: Uuid) -> Option<(Uuid, String)> {
    let row = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::Id.eq(session))
        .one(db.conn())
        .await
        .ok()
        .flatten()?;
    Some((row.tenant_id, row.owner_user_id.to_string()))
}
