//! 原生 worker 封装、终态钩子（M-2 真实 `run.state` 校验 + 幂等原子标记）、无状态控制面
//! 与后台对账回路（EXHAUST 静默判死 sweep、H-2 approve wake 失败对账）。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::run_store::RunState;
use adk_core::{
    ApprovalScope, DurableRunStore, ErrorCategory, ErrorComponent, NewRun, OnConflict, RunFilter,
    ToolApproval,
};
use adk_server::background::{
    DurableWorker, DurableWorkerConfig, ParkReason, WorkerHandle, WorkerHooks,
};
use adk_session::SessionService as _;
use dashmap::DashMap;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};
use uuid::Uuid;

use super::admission::NativeAdmissionGate;
use super::executor::{NativeExecutor, SteerBridge, run_input_to_json};
use super::fence::with_session_write_lock;
use super::{
    NATIVE_EXHAUST_ERROR_PREFIX, NATIVE_TARGET, NativeKernelConfig, NativeStores, SessionFrameBus,
    SliceRunStore, adk_to_app,
};
use crate::deps::AgentDeps;
use crate::deps::RunInput;
use crate::identity::identity_of;
use crate::translate::{row_lifecycle, sse_of_error};
use transcript::EventKind;

/// A3 单轮 `adk_runs` 终态行 GC 的最大批次数（每批 500 行 → 单轮上限 10000 行），
/// 防单轮长时间占用连接；余量由下一轮 reconcile 继续。
const GC_FINISHED_RUNS_MAX_ROUNDS: usize = 20;

/// P2 D-P2-3：清除会话审批挂起面——业务窄表 `approval_pending` 行（未决 + 已决，含 ask
/// 文本通道）、本地原生收件箱内存宽视图（open 请求 withdraw）与框架 SQL
/// `adk_approval_pending` / `adk_approval_decisions` 派生行。取消会话/取消竞态收口时调用；
/// 幂等可重入（无行即 no-op），失败仅告警不阻断取消收口（帧/终态发射优先）。
pub(crate) async fn cleanup_session_approvals(
    deps: &AgentDeps,
    stores: &NativeStores,
    session_id: Uuid,
) {
    if let Some(store) = deps.approvals.as_ref() {
        match store.cancel_session_pending(session_id).await {
            Ok(n) if n > 0 => {
                tracing::info!(session_id = %session_id, rows = n, "会话审批窄表卡已清理")
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(
                session_id = %session_id,
                error = %e,
                "会话审批窄表清理失败（不阻断取消收口）"
            ),
        }
    }
    if let Err(e) = stores.steer.delete_session_approvals(session_id).await {
        tracing::warn!(
            session_id = %session_id,
            error = %e,
            "框架审批派生行清理失败（不阻断取消收口）"
        );
    }
}

#[derive(Clone)]
pub(crate) struct PendingTerminal {
    pub epoch: u64,
    pub row: transcript::NewSessionEvent,
    pub sse: wire::SseEvent,
}

/// 该 `biz_run_id` 是否已有**真终态**行（RUN_FINISHED / RUN_ERROR / 非挂起 RUN_INTERRUPTED）。
///
/// P2 关键修正：审批挂起（park）也落一条 `RUN_INTERRUPTED`（reason = `RUN_HELD_REASON`），
/// 但那**不是终态**——同一 durable run 唤醒续跑后还要落真 `RunFinished`。若把挂起行
/// 当终态行，恢复轮的 `RunFinished` 会被本预查 + 终态标记双重吞掉（审批闭环断链）。
/// 故此处显式忽略 `RUN_INTERRUPTED` 且 `text == RUN_HELD_REASON` 的挂起行。
async fn terminal_lifecycle_row_exists(
    db: &db_core::Database,
    session_id: Uuid,
    biz_run_id: &str,
) -> AppResult<bool> {
    // 对齐 `attended_recovery.rs:557-577`：SQL 只筛 kind，meta.runId 在 Rust 侧比对（零方言 JSON 函数）。
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .filter(db_entities::session_events::Column::Kind.is_in([
            EventKind::RUN_FINISHED,
            EventKind::RUN_ERROR,
            EventKind::RUN_INTERRUPTED,
        ]))
        .all(db.conn())
        .await
        .map_err(|e| AppError::Database(format!("session_events 终态行查询失败：{e}")))?;
    Ok(rows.iter().any(|m| {
        if m.kind == EventKind::RUN_INTERRUPTED && m.text.as_deref() == Some(wire::RUN_HELD_REASON)
        {
            return false; // 审批挂起行：非终态，不得拦后续真终态
        }
        m.meta
            .as_ref()
            .and_then(|meta| meta.get("runId").and_then(Value::as_str))
            == Some(biz_run_id)
    }))
}

/// 读取终态发射未完结状态并做有界宽限平滑（M-P1-1）：仅当当前确有未完结标记时进入
/// 最多 300ms（每 5ms）轮询，标记一完成立即返回 None（消除「帧已送达、发布端完成 SQL 晚 ~2ms
/// 落库」的读后假忙）；若 300ms 后仍未完成则原样返回 `Some(biz)` 保守视为未完结（绝不提前报空闲）。
/// 稳态无未完成标记时只查一次立即返回，零额外延迟。
pub(crate) async fn pending_terminal_biz_with_grace(
    steer: &super::SteerInboxStore,
    queue: &str,
    session_id: Uuid,
) -> AppResult<Option<String>> {
    let first = steer
        .session_pending_terminal_biz(queue, session_id)
        .await?;
    if first.is_none() {
        return Ok(None);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    loop {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let cur = steer
            .session_pending_terminal_biz(queue, session_id)
            .await?;
        if cur.is_none() || tokio::time::Instant::now() >= deadline {
            return Ok(cur);
        }
    }
}

pub(crate) async fn session_row_exists(
    db: &db_core::Database,
    tenant_id: Uuid,
    session_id: Uuid,
) -> AppResult<bool> {
    db_entities::sessions::Entity::find_by_id(session_id)
        .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
        .one(db.conn())
        .await
        .map(|r| r.is_some())
        .map_err(|e| AppError::Database(format!("sessions 存活查询失败：{e}")))
}

/// 终态唯一发射口（`on_finish`、取消补发与 EXHAUST sweep 共用，M-P1-1 / High-1 加固）：
/// 1. 只读 `has_terminal_marker` 短路（已存在标记零 DB 写）；
/// 2. **会话行已不存在**：只写一次「永不投递」占位标记（`mark_terminal_skipped`），绝不写 transcript、
///    绝不发 bus 帧、绝不释放标记——从根上消灭已删会话 EXHAUST sweep 每轮 INSERT/写失败/DELETE 死循环；
/// 3. 会话存活：`terminal_lifecycle_row_exists` 预查 → `claim_terminal_marker_for_session` 原子抢占 →
///    独立命名空间写短锁内落 transcript 行（失败时若会话已删则转完成占位标记、绝不释放重试；会话仍在
///    才释放标记供重试）→ 发布共享 bus 终态帧 → **`complete_terminal_marker` 写完成时间**。
///
/// `completed_at_us` 严格在 transcript 行落库 **且** 终态帧发布完成后才落库——发布完成之前
/// `run_status`/`use_native`/`submit` 绝不视会话空闲。为避免「帧已到订阅端 mpsc、发布端最后一小段
/// 完成 SQL 尚差 ~2ms 提交」造成收到终态帧即查 `run_status`/`use_native` 读到假忙，读取端在见到未完结
/// 标记时做最多 300ms（5ms 步长）的有界宽限轮询：标记完成立即报空闲，超时仍开则保守报未完结。
#[allow(clippy::too_many_arguments)] // 终态发射上下文参数面
/// 真终态唯一发射口（`on_finish`、取消补发与 EXHAUST sweep 共用）：标记键按
/// `biz_run_id` 单次（一个 run 只有一个真终态）。
pub(crate) async fn emit_terminal_once(
    deps: &AgentDeps,
    stores: &NativeStores,
    frames: &dyn SessionFrameBus,
    queue: &str,
    session_id: Uuid,
    tenant_id: Uuid,
    biz_run_id: &str,
    row: transcript::NewSessionEvent,
    sse: wire::SseEvent,
) -> bool {
    emit_marked_once(
        deps,
        stores,
        frames,
        session_id,
        tenant_id,
        biz_run_id,
        format!("native-terminal:{queue}:{biz_run_id}"),
        row,
        sse,
    )
    .await
}

/// 审批挂起（park）信号发射口（P2）：**不是终态**——标记键带 `lease_epoch`（同一
/// durable run 每次 park 一个独立键），绝不占用 `native-terminal:{queue}:{biz_run_id}`
/// 真终态标记，唤醒续跑后的 `RunFinished` 照常发射。挂起帧与 legacy 同形：
/// `RunInterrupted { reason: RUN_HELD_REASON }`（前端据此保持审批卡、关流回 idle）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn emit_held_once(
    deps: &AgentDeps,
    stores: &NativeStores,
    frames: &dyn SessionFrameBus,
    queue: &str,
    session_id: Uuid,
    tenant_id: Uuid,
    biz_run_id: &str,
    epoch: u64,
    row: transcript::NewSessionEvent,
    sse: wire::SseEvent,
) -> bool {
    emit_marked_once(
        deps,
        stores,
        frames,
        session_id,
        tenant_id,
        biz_run_id,
        format!("native-held:{queue}:{biz_run_id}:{epoch}"),
        row,
        sse,
    )
    .await
}

#[allow(clippy::too_many_arguments)] // 终态发射上下文参数面
async fn emit_marked_once(
    deps: &AgentDeps,
    stores: &NativeStores,
    frames: &dyn SessionFrameBus,
    session_id: Uuid,
    tenant_id: Uuid,
    biz_run_id: &str,
    key: String,
    row: transcript::NewSessionEvent,
    sse: wire::SseEvent,
) -> bool {
    match stores.steer.has_terminal_marker(&key).await {
        Ok(true) => return false,
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(error = %e, "终态标记只读预查失败，本轮跳过");
            return false;
        }
    }
    match session_row_exists(&deps.db, tenant_id, session_id).await {
        Ok(false) => {
            if let Err(e) = stores.steer.mark_terminal_skipped(&key, session_id).await {
                tracing::warn!(error = %e, "已删会话终态跳过标记写入失败（不写 transcript/bus）");
            }
            return false;
        }
        Ok(true) => {}
        Err(e) => {
            tracing::warn!(error = %e, "会话存活预查失败，本轮跳过终态发射");
            return false;
        }
    }
    match terminal_lifecycle_row_exists(&deps.db, session_id, biz_run_id).await {
        Ok(true) => return false,
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(error = ?e, "终态行预查失败，本轮跳过下轮重试");
            return false;
        }
    }
    match stores
        .steer
        .claim_terminal_marker_for_session(&key, session_id)
        .await
    {
        Ok(true) => {}
        Ok(false) => return false, // 其他节点/sweep 已抢得，绝不重复发
        Err(e) => {
            tracing::warn!(error = ?e, "终态标记抢占失败，本轮跳过");
            return false;
        }
    }
    let appended = with_session_write_lock(deps.lease_store.as_ref(), session_id, || async {
        deps.transcript_append(session_id, row).await
    })
    .await;
    if let Err(e) = appended {
        if matches!(
            session_row_exists(&deps.db, tenant_id, session_id).await,
            Ok(false)
        ) {
            // 会话在写锁排队期间被硬删：保留并关闭标记为完成态，绝不释放后每轮重试。
            let _ = stores.steer.complete_terminal_marker(&key).await;
        } else {
            tracing::warn!(session_id = %session_id, error = ?e, "终态行落库失败，释放标记等待重试");
            let _ = stores.steer.release_terminal_marker(&key).await;
        }
        return false;
    }
    if let Err(e) = frames.publish_frame(session_id, sse).await {
        tracing::warn!(session_id = %session_id, error = ?e, "终态帧 bus 发布失败（transcript 行已落可回放）");
    }
    if let Err(e) = stores.steer.complete_terminal_marker(&key).await {
        // 未完成标记会把 `session_pending_terminal_biz` 的分支 A（`completed_at_us IS
        // NULL` 且 120s 内）长期挂成「未完结」——`run_status`/`use_native`/`submit` 全部
        // 误报忙，P1 硬删回滚用例的 `run_status 不永久卡 unfinished` 在此稳定超时
        // （本机 10~37% 复现）。此时 transcript 行已落、`terminal_lifecycle_row_exists`
        // 预查已能防重复发射，故释放标记是安全的自愈口径：标记收敛为「已完成或不存在」，
        // 绝不留「已抢占未完成」的悬挂态。
        tracing::warn!(
            session_id = %session_id,
            error = %e,
            "终态完成标记落库失败，释放标记自愈（防未完结标记卡住 run_status）"
        );
        let _ = stores.steer.release_terminal_marker(&key).await;
    }
    true
}

