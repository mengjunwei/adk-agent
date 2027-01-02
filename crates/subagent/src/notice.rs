//! notice 投递链（subagent P3 Task 3）：子 run 终态回报父会话的 Steered-Queued
//! 二分 + goal `RunOutcomeSink` 装饰器 + 标注联动 hook。
//!
//! ============ 投递二分图 ============
//!
//! 子 run 流终（`SubagentOutcomeSink::on_finished`）→ launches.get + from_runs
//! 派生 record → `SubagentEventSink::on_finished`（SSE 推送面，Task 5
//! BusSubagentSink 实现落 wire）→ **终答落子会话**（persist_final_answer：
//! RunRecord.result 全文作 assistant 报告行落 session_events——查询先行判重
//! 幂等，失败/取消轮终态全文同理落）→ `launch.notify_parent` 才投递（item 338
//! D-8：blocking 等待中/已交付的 run 先经抑制登记簿静默——终答已随工具回执进
//! 父上下文，再投递只会新开冗余确认轮）：
//! - **Steered 臂**：父会话有活跃轮（`SessionSteerer::steer_if_active` 命中
//!   `SteerAttempt::Delivered`）→ notice 直接注入活跃轮 steering inbox，即止；
//! - **Queued 臂**：无活跃轮/steering 拒绝 → enqueue notice run 到父会话
//!   （共享队列 + `concurrency_key="session:{父}"` 与 goal 轮串行；无 goal_id
//!   ——worker 业务分派既有"非 goal run"分支全跳过，纯对话轮）。
//! - **waiting 不 enqueue**：审批停靠轮的可见性由 SSE 卡面承担（SubagentEventSink::
//!   on_waiting），父轮由用户 decide 后自然恢复——回报轮无产出可读，入队只会
//!   产生空转（计划裁定，注释留痕）。
//!
//! ============ 标注窗口（source 内嵌 id）============
//!
//! notice run 被认领执行期间，其事件行的 agent_path 落 `"subagent:{id}"`（回放
//! 按来源过滤）——由 [`SubagentActivityHook`] 实现：`on_run_active` 且
//! `source` 以 `"subagent-notice"` 为前缀时 set、`on_run_inactive` 时 clear
//! （session-store 标注通道，Task 3 第一段）。子代理 id 内嵌在 run input 的
//! `source` 串（`"subagent-notice:{id}"`，deliver_notice 入队时写入）——id 随
//! run input 原子落库，认领时 hook 从 source 解析，claim 顺序天然对齐：同一父
//! 会话多子代理连续完成不再有共享内存板的单槽覆盖/写读倒错竞态（marker 板
//! 方案已废弃）。解析失败（裸前缀/空 id，仅 crash replay 后旧格式 run 可能）
//! 保底标注 `"subagent-notice"` 来源可辨、id 降级。steering 臂注入的消息不标注
//! （notice_header 文本内嵌 `[sub-agent …]` 自描述兜底，回放过滤不覆盖 steer
//! 行——deviations 登记）。
//!
//! 红线：**禁止写 board / pending_injections 通道**（D9 分域拍板）；notice 全文
//! 来自框架 `adk_core::subagent::subagent_notice`（数据非指令的防注入框架，
//! 零自写文案）。
use std::sync::Arc;

use adk_core::subagent::subagent_notice;
use adk_core::{Content, DurableRunStore, LlmResponse, RunFilter, SubagentRecord};
use adk_session::{GetRequest, SessionService as _};
use goal::{RunActivityHook, RunContext, RunEnd, RunOutcomeSink};
use session::DbSessionService;

use crate::blocking::BlockWaitRegistry;
use crate::host::{SessionSteerer, SteerAttempt, SubagentEventSink};
use crate::store::{LaunchRow, LaunchStore, row_to_launch};

/// notice run 的 source 前缀（gate 判别 + id 内嵌载体）。
const NOTICE_SOURCE_PREFIX: &str = "subagent-notice";

/// notice run 来源串：前缀内嵌子代理 id（`"subagent-notice:{id}"`）——id 随
/// run input 原子落库，hook 认领时从 source 解析（多子连续完成零竞态）。
fn notice_source(subagent_id: &str) -> String {
    format!("{NOTICE_SOURCE_PREFIX}:{subagent_id}")
}

/// goal [`RunOutcomeSink`] 装饰器（subagent P3 Task 3）：五回调先委派 inner
/// （goal 记账/连击语义零变化），`on_started`/`on_finished`/`on_approval_held`
/// 后置 subagent 臂（`ctx.session_id` 以 `subagent-` 前缀判别——非子代理轮零
/// 额外动作）。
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
    /// blocking 等待登记簿（item 338 D-8）：子 run 处于 blocking 等待中或已
    /// blocking 交付 → on_finished 臂跳过 notice 投递（终答已随工具回执进父
    /// 上下文，再投递只会新开冗余确认轮）。与 PlatformSubagentHost 共享同一
    /// 实例（装配处单点构造）。
    block_waits: Arc<BlockWaitRegistry>,
}

