//! notice 投递链（subagent P3 Task 3）：子 run 终态回报父会话的 Steered-Queued
//! 二分 + goal `RunOutcomeSink` 装饰器 + 标注联动 hook。
//!
//! ============ 投递二分图 ============
//!
//! 子 run 流终（`SubagentOutcomeSink::on_finished`）→ launches.get + from_runs
//! 派生 record → `SubagentEventSink::on_finished`（SSE 推送面，Task 5
//! BusSubagentSink 实现落 wire）→ `launch.notify_parent` 才投递：
//! - **Steered 臂**：父会话有活跃轮（`SessionSteerer::steer_if_active` 命中
//!   `SteerAttempt::Delivered`）→ notice 直接注入活跃轮 steering inbox，即止；
//! - **Queued 臂**：无活跃轮/steering 拒绝 → enqueue notice run 到父会话
//!   （共享队列 + `concurrency_key="session:{父}"` 与 goal 轮串行；无 goal_id
//!   ——worker 业务分派既有"非 goal run"分支全跳过，纯对话轮）。
//! - **waiting 不 enqueue**：审批停靠轮的可见性由 SSE 卡面承担（SubagentEventSink::
//!   on_waiting），父轮由用户 decide 后自然恢复——回报轮无产出可读，入队只会
//!   产生空转（计划裁定，注释留痕）。
//!
//! ============ 一次性标注窗口 ============
//!
//! notice run 被认领执行期间，其事件行的 agent_path 落 `"subagent:{id}"`（回放
//! 按来源过滤）——由 [`SubagentActivityHook`] 实现：`on_run_active` 且
//! `source=="subagent-notice"` 时 set、`on_run_inactive` 时 clear（session-store
//! 标注通道，Task 3 第一段）。子代理 id 经 [`SubagentMarkerBoard`] 传递：
//! deliver_notice 入队 notice run 前写入（父会话 → id），hook 认领窗口取走标注
//! （认领即消费，条目零残留；内存态——crash replay 后板无条目，保底标注
//! `"subagent-notice"` 来源可辨、id 缺失降级）。steering 臂注入的消息不标注
//! （notice_header 文本内嵌 `[sub-agent …]` 自描述兜底，回放过滤不覆盖 steer
//! 行——deviations 登记）。
//!
//! 红线：**禁止写 board / pending_injections 通道**（D9 分域拍板）；notice 全文
//! 来自框架 `adk_core::subagent::subagent_notice`（数据非指令的防注入框架，
//! 零自写文案）。
use std::collections::HashMap;
use std::sync::Arc;

use adk_core::subagent::subagent_notice;
use adk_core::{DurableRunStore, RunFilter, SubagentRecord};
use goal::{RunActivityHook, RunContext, RunEnd, RunOutcomeSink};
use session_store::DbSessionService;

use crate::host::{SessionSteerer, SteerAttempt, SubagentEventSink};
use crate::store::{LaunchRow, LaunchStore, row_to_launch};

/// notice 认领标注板（父会话 → 子代理 id；Task 6 e2e 暴露的实现缺口补齐）：
/// deliver_notice 写入、SubagentActivityHook 认领取走——hook 的 `on_run_active`
/// 同步签名拿不到 run input，子代理 id 只能经此内存面传递（板由装配方构造后
/// 同时注入 sink 与 hook，条目认领即消费零残留）。
pub type SubagentMarkerBoard = Arc<std::sync::Mutex<HashMap<String, String>>>;

/// goal [`RunOutcomeSink`] 装饰器（subagent P3 Task 3）：五回调先委派 inner
/// （goal 记账/连击语义零变化），`on_finished`/`on_approval_held` 后置 subagent
/// 臂（`ctx.session_id` 以 `subagent-` 前缀判别——非子代理轮零额外动作）。
pub struct SubagentOutcomeSink {
    inner: Arc<dyn RunOutcomeSink>,
    launches: Arc<LaunchStore>,
    runs: Arc<dyn DurableRunStore>,
    steerer: Arc<dyn SessionSteerer>,
    sink: Arc<dyn SubagentEventSink>,
    /// 预留：notice report 落会话历史通道（V1 未消费——Task 3 计划 §9.4 语义锁定，
    /// 装配传入保持签名稳定；消费接线归后续 notice 持久化批次）。
    #[allow(dead_code)]
    sessions: Arc<DbSessionService>,
    /// notice report 段截断上限（`SubagentSection.notice_max_chars`，默认 4000）。
    notice_max_chars: usize,
    /// notice run 入队队列（与 goal 轮共享——互审契约中性 "tasks"）。
    queue: String,
    /// notice 认领标注板：Queued 臂入队前写入（父会话 → 子代理 id），hook 认领
    /// 窗口取走（Task 6 e2e 暴露的实现缺口补齐——见 SubagentMarkerBoard 注释）。
    markers: SubagentMarkerBoard,
}