fn row_with_attempts(
    kind: i16,
    biz_run_id: &str,
    text: Option<String>,
    extra: Value,
) -> transcript::NewSessionEvent {
    let mut row = row_lifecycle(kind, biz_run_id, text);
    let mut meta = json!({ "runId": biz_run_id });
    if let (Some(base), Some(extra_obj)) = (meta.as_object_mut(), extra.as_object()) {
        for (k, v) in extra_obj {
            base.insert(k.clone(), v.clone());
        }
    }
    row.meta = Some(meta);
    row
}

fn synthesize_terminal_from_state(
    run: &adk_core::RunRecord,
    biz_run_id: &str,
    candidate: Option<PendingTerminal>,
) -> Option<(transcript::NewSessionEvent, wire::SseEvent)> {
    match run.state {
        RunState::Completed => {
            if let Some(c) = &candidate
                && matches!(c.sse, wire::SseEvent::RunFinished { .. })
            {
                return Some((c.row.clone(), c.sse.clone()));
            }
            Some((
                row_lifecycle(EventKind::RUN_FINISHED, biz_run_id, None),
                wire::SseEvent::RunFinished {
                    run_id: biz_run_id.to_string(),
                },
            ))
        }
        RunState::Failed => {
            // Failed 绝不发 RunFinished（即便 outbox 残留旧完成项）。
            if let Some(c) = &candidate
                && matches!(c.sse, wire::SseEvent::RunError { .. })
            {
                return Some((c.row.clone(), c.sse.clone()));
            }
            let msg = run
                .error
                .clone()
                .unwrap_or_else(|| "run failed".to_string());
            let err = adk_core::AdkError::new(
                ErrorComponent::Server,
                ErrorCategory::Internal,
                "native.run.failed",
                msg.clone(),
            );
            let trace_id = run
                .input
                .get("trace_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some((
                row_lifecycle(EventKind::RUN_ERROR, biz_run_id, Some(msg)),
                sse_of_error(&err, biz_run_id, trace_id),
            ))
        }
        RunState::Cancelled => {
            if let Some(c) = &candidate
                && matches!(c.sse, wire::SseEvent::RunInterrupted { .. })
            {
                return Some((c.row.clone(), c.sse.clone()));
            }
            let reason = "用户取消".to_string();
            Some((
                row_lifecycle(EventKind::RUN_INTERRUPTED, biz_run_id, Some(reason.clone())),
                wire::SseEvent::RunInterrupted {
                    run_id: biz_run_id.to_string(),
                    reason,
                },
            ))
        }
        RunState::Waiting => {
            if let Some(c) = &candidate
                && matches!(c.sse, wire::SseEvent::RunInterrupted { .. })
            {
                return Some((c.row.clone(), c.sse.clone()));
            }
            let reason = wire::RUN_HELD_REASON.to_string();
            Some((
                row_lifecycle(EventKind::RUN_INTERRUPTED, biz_run_id, Some(reason.clone())),
                wire::SseEvent::RunInterrupted {
                    run_id: biz_run_id.to_string(),
                    reason,
                },
            ))
        }
        _ => None,
    }
}

fn tenant_id_from_record(run: &adk_core::RunRecord) -> Uuid {
    Uuid::parse_str(&run.app_name).unwrap_or_default()
}

/// P2-B1/B2 Waiting 行的回队停靠判定（on_finish 的 Held 信号豁免判据）：native
/// 队列的 Waiting 形态有三种来源——
/// ① 审批停靠（park 分支先写 `AwaitingApproval` checkpoint 再 `wait(None)`——
///    **not_before=None**）；
/// ② P2-B 回队（亲和回队/租约等待超限重排，**checkpoint 原样保留**：fresh
///    claim=None、恢复 claim=Session/…，not_before=回队时刻+poll_interval Some）；
/// ③ P2-B2 审批恢复轮被租约等待超限重排（评审 F2：checkpoint 仍
///    `AwaitingApproval`，但 wait 带 not_before=Some——**有它即回队形态**，绝不
///    发 Held：approve 已消费、卡已收口，重复 Held 会让前端复开已决卡）。
/// 判据：`Waiting && (checkpoint 非 AwaitingApproval || not_before.is_some())`。
/// ①③ 的区分锚=not_before（审批停靠恒 `wait(None)`——park 载荷 expires_at 恒
/// null；wake_pending 置 not_before 的形态要求同会话 Running 行并发 wake，被
/// 单活跃仲裁排除）。goal/subagent `tasks` 队列不经本钩子，零交叠。
fn waiting_record_is_requeue_form(run: &adk_core::RunRecord) -> bool {
    if run.state != RunState::Waiting {
        return false;
    }
    match run.checkpoint {
        Some(adk_core::RunCheckpointRef::AwaitingApproval { .. }) => run.not_before.is_some(),
        _ => true,
    }
}

struct NativeWorkerHooks {
    deps: Arc<AgentDeps>,
    stores: Arc<NativeStores>,
    frames: Arc<dyn SessionFrameBus>,
    outbox: Arc<DashMap<String, PendingTerminal>>,
}