impl SubagentOutcomeSink {
    /// 装饰器构造（Task 5 装配消费；测试直构）。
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
        block_waits: Arc<BlockWaitRegistry>,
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
            block_waits,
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
        // 回帖以父会话身份执行，审计记账归属正确）。source 内嵌子代理 id——
        // id 随 run input 原子落库，hook 认领窗口从 source 解析（共享内存板的
        // 单槽覆盖竞态已除：多子连续完成时各 run 标注各自 id，顺序天然对齐）
        let run = adk_core::NewRun::new(
            self.queue.clone(),
            launch_row.parent.app_name.clone(),
            launch_row.parent.user_id.clone(),
            record.target.clone(),
            serde_json::json!({
                "text": notice,
                "source": notice_source(&record.id),
                "subagent_id": record.id,
                "parent_session": parent,
            }),
        )
        .with_session_id(parent.clone())
        .with_concurrency_key(format!("session:{parent}"), adk_core::OnConflict::Enqueue);
        match self.runs.enqueue(run).await {
            Ok(_) => {
                tracing::info!(
                    subagent = %record.id,
                    parent = %parent,
                    "notice run 已入队父会话（Queued 臂）"
                );
            }
            Err(error) => {
                tracing::warn!(error = %error, subagent = %record.id, "notice run 入队失败（子 run 终态已在事实源）");
            }
        }
    }

    /// 子 run 终答落子会话（终态回写链 assistant 报告行）：RunRecord.result 终答
    /// 全文以 assistant 角色消息事件落子会话 session_events——子会话页由此渲染
    /// 报告正文（修复用户实测缺陷"subagent 没有记录返回内容"：Runner 事件流的
    /// 文本增量帧 partial=true 不落库、RunRecord.result 只存 adk_runs 库且无读取
    /// 端点，子代理报告对用户不可见）。
    ///
    /// 幂等：查询先行判重——子会话已有同内容 assistant 行（author=target 且
    /// 文本精确相同）即跳过（重启恢复轮/重放零重复；同内容键兼防上游框架未来
    /// 补落 final 帧的双行）。不用 invocation_id 独立判重：同一 run 可重试换终态
    /// （失败行→重跑成功行），同 run 不同终态各落各的才是真实历史。判重查询
    /// 失败（会话行缺失等）按不可判处理、宁缺毋重跳过落库。失败仅 warn 不传播
    /// ——落库是旁路，子 run 终态已由 launches+runs 事实源承载（deliver_notice
    /// 同款纪律）。
    async fn persist_final_answer(&self, row: &LaunchRow, ctx: &RunContext, end: &RunEnd) {
        let Some(text) = final_answer_text(end) else {
            return;
        };
        let session_id = format!("subagent-{}", row.id);
        // 判重先行（身份取 launch 行——ctx.tenant_id 子 run input 不携带恒 None）
        let already = self
            .sessions
            .get(GetRequest {
                app_name: row.tenant_id.to_string(),
                user_id: row.parent.user_id.clone(),
                session_id: session_id.clone(),
                num_recent_events: None,
                after: None,
            })
            .await
            .map(|session| {
                session
                    .events()
                    .all()
                    .iter()
                    .any(|e| e.author == row.target && event_text_of(e) == text)
            });
        match already {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(subagent = %row.id, error = %error, "终答判重查询失败，跳过落库（宁缺毋重）");
                return;
            }
        }
        // assistant 报告行：author=target（Runner agent 名——历史投影当自己说的
        // 行，follow-up 轮上下文正确；非 agent 名会被包装 other-agent 前缀回灌）；
        // role=content.role("model")→ASSISTANT，kind=MESSAGE——前端 EventDto
        // 通用渲染面（role=2）零改动可渲染
        let mut ev = adk_core::Event::new(&ctx.run_id);
        ev.author = row.target.clone();
        ev.llm_response = LlmResponse::new(Content::new("model").with_text(text));
        if let Err(error) = self.sessions.append_event(&session_id, ev).await {
            tracing::warn!(subagent = %row.id, error = %error, "终答落子会话失败（旁路不中断）");
        } else {
            tracing::info!(
                subagent = %row.id,
                run = %ctx.run_id,
                "子 run 终答已落子会话（assistant 报告行）"
            );
        }
    }
}