impl SubagentOutcomeSink {
    /// 装饰器构造（Task 5 装配消费；测试直构）。`markers` 由装配方构造后同时
    /// 注入本 sink 与 [`SubagentActivityHook`]（两端共享同一板）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        inner: Arc<dyn RunOutcomeSink>,
        launches: Arc<LaunchStore>,
        runs: Arc<dyn DurableRunStore>,
        steerer: Arc<dyn SessionSteerer>,
        sink: Arc<dyn SubagentEventSink>,
        sessions: Arc<DbSessionService>,
        notice_max_chars: usize,
        queue: impl Into<String>,
        markers: SubagentMarkerBoard,
    ) -> Self {
        Self {
            inner,
            launches,
            runs,
            steerer,
            sink,
            sessions,
            notice_max_chars,
            queue: queue.into(),
            markers,
        }
    }

    /// subagent 臂公共前缀：session 前缀判别 → launches.get（去前缀 id）→
    /// runs 派生 record。任一环节缺失（非子代理轮/launch 不存在/派生不可得）
    /// 返回 None——调用方静默跳过（委派已完成，不影响 goal 语义）。
    async fn derive_sub_record(&self, ctx: &RunContext) -> Option<SubagentRecord> {
        let session = ctx.session_id.as_deref()?;
        let id = session.strip_prefix("subagent-")?;
        let row = self.launches.get(id).await.ok().flatten()?;
        let launch = row_to_launch(&row).ok()?;
        let runs = self
            .runs
            .list(RunFilter::default().session_id(session))
            .await
            .ok()?;
        SubagentRecord::from_runs(&launch, &runs)
    }

    /// notice 投递二分（`launch.notify_parent` 才投递——Steered 即止 / Queued 臂
    /// enqueue notice run）。投递失败仅 warn 不传播——回报是旁路，子 run 终态已由
    /// launches+runs 事实源承载。
    async fn deliver_notice(&self, launch_row: &LaunchRow, record: &SubagentRecord) {
        if !launch_row.notify_parent {
            return;
        }
        let notice = subagent_notice(record, self.notice_max_chars);
        let parent = launch_row.parent_session_id.to_string();
        // Steered 臂：活跃轮注入即止（父轮下一模型调用即见——零延迟回报）；
        // Rejected（guardrail/身份）V1 与 NoActiveRun 同走 Queued 兜底（host 侧
        // 同款裁定——警告留痕）
        match self
            .steerer
            .steer_if_active(
                &launch_row.parent.app_name,
                &launch_row.parent.user_id,
                &parent,
                &notice,
            )
            .await
        {
            SteerAttempt::Delivered { .. } => {
                tracing::info!(subagent = %record.id, "notice 经 steering 注入父活跃轮");
                return;
            }
            SteerAttempt::Rejected(reason) => {
                tracing::warn!(reason = %reason, subagent = %record.id, "steering 拒绝，转 Queued 臂兜底");
            }
            SteerAttempt::NoActiveRun => {}
        }
        // Queued 臂：enqueue notice run 到父会话（共享队列 + 会话并发键串行；
        // 无 goal_id——worker 业务分派全跳过，纯对话轮；身份取 launch.parent——
        // 回帖以父会话身份执行，审计记账归属正确）
        let run = adk_core::NewRun::new(
            self.queue.clone(),
            launch_row.parent.app_name.clone(),
            launch_row.parent.user_id.clone(),
            record.target.clone(),
            serde_json::json!({
                "text": notice,
                "source": "subagent-notice",
                "subagent_id": record.id,
                "parent_session": parent,
            }),
        )
        .with_session_id(parent.clone())
        .with_concurrency_key(format!("session:{parent}"), adk_core::OnConflict::Enqueue);
        match self.runs.enqueue(run).await {
            Ok(_) => {
                // 标注板预写（父会话 → 子代理 id）：hook 在 notice run 认领窗口
                // 取走（认领即消费）。先于 enqueue 完成返回——replay 场景板条目
                // 缺失走 hook 保底分支（Task 6 偏差登记）
                self.markers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(parent.clone(), record.id.clone());
                tracing::info!(
                    subagent = %record.id,
                    parent = %parent,
                    "notice run 已入队父会话（Queued 臂）"
                );
            }
            Err(error) => {
                tracing::warn!(error = %error, subagent = %record.id, "notice run 入队失败（落板兜底：子 run 终态已在事实源）");
            }
        }
    }
}