#[async_trait::async_trait]
impl WorkerHooks for NativeWorkerHooks {
    async fn on_finish(&self, run: &adk_core::RunRecord) {
        if run.state == RunState::Queued {
            self.outbox
                .remove_if(&run.run_id, |_, v| v.epoch == run.lease_epoch);
            return;
        }
        let Some(session_id) = run
            .session_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            return;
        };
        let biz_run_id = run
            .input
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| run.run_id.clone());
        let tenant_id = Uuid::parse_str(&run.app_name).unwrap_or_default();
        // P2 D-P2-3：取消终态收口兜底清场——取消请求与 park 落行竞态（M-1：park 指令
        // 遇 `cancel_requested` 转 Cancelled）时 `cancel()` 的一次性清理可能早于本
        // attempt 的 park 行写入；终态钩子再清一次（幂等），保证取消后无幽灵卡/迟到
        // approve 假成功。
        if run.state == RunState::Cancelled {
            cleanup_session_approvals(&self.deps, &self.stores, session_id).await;
        }
        let candidate = self
            .outbox
            .remove_if(&run.run_id, |_, v| v.epoch == run.lease_epoch)
            .map(|(_, v)| v);
        if let Some((row, sse)) = synthesize_terminal_from_state(run, &biz_run_id, candidate) {
            if run.state == RunState::Waiting {
                // P2 审批挂起：发 Held 挂起信号（`RunInterrupted{reason:RUN_HELD_REASON}`，
                // legacy 同形——前端保持审批卡并关流回 idle），但**不是终态**：用带
                // `lease_epoch` 的独立标记键，唤醒续跑后的真 `RunFinished` 不被吞。
                // P2-B1/B2 回队停靠（`waiting_record_is_requeue_form`——checkpoint 非
                // AwaitingApproval）**不发 Held**：审批卡语义信号绝不因亲和回队/
                // 租约等待重排误发（回队是调度内部形态，前端零感知）。
                if waiting_record_is_requeue_form(run) {
                    return;
                }
                emit_held_once(
                    &self.deps,
                    &self.stores,
                    self.frames.as_ref(),
                    &run.queue,
                    session_id,
                    tenant_id,
                    &biz_run_id,
                    run.lease_epoch,
                    row,
                    sse,
                )
                .await;
            } else {
                emit_terminal_once(
                    &self.deps,
                    &self.stores,
                    self.frames.as_ref(),
                    &run.queue,
                    session_id,
                    tenant_id,
                    &biz_run_id,
                    row,
                    sse,
                )
                .await;
            }
        }
    }

    async fn on_park(&self, _run: &adk_core::RunRecord, _reason: ParkReason) {}
}

// ---------------------------------------------------------------------------
// NativeWorker 封装（生命周期归框架 DurableWorker）
// ---------------------------------------------------------------------------

pub struct NativeWorker {
    handle: Mutex<Option<WorkerHandle>>,
}