/// 终答行正文提取（终态 → assistant 报告全文；None = 无产出不落）：Completed
/// 取 result.text 全文（worker 侧 `json!({"text": final_text})` 产出口径）；Failed
/// 落错误全文（通知卡 errorPreview 1024B 摘要，全文随行落库）；Cancelled 落取消
/// 终态说明；ParkedForApproval 无产出（审批卡面承担，notice 同款裁定）；放弃两臂
/// （StaleAbandoned/Abandoned）worker 不回调 on_finished，防御分支同样不落。
fn final_answer_text(end: &RunEnd) -> Option<String> {
    match end {
        RunEnd::Completed(result) => result
            .get("text")
            .and_then(serde_json::Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_owned),
        RunEnd::Failed(error) => Some(error.clone()).filter(|t| !t.is_empty()),
        RunEnd::Cancelled => Some("子任务已取消，本轮未产出最终结果。".to_string()),
        _ => None,
    }
}

/// 事件正文（Text parts 拼接——codec 行投影回读形态，与落库时 with_text 单
/// Text part 对称）。
fn event_text_of(e: &adk_core::Event) -> String {
    e.llm_response
        .content
        .as_ref()
        .map(|c| {
            c.parts
                .iter()
                .filter_map(|p| match p {
                    adk_core::Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[async_trait::async_trait]
impl RunOutcomeSink for SubagentOutcomeSink {
    async fn on_started(&self, goal_ctx: &RunContext) -> util::AppResult<()> {
        self.inner.on_started(goal_ctx).await?;
        // subagent 臂：子 run 被 claim 开始执行（goal worker on_started 回调点
        // = run state Queued→Running store 转换之后）→ SSE running 转换事件
        // （协议 v6）——排队卡跳"运行中"（父会话 goal/notice 轮 session 无
        // subagent- 前缀不命中，零误发）。恢复轮（租约/审批恢复）同为合法
        // 转换：waiting 卡被拉回 running。
        if let Some(record) = self.derive_sub_record(goal_ctx).await {
            self.sink.on_running(&record);
        }
        Ok(())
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
        // subagent 臂：派生 record → SSE 推送 → 终答落子会话 → notify_parent 时
        // notice 投递（blocking 等待中/已交付的 run 静默——D-8，item 338）
        if let Some(record) = self.derive_sub_record(goal_ctx).await {
            self.sink.on_finished(&record);
            if let Some(row) = self.launches.get(&record.id).await.ok().flatten() {
                self.persist_final_answer(&row, goal_ctx, end).await;
                if self.block_waits.is_blocking(goal_ctx.run_id.as_str()) {
                    // D-8：父模型已在该 run 的 blocking 工具回执拿到终答/终态
                    //（或正持有等待）——notice 再投只会新开冗余确认轮。交付
                    // 路径条目滞留（防 host 观察晚于本臂到达的乱序竞态），
                    // 降级路径已由 host 即时释放、进不了此分支。
                    tracing::info!(
                        subagent = %record.id,
                        run = %goal_ctx.run_id,
                        "notice 抑制：子 run 处于 blocking 等待/已 blocking 交付（D-8）"
                    );
                } else {
                    self.deliver_notice(&row, &record).await;
                }
            }
        }
        Ok(())
    }
}

/// 标注联动 hook（subagent P3 Task 3：subagent 域给 goal worker 注入的
/// `goal::RunActivityHook` 实现）——notice run 认领窗口的一次性标注：
/// `on_run_active` 且 `source` 带 `"subagent-notice"` 前缀 → set `"subagent:{id}"`
/// （id 从 source 内嵌段解析——notice run 落父会话，session_id 无子前缀可剥；
/// 解析失败/空 id 保底标注 `"subagent-notice"` 来源可辨）；`on_run_inactive` →
/// clear（session-store 标注通道，Task 3 第一段）。
pub struct SubagentActivityHook {
    sessions: Arc<DbSessionService>,
}

impl SubagentActivityHook {
    /// 构造。
    pub fn new(sessions: Arc<DbSessionService>) -> Self {
        Self { sessions }
    }
}

impl RunActivityHook for SubagentActivityHook {
    fn on_run_active(
        &self,
        session_id: &str,
        source: Option<&str>,
        _runner: Arc<adk_runner::Runner>,
    ) {
        let Some(source) = source.filter(|s| s.starts_with(NOTICE_SOURCE_PREFIX)) else {
            return;
        };
        let Ok(session) = session_id.parse::<uuid::Uuid>() else {
            return;
        };
        // id 取自 source 内嵌段（claim 顺序天然对齐——无共享内存板）；裸前缀/
        // 空 id（旧格式 run）→ 保底标注来源串，回放过滤仍可辨来源、id 降级
        let marker = source
            .strip_prefix(NOTICE_SOURCE_PREFIX)
            .and_then(|rest| rest.strip_prefix(':'))
            .filter(|id| !id.is_empty())
            .map_or_else(
                || NOTICE_SOURCE_PREFIX.to_string(),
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