#[async_trait::async_trait]
impl RunOutcomeSink for SubagentOutcomeSink {
    async fn on_started(&self, goal_ctx: &RunContext) -> util::AppResult<()> {
        self.inner.on_started(goal_ctx).await
    }

    async fn on_usage(&self, goal_ctx: &RunContext, total_tokens: i64) -> util::AppResult<()> {
        self.inner.on_usage(goal_ctx, total_tokens).await
    }

    async fn on_progress(&self, goal_ctx: &RunContext, made_progress: bool) -> util::AppResult<()> {
        self.inner.on_progress(goal_ctx, made_progress).await
    }

    async fn on_approval_held(
        &self,
        goal_ctx: &RunContext,
        fingerprints: Vec<String>,
    ) -> util::AppResult<()> {
        self.inner.on_approval_held(goal_ctx, fingerprints).await?;
        // subagent 臂：审批停靠 → SSE 卡面可见（on_waiting）——**不 enqueue**：
        // 停靠轮无产出可读，父轮由用户 decide 后自然恢复（计划裁定留痕）
        if let Some(record) = self.derive_sub_record(goal_ctx).await {
            self.sink.on_waiting(&record);
        }
        Ok(())
    }

    async fn on_finished(
        &self,
        goal_ctx: &RunContext,
        end: &RunEnd,
        usage: i64,
    ) -> util::AppResult<()> {
        self.inner.on_finished(goal_ctx, end, usage).await?;
        // subagent 臂：派生 record → SSE 推送 → notify_parent 时 notice 投递
        if let Some(record) = self.derive_sub_record(goal_ctx).await {
            self.sink.on_finished(&record);
            if let Some(row) = self.launches.get(&record.id).await.ok().flatten() {
                self.deliver_notice(&row, &record).await;
            }
        }
        Ok(())
    }
}

/// 标注联动 hook（subagent P3 Task 3：subagent 域给 goal worker 注入的
/// `goal::RunActivityHook` 实现）——notice run 认领窗口的一次性标注：
/// `on_run_active` 且 `source=="subagent-notice"` → set `"subagent:{id}"`（id 取
/// 自标注板；notice run 落父会话，session_id 无子前缀可剥——Task 6 修正原
/// "去前缀"推导，板缺失时保底标注 `"subagent-notice"` 来源可辨）；
/// `on_run_inactive` → clear（session-store 标注通道，Task 3 第一段）。
pub struct SubagentActivityHook {
    sessions: Arc<DbSessionService>,
    markers: SubagentMarkerBoard,
}

impl SubagentActivityHook {
    /// 构造（`markers` 与 [`SubagentOutcomeSink`] 共享同一板——装配方同源注入）。
    pub fn new(sessions: Arc<DbSessionService>, markers: SubagentMarkerBoard) -> Self {
        Self { sessions, markers }
    }
}

impl RunActivityHook for SubagentActivityHook {
    fn on_run_active(
        &self,
        session_id: &str,
        source: Option<&str>,
        _runner: Arc<adk_runner::Runner>,
    ) {
        if source != Some("subagent-notice") {
            return;
        }
        let Ok(session) = session_id.parse::<uuid::Uuid>() else {
            return;
        };
        // 认领即消费：板条目（父会话 → 子代理 id）取走后无残留；notice run 投递
        // 目标是父会话（无 "subagent-" 前缀可剥），id 只能来自板（crash replay
        // 板为空 → 保底标注来源串，回放过滤仍可辨来源、id 缺失降级）
        let marker = self
            .markers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id)
            .map_or_else(
                || "subagent-notice".to_string(),
                |id| format!("subagent:{id}"),
            );
        self.sessions.set_event_annotation(session, &marker);
    }

    fn on_run_inactive(&self, session_id: &str) {
        let Ok(session) = session_id.parse::<uuid::Uuid>() else {
            return;
        };
        self.sessions.clear_event_annotation(session);
    }
}