impl std::fmt::Debug for NativeWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeWorker").finish()
    }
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
        mut worker_config: DurableWorkerConfig,
    ) -> Self {
        // R-2 硬约束：任何调用方传入的 config 都不能打开跨队列 prune；run_timeout 兜底非空。
        worker_config.retain_finished = None;
        if worker_config.run_timeout.is_none() {
            worker_config.run_timeout = Some(executor.config.run_timeout);
        }
        let store: Arc<dyn DurableRunStore> = executor.slice_runs.clone();
        let hooks = Arc::new(NativeWorkerHooks {
            deps: executor.deps.clone(),
            stores: executor.stores.clone(),
            frames: executor.frames.clone(),
            outbox: executor.outbox.clone(),
        });
        let worker = DurableWorker::new(store)
            .with_workflows(executor.clone())
            .with_hooks(hooks)
            .with_config(worker_config);
        Self {
            handle: Mutex::new(Some(worker.spawn())),
        }
    }

    pub fn heartbeat_now(&self) {
        let g = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(h) = g.as_ref() {
            h.heartbeat_now();
        }
    }

    pub fn abort(&self) {
        let g = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(h) = g.as_ref() {
            h.abort();
        }
    }

    pub fn is_finished(&self) -> bool {
        let g = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.as_ref().map(|h| h.is_finished()).unwrap_or(true)
    }

    /// 优雅停机（受 `grace` 上界约束，不无限卡住 server 退出；超时后剩余 in-flight 由外层 runtime 退出终止）。
    pub async fn shutdown(&self, grace: Duration) {
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(h) = handle
            && tokio::time::timeout(grace, h.shutdown()).await.is_err()
        {
            tracing::warn!(
                grace_ms = grace.as_millis() as u64,
                "native worker 优雅停机超时，退出兜底"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 控制面与入队辅助
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeRunStatus {
    /// 正在排队或执行（Queued/Running）——驱动前端执行态 spinner。
    pub running: bool,
    /// 会话存在未完结 native run 或仍处于终态发射收尾窗口（HTTP `run_status` 据此映射 `running`）。
    pub unfinished: bool,
    /// `adk_runs` 中存在非终态活跃行（Queued/Running/Waiting）——`run_stream` **只在它为 true 时挂流**；
    /// 仅终态发射收尾中时 `unfinished` 可为 true 而 `has_active_row=false`，此时直接空 EOF 走回放
    /// （终态行已先于帧落 transcript），避免挂上一个已发过终态帧的窗口。
    pub has_active_row: bool,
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

#[allow(clippy::too_many_arguments)]
pub(crate) async fn enqueue_native_run_inner(
    deps: &AgentDeps,
    slice_runs: &SliceRunStore,
    steer_store: &super::SteerInboxStore,
    config: &NativeKernelConfig,
    tenant_id: Uuid,
    team_id: Uuid,
    owner_user_id: Uuid,
    session_id: Uuid,
    input: &RunInput,
    on_conflict: OnConflict,
    idempotency_key: String,
) -> AppResult<SubmittedNativeRun> {
    let session_obj = deps
        .sessions
        .get_for_identity(&identity_of(tenant_id, owner_user_id, session_id)?)
        .await
        .map_err(|e| AppError::Invalid(format!("会话归属校验失败：{}", e.message)))?;
    // M-P1-5 入队基线序号：记录入队时已有会话事件数写入 `input` JSON 顶层（`restore_run_input`
    // 按字段读取自动忽略扩展键、旧行缺省 0 天然兼容），恢复判据只在基线之后找本 run 落库的 user 行。
    let base_event_count = session_obj.events().all().len();
    // M-P1-1 终态发射沉降栅栏：上一 run 的 DB 行已翻终态但终态 transcript 行 / 终态 bus 帧
    // 尚未发布完成前，绝不入队新 run（最长短退避等 2s，仍未完成则显式 409 让客户端重试），
    // 保证 transcript 恒有 `RUN_FINISHED(run1)` 早于 `RUN_STARTED(run2)` 且旧 SSE 流不串新 run delta。
    let settle_start = tokio::time::Instant::now();
    loop {
        let pending = steer_store
            .session_pending_terminal_biz(&config.queue, session_id)
            .await?;
        let Some(pending_biz) = pending else {
            break;
        };
        if settle_start.elapsed() >= Duration::from_secs(2) {
            return Err(AppError::Conflict(format!(
                "上一 run（{pending_biz}）终态正在落库收尾，请稍后重试"
            )));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut input_json = run_input_to_json(input, team_id);
    if let Some(obj) = input_json.as_object_mut() {
        obj.insert("base_event_count".to_string(), json!(base_event_count));
    }
    let new_run = NewRun::new(
        config.queue.clone(),
        tenant_id.to_string(),
        owner_user_id.to_string(),
        NATIVE_TARGET,
        input_json,
    )
    .with_session_id(session_id.to_string())
    .with_idempotency_key(idempotency_key)
    .with_concurrency_key(format!("session:{session_id}"), on_conflict)
    .with_max_attempts(config.max_attempts);
    let enqueued = slice_runs
        .enqueue(new_run)
        .await
        .map_err(|e| adk_to_app(&e))?;
    match enqueued {
        adk_core::Enqueued::Created(record) | adk_core::Enqueued::Existing(record) => {
            Ok(SubmittedNativeRun {
                durable_run_id: record.run_id,
                business_run_id: input.run_id.clone(),
                state: record.state,
            })
        }
        adk_core::Enqueued::Rejected { blocking_run_id } => Err(AppError::Conflict(format!(
            "会话已有进行中的 run（durable {blocking_run_id}）"
        ))),
    }
}

/// 无状态控制面：任意节点构造一份即可服务入队、活跃查询、取消、审批（H-2 幂等）与 steer。
pub struct NativeControlPlane {
    pub(crate) config: NativeKernelConfig,
    pub(crate) deps: Arc<AgentDeps>,
    pub(crate) runs: Arc<SliceRunStore>,
    pub(crate) stores: Arc<NativeStores>,
    pub(crate) frames: Arc<dyn SessionFrameBus>,
    local_heartbeat: Option<std::sync::Weak<NativeWorker>>,
    admission_gate: Option<Arc<NativeAdmissionGate>>,
}

impl std::fmt::Debug for NativeControlPlane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeControlPlane")
            .field("queue", &self.config.queue)
            .finish_non_exhaustive()
    }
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
            admission_gate: None,
        }
    }

    pub fn with_local_worker(mut self, worker: &Arc<NativeWorker>) -> Self {
        self.local_heartbeat = Some(Arc::downgrade(worker));
        self
    }

    /// 装配 admission gate 后，`submit` 自身也会复核 `use_native`（双保险）。
    pub fn with_admission_gate(mut self, gate: Arc<NativeAdmissionGate>) -> Self {
        self.admission_gate = Some(gate);
        self
    }

    fn active_filter(&self, tenant_id: Uuid, session_id: Uuid) -> RunFilter {
        RunFilter::default()
            .queue(self.config.queue.clone())
            .app_name(tenant_id.to_string())
            .session_id(session_id.to_string())
            .states([RunState::Queued, RunState::Running, RunState::Waiting])
    }

    /// 入队（P4：H-1 跨链准入锁已随 legacy 执行面退役——native submit 间由
    /// `concurrency_key` + `OnConflict` 唯一仲裁；先复核 `use_native` 准入双保险，
    /// 再走 [`enqueue_native_run_inner`]（终态发射沉降栅栏 + 入队落库）。
    #[allow(clippy::too_many_arguments)] // 入队上下文参数面
    pub async fn submit(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        input: &RunInput,
        on_conflict: OnConflict,
    ) -> AppResult<SubmittedNativeRun> {
        if let Some(gate) = &self.admission_gate
            && !gate.use_native(session_id).await
        {
            return Err(AppError::Conflict(
                "会话未命中 native 准入（准入复核未通过）".into(),
            ));
        }
        enqueue_native_run_inner(
            &self.deps,
            &self.runs,
            &self.stores.steer,
            &self.config,
            tenant_id,
            team_id,
            owner_user_id,
            session_id,
            input,
            on_conflict,
            input.run_id.clone(),
        )
        .await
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
                let unfinished = !r.state.is_terminal();
                Ok(NativeRunStatus {
                    running: matches!(r.state, RunState::Queued | RunState::Running),
                    unfinished,
                    has_active_row: true,
                    business_run_id: business,
                    durable_run_id: Some(r.run_id),
                    state: Some(r.state),
                    attempt: r.attempt,
                    cancel_requested: r.cancel_requested,
                })
            }
            None => {
                // M-P1-1：非终态行为空但上一 run 的终态行/帧仍在发射中——HTTP `run_status`（看 `unfinished`）
                // 保持 running:true、drain-pin 保持钉 native；探测 SQL 失败时保守按未完结处理不吞成空闲。
                match pending_terminal_biz_with_grace(
                    &self.stores.steer,
                    &self.config.queue,
                    session_id,
                )
                .await
                {
                    Ok(Some(biz)) => Ok(NativeRunStatus {
                        running: false,
                        unfinished: true,
                        has_active_row: false,
                        business_run_id: Some(biz),
                        durable_run_id: None,
                        state: None,
                        attempt: 0,
                        cancel_requested: false,
                    }),
                    Ok(None) => Ok(NativeRunStatus {
                        running: false,
                        unfinished: false,
                        has_active_row: false,
                        business_run_id: None,
                        durable_run_id: None,
                        state: None,
                        attempt: 0,
                        cancel_requested: false,
                    }),
                    Err(e) => {
                        tracing::warn!(session_id = %session_id, error = %e, "终态未完结标记探测失败，保守按未完结处理");
                        Ok(NativeRunStatus {
                            running: true,
                            unfinished: true,
                            has_active_row: false,
                            business_run_id: None,
                            durable_run_id: None,
                            state: None,
                            attempt: 0,
                            cancel_requested: false,
                        })
                    }
                }
            }
        }
    }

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
        // P2 D-P2-3：取消即清该会话审批挂起面——窄表卡（未决/已决，GET /approvals
        // 立即空）、框架 adk_approval_pending/decisions（无残留决定，迟到同指纹新 run
        // 不被旧决定唤醒）与本地收件箱 open 请求。清理在 request_cancel 之后执行，
        // 取消终态帧/行发射随后照常（失败不阻断收口）。
        cleanup_session_approvals(&self.deps, &self.stores, session_id).await;
        // 修正 claim 竞态：不能用 request_cancel 之前的旧 state 判断是否需补帧（读时 Queued、随后被
        // claim 成 Running 时旧判断会对仍在执行的 run 提前发终态帧）。改为 request_cancel 后逐行
        // 回读真实当前行态：**只有回读已处于终态**（Queued/Waiting 被取消直转 Cancelled 无 worker
        // attempt、不会触发 on_finish 的情况）才经 `emit_terminal_once` 补终态行/帧；回读仍 Running
        // 的交给执行 attempt 收尾 on_finish 发终态。若两边因时序重叠都进入，原子终态标记保证只发一次。
        for r in &list {
            let after = match self.runs.get(&r.run_id).await {
                Ok(Some(rec)) => rec,
                _ => continue,
            };
            if after.state.is_terminal()
                && let Some(session_id) = after
                    .session_id
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
            {
                let biz_run_id = after
                    .input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .unwrap_or(&after.run_id)
                    .to_string();
                if let Some((row, sse)) = synthesize_terminal_from_state(&after, &biz_run_id, None)
                {
                    let _ = emit_terminal_once(
                        &self.deps,
                        &self.stores,
                        self.frames.as_ref(),
                        &after.queue,
                        session_id,
                        tenant_id,
                        &biz_run_id,
                        row,
                        sse,
                    )
                    .await;
                }
            }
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

    /// H-2 修复（P1 内部能力保留给 P2，P1 灰度会话本身由方案 A 不开放审批）：
    /// ① 先查 `pending(scope)` 仍存在目标 fingerprint 才 `decide`（绝不重新写入已消费决定）；
    /// ② wake 严格限定 checkpoint 为 `AwaitingApproval` 且 `fingerprints` 含目标指纹的行
    ///    （state 限 Waiting 或 checkpoint 已是 AwaitingApproval 的 Running 竞态窗口——绝不对
    ///    无关 Running 行 blanket wake 污染 `wake_pending`）；
    /// ③ `decide` 成功但 wake 失败时明确返回 Err 并靠 `reconcile_approved_waits` 周期对账收敛，
    ///    客户端重试因①的 pending 前置判断幂等无副作用。
    pub async fn approve(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
        approval: ToolApproval,
    ) -> AppResult<bool> {
        for s in [&scope.app_name, &scope.user_id, &scope.session_id] {
            Uuid::parse_str(s)
                .map_err(|_| AppError::Invalid("ApprovalScope 非 UUID 三元组".into()))?;
        }
        let pending = self
            .stores
            .approvals
            .pending(scope)
            .await
            .map_err(|e| adk_to_app(&e))?;
        if !pending.iter().any(|p| p.fingerprint == fingerprint) {
            // 无 pending = 从未有该请求或决定已被消费/关闭：绝不重建 decision 行。
            return Ok(false);
        }
        self.stores
            .approvals
            .decide(scope, fingerprint, approval)
            .await
            .map_err(|e| adk_to_app(&e))?;
        self.wake_matching_park(scope, fingerprint).await?;
        Ok(true)
    }

    async fn wake_matching_park(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> AppResult<usize> {
        let tenant_id =
            Uuid::parse_str(&scope.app_name).map_err(|e| AppError::Invalid(e.to_string()))?;
        let session_id =
            Uuid::parse_str(&scope.session_id).map_err(|e| AppError::Invalid(e.to_string()))?;
        let filter = self
            .active_filter(tenant_id, session_id)
            .user_id(scope.user_id.clone());
        let list = self.runs.list(filter).await.map_err(|e| adk_to_app(&e))?;
        let mut woken = 0usize;
        let mut failures = 0usize;
        for r in &list {
            // delta W-2 纵深防御：只唤 Waiting——② 内窄面 wake（decide_by_call→
            // wake_parked_run 的队列隔离前形态）/并发 approve 已唤醒并被 worker
            // claim 回 Running 时，本处再 wake 会置 wake_pending=TRUE 残留（WAKE
            // SQL 对 running 写标志），毒化同轮下一次审批停靠（pause 档
            // not_before=NULL 被 WAIT SQL 偷换为 now——未经人工即自醒）
            let matches = r.state == adk_core::RunState::Waiting
                && matches!(
                    &r.checkpoint,
                    Some(adk_core::RunCheckpointRef::AwaitingApproval { fingerprints, .. })
                        if fingerprints.iter().any(|fp| fp == fingerprint)
                );
            if !matches {
                continue;
            }
            match self.runs.wake(&r.run_id).await {
                Ok(()) => woken += 1,
                Err(e) => {
                    failures += 1;
                    tracing::warn!(run_id = %r.run_id, error = %e.message, "approve wake 失败，留对账 sweep 补偿");
                }
            }
        }
        if failures > 0 {
            return Err(AppError::Database(format!(
                "审批决定已落库，但 {failures} 个挂起 run wake 失败（对账 sweep 将幂等补唤醒）"
            )));
        }
        Ok(woken)
    }

    /// H-2 对账：扫 native 队列 `Waiting(not_before IS NULL)` 且 checkpoint 指纹在 SQL
    /// `ApprovalStore` 有仍有效决定的行补 `wake`（不消费决定，留给恢复 attempt 的 governed path
    /// `take_approval` 原子消费）。幂等：重复调用不会重复唤醒或重写决定。
    ///
    /// P2 D-P2-2 加固（防陈旧决定误唤醒）：挂起轮若已投影窄表卡行（inline 确认 / park
    /// 投影），唤醒判据改按**本业务 run 的窄表行是否已决**对账（且框架决定仍在）——
    /// 窄表全未决 = 用户尚未批准，即使框架 `adk_approval_decisions` 存在同指纹旧残留
    /// （历史同参确认未清理）也绝不唤醒；无窄表行（governed 无窄面 / 窄投影失败）才
    /// 回退框架 `has_decision` 判据（P1 H-2 语义保留）。
    pub async fn reconcile_approved_waits(&self) -> AppResult<usize> {
        let waiting = self
            .runs
            .list(
                RunFilter::default()
                    .queue(self.config.queue.clone())
                    .states([RunState::Waiting])
                    .limit(256),
            )
            .await
            .map_err(|e| adk_to_app(&e))?;
        let mut woken = 0usize;
        for r in waiting {
            if r.not_before.is_some() || r.cancel_requested {
                continue;
            }
            let Some(adk_core::RunCheckpointRef::AwaitingApproval {
                session_id: cp_session,
                fingerprints,
                ..
            }) = &r.checkpoint
            else {
                continue;
            };
            if fingerprints.is_empty() {
                continue;
            }
            let scope_session = r
                .session_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(cp_session.as_str());
            let scope = ApprovalScope::new(&r.app_name, &r.user_id, scope_session);
            let mut framework_decided = false;
            for fp in fingerprints {
                if self
                    .stores
                    .approvals
                    .has_decision(&scope, fp)
                    .await
                    .unwrap_or(false)
                {
                    framework_decided = true;
                    break;
                }
            }
            if !framework_decided {
                continue;
            }
            // 窄表对账（本业务 run 的卡行）：有行则要求至少一行已决，全未决 = 未批准，
            // 框架决定只能是同指纹陈旧残留（D-P2-2 根因）→ 不唤醒。
            let biz_run_id = r
                .input
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or(&r.run_id);
            let mut narrow_state: Option<(u64, u64)> = None;
            if let Some(store) = self.deps.approvals.as_ref()
                && let Ok(sid) = Uuid::parse_str(cp_session)
            {
                match store.run_rows_state(sid, biz_run_id).await {
                    Ok(v) => narrow_state = v,
                    Err(e) => tracing::warn!(
                        session_id = %cp_session,
                        error = %e,
                        "对账查询窄表审批行状态失败，回退框架决定判据"
                    ),
                }
            }
            let actionable = match narrow_state {
                Some((_, decided_rows)) => decided_rows > 0,
                None => true,
            };
            if actionable {
                match self.runs.wake(&r.run_id).await {
                    Ok(()) => woken += 1,
                    Err(e) => {
                        tracing::warn!(run_id = %r.run_id, error = %e.message, "对账补 wake 失败下轮重试")
                    }
                }
            }
        }
        Ok(woken)
    }

    /// M-2② 幂等 EXHAUST 终态对账 sweep：扫本 native 队列 `Failed` 且 error 前缀为框架
    /// `"attempts exhausted: "` 的行，经共享 `emit_terminal_once`（原子标记抢占 + 已有终态行预查）
    /// 补终态行与总线帧。多节点/两实例并发跑也只会有一个胜家实际发射。
    pub async fn sweep_exhaust_failures(&self) -> AppResult<usize> {
        let failed = self
            .runs
            .list(
                RunFilter::default()
                    .queue(self.config.queue.clone())
                    .states([RunState::Failed])
                    .limit(256),
            )
            .await
            .map_err(|e| adk_to_app(&e))?;
        let mut emitted = 0usize;
        for r in failed {
            let Some(err) = r.error.as_deref() else {
                continue;
            };
            if !err.starts_with(NATIVE_EXHAUST_ERROR_PREFIX) {
                continue;
            }
            let Some(session_id) = r
                .session_id
                .as_deref()
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let biz_run_id = r
                .input
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or(&r.run_id)
                .to_string();
            let reason = "连续崩溃：恢复重试已烧尽".to_string();
            let row = row_with_attempts(
                EventKind::RUN_INTERRUPTED,
                &biz_run_id,
                Some(reason.clone()),
                json!({
                    "reason": "attempts_exhausted",
                    "durableRunId": r.run_id,
                    "attempt": r.attempt,
                    "error": err,
                }),
            );
            let sse = wire::SseEvent::RunInterrupted {
                run_id: biz_run_id.clone(),
                reason,
            };
            if emit_terminal_once(
                &self.deps,
                &self.stores,
                self.frames.as_ref(),
                &self.config.queue,
                session_id,
                tenant_id_from_record(&r),
                &biz_run_id,
                row,
                sse,
            )
            .await
            {
                emitted += 1;
            }
        }
        Ok(emitted)
    }

    /// High-1（复审 #1 1c 修法 1）：会话硬删 `purge` **事务提交前** `before` 钩子——只做可取消的
    /// 幂等 `request_cancel` + 本地 `heartbeat_now`，**绝不写不可逆跳过标记、绝不物理删派生行**。
    /// 因此若随后业务删除事务回滚/失败，存活会话的取消 run 仍能正常 `on_finish` 写 `RunInterrupted`
    /// 终态行、发终态帧（SSE 正常收终态关流），原有 `pending` steer 也原样保留不丢。真实取消存储错
    /// 直接返回 Err 中止 purge（此时业务表尚未开始删除，可安全重试）。
    pub async fn hard_delete_session_cleanup(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<()> {
        let non_terminal = self
            .runs
            .list(self.active_filter(tenant_id, session_id).limit(512))
            .await
            .map_err(|e| adk_to_app(&e))?;
        for r in &non_terminal {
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
        Ok(())
    }

    /// High-1（复审 #1 1c 修法 1）：`purge` **事务 commit 之后** `after` 钩子（会话行已物理删除）：
    /// - 幂等二扫非终态行再 `request_cancel`（覆盖 `before`→commit 窗口新漏入的 `Queued` 行），并对
    ///   该会话行 `mark_terminal_skipped`（`ON CONFLICT DO NOTHING` 不覆盖已存在标记）防迟到 `on_finish`
    ///   残留任何重复动作（`emit_terminal_once` 自身的 `session_row_exists==false` 分支同样兜底）；
    /// - 物理删除该会话 `adk_native_steer_inbox`、框架 `adk_approval_pending`、框架 `adk_approval_decisions`
    ///   派生行；错误上抛由 `session::purge` 记告警（不回滚已提交删除，下次清理/GC 仍可兜底）。
    pub async fn post_hard_delete_session_cleanup(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<()> {
        let session_runs = self
            .runs
            .list(
                RunFilter::default()
                    .queue(self.config.queue.clone())
                    .app_name(tenant_id.to_string())
                    .session_id(session_id.to_string())
                    .limit(1024),
            )
            .await
            .map_err(|e| adk_to_app(&e))?;
        for r in &session_runs {
            if !r.state.is_terminal()
                && let Err(e) = self.runs.request_cancel(&r.run_id).await
            {
                tracing::warn!(run_id = %r.run_id, error = %e.message, "硬删 after 二扫取消返回错误");
            }
            let biz = r
                .input
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or(&r.run_id);
            let key = format!("native-terminal:{}:{biz}", r.queue);
            if let Err(e) = self
                .stores
                .steer
                .mark_terminal_skipped(&key, session_id)
                .await
            {
                tracing::warn!(run_id = %r.run_id, error = %e, "硬删 after 跳过标记写入失败");
            }
        }
        self.stores.steer.delete_session_derived(session_id).await?;
        if let Some(w) = self
            .local_heartbeat
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            w.heartbeat_now();
        }
        Ok(())
    }

    /// A2 批删桥（`delete_tenant` / `delete_account` 的 raw SQL 批量 `DELETE FROM sessions`
    /// ——绕过 `SessionService::purge`，须显式接桥否则 native 派生表留孤儿行）：
    /// 事务**开始前**对每个待删会话执行单会话 `before` 语义（取消 native 非终态 run +
    /// 本地 `heartbeat_now`，不做不可逆物理删——业务事务仍可能回滚）。
    /// 任一会话取消失败即上抛中止整批删除（业务表一行未删、可安全重试）。
    /// 语义与单会话 `hard_delete_session_cleanup` 完全同源（逐会话复用，绝不另写一套）。
    pub async fn hard_delete_sessions_cleanup(&self, sessions: &[(Uuid, Uuid)]) -> AppResult<()> {
        for (tenant_id, session_id) in sessions {
            self.hard_delete_session_cleanup(*tenant_id, *session_id)
                .await?;
        }
        Ok(())
    }

    /// A2 批删桥：事务**提交后**（会话行已物理删除）对每个已删会话执行单会话 `after`
    /// 语义（幂等二扫取消 + `mark_terminal_skipped` 防迟到 `on_finish` + 物理清
    /// `adk_native_steer_inbox` / 框架 `adk_approval_pending` / `adk_approval_decisions`）。
    /// 逐会话尽力而为：单会话失败不影响其余会话清理，最后把失败清单上抛由调用方记告警
    ///（不回滚已提交的业务删除，残留行由 GC / 对账兜底）。
    pub async fn post_hard_delete_sessions_cleanup(
        &self,
        sessions: &[(Uuid, Uuid)],
    ) -> AppResult<()> {
        let mut failures: Vec<String> = Vec::new();
        for (tenant_id, session_id) in sessions {
            if let Err(e) = self
                .post_hard_delete_session_cleanup(*tenant_id, *session_id)
                .await
            {
                // AppError 的 Display 对 Database/Internal 脱敏——此处失败清单只作
                // 告警面（不透给客户端），细节由 warn 日志的 `error = %e` 留痕。
                failures.push(format!("{session_id}: {e}"));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(AppError::Database(format!(
                "{} 个会话的 native 派生行清理失败：{}",
                failures.len(),
                failures.join("; ")
            )))
        }
    }

    /// A3：本队列终态 run 行按保留期分批 GC（显式 `queue` 过滤）。
    ///
    /// **绝不调用框架 `.prune()`**——其 SQL 无 queue 过滤，会误删 legacy `attended`
    /// 与 goal/subagent `tasks` 队列的行（蓝图 §2.3 R-2）。只删 `queue = self.queue`
    /// 且 `state IN ('completed','failed','cancelled')` 且 `updated_at_us` 早于
    /// `config.finished_retain`（默认 7 天）的行，每批 `LIMIT 500` 循环到删完或达
    /// 单轮上限（余量留待下轮 reconcile）。native 关闭时零动作（reconcile 循环本身
    /// 也只在 native 装配后才启动；P5 起无 enabled 开关——装配即恒真）。返回本轮删除行数。
    pub async fn gc_finished_runs(&self) -> AppResult<u64> {
        let retain_us = i64::try_from(self.config.finished_retain.as_micros())
            .unwrap_or(i64::MAX)
            .max(0);
        let cutoff = chrono::Utc::now()
            .timestamp_micros()
            .saturating_sub(retain_us);
        self.stores
            .steer
            .gc_finished_runs(&self.config.queue, cutoff, GC_FINISHED_RUNS_MAX_ROUNDS)
            .await
    }

    /// P3 M-P1-4：steer 收件箱卫生对账（常驻 reconcile 与活跃桥 tick 共用同一
    /// `SteerBridge` 口径）——① 超期 `dispatched` 按 `durable_run_id:lease_epoch`
    /// 判活回收；② 无活跃 run 会话滞留 `pending` 兜底转 follow-up。与活跃桥内
    /// tick 的互斥：pending CAS 认领（谁先抢到谁处理）+ `SteeringMarker` 去重 +
    /// `steer-returned:{steer_id}` 幂等键防双投。返回 `(回收数, 转投数)`。
    pub async fn reconcile_steer_hygiene(&self) -> AppResult<(usize, usize)> {
        let bridge = self.steer_bridge();
        let reclaimed = bridge.reclaim_stale_dispatched().await;
        let converted = bridge.followup_pending_without_active_run().await;
        Ok((reclaimed, converted))
    }

    /// P3 R2-1：单会话「节点内存宽视图 ↔ 共享审批面」对账——宽视图 open 条目在
    /// 共享面（框架 SQL pending + 业务窄表）已消失或已决时收口（withdraw + 清条目），
    /// 使 `GET /approvals` 三节点视图一致（跨节点已决/已清后执行节点不再出幽灵卡）。
    /// http-api 审批列表路由在列表前调用（查询时点收敛）。**仅 native 会话参与**
    /// （本 native 队列确有该会话 run 行）——goal/subagent 无人值守轮的 governed
    /// 停靠同驻宽视图但框架面是 gate 内存态，误对账会收活卡。返回收口条数。
    pub async fn reconcile_session_wide_view(&self, session_id: Uuid) -> AppResult<u64> {
        let Some(store) = self.deps.approvals.as_ref() else {
            return Ok(0);
        };
        if !self.native_session_has_rows(session_id).await? {
            return Ok(0);
        }
        tools::ApprovalStore::reconcile_session_wide_view(
            store.as_ref(),
            session_id,
            self.stores.approvals.as_ref(),
        )
        .await
    }

    /// P3 R2-1 常驻兜底：全节点宽视图幽灵对账——先枚举宽视图会话（`wide_view_sessions`），
    /// 仅对 native 会话（本队列有 run 行）逐会话对账，最多 `max_sessions` 个/轮。
    pub async fn reconcile_ghost_approvals(&self, max_sessions: usize) -> AppResult<u64> {
        let Some(store) = self.deps.approvals.as_ref() else {
            return Ok(0);
        };
        let sessions = tools::ApprovalStore::wide_view_sessions(store.as_ref()).await;
        let mut total = 0u64;
        for session_id in sessions.into_iter().take(max_sessions.max(1)) {
            match self.native_session_has_rows(session_id).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    tracing::debug!(
                        session_id = %session_id,
                        error = %e,
                        "宽视图对账预过滤查询失败，本会话本轮跳过"
                    );
                    continue;
                }
            }
            match tools::ApprovalStore::reconcile_session_wide_view(
                store.as_ref(),
                session_id,
                self.stores.approvals.as_ref(),
            )
            .await
            {
                Ok(n) => total += n,
                Err(e) => {
                    tracing::debug!(
                        session_id = %session_id,
                        error = %e,
                        "宽视图幽灵对账（会话）失败下轮重试"
                    );
                }
            }
        }
        Ok(total)
    }

    /// 本 native 队列是否确有该会话的 run 行（任意状态，含终态——native 会话的
    /// 判据：取消/收尾后的幽灵对账仍需 run 行在场；历史行 GC 后会话不再参与）。
    async fn native_session_has_rows(&self, session_id: Uuid) -> AppResult<bool> {
        let rows = self
            .runs
            .list(
                RunFilter::default()
                    .queue(self.config.queue.clone())
                    .session_id(session_id.to_string())
                    .limit(1),
            )
            .await
            .map_err(|e| adk_to_app(&e))?;
        Ok(!rows.is_empty())
    }

    fn steer_bridge(&self) -> SteerBridge {
        SteerBridge {
            deps: self.deps.clone(),
            stores: self.stores.clone(),
            slice_runs: self.runs.clone(),
            config: self.config.clone(),
        }
    }

    /// P2：按前端寻址键（`function_call_id`）回填审批决定——**native 审批分流主入口**。
    ///
    /// `call_id ↔ (session_id, fingerprint)` 映射（任务要求）：框架 `ApprovalStore` 的
    /// pending 行按 fingerprint 键控、但 `ToolConfirmationRequest.function_call_id` 随
    /// `request` 列一并存——故 `pending(scope)` 按 `function_call_id` 精确反查即得该调用
    /// 自己的 fingerprint（不同工具 / 不同参数指纹天然不同，绝不串卡）。
    ///
    /// 双视图写（与 legacy 双视图联动桥同构，两处各按各的消费面闭环；P2 返工后顺序）：
    /// ① 业务窄表 `decide_by_call` 的 CAS（`decision_json IS NULL`）先行原子占位（并发
    ///    重复 approve 恰一赢家；卡片随 `inbox_by_session` 立即消失，绝不留幽灵卡）——
    ///    `ask_user` 等工具内确认经 `hold_or_take_decision` 的 `take_decision` 消费文本/理由；
    /// ② 框架 SQL `ApprovalStore::decide`（清 pending + 写 decision）——恢复扫描门槛
    ///    `has_decision` 转真阳性命中、governed 路径 `take_approval` 单次消费；失败回滚
    ///    窄表 claim（恢复未决可重试）；
    /// ③ `wake` 停靠 run（H-2 语义：只 wake checkpoint 含该指纹的 Waiting 行；wake 失败
    ///    返回 Err 由 `reconcile_approved_waits` 对账补偿——窄表已决 + 框架决定在 → 补唤醒）。
    ///
    /// 幂等/防重放：`pending` 反查（不在 pending = 已决/已消费）与窄表 CAS 双闸 → 返回
    /// `Ok(false)`，**绝不重建 decision 行**（H-2 核心）。返回 `false` 时调用方回落
    /// legacy 双寻址路径（历史 legacy 会话零改动）。
    pub async fn approve_by_call(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        call_id: &str,
        decision: &tools::ApprovalDecision,
    ) -> AppResult<bool> {
        let scope = ApprovalScope::new(
            tenant_id.to_string(),
            owner_user_id.to_string(),
            session_id.to_string(),
        );
        // ① call_id → fingerprint 精确反查（native 审批面在场判据）。
        let pending = self
            .stores
            .approvals
            .pending(&scope)
            .await
            .map_err(|e| adk_to_app(&e))?;
        let Some(entry) = pending
            .iter()
            .find(|p| p.request.function_call_id.as_deref() == Some(call_id))
        else {
            return Ok(false); // 不在 native 审批面（legacy 会话 / 已消费 / 已决）
        };
        let fingerprint = entry.fingerprint.clone();
        // ② 窄决定 → 框架 ToolApproval（answer 文本 / Deny reason 经 message 承载，
        //    与 approval 域 `tool_approval_of` 同一映射口径——模型可见）。
        let tool_approval = match decision {
            tools::ApprovalDecision::Approve { answer } => {
                let mut a = ToolApproval::approve();
                if let Some(text) = answer {
                    a = a.with_message(text.clone());
                }
                a
            }
            tools::ApprovalDecision::Deny { reason } => {
                ToolApproval::deny().with_message(reason.clone())
            }
        };
        // ③ P2 并发幂等（PLAUSIBLE-1 收口）：先以业务窄表 `decide_by_call` 的 CAS
        //    （`WHERE decision_json IS NULL`）作原子占位——同一张卡被多节点并发 approve
        //    时恰一个赢家（其余 CAS 落 0 行 → false → 调用方 4101 幂等回执），消灭
        //    「pending 前置检查 → decide」窗口双 200 竞态。窄表无该 call 行（窄投影
        //    失败/纯框架形态）→ 留痕后回退框架单面决定（旧行为兜底）；CAS 失败但行
        //    仍在（已决/输家/迟到重试）→ false 幂等。
        if let Some(store) = self.deps.approvals.as_ref() {
            // F2 批准事实传导登记：恢复重入的 wrapper take_decision 窄取空时
            // （窄行清场窗口/竞态丢失）经 grant 兜底取回批准事实并执行。
            store.register_resume_grant(call_id, &decision.clone());
            match store.decide_by_call(call_id, decision.clone()).await {
                Ok(true) => {}
                Ok(false) => match store.ownership_by_call(call_id).await {
                    Ok(None) => tracing::warn!(
                        session_id = %session_id,
                        call_id = %call_id,
                        "审批窄表无该 call 行（窄投影缺席），回退框架单面决定"
                    ),
                    Ok(Some(_)) => return Ok(false),
                    Err(e) => tracing::warn!(
                        session_id = %session_id,
                        call_id = %call_id,
                        error = %e,
                        "审批窄表归属复核失败，回退框架单面决定"
                    ),
                },
                Err(e) => tracing::warn!(
                    session_id = %session_id,
                    call_id = %call_id,
                    error = %e,
                    "native 审批窄表回填失败（继续写框架决定面）"
                ),
            }
        }
        // ④ 框架面：decide（清 pending + 写 decision）。失败时回滚窄表 claim 恢复未决
        //    （pending 仍在 → 客户端可重试；绝不让「窄已决/框架无决定」撕裂）。
        if let Err(e) = self
            .stores
            .approvals
            .decide(&scope, &fingerprint, tool_approval)
            .await
        {
            if self.deps.approvals.is_some() {
                self.revert_narrow_claim(call_id, decision).await;
            }
            return Err(adk_to_app(&e));
        }
        // ⑤ wake 停靠 run（H-2：decide 成功但 wake 失败 → 返回 Err，双决定均已落库，
        //    由 `reconcile_approved_waits` 周期补偿；客户端重试因 pending 已清/窄表已决
        //    幂等返回 false → 4101，绝不重复写决定）。
        self.wake_matching_park(&scope, &fingerprint).await?;
        Ok(true)
    }

    /// F2 定点（QA item226）回落回填：`approve_by_call` 返回 false（框架 SQL
    /// `adk_approval_pending` 缺席该 call 的形态——O1 停靠落位前批准窗口等）时，
    /// native 会话的窄表未决卡片原先经 `decide_native`（内存宽视图 decide +
    /// apply 内 wake 先行）→ 窄决定后写——恢复 attempt 的工具重入在窄决定落库前
    /// 取空 → 再停靠，框架 action ledger 留下 held-key begun-no-outcome 记录，
    /// 后续 resume 重派被确定性防重护栏 `outcome_unknown` 拒绝 → **批准后永不执行**。
    ///
    /// 本方法与 `approve_by_call` ③④⑤ 同序的纯 SQL 回填：调用方已先写窄决定 →
    /// 此处按 call_id 反查框架 pending 指纹 → SQL decide → wake。pending 缺席
    /// （真·停靠落位前批准窗口）→ false 留痕（决定仅在窄表，由 UI 契约
    /// `start('')` 重挂收敛——O1 既有口径）。
    pub async fn approve_sql_backfill(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        call_id: &str,
        decision: &tools::ApprovalDecision,
    ) -> AppResult<bool> {
        let scope = ApprovalScope::new(
            tenant_id.to_string(),
            owner_user_id.to_string(),
            session_id.to_string(),
        );
        let pending = self
            .stores
            .approvals
            .pending(&scope)
            .await
            .map_err(|e| adk_to_app(&e))?;
        let found = pending
            .iter()
            .find(|p| p.request.function_call_id.as_deref() == Some(call_id))
            .map(|entry| entry.fingerprint.clone());
        let fingerprint = match found {
            Some(fingerprint) => fingerprint,
            None => {
                // pending 缺席重建（O1 停靠落位前批准窗口/审计面形态）：transcript
                // held 请求携带完整 ToolConfirmationRequest
                // （function_call_id/acting/origin/args），指纹与恢复扫描同源——
                // 补登记后 SQL 决定才落在恢复扫描（has_decision 精确查 decisions 行）
                // 可见的面，held call 才会派发。
                let session = self
                    .deps
                    .sessions
                    .get_for_identity(&identity_of(tenant_id, owner_user_id, session_id)?)
                    .await
                    .map_err(|e| adk_to_app(&e))?;
                let held = super::executor::all_held_calls(&session.events().all())
                    .into_iter()
                    .find(|h| h.request.function_call_id.as_deref() == Some(call_id))
                    .map(|h| h.request);
                let Some(request) = held else {
                    tracing::warn!(
                        session_id = %session_id,
                        call_id = %call_id,
                        "SQL 审批面与 transcript held 均无该 call（停靠落位前批准窗口最早段）——决定仅落窄表，由 start('') 重挂收敛"
                    );
                    return Ok(false);
                };
                tracing::info!(
                    session_id = %session_id,
                    call_id = %call_id,
                    "SQL 审批面 pending 缺席：已从 transcript held 请求重建登记（F2 回落回填）"
                );
                self.stores
                    .approvals
                    .record_pending(&scope, &request)
                    .await
                    .map_err(|e| adk_to_app(&e))?;
                request.fingerprint()
            }
        };
        let tool_approval = match decision {
            tools::ApprovalDecision::Approve { answer } => {
                let mut a = ToolApproval::approve();
                if let Some(text) = answer {
                    a = a.with_message(text.clone());
                }
                a
            }
            tools::ApprovalDecision::Deny { reason } => {
                ToolApproval::deny().with_message(reason.clone())
            }
        };
        self.stores
            .approvals
            .decide(&scope, &fingerprint, tool_approval)
            .await
            .map_err(|e| adk_to_app(&e))?;
        self.wake_matching_park(&scope, &fingerprint).await?;
        Ok(true)
    }

    /// 回滚窄表 CAS claim（框架 `decide` 失败时）：仅当行仍持本次写入的决定载荷时
    /// 恢复未决（decision_json/decided_at 置 NULL），使客户端重试可再次占位。
    async fn revert_narrow_claim(&self, call_id: &str, decision: &tools::ApprovalDecision) {
        // delta W-2 纵深防御：回滚同步清 resume grant（③ 登记于 decide_by_call
        // 之前）——④ 失败时决定面整体还原为未决，残留 grant 会让被提前唤醒的
        // 恢复重入在窄行未决时经兜底取回批准事实执行（HTTP 500 仍执行工具）
        if let Some(store) = self.deps.approvals.as_ref() {
            store.remove_resume_grant(call_id);
        }
        let Ok(payload) = serde_json::to_string(decision) else {
            return;
        };
        let res = db_entities::approval_pending::Entity::update_many()
            .col_expr(
                db_entities::approval_pending::Column::DecisionJson,
                sea_orm::sea_query::Expr::value(None::<String>),
            )
            .col_expr(
                db_entities::approval_pending::Column::DecidedAt,
                sea_orm::sea_query::Expr::value(None::<chrono::DateTime<chrono::Utc>>),
            )
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(call_id))
            .filter(db_entities::approval_pending::Column::DecisionJson.eq(payload))
            .exec(self.deps.db.conn())
            .await;
        match res {
            Ok(r) if r.rows_affected > 0 => tracing::warn!(
                call_id = %call_id,
                "框架审批 decide 失败：窄表 claim 已回滚为未决（客户端可重试）"
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!(
                call_id = %call_id,
                error = %e,
                "框架审批 decide 失败且窄表 claim 回滚失败"
            ),
        }
    }

    /// P2：审批恢复（前端 approve 后的空文本 `POST /run`）目标解析。
    ///
    /// 返回该会话当前 native 非终态 run（Queued/Running/Waiting）——前端 resume 链
    /// 不新建 run（同 `concurrency_key` 会被 `OnConflict::Reject` 拒），而是挂回这条
    /// durable run 的 SSE 流；`Waiting` 且已有决定时补 `wake`（approve 端点 wake 失败
    /// 的兜底收敛，H-2 对账同语义、幂等）。
    pub async fn resume_target(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<Option<NativeRunStatus>> {
        let st = self.run_status(tenant_id, session_id).await?;
        if !st.has_active_row {
            return Ok(None);
        }
        // 停靠且尚未唤醒：有决定才补 wake（无决定时保持停靠，绝不空转一轮）。
        if matches!(st.state, Some(RunState::Waiting))
            && let Ok(n) = self.reconcile_approved_waits().await
            && n > 0
        {
            tracing::debug!(session_id = %session_id, woken = n, "审批恢复：补 wake 停靠 run");
        }
        Ok(Some(st))
    }

    /// P2 D-P2-4：空文本 `POST /run` 在**无在途 run** 时的判定——该会话是否仍有未消费的
    /// 框架审批决定（`adk_approval_decisions`）。为真 = 仍有挂起调用等在下一轮
    /// `RESUME HELD CALLS` 里被消费（「分先后批准」形态：上一 resume 轮已收尾、第二个
    /// 决定需新一轮 run）→ 允许新建 resume run；为假 = 本轮已收尾，调用方返回空流、
    /// **绝不 submit 空用户轮新 run**（防模型收到空消息多产一轮）。
    ///
    /// 框架决定行在消费后由 executor 运行尾 `gc_consumed_decisions` 清除（inline 确认）或
    /// 由 governed `take_approval` 消费（governed 路径），故稳态下「有决定行」⇔「有待
    /// resume 的挂起调用」；残留窗口内最坏多起一轮空 resume 也只是重派挂起调用。
    pub async fn has_pending_approval_resume(&self, session_id: Uuid) -> AppResult<bool> {
        Ok(self
            .stores
            .steer
            .count_session_decisions(session_id)
            .await?
            > 0)
    }

    /// P2-A2：会话最近一条**终态** native run 的业务 id（`input.run_id`，与 SSE
    /// 帧同键）。空 resume 链 0 帧窗口的合成 `RunFinished` 依据（订阅竞态：恢复
    /// run 已在 SSE 订阅建立前跑完并发布终态，bus 无回放——前端收 0 帧流）；
    /// 无终态 run 返回 None（窗口外场景维持空 EOF 不变）。runs 列表 oldest
    /// first，取末位即最近终态。
    pub async fn last_terminal_run_biz_id(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<Option<String>> {
        let list = self
            .runs
            .list(
                RunFilter::default()
                    .queue(self.config.queue.clone())
                    .app_name(tenant_id.to_string())
                    .session_id(session_id.to_string())
                    .states([RunState::Completed, RunState::Failed, RunState::Cancelled]),
            )
            .await
            .map_err(|e| adk_to_app(&e))?;
        Ok(list.last().and_then(|r| {
            r.input
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        }))
    }

    pub async fn steer(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        text: String,
        attachments: Vec<attachments::AttachmentInput>,
    ) -> AppResult<String> {
        // 期B B3 steer 多模态：文本与附件至少其一非空（纯图 steer 合法——
        // 「把这个标注一下」式补图常不带字）。
        if text.trim().is_empty() && attachments.is_empty() {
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
        let payload = super::stores::steer_attachments_payload(&attachments);
        self.stores
            .steer
            .enqueue(
                tenant_id,
                owner_user_id,
                session_id,
                &text,
                payload.as_deref(),
            )
            .await
    }

    pub async fn subscribe_session(
        &self,
        session_id: Uuid,
    ) -> AppResult<mpsc::Receiver<wire::SseEvent>> {
        self.frames.subscribe_session(session_id).await
    }
}

/// 装配产物句柄（server-core `DomainServices` / http-api `Inner` / `ClusterRouter` 共用）：
/// `control` 与 `gate` 保证 handler 与中间件调同一 `gate.use_native` 谓词。
#[derive(Clone)]
pub struct NativeRuntime {
    pub control: Arc<NativeControlPlane>,
    pub gate: Arc<NativeAdmissionGate>,
    /// 执行节点为 `Some`；纯控制面/API-only 节点（本切片测试的远端接入节点 B）为 `None`。
    pub worker: Option<Arc<NativeWorker>>,
    pub slice_runs: Arc<SliceRunStore>,
}

/// 后台幂等对账任务：周期执行 H-2 wake 对账与 M-2 EXHAUST 终态 sweep；随 `shutdown` 干净退出。
pub fn spawn_native_reconcile_loop(
    control: Arc<NativeControlPlane>,
    interval: Duration,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval.max(Duration::from_millis(100)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_gc = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    if let Err(e) = control.reconcile_approved_waits().await {
                        tracing::debug!(error = %e, "native approve wake 对账失败下轮重试");
                    }
                    if let Err(e) = control.sweep_exhaust_failures().await {
                        tracing::debug!(error = %e, "native EXHAUST sweep 失败下轮重试");
                    }
                    // P3 M-P1-4①②：超期 dispatched epoch 判活回收 + 无活跃 run 会话
                    // 滞留 pending 兜底转 follow-up（带 LIMIT 分批；与活跃桥 tick 幂等互斥）。
                    match control.reconcile_steer_hygiene().await {
                        Ok((r, f)) if r > 0 || f > 0 => {
                            tracing::debug!(reclaimed = r, followups = f, "steer 收件箱卫生对账完成")
                        }
                        Ok(_) => {}
                        Err(e) => tracing::debug!(error = %e, "steer 收件箱卫生对账失败下轮重试"),
                    }
                    // P3 R2-1：宽视图幽灵对账（跨节点已决/已清后执行节点不再显示幽灵卡）。
                    if let Err(e) = control.reconcile_ghost_approvals(64).await {
                        tracing::debug!(error = %e, "宽视图幽灵对账失败下轮重试");
                    }
                    // M-P1-3①：每小时跑一次轻量 GC（7 天保留期，分批 SQL LIMIT 500），
                    // 绝不清 `adk_runs`（框架 prune 无 queue 过滤会误伤 legacy/tasks）。
                    if last_gc.elapsed() >= Duration::from_secs(3600) {
                        let cutoff = chrono::Utc::now().timestamp_micros()
                            - Duration::from_secs(7 * 24 * 3600).as_micros().min(i64::MAX as u128) as i64;
                        if let Err(e) = control
                            .stores
                            .steer
                            .gc_expired_marks_and_steer(cutoff)
                            .await
                        {
                            tracing::debug!(error = %e, "native 标记/steer 表周期 GC 失败下小时重试");
                        }
                        // A3：本队列（`attended-native`）终态 run 行按保留期分批 GC
                        // ——显式 queue 过滤，绝不调用框架无 queue 过滤的 `.prune()`，
                        // 也绝不碰 legacy `attended` / goal `tasks` 队列。
                        match control.gc_finished_runs().await {
                            Ok(n) if n > 0 => {
                                tracing::debug!(deleted = n, "native 终态 run 行周期 GC 完成")
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::debug!(error = %e, "native 终态 run 行 GC 失败下小时重试")
                            }
                        }
                        last_gc = tokio::time::Instant::now();
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn fake_run(state: RunState) -> adk_core::RunRecord {
        let mut r = adk_core::RunRecord::queued(
            "dur-1",
            NewRun::new(
                "q",
                "app",
                "user",
                NATIVE_TARGET,
                json!({"run_id": "biz-1"}),
            ),
            Utc::now(),
        );
        r.state = state;
        r
    }

    #[test]
    fn on_finish_state_authority_never_emits_runfinished_for_cancelled_or_failed() {
        let row = row_lifecycle(EventKind::RUN_FINISHED, "biz-1", None);
        let bad_outbox = PendingTerminal {
            epoch: 1,
            row,
            sse: wire::SseEvent::RunFinished {
                run_id: "biz-1".into(),
            },
        };
        let cancelled = fake_run(RunState::Cancelled);
        let out1 =
            match synthesize_terminal_from_state(&cancelled, "biz-1", Some(bad_outbox.clone())) {
                Some(v) => v,
                None => panic!("Cancelled 必须有合成终态帧"),
            };
        assert!(
            matches!(out1.1, wire::SseEvent::RunInterrupted { .. }),
            "Cancelled 绝不发 RunFinished"
        );

        let failed = fake_run(RunState::Failed);
        let mut failed_rec = failed;
        failed_rec.error = Some("boom".into());
        let out2 = match synthesize_terminal_from_state(&failed_rec, "biz-1", Some(bad_outbox)) {
            Some(v) => v,
            None => panic!("Failed 必须有合成终态帧"),
        };
        assert!(
            matches!(out2.1, wire::SseEvent::RunError { .. }),
            "Failed 绝不发 RunFinished，改发 RunError"
        );
    }

    /// P2-B1/B2 Held 豁免判据锁定：Waiting+非 AwaitingApproval checkpoint = 回队
    /// 停靠（不发 Held）；审批停靠（AwaitingApproval）恒发；非 Waiting 恒 false。
    #[test]
    fn waiting_record_is_requeue_form_discriminates_park_from_requeue() {
        // fresh claim 回队：checkpoint=None → 回队形态。
        let requeued = fake_run(RunState::Waiting);
        assert!(waiting_record_is_requeue_form(&requeued));
        // 恢复 claim 回队（Session checkpoint 原样保留）→ 回队形态。
        let mut resumed = fake_run(RunState::Waiting);
        resumed.checkpoint = Some(adk_core::RunCheckpointRef::Session {
            session_id: "s".into(),
            invocation_id: None,
        });
        assert!(waiting_record_is_requeue_form(&resumed));
        // 审批停靠：AwaitingApproval checkpoint + not_before=None → 非回队（Held 恒发）。
        let mut parked = fake_run(RunState::Waiting);
        parked.checkpoint = Some(adk_core::RunCheckpointRef::AwaitingApproval {
            session_id: "s".into(),
            invocation_id: None,
            fingerprints: vec!["fp".into()],
            expires_at: None,
        });
        assert!(!waiting_record_is_requeue_form(&parked));
        // F2：审批恢复轮被 B2 租约等待超限重排（AwaitingApproval + not_before=Some）
        // → 回队形态（绝不重复发 Held——approve 已消费，卡已收口）。
        let mut approval_requeued = parked.clone();
        approval_requeued.not_before = Some(Utc::now());
        assert!(waiting_record_is_requeue_form(&approval_requeued));
        // 非 Waiting 恒 false。
        assert!(!waiting_record_is_requeue_form(&fake_run(
            RunState::Running
        )));
    }
}
