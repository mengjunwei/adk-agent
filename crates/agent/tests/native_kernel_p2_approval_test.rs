//! P2 原生审批闭环（agent 层）：park 挂起 → 业务窄表审批卡 → Held 挂起帧 → REST
//! 回填（`NativeControlPlane::approve_by_call`）→ wake 恢复 → 获批工具恰执行 1 次 /
//! 拒绝 0 次。全离线假模型，零外部 LLM API。
//!
//! 覆盖任务 §四.1 的 agent 侧断言面：窄表卡片字段齐 + callId 精确对应、恢复前工具
//! 0 执行、deny 0 执行且模型收到拒绝、重复 approve 幂等不重建 decision、多工具并发
//! 确认卡片独立不串卡、挂起期硬删会话卡片清理且不复活。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{
    ApprovalScope, ClaimedRun, DurableRunStore, Enqueued, ErrorCategory, ErrorComponent, Llm,
    NewRun, OnConflict, RunCheckpointRef, RunFilter, RunOutcome, RunRecord, RunState, ToolApproval,
    ToolConfirmationRequest, ToolContext, ToolEffect,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use agent::native_kernel::{NativeControlPlane, NativeStores, SliceRunStore};
use harness::*;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 夹具辅助
// ---------------------------------------------------------------------------

/// 业务窄表 `approval_pending` 中本会话的卡片（含已决行——卡片消失口径看
/// `decision_json`，与 `inbox_by_session` 只列未决行同源）。
async fn narrow_rows(
    fx: &ClusterFixture,
    session: Uuid,
) -> Vec<db_entities::approval_pending::Model> {
    db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(session))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查窄表卡片失败：{e}"))
}

/// 未决卡片（`decision_json IS NULL`）——`GET /api/sessions/{id}/approvals` 的可见集。
async fn open_narrow_rows(
    fx: &ClusterFixture,
    session: Uuid,
) -> Vec<db_entities::approval_pending::Model> {
    narrow_rows(fx, session)
        .await
        .into_iter()
        .filter(|m| m.decision_json.is_none())
        .collect()
}

fn scope_of(tenant: Uuid, owner: Uuid, session: Uuid) -> ApprovalScope {
    ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string())
}

/// 一个「需确认」计数工具 + 一个「免确认」计数工具的工具集。
fn two_tool_registry(
    danger: Arc<AtomicUsize>,
    prep: Arc<AtomicUsize>,
    danger_name: &str,
) -> Arc<dyn adk_core::Toolset> {
    build_registry(vec![
        Arc::new(CountedApprovalTool {
            name: danger_name.into(),
            require_confirm: true,
            calls: danger,
        }),
        Arc::new(CountedApprovalTool {
            name: "prep_step".into(),
            require_confirm: false,
            calls: prep,
        }),
    ])
}

/// 收集到下一条终态帧（park 的 Held 与恢复轮的 RunFinished 各收一次）。
async fn next_terminal(
    rx: &mut tokio::sync::mpsc::Receiver<wire::SseEvent>,
) -> Vec<wire::SseEvent> {
    collect_until_terminal(rx, Duration::from_secs(20)).await
}

// ---------------------------------------------------------------------------
// ① 挂起 → 卡片 → Held 帧 → 恢复前 0 执行 → approve → 恰执行 1 次
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_park_projects_card_and_approve_executes_tool_exactly_once() {
    let danger = Arc::new(AtomicUsize::new(0));
    let prep = Arc::new(AtomicUsize::new(0));
    let toolset = two_tool_registry(Arc::clone(&danger), Arc::clone(&prep), "danger_step");
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));

    // 脚本：第 1 拍发出需确认工具调用 → 挂起；恢复轮消费决定后模型收尾。
    let llm = Arc::new(ScriptedLlm::new(
        "p2-park-approve",
        vec![
            ScriptedResponse::function_call("danger_step", serde_json::json!({"step": 1})),
            ScriptedResponse::text("approved-and-done"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        stores_a.clone(),
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );

    let stores_b = fx.stores().await;
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-p2-approve", "执行危险操作");
    let sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    // ── 挂起帧：legacy 同形 `RunInterrupted{reason: RUN_HELD_REASON}`（前端据此弹卡关流）──
    let events = next_terminal(&mut bus_b).await;
    let held = events
        .iter()
        .find_map(|e| match e {
            wire::SseEvent::RunInterrupted { run_id, reason } => {
                Some((run_id.clone(), reason.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("park 必须发 RunInterrupted：{events:?}"));
    assert_eq!(held.0, "biz-p2-approve", "挂起帧 run_id = 业务 run_id");
    assert_eq!(
        held.1,
        wire::RUN_HELD_REASON,
        "挂起帧 reason 必须是 legacy 同款稳定标记（前端据此区分审批挂起与异常失败）"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::ApprovalRequested { .. })),
        "必须同时下发 approval_requested（前端审批卡）：{events:?}"
    );

    // ── run 行：Waiting + AwaitingApproval checkpoint（fingerprints 精确）──
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing run"));
    assert_eq!(rec.state, RunState::Waiting, "park 必须落 Waiting");
    let fps = match &rec.checkpoint {
        Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. }) => fingerprints.clone(),
        other => panic!("checkpoint 必须是 AwaitingApproval：{other:?}"),
    };
    assert_eq!(fps.len(), 1, "单个 held 调用一个指纹：{fps:?}");

    // ── 框架 SQL ApprovalStore：pending 在册，恢复前 0 执行 ──
    let scope = scope_of(tenant, owner, session);
    let pending = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert_eq!(pending.len(), 1, "框架 pending 恰 1 条：{pending:?}");
    assert_eq!(
        pending[0].fingerprint, fps[0],
        "checkpoint 指纹 = pending 指纹"
    );
    let call_id = pending[0]
        .request
        .function_call_id
        .clone()
        .unwrap_or_else(|| panic!("pending 必须带 function_call_id（call_id↔fingerprint 映射源）"));
    assert_eq!(
        pending[0].request.tool_name, "danger_step",
        "pending 的工具名必须精确"
    );
    assert_eq!(danger.load(Ordering::SeqCst), 0, "恢复前需确认工具 0 执行");

    // ── 业务窄表卡片：字段齐 + callId 精确对应（前端 GET /approvals 数据源）──
    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 1, "窄表未决卡片恰 1 条：{cards:?}");
    let card = &cards[0];
    assert_eq!(
        card.function_call_id, call_id,
        "卡片 callId 与 pending 精确对应"
    );
    assert_eq!(card.session_id, session);
    assert_eq!(card.tenant_id, tenant);
    assert_eq!(card.owner_user_id, owner);
    assert_eq!(
        card.run_id, "biz-p2-approve",
        "卡片 run_id = 业务 run_id（前端寻址）"
    );
    assert_eq!(card.tool, "danger_step");
    assert!(
        !card.preview.is_empty(),
        "卡片 preview 必须非空（参数预览）"
    );
    assert!(
        card.decision_json.is_none(),
        "未决卡片 decision_json 必须为空"
    );

    // ── 挂起期 run_status 不报 running（前端不转圈；卡片由 GET /approvals 恢复）──
    let st = control_b
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st: {e}"));
    assert!(!st.running, "挂起（Waiting）不得报 running=true：{st:?}");
    assert!(st.has_active_row, "Waiting 仍是活跃行（resume 挂流判据）");

    // ── 回填（approve_by_call：call_id 精确寻址）──
    let applied = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("approve_by_call: {e}"));
    assert!(applied, "合法 approve 必须受理");
    assert_eq!(
        decision_rows(&stores_b, &fps[0]).await,
        1,
        "框架 decision 已落（单次）"
    );
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "已点卡片必须从未决集消失（绝不留幽灵卡）"
    );

    // ── 恢复：wake → worker 认领 → 获批工具恰执行 1 次 → RunFinished ──
    let events2 = next_terminal(&mut bus_b).await;
    assert!(
        events2
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "恢复轮必须以 RunFinished 收尾（真终态不得被挂起行吞掉）：{events2:?}"
    );
    assert_eq!(danger.load(Ordering::SeqCst), 1, "获批工具恰执行 1 次");
    assert_eq!(
        decision_rows(&stores_b, &fps[0]).await,
        0,
        "take_approval 单次消费删除 decision 行"
    );
    let rec2 = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get2: {e}"))
        .unwrap_or_else(|| panic!("missing2"));
    assert_eq!(
        rec2.state,
        RunState::Completed,
        "恢复后同一 durable run 正常收尾：{:?}",
        rec2.state
    );
    assert_eq!(
        rec2.attempt, 1,
        "唤醒恢复不增 attempt（框架 WAIT→CLAIM waiting 分支零 attempt）"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ② deny：工具 0 执行、模型收到拒绝、run 正常终态、卡片清理
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_deny_executes_zero_tool_and_run_finishes_with_denial() {
    let danger = Arc::new(AtomicUsize::new(0));
    let prep = Arc::new(AtomicUsize::new(0));
    let toolset = two_tool_registry(Arc::clone(&danger), Arc::clone(&prep), "danger_step");
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));

    let llm = Arc::new(ScriptedLlm::new(
        "p2-deny",
        vec![
            ScriptedResponse::function_call("danger_step", serde_json::json!({"step": 7})),
            ScriptedResponse::text("understood-not-running"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-p2-deny", "执行危险操作");
    let sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let _ = next_terminal(&mut bus_b).await;

    let scope = scope_of(tenant, owner, session);
    let pending = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    let call_id = pending[0]
        .request
        .function_call_id
        .clone()
        .unwrap_or_else(|| panic!("call_id"));
    let fp = pending[0].fingerprint.clone();

    let applied = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Deny {
                reason: "用户拒绝".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("deny: {e}"));
    assert!(applied, "deny 必须受理");

    let events2 = next_terminal(&mut bus_b).await;
    assert!(
        events2
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "deny 后 run 必须正常收尾（不是 Failed/挂死）：{events2:?}"
    );
    assert_eq!(danger.load(Ordering::SeqCst), 0, "被拒工具必须 0 执行");
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "deny 决定同样被单次消费"
    );
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        rec.state,
        RunState::Completed,
        "deny 后 Completed：{:?}",
        rec.state
    );
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "deny 后卡片必须清理（不留在列表里）"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ③ 重复 approve / HTTP 重试：幂等、不重建 decision、不免审后续同参调用
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_repeated_approve_is_idempotent_and_never_rebuilds_decision() {
    let danger = Arc::new(AtomicUsize::new(0));
    let prep = Arc::new(AtomicUsize::new(0));
    let toolset = two_tool_registry(Arc::clone(&danger), Arc::clone(&prep), "danger_step");
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));

    let llm = Arc::new(ScriptedLlm::new(
        "p2-idem",
        vec![
            ScriptedResponse::function_call("danger_step", serde_json::json!({"step": 3})),
            ScriptedResponse::text("done"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-p2-idem", "执行危险操作");
    let _sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let _ = next_terminal(&mut bus_b).await;

    let scope = scope_of(tenant, owner, session);
    let pending = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    let call_id = pending[0]
        .request
        .function_call_id
        .clone()
        .unwrap_or_default();
    let fp = pending[0].fingerprint.clone();

    let first = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("approve1: {e}"));
    assert!(first, "首次 approve 必须受理");
    assert_eq!(decision_rows(&stores_b, &fp).await, 1, "decision 恰 1 行");

    // 重复点批准 / HTTP 重试：不再受理、绝不重建 decision 行（H-2 核心）。
    for i in 0..3 {
        let again = control_b
            .approve_by_call(
                tenant,
                owner,
                session,
                &call_id,
                &tools::ApprovalDecision::Approve { answer: None },
            )
            .await
            .unwrap_or_else(|e| panic!("approve retry {i}: {e}"));
        assert!(!again, "第 {i} 次重发 approve 必须幂等 no-op");
        assert_eq!(
            decision_rows(&stores_b, &fp).await,
            1,
            "重发 approve 绝不重建 decision 行"
        );
    }

    // 恢复轮消费决定 → 工具恰执行 1 次 → 终态。
    let _ = next_terminal(&mut bus_b).await;
    assert_eq!(danger.load(Ordering::SeqCst), 1, "获批工具恰执行 1 次");

    // 消费后再次迟到 approve：无 pending 无 decision → no-op，且同参后续调用不免审。
    let late = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("late approve: {e}"));
    assert!(!late, "消费后的迟到 approve 必须 no-op");
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "迟到 approve 不得复活 decision 行"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ④ 多工具并发确认：卡片各自独立，先后批准互不串卡
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_multi_tool_batch_cards_stay_independent_and_partial_approve() {
    // 三个不同工具（不同工具名 → 不同指纹）同批需确认：卡片 3 条各自独立，
    // 先后批准互不串卡、各恰执行 1 次。
    let c1 = Arc::new(AtomicUsize::new(0));
    let c2 = Arc::new(AtomicUsize::new(0));
    let c3 = Arc::new(AtomicUsize::new(0));
    let toolset = build_registry(vec![
        Arc::new(CountedApprovalTool {
            name: "alpha_op".into(),
            require_confirm: true,
            calls: Arc::clone(&c1),
        }),
        Arc::new(CountedApprovalTool {
            name: "beta_op".into(),
            require_confirm: true,
            calls: Arc::clone(&c2),
        }),
        Arc::new(CountedApprovalTool {
            name: "gamma_op".into(),
            require_confirm: true,
            calls: Arc::clone(&c3),
        }),
    ]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));

    // 一拍发 3 个调用（`function_calls` 批形态）→ 三个 held → 一次 park。
    let llm = Arc::new(ScriptedLlm::new(
        "p2-multi",
        vec![
            ScriptedResponse::function_calls([
                ("alpha_op", serde_json::json!({"n": 1})),
                ("beta_op", serde_json::json!({"n": 2})),
                ("gamma_op", serde_json::json!({"n": 3})),
            ]),
            ScriptedResponse::text("all-settled"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-p2-multi", "批量执行三个操作");
    let _sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let _ = next_terminal(&mut bus_b).await;

    let scope = scope_of(tenant, owner, session);
    let pending = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert_eq!(pending.len(), 3, "三个 held 调用三条 pending：{pending:?}");
    let fps: Vec<String> = pending.iter().map(|p| p.fingerprint.clone()).collect();
    assert_eq!(
        fps.iter().collect::<std::collections::BTreeSet<_>>().len(),
        3,
        "三个调用指纹必须互不相同（同批次不同工具绝不串卡）：{fps:?}"
    );

    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 3, "窄表 3 张独立卡片：{cards:?}");
    let call_ids: Vec<String> = cards.iter().map(|c| c.function_call_id.clone()).collect();
    assert_eq!(
        call_ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        3,
        "卡片 callId 互不相同（绝不串卡）：{call_ids:?}"
    );
    // callId ↔ fingerprint 双向精确映射（pending.request.function_call_id 是映射源）
    for cid in &call_ids {
        assert!(
            pending
                .iter()
                .any(|p| p.request.function_call_id.as_deref() == Some(cid.as_str())),
            "每张卡片 callId 必须能在 pending 里精确反查到自己的 fingerprint：{cid}"
        );
    }
    assert_eq!(
        c1.load(Ordering::SeqCst) + c2.load(Ordering::SeqCst) + c3.load(Ordering::SeqCst),
        0,
        "恢复前三个工具全 0 执行"
    );

    // 先批 alpha_op：只它执行，其余仍挂起。
    let alpha = call_ids
        .iter()
        .find(|cid| {
            pending.iter().any(|p| {
                p.request.tool_name == "alpha_op"
                    && p.request.function_call_id.as_deref() == Some(cid.as_str())
            })
        })
        .unwrap_or_else(|| panic!("找不到 alpha_op 卡片"));
    assert!(
        control_b
            .approve_by_call(
                tenant,
                owner,
                session,
                alpha,
                &tools::ApprovalDecision::Approve { answer: None },
            )
            .await
            .unwrap_or_else(|e| panic!("approve alpha: {e}")),
        "alpha_op 必须受理"
    );
    let _ = next_terminal(&mut bus_b).await;
    assert_eq!(c1.load(Ordering::SeqCst), 1, "alpha_op 恰执行 1 次");
    assert_eq!(c2.load(Ordering::SeqCst), 0, "beta_op 未获批 0 执行");
    assert_eq!(c3.load(Ordering::SeqCst), 0, "gamma_op 未获批 0 执行");
    // 兄弟卡仍存活（部分批准不误清兄弟）
    let open_after = open_narrow_rows(&fx, session).await;
    assert_eq!(
        open_after.len(),
        2,
        "部分批准不得误清兄弟卡片：{open_after:?}"
    );
    // 框架语义（任务 §四.1「若框架一次 AwaitingApproval 只恢复部分兄弟语义，按实测
    // 机制写准确断言并说明」）：`RESUME HELD CALLS` **只重派已有决定的 held 调用**，
    // 未决兄弟既不执行也不重新 park——上一 run 以 RunFinished 收尾、兄弟卡继续挂。
    // 故「分先后批准」的后续决定需要一条新的 resume run（前端 approve 后的空文本
    // `POST /run` 正是它）来消费。
    let team = team_of(&fx, tenant, owner).await;

    // 再批 beta_op（拒绝）+ gamma_op（批准）：各自正确处理。
    let beta = call_ids
        .iter()
        .find(|cid| {
            pending.iter().any(|p| {
                p.request.tool_name == "beta_op"
                    && p.request.function_call_id.as_deref() == Some(cid.as_str())
            })
        })
        .unwrap_or_else(|| panic!("找不到 beta_op 卡片"));
    let gamma = call_ids
        .iter()
        .find(|cid| {
            pending.iter().any(|p| {
                p.request.tool_name == "gamma_op"
                    && p.request.function_call_id.as_deref() == Some(cid.as_str())
            })
        })
        .unwrap_or_else(|| panic!("找不到 gamma_op 卡片"));
    assert!(
        control_b
            .approve_by_call(
                tenant,
                owner,
                session,
                beta,
                &tools::ApprovalDecision::Deny {
                    reason: "不执行 beta".into()
                },
            )
            .await
            .unwrap_or_else(|e| panic!("deny beta: {e}"))
    );
    assert!(
        control_b
            .approve_by_call(
                tenant,
                owner,
                session,
                gamma,
                &tools::ApprovalDecision::Approve { answer: None },
            )
            .await
            .unwrap_or_else(|e| panic!("approve gamma: {e}"))
    );
    // 新一轮 resume run（等价前端空文本 POST /run）消费这两个决定。
    let resume = run_input("biz-p2-multi-resume", "");
    control_b
        .submit(tenant, team, owner, session, &resume, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("resume submit: {e}"));
    let _ = next_terminal(&mut bus_b).await;
    assert_eq!(c2.load(Ordering::SeqCst), 0, "beta_op 被拒 0 执行");
    assert_eq!(c3.load(Ordering::SeqCst), 1, "gamma_op 恰执行 1 次");
    assert_eq!(c1.load(Ordering::SeqCst), 1, "alpha_op 不被重复执行");
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "全部回填后卡片清空"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑤ 挂起期硬删会话：卡片清理、Waiting 行收口、不复活
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_hard_delete_while_parked_cleans_card_and_never_resurrects() {
    let danger = Arc::new(AtomicUsize::new(0));
    let prep = Arc::new(AtomicUsize::new(0));
    let toolset = two_tool_registry(Arc::clone(&danger), Arc::clone(&prep), "danger_step");
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));

    let llm = Arc::new(ScriptedLlm::new(
        "p2-hard-delete",
        vec![
            ScriptedResponse::function_call("danger_step", serde_json::json!({"step": 1})),
            ScriptedResponse::text("never-reached"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-p2-hard", "执行危险操作");
    let sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let _ = next_terminal(&mut bus_b).await;
    assert_eq!(
        open_narrow_rows(&fx, session).await.len(),
        1,
        "挂起期应有 1 张卡片"
    );

    // 业务侧硬删（`session::SessionService::purge` 的单会话钩子语义：
    // before 取消 → 事务删业务行 → after 清 native 派生行）。
    control_b
        .hard_delete_session_cleanup(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("before: {e}"));
    // 业务行删除（purge 事务的等价动作）：窄表卡片随 purge 一并删（此处显式清，
    // 与 `SessionService::purge` 的 `DELETE FROM approval_pending WHERE session_id` 同源）。
    db_entities::approval_pending::Entity::delete_many()
        .filter(db_entities::approval_pending::Column::SessionId.eq(session))
        .exec(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("del cards: {e}"));
    control_b
        .post_hard_delete_session_cleanup(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("after: {e}"));

    // 卡片清空、框架 pending 清空、Waiting 行被取消收口。
    assert!(
        narrow_rows(&fx, session).await.is_empty(),
        "硬删后窄表卡片必须零残留"
    );
    let scope = scope_of(tenant, owner, session);
    assert!(
        stores_b
            .approvals
            .pending(&scope)
            .await
            .unwrap_or_else(|e| panic!("pending: {e}"))
            .is_empty(),
        "硬删后框架 adk_approval_pending 必须零残留"
    );
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert!(
        rec.state.is_terminal(),
        "硬删后 Waiting 行必须收口为终态（不复活）：{:?}",
        rec.state
    );

    // 迟到 approve：4101 语义（approve_by_call 返回 false）——不重建卡片不复活。
    let late = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            "call-gone",
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("late: {e}"));
    assert!(!late, "已删会话的迟到 approve 必须 no-op");
    assert!(
        narrow_rows(&fx, session).await.is_empty(),
        "迟到 approve 不得复活卡片"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑥ D-P2-2：同指纹二次确认必须重新挂起等待用户（无陈旧框架决定自动唤醒 /
//    无 already_succeeded 假完成 / 无 adk_approval_decisions 残留）
// ---------------------------------------------------------------------------

/// 延迟装配的工具集（夹具先建、`ApprovalGateImpl` 依赖夹具 DB，故工具集后装）。
struct LateToolset(std::sync::OnceLock<Arc<dyn adk_core::Toolset>>);

#[async_trait::async_trait]
impl adk_core::Toolset for LateToolset {
    fn name(&self) -> &str {
        "late-toolset"
    }
    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        match self.0.get() {
            Some(ts) => ts.tools(ctx).await,
            None => Ok(Vec::new()),
        }
    }
}

/// 模型请求里全部 FunctionResponse 载荷的文本拼接（工具结果 → 模型可见事实）。
fn function_response_texts(req: &adk_core::LlmRequest) -> String {
    req.contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            adk_core::Part::FunctionResponse {
                function_response, ..
            } => Some(function_response.response.to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn ask_user_registry(gate: &Arc<approval::ApprovalGateImpl>) -> Arc<dyn adk_core::Toolset> {
    build_registry(vec![tools::builtin::ask_user_tool(Some(
        gate.clone() as Arc<dyn tools::ApprovalStore>
    ))])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_same_fingerprint_second_confirmation_holds_again_without_auto_wake() {
    let late = Arc::new(LateToolset(std::sync::OnceLock::new()));
    let fx = ClusterFixture::new(late.clone()).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));
    assert!(
        late.0.set(ask_user_registry(&gate)).is_ok(),
        "late toolset 注入一次"
    );

    // 两个 run 都调同参数 ask_user（同工具同参 → 同指纹；框架每次模型调用生成不同
    // function_call_id，与真机 QA repro 同形）。
    let llm = Arc::new(ScriptedLlm::new(
        "p2-same-fp",
        vec![
            ScriptedResponse::function_call("ask_user", serde_json::json!({"question": "SAME_Q"})),
            ScriptedResponse::text("run1-done"),
            ScriptedResponse::function_call("ask_user", serde_json::json!({"question": "SAME_Q"})),
            ScriptedResponse::text("run2-done"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let gate_store = Some(gate.clone() as Arc<dyn tools::ApprovalStore>);
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        gate_store.clone(),
    );
    let control_b = fx.node_control_full(&cfg, stores_b.clone(), gate_store);
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let scope = scope_of(tenant, owner, session);
    let team = team_of(&fx, tenant, owner).await;

    // ── run1：ask_user 挂起 → 批准 FIRST_ANSWER → 恢复执行 → RunFinished ──
    let input1 = run_input("biz-samefp-1", "第一轮");
    control_b
        .submit(tenant, team, owner, session, &input1, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit1: {e}"));
    let ev1 = next_terminal(&mut bus_b).await;
    assert!(
        ev1.iter()
            .any(|e| matches!(e, wire::SseEvent::ApprovalRequested { .. })),
        "run1 必须下发 approval_requested：{ev1:?}"
    );
    let cards1 = open_narrow_rows(&fx, session).await;
    assert_eq!(cards1.len(), 1, "run1 挂起 1 张未决卡：{cards1:?}");
    let call1 = cards1[0].function_call_id.clone();
    let pending1 = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending1: {e}"));
    assert_eq!(pending1.len(), 1, "框架 pending 恰 1 条：{pending1:?}");
    let fp = pending1[0].fingerprint.clone();
    assert_eq!(
        pending1[0].request.function_call_id.as_deref(),
        Some(call1.as_str())
    );
    assert_eq!(llm.requests().len(), 1, "run1 挂起前恰 1 次模型调用");

    assert!(
        control_b
            .approve_by_call(
                tenant,
                owner,
                session,
                &call1,
                &tools::ApprovalDecision::Approve {
                    answer: Some("FIRST_ANSWER".into()),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("approve1: {e}")),
        "run1 首次批准必须受理"
    );
    let ev1r = next_terminal(&mut bus_b).await;
    assert!(
        ev1r.iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "run1 恢复必须以 RunFinished 收尾：{ev1r:?}"
    );
    assert_eq!(llm.requests().len(), 2, "run1 恢复轮恰 1 次模型调用");
    let seen1 = function_response_texts(&llm.requests()[1]);
    assert!(
        seen1.contains("FIRST_ANSWER"),
        "run1 恢复轮模型必须收到真实用户答案：{seen1}"
    );
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "D-P2-2：inline 确认消费后框架 adk_approval_decisions 必须零残留（旧代码遗留 1 行）"
    );
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "run1 完成后无未决卡"
    );

    // ── run2：同会话新 run 同参数 ask_user（同指纹）→ 必须重新挂起等待第二次批准 ──
    let input2 = run_input("biz-samefp-2", "第二轮");
    control_b
        .submit(tenant, team, owner, session, &input2, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit2: {e}"));
    let ev2 = next_terminal(&mut bus_b).await;
    assert!(
        ev2.iter()
            .any(|e| matches!(e, wire::SseEvent::ApprovalRequested { .. })),
        "run2 同指纹必须重新发 approval_requested：{ev2:?}"
    );
    let held2 = ev2
        .iter()
        .find_map(|e| match e {
            wire::SseEvent::RunInterrupted { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("run2 必须挂起（Held 帧）：{ev2:?}"));
    assert_eq!(held2, wire::RUN_HELD_REASON, "run2 挂起帧 reason 稳定标记");
    let cards2 = open_narrow_rows(&fx, session).await;
    assert_eq!(cards2.len(), 1, "run2 新卡必须未决挂起：{cards2:?}");
    let call2 = cards2[0].function_call_id.clone();
    assert_ne!(call1, call2, "同指纹二次确认是独立 call_id 的新卡");
    let pending2 = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending2: {e}"));
    assert_eq!(
        pending2.len(),
        1,
        "框架 pending 重新登记该指纹：{pending2:?}"
    );
    assert_eq!(
        pending2[0].fingerprint, fp,
        "同工具同参指纹相同（D-P2-2 激励条件）"
    );
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "run2 挂起时框架决定表零残留（不清理会被 reconcile 误判为新决定）"
    );
    assert_eq!(
        llm.requests().len(),
        3,
        "run2 挂起前 1 次模型调用（累计 3）"
    );

    // ── 反复 reconcile 扫：绝不得未经第二次批准自动唤醒（旧代码此处按残留 has_decision 唤醒）──
    for i in 0..4 {
        let woken = control_b
            .reconcile_approved_waits()
            .await
            .unwrap_or_else(|e| panic!("reconcile {i}: {e}"));
        assert_eq!(
            woken, 0,
            "第 {i} 轮 reconcile 不得唤醒未批准的同指纹新挂起（D-P2-2 旧缺陷）"
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let st2 = control_b
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st2: {e}"));
    assert_eq!(
        st2.state,
        Some(RunState::Waiting),
        "reconcile 后 run2 必须仍 Waiting（未二次批准不得自行恢复）"
    );
    assert!(!st2.running, "Waiting 不报 running");
    assert_eq!(
        llm.requests().len(),
        3,
        "无自动唤醒 → 无恢复模型调用（旧代码会以 already_succeeded 继续并完成）"
    );
    assert_eq!(
        open_narrow_rows(&fx, session).await.len(),
        1,
        "run2 卡必须仍挂起未决（旧代码卡片残留而 run 已 completed）"
    );
    assert_eq!(decision_rows(&stores_b, &fp).await, 0);

    // ── 用户第二次批准 SECOND_ANSWER → 恢复 → 工具真实执行 → 模型收到第二次真实答案 ──
    assert!(
        control_b
            .approve_by_call(
                tenant,
                owner,
                session,
                &call2,
                &tools::ApprovalDecision::Approve {
                    answer: Some("SECOND_ANSWER".into()),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("approve2: {e}")),
        "run2 第二次批准必须受理"
    );
    let ev2r = next_terminal(&mut bus_b).await;
    assert!(
        ev2r.iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "run2 恢复必须以 RunFinished 收尾：{ev2r:?}"
    );
    assert_eq!(llm.requests().len(), 4, "run2 恢复轮恰 1 次模型调用");
    let seen2 = function_response_texts(&llm.requests()[3]);
    assert!(
        seen2.contains("SECOND_ANSWER"),
        "run2 恢复轮模型必须收到第二次真实用户答案：{seen2}"
    );
    assert!(
        !seen2.contains("already_succeeded"),
        "绝不可是 already_succeeded 假完成（D-P2-2 旧缺陷）：{seen2}"
    );
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "run2 消费后框架决定行再次清零（无残留）"
    );
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "run2 完成后无未决卡"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑦ D-P2-3：挂起期取消清窄表卡 + 框架 pending/decisions，迟到 approve 显式 no-op
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_cancel_parked_run_cleans_cards_and_late_approve_is_noop() {
    let late = Arc::new(LateToolset(std::sync::OnceLock::new()));
    let fx = ClusterFixture::new(late.clone()).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));
    assert!(late.0.set(ask_user_registry(&gate)).is_ok());

    let llm = Arc::new(ScriptedLlm::new(
        "p2-cancel",
        vec![
            ScriptedResponse::function_call(
                "ask_user",
                serde_json::json!({"question": "CANCEL_Q"}),
            ),
            ScriptedResponse::text("never"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let gate_store = Some(gate.clone() as Arc<dyn tools::ApprovalStore>);
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        gate_store.clone(),
    );
    let control_b = fx.node_control_full(&cfg, stores_b.clone(), gate_store);
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let scope = scope_of(tenant, owner, session);
    let team = team_of(&fx, tenant, owner).await;

    let input = run_input("biz-p2-cancel", "提问后取消");
    control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let _ = next_terminal(&mut bus_b).await;
    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 1, "挂起 1 张未决卡：{cards:?}");
    let call_id = cards[0].function_call_id.clone();
    let pending = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert_eq!(pending.len(), 1);
    let fp = pending[0].fingerprint.clone();

    // 挂起期取消（POST /cancel 同一入口）
    assert!(
        control_b
            .cancel(tenant, session)
            .await
            .unwrap_or_else(|e| panic!("cancel: {e}")),
        "挂起 run 应可取消"
    );
    // 取消终态帧（合成 RunInterrupted 用户取消）
    let ev = next_terminal(&mut bus_b).await;
    assert!(
        ev.iter().any(|e| matches!(
            e,
            wire::SseEvent::RunInterrupted { reason, .. } if reason == "用户取消"
        )),
        "取消必须发 RunInterrupted(用户取消)：{ev:?}"
    );

    // 取消后立即（同步）清干净：窄表卡（未决 + 已决）、框架 pending/decisions 零残留
    assert!(
        narrow_rows(&fx, session).await.is_empty(),
        "取消后窄表审批行必须零残留（GET /approvals 无幽灵卡）"
    );
    assert!(
        stores_b
            .approvals
            .pending(&scope)
            .await
            .unwrap_or_else(|e| panic!("pending after cancel: {e}"))
            .is_empty(),
        "取消后框架 adk_approval_pending 必须零残留"
    );
    let pool = stores_b
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    let framework_rows: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM adk_approval_pending WHERE session_id = $1",
    )
    .bind(session.to_string())
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("count pending: {e}"));
    assert_eq!(framework_rows, 0, "框架 pending 行零残留");
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "取消后框架决定行零残留"
    );
    let inbox = gate
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox: {e}"));
    assert!(inbox.is_empty(), "取消后会话审批列表必须为空：{inbox:?}");

    // 迟到 approve（点已取消的卡）：显式 no-op（调用方 4101），不写决定不复活卡
    let late = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("late approve: {e}"));
    assert!(!late, "取消后迟到 approve 必须 no-op（非 200 假成功）");
    assert!(
        narrow_rows(&fx, session).await.is_empty(),
        "迟到 approve 不得复活卡"
    );
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "迟到 approve 不得复活决定行"
    );
    // 再取消一次：无活跃 run → false（幂等）
    assert!(
        !control_b
            .cancel(tenant, session)
            .await
            .unwrap_or_else(|e| panic!("cancel2: {e}")),
        "无活跃 run 的重复取消幂等 false"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑧ D-P2-2/P1 H-2：approve_by_call 窄 CAS 已决 + 框架决定已落但 wake 失败 →
//    reconcile 幂等补唤醒一次；恢复后 inline 工具消费真实决定并清残留
// ---------------------------------------------------------------------------

struct FailWakeOnce {
    inner: Arc<dyn DurableRunStore>,
    fail_once: AtomicBool,
}

#[async_trait::async_trait]
impl DurableRunStore for FailWakeOnce {
    async fn enqueue(&self, run: NewRun) -> adk_core::Result<Enqueued> {
        self.inner.enqueue(run).await
    }
    async fn claim(&self, q: &str, w: &str, ttl: Duration) -> adk_core::Result<Option<ClaimedRun>> {
        self.inner.claim(q, w, ttl).await
    }
    async fn heartbeat(&self, r: &str, e: u64, ttl: Duration) -> adk_core::Result<bool> {
        self.inner.heartbeat(r, e, ttl).await
    }
    async fn set_checkpoint(&self, r: &str, e: u64, c: RunCheckpointRef) -> adk_core::Result<()> {
        self.inner.set_checkpoint(r, e, c).await
    }
    async fn wait(
        &self,
        r: &str,
        e: u64,
        u: Option<chrono::DateTime<chrono::Utc>>,
    ) -> adk_core::Result<()> {
        self.inner.wait(r, e, u).await
    }
    async fn wake(&self, r: &str) -> adk_core::Result<()> {
        if self.fail_once.swap(false, Ordering::SeqCst) {
            return Err(adk_core::AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::Unavailable,
                "test.injected_wake_failure",
                "injected wake failure".to_string(),
            ));
        }
        self.inner.wake(r).await
    }
    async fn finish(&self, r: &str, e: u64, o: RunOutcome) -> adk_core::Result<RunRecord> {
        self.inner.finish(r, e, o).await
    }
    async fn request_cancel(&self, r: &str) -> adk_core::Result<()> {
        self.inner.request_cancel(r).await
    }
    async fn get(&self, r: &str) -> adk_core::Result<Option<RunRecord>> {
        self.inner.get(r).await
    }
    async fn list(&self, f: RunFilter) -> adk_core::Result<Vec<RunRecord>> {
        self.inner.list(f).await
    }
    async fn prune(&self, t: chrono::DateTime<chrono::Utc>) -> adk_core::Result<u64> {
        self.inner.prune(t).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_inline_approve_wake_failure_reconcile_wakes_once_and_consumes_decision() {
    let late = Arc::new(LateToolset(std::sync::OnceLock::new()));
    let fx = ClusterFixture::new(late.clone()).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));
    assert!(late.0.set(ask_user_registry(&gate)).is_ok());

    let llm = Arc::new(ScriptedLlm::new(
        "p2-wake-fail",
        vec![
            ScriptedResponse::function_call("ask_user", serde_json::json!({"question": "WAKE_Q"})),
            ScriptedResponse::text("wake-recovered"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let gate_store = Some(gate.clone() as Arc<dyn tools::ApprovalStore>);
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        gate_store.clone(),
    );
    // 控制面（带 fail-once wake 注入）：approve_by_call 的 wake 首次失败。
    let flaky_runs = Arc::new(SliceRunStore::new(Arc::new(FailWakeOnce {
        inner: stores_b.inner_runs.clone(),
        fail_once: AtomicBool::new(true),
    })));
    let deps_flaky = fx.make_deps_full(gate_store.clone());
    let control = Arc::new(NativeControlPlane::new(
        cfg.clone(),
        deps_flaky,
        flaky_runs,
        stores_b.clone(),
        fx.bus_for_node(),
    ));
    let mut bus_b = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let scope = scope_of(tenant, owner, session);

    let input = run_input("biz-p2-wakefail", "提问");
    control
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let _ = next_terminal(&mut bus_b).await;
    let cards = open_narrow_rows(&fx, session).await;
    let call_id = cards[0].function_call_id.clone();
    let pending = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    let fp = pending[0].fingerprint.clone();
    assert_eq!(cards.len(), 1);

    // approve_by_call：窄 CAS 占位 + 框架 decide 成功，但 wake 注入失败 → 返回 Err。
    let r = control
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve {
                answer: Some("WAKE_RECOVERED_ANSWER".into()),
            },
        )
        .await;
    assert!(r.is_err(), "wake 失败 approve_by_call 必须 Err：{r:?}");
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        1,
        "双决定已落（窄已决 + 框架 decision 行）"
    );
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "窄 CAS 已决：卡片立即消失（旧代码先 decide 后窄写，wake 失败时窄行仍未决）"
    );
    let st_wait = control
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st: {e}"));
    assert_eq!(
        st_wait.state,
        Some(RunState::Waiting),
        "wake 失败后仍 Waiting"
    );

    // 对账补唤醒：窄已决 + 框架决定在 → 恰唤醒 1 次；重复对账幂等 0。
    let n1 = control
        .reconcile_approved_waits()
        .await
        .unwrap_or_else(|e| panic!("reconcile: {e}"));
    assert_eq!(n1, 1, "对账补唤醒 1 行（窄表已决判定）");
    let n2 = control
        .reconcile_approved_waits()
        .await
        .unwrap_or_else(|e| panic!("reconcile2: {e}"));
    assert_eq!(n2, 0, "重复对账幂等不重复 wake");

    // 恢复轮：await_user 真实消费窄决定（第二次答案文本）→ 模型收到答案 → RunFinished → GC 清框架决定。
    let ev = next_terminal(&mut bus_b).await;
    assert!(
        ev.iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "对账唤醒后恢复轮必须 RunFinished：{ev:?}"
    );
    assert_eq!(llm.requests().len(), 2, "恢复轮恰 1 次模型调用");
    let seen = function_response_texts(&llm.requests()[1]);
    assert!(
        seen.contains("WAKE_RECOVERED_ANSWER"),
        "恢复轮模型必须收到真实答案（非 already_succeeded）：{seen}"
    );
    assert_eq!(
        decision_rows(&stores_b, &fp).await,
        0,
        "恢复消费后框架决定行由 GC 清零"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑨ PLAUSIBLE-1：并发重复 approve 恰一个赢家（窄表 CAS 原子占位），其余显式 false
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_concurrent_duplicate_approve_has_single_winner() {
    let late = Arc::new(LateToolset(std::sync::OnceLock::new()));
    let fx = ClusterFixture::new(late.clone()).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));
    assert!(late.0.set(ask_user_registry(&gate)).is_ok());

    // 只挂起不恢复：不启 worker（approve 赢家不应触发真实 resume 干扰断言）。
    let llm = Arc::new(ScriptedLlm::new(
        "p2-concurrent",
        vec![ScriptedResponse::function_call(
            "ask_user",
            serde_json::json!({"question": "CONCURRENT_Q"}),
        )],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let gate_store = Some(gate.clone() as Arc<dyn tools::ApprovalStore>);
    let stores = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        gate_store.clone(),
    );
    let control_1 = fx.node_control_full(&cfg, stores.clone(), gate_store.clone());
    let control_2 = fx.node_control_full(&cfg, stores.clone(), gate_store);
    let mut bus = control_1
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let input = run_input("biz-p2-concurrent", "并发批准");
    control_1
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let _ = next_terminal(&mut bus).await;
    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 1);
    let call_id = cards[0].function_call_id.clone();
    let scope = scope_of(tenant, owner, session);
    let fp = stores
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"))[0]
        .fingerprint
        .clone();

    // 停掉本地 worker 前先取消它对该 run 的认领可能：直接用两个控制面并发 approve 同一 call。
    let (r1, r2) = tokio::join!(
        control_1.approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        ),
        control_2.approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        ),
    );
    let oks = usize::from(matches!(&r1, Ok(true))) + usize::from(matches!(&r2, Ok(true)));
    assert_eq!(
        oks, 1,
        "并发重复 approve 恰一个赢家（旧代码可双 200）：{r1:?} / {r2:?}"
    );
    // 让赢家触发的恢复轮跑完（脚本耗尽 → 终态帧），框架决定行由 GC 清零、卡片清空。
    let _ = next_terminal(&mut bus).await;
    assert!(open_narrow_rows(&fx, session).await.is_empty(), "卡片清空");
    assert_eq!(
        decision_rows(&stores, &fp).await,
        0,
        "并发生效一次：消费后无残留决定行"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// 辅助
// ---------------------------------------------------------------------------

/// 取会话所属团队（submit 需要 team_id）。
async fn team_of(fx: &ClusterFixture, tenant: Uuid, owner: Uuid) -> Uuid {
    let rows = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::TenantId.eq(tenant))
        .filter(db_entities::sessions::Column::OwnerUserId.eq(owner))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话: {e}"));
    rows.first()
        .map(|r| r.team_id)
        .unwrap_or_else(|| panic!("会话缺 team_id"))
}

/// 框架 `adk_approval_decisions` 中该指纹的行数（单次消费断言用）。
async fn decision_rows(stores: &NativeStores, fp: &str) -> i64 {
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM adk_approval_decisions WHERE fingerprint = $1",
    )
    .bind(fp)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("count: {e}"))
}

// 静态断言：`ToolConfirmationRequest::fingerprint` 不含 call_id（同参不同 call 的
// 指纹相同是框架固有语义——本项目按「不同工具 / 不同参数」保证不串卡，
// 与 legacy 双视图桥口径一致）。此处以编译期可见的 API 存在性锚定该事实面。
#[test]
fn fingerprint_api_is_the_decision_key_not_call_id() {
    let a = ToolConfirmationRequest::new("t", serde_json::json!({"x": 1}))
        .with_function_call_id("call-a");
    let b = ToolConfirmationRequest::new("t", serde_json::json!({"x": 1}))
        .with_function_call_id("call-b");
    assert_eq!(
        a.fingerprint(),
        b.fingerprint(),
        "同工具同参：指纹相同（框架『一次决定恢复一个调用』语义）"
    );
    let c = ToolConfirmationRequest::new("t", serde_json::json!({"x": 2}))
        .with_function_call_id("call-a");
    assert_ne!(
        a.fingerprint(),
        c.fingerprint(),
        "不同参数：指纹不同（绝不串卡）"
    );
    let d = ToolConfirmationRequest::new("u", serde_json::json!({"x": 1}))
        .with_function_call_id("call-a");
    assert_ne!(
        a.fingerprint(),
        d.fingerprint(),
        "不同工具：指纹不同（绝不串卡）"
    );
    let _ = ToolApproval::approve();
}

// ---------------------------------------------------------------------------
// ⑥ 四档门控 wrapper 级停靠恢复（QA item226 F2 复现锁定）：工具内
// `hold_or_take_decision` 停靠（GatedTool/FileWrite 域——write_file/ApprovalShellTool
// 同形，框架面 requires_confirmation=false，缺省 ask_when_needed 档）→ 生产 approve
// 现行序（`decide_native`→apply 内 wake 先于窄决定后写）→ 恢复 attempt 的 wrapper
// 窄取空 → 再停靠 + 框架 action ledger held-key begun-no-outcome 残留（后续 resume
// 重派被确定性防重护栏 outcome_unknown 拒绝）→ 批准后永不真执行。
// ---------------------------------------------------------------------------

/// held-key（`…/held/{call_id}/{digest}`）action ledger 行（防重护栏判定的事实源）。
async fn held_ledger_rows(fx: &ClusterFixture) -> Vec<(String, Option<String>)> {
    let stores = fx.stores().await;
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("native stores 必须持 sqlite pool"));
    sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT idempotency_key, outcome FROM adk_action_ledger \
         WHERE idempotency_key LIKE '%/held/%'",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| panic!("ledger 查询失败: {e}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_wrapper_hold_resume_executes_approved_tool_exactly_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_cell: std::sync::OnceLock<Arc<approval::ApprovalGateImpl>> =
        std::sync::OnceLock::new();
    let calls_for_registry = Arc::clone(&calls);
    let fx = ClusterFixture::with_toolset_fn(|db| {
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        let inner = Arc::new(CountedApprovalTool {
            name: "gen_file".into(),
            // 框架面不确认：停靠全在门控 wrapper（inline 确认形态——governed
            // take_approval 不参与，窄表 take_decision 是唯一决定消费面）
            require_confirm: false,
            calls: calls_for_registry,
        });
        let _ = gate_cell.set(Arc::clone(&gate));
        build_registry(vec![Arc::new(tools::gating::GatedTool::new(
            inner,
            gate as Arc<dyn tools::gating::PolicyGate>,
            tools::gating::GatingDomain::FileWrite,
        )) as Arc<dyn adk_core::Tool>])
    })
    .await;
    let gate = gate_cell
        .get()
        .cloned()
        .unwrap_or_else(|| panic!("夹具门未装配"));
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    // 单一 cfg 实例：simple_cfg 每次生成随机队列名——spawn/control 必须同队列
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    // 原生收件箱服务接线（生产 serve 同款）：wrapper submit_inbox 走宽视图 +
    // decide_native/apply 的 run wake 依赖它——缺席则窄面单轨，F2 序不成立
    let _ = gate.init_approval_service(Some(Arc::clone(&stores_a.inner_runs) as Arc<_>));
    let node_a = fx.spawn_node_full(
        &cfg,
        stores_a.clone(),
        Arc::new(MapModelProvider::with_default(Arc::new(ScriptedLlm::new(
            "p2-wrapper-approve",
            vec![
                ScriptedResponse::function_call("gen_file", serde_json::json!({"path": "x.txt"})),
                ScriptedResponse::text("approved-and-done"),
            ],
        )))),
        true,
        None,
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let stores_b = fx.stores().await;
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-p2-wrapper-approve", "写文件");
    let sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    // ── 停靠：wrapper hold → Held 帧 + 窄表卡片 ──
    let events = next_terminal(&mut bus_b).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunInterrupted { .. })),
        "wrapper 停靠必须发 Held 帧：{events:?}"
    );
    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 1, "窄表未决卡片恰 1 条：{cards:?}");
    let call_id = cards[0].function_call_id.clone();
    assert_eq!(calls.load(Ordering::SeqCst), 0, "恢复前内层 0 执行");

    // ── 生产 approve 序（run.rs native 分流的完整镜像）：approve_by_call 主路径，
    //    Ok(false)（native 审批面缺席形态）→ 窄表未决复核 → 控制面 SQL 决定回填
    //    （窄→SQL→wake 同序——F2 修复后的回落面；现行代码该序为 decide_native
    //    wake-first+窄后写，红态锁定）。──
    let mut applied = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("approve_by_call: {e}"));
    if !applied {
        let hit = tools::ApprovalStore::decide_by_call(
            gate.as_ref(),
            &call_id,
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("窄回填: {e}"));
        assert!(
            hit,
            "窄表未决复核必须命中（run.rs narrow_undecided_exists 同判据）"
        );
        applied = control_b
            .approve_sql_backfill(
                tenant,
                owner,
                session,
                &call_id,
                &tools::ApprovalDecision::Approve { answer: None },
            )
            .await
            .unwrap_or_else(|e| panic!("approve_sql_backfill: {e}"));
    }

    // ── 恢复 attempt 行为断言（修复后：批准 → 窄取到 → 恰执行 1 次 → 收尾）──
    let events2 = next_terminal(&mut bus_b).await;
    let finished = events2
        .iter()
        .any(|e| matches!(e, wire::SseEvent::RunFinished { .. }));
    let executed = calls.load(Ordering::SeqCst);
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing run"));
    let held_rows = held_ledger_rows(&fx).await;

    assert_eq!(
        executed, 1,
        "批准后内层必须恰执行 1 次（F2 缺陷形态=0 执行再停靠；本轮 executed={executed}，\
         frames={events2:?}，run={:?}，held-ledger={held_rows:?}）",
        rec.state
    );
    assert!(
        finished,
        "批准后 run 必须以 RunFinished 真收尾（红态=再停靠 Waiting）"
    );
    assert_eq!(
        rec.state,
        RunState::Completed,
        "恢复轮真收尾：{:?}",
        rec.state
    );
    assert!(
        held_rows.iter().all(|(_, outcome)| outcome.is_some()),
        "held-key ledger 记录必须带 outcome（begun-no-outcome 残留=防重护栏将拒绝一切后续 resume）：{held_rows:?}"
    );
    assert!(
        applied,
        "approve 回填（主路径或 SQL backfill）必须受理：call_id={call_id}"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑦ F2 回落形态回归（piranha 复审 ①）：**pending 缺席形态**——O1 停靠落位前
// 批准窗口/审计面清理导致 `approve_by_call` ① 查无 SQL pending → Ok(false) →
// run.rs 回落分支。修前：legacy 回落 = decide_native（决定写内存宽视图 + apply 内
// wake 先行）+ 窄决定后写——SQL 面（`has_decision` 精确查 decisions 行）决定恒
// 缺席 → 恢复扫描取空 → held call 不派发 → 模型直收尾 → **0 执行**
// （deterministic，与窄写时序无关——SQL pending 删除构造使窄写时序失效；红态
// 锁证见文末 `red_lock` 用例）。修后：窄决定先行 → approve_sql_backfill
// （transcript held 请求重建登记 + SQL decide + wake_matching_park）→ 恢复扫描
// 见决定 → **恰 1 次执行**。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_wrapper_hold_resume_fallback_backfill_executes_approved_tool_exactly_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_cell: std::sync::OnceLock<Arc<approval::ApprovalGateImpl>> =
        std::sync::OnceLock::new();
    let calls_for_registry = Arc::clone(&calls);
    let fx = ClusterFixture::with_toolset_fn(|db| {
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        let inner = Arc::new(CountedApprovalTool {
            name: "gen_file".into(),
            require_confirm: false,
            calls: calls_for_registry,
        });
        let _ = gate_cell.set(Arc::clone(&gate));
        build_registry(vec![Arc::new(tools::gating::GatedTool::new(
            inner,
            gate as Arc<dyn tools::gating::PolicyGate>,
            tools::gating::GatingDomain::FileWrite,
        )) as Arc<dyn adk_core::Tool>])
    })
    .await;
    let gate = gate_cell
        .get()
        .cloned()
        .unwrap_or_else(|| panic!("夹具门未装配"));
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let _ = gate.init_approval_service(Some(Arc::clone(&stores_a.inner_runs) as Arc<_>));
    let node_a = fx.spawn_node_full(
        &cfg,
        stores_a.clone(),
        Arc::new(MapModelProvider::with_default(Arc::new(ScriptedLlm::new(
            "p2-wrapper-fallback",
            vec![
                ScriptedResponse::function_call("gen_file", serde_json::json!({"path": "x.txt"})),
                ScriptedResponse::text("approved-and-done"),
            ],
        )))),
        true,
        None,
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let stores_b = fx.stores().await;
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-p2-wrapper-fallback", "写文件");
    let sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    // ── 停靠（同 ⑤ 形态）──
    let events = next_terminal(&mut bus_b).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunInterrupted { .. })),
        "wrapper 停靠必须发 Held 帧：{events:?}"
    );
    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 1, "窄表未决卡片恰 1 条：{cards:?}");
    let call_id = cards[0].function_call_id.clone();
    let scope = scope_of(tenant, owner, session);
    assert_eq!(
        stores_b
            .approvals
            .pending(&scope)
            .await
            .unwrap_or_else(|e| panic!("pending: {e}"))
            .len(),
        1,
        "park 双视图登记：SQL pending 在册"
    );

    // ── pending 缺席构造（O1/审计面）：先轮询等 park 双视图登记完成（Held 帧先于
    //    park SQL 写到达，直接删会命中空表），再删行 → approve_by_call ① 查无 →
    //    Ok(false) → 回落分支 ──
    let mut sql_pending_seen = false;
    for _ in 0..100 {
        if !stores_b
            .approvals
            .pending(&scope)
            .await
            .unwrap_or_else(|e| panic!("pending: {e}"))
            .is_empty()
        {
            sql_pending_seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        sql_pending_seen,
        "park 双视图登记必须完成（SQL pending 在册）"
    );
    stores_b
        .steer
        .delete_approval_pending(session)
        .await
        .unwrap_or_else(|e| panic!("pending 缺席构造失败: {e}"));
    let applied = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("approve_by_call: {e}"));
    assert!(
        !applied,
        "pending 缺席形态必须走回落（approve_by_call Ok(false)）"
    );

    // ── 修后回落序（run.rs Ok(false) 分支）：窄决定先行 → approve_sql_backfill
    //    （transcript held 请求重建登记 + SQL decide + wake_matching_park）──
    let narrow_hit = tools::ApprovalStore::decide_by_call(
        gate.as_ref(),
        &call_id,
        tools::ApprovalDecision::Approve { answer: None },
    )
    .await
    .unwrap_or_else(|e| panic!("窄决定先行: {e}"));
    assert!(narrow_hit, "窄决定先行必须命中（wrapper 消费面）");
    let backfilled = control_b
        .approve_sql_backfill(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("approve_sql_backfill: {e}"));
    assert!(
        backfilled,
        "SQL 回填必须受理（transcript held 请求重建登记路径）"
    );

    // ── 恢复 attempt 断言：恢复扫描见 SQL 决定 → 派发 → 恰执行 1 次 → 真收尾 ──
    let events2 = next_terminal(&mut bus_b).await;
    let finished = events2
        .iter()
        .any(|e| matches!(e, wire::SseEvent::RunFinished { .. }));
    let executed = calls.load(Ordering::SeqCst);
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing run"));
    let held_rows = held_ledger_rows(&fx).await;

    assert_eq!(
        executed, 1,
        "批准后内层必须恰执行 1 次（F2 回落缺陷形态=0 执行模型直收尾；本轮 \
         executed={executed}，frames={events2:?}，run={:?}）",
        rec.state
    );
    assert!(finished, "批准后 run 必须以 RunFinished 真收尾");
    assert_eq!(
        rec.state,
        RunState::Completed,
        "恢复轮真收尾：{:?}",
        rec.state
    );
    assert!(
        held_rows.iter().all(|(_, outcome)| outcome.is_some()),
        "held-key ledger 记录必须带 outcome（begun-no-outcome 残留=防重护栏将拒绝一切后续 resume）：{held_rows:?}"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// 【F2 红态机制锚（`--ignored` 显式运行；默认跳过）】pending 缺席形态 + legacy
// 回落序（`decide_native` 内存宽视图 decide + apply 内 wake 先行 → 窄决定后写）
// 的确定性失败签名：SQL 面（`has_decision` 精确查 decisions 行）决定恒缺席 →
// 恢复扫描取空 → held call 不派发 → **模型直收尾 0 执行**（RunFinished +
// Completed + `adk_approval_decisions` 恒空——与窄写时序无关，结构割裂）。
// 生产 native 回落已在 4fdc1d6 改序为窄决定先行 + `approve_sql_backfill`
// （SQL decide + wake），本用例保留为缺陷机制回归锚。修前红复现配方：
// `git checkout 4fdc1d6^ -- crates/agent/src/native_kernel/node.rs
//  crates/agent/src/native_kernel/executor.rs crates/http-api/src/routes/run.rs
//  crates/agent/tests/native_kernel_p2_approval_test.rs` 后将本用例追加回测试
// 文件，`cargo test -p agent --features native-kernel --test
// native_kernel_p2_approval_test -- --ignored` → 0 执行红签名（本任务实跑记录）。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "F2 缺陷机制锁定（红态锚）：断言 legacy decide_native 回落序的 0 执行失败签名——该序已从生产回落路径移除，显式 --ignored 运行复核机制"]
async fn red_lock_legacy_decide_native_fallback_yields_zero_executions() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_cell: std::sync::OnceLock<Arc<approval::ApprovalGateImpl>> =
        std::sync::OnceLock::new();
    let calls_for_registry = Arc::clone(&calls);
    let fx = ClusterFixture::with_toolset_fn(|db| {
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        let inner = Arc::new(CountedApprovalTool {
            name: "gen_file".into(),
            require_confirm: false,
            calls: calls_for_registry,
        });
        let _ = gate_cell.set(Arc::clone(&gate));
        build_registry(vec![Arc::new(tools::gating::GatedTool::new(
            inner,
            gate as Arc<dyn tools::gating::PolicyGate>,
            tools::gating::GatingDomain::FileWrite,
        )) as Arc<dyn adk_core::Tool>])
    })
    .await;
    let gate = gate_cell
        .get()
        .cloned()
        .unwrap_or_else(|| panic!("夹具门未装配"));
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let _ = gate.init_approval_service(Some(Arc::clone(&stores_a.inner_runs) as Arc<_>));
    let node_a = fx.spawn_node_full(
        &cfg,
        stores_a.clone(),
        Arc::new(MapModelProvider::with_default(Arc::new(ScriptedLlm::new(
            "red-lock-fallback",
            vec![
                ScriptedResponse::function_call("gen_file", serde_json::json!({"path": "x.txt"})),
                ScriptedResponse::text("approved-and-done"),
            ],
        )))),
        true,
        None,
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let stores_b = fx.stores().await;
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-red-lock-fallback", "写文件");
    let sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    // 停靠 + pending 缺席构造（同步等 park 双视图登记后删行）
    let events = next_terminal(&mut bus_b).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunInterrupted { .. })),
        "停靠必须发 Held 帧：{events:?}"
    );
    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 1);
    let call_id = cards[0].function_call_id.clone();
    let scope = scope_of(tenant, owner, session);
    let mut sql_pending_seen = false;
    for _ in 0..50 {
        if !stores_b
            .approvals
            .pending(&scope)
            .await
            .unwrap_or_else(|e| panic!("pending: {e}"))
            .is_empty()
        {
            sql_pending_seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(sql_pending_seen, "park 双视图登记必须完成");
    stores_b
        .steer
        .delete_approval_pending(session)
        .await
        .unwrap_or_else(|e| panic!("pending 缺席构造失败: {e}"));

    // legacy 回落序（修前形态）：decide_native wake 先行 → 窄决定后写 →
    // start('') 契约 resume_target
    let resolved = gate
        .decide_native(&call_id, approval::NativeAction::Approve)
        .await
        .unwrap_or_else(|e| panic!("decide_native: {e}"));
    assert!(resolved.is_some());
    let narrow_hit = tools::ApprovalStore::decide_by_call(
        gate.as_ref(),
        &call_id,
        tools::ApprovalDecision::Approve { answer: None },
    )
    .await
    .unwrap_or_else(|e| panic!("窄决定: {e}"));
    assert!(narrow_hit);
    let _st = control_b
        .resume_target(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("resume_target: {e}"));

    // 红态签名断言：恢复扫描取空 → 模型直收尾 → 0 执行 + SQL 决定面恒缺席
    let events2 = next_terminal(&mut bus_b).await;
    let executed = calls.load(Ordering::SeqCst);
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing run"));
    assert!(
        events2
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "legacy 序：模型直收尾（RunFinished）：{events2:?}"
    );
    assert_eq!(
        executed, 0,
        "红态签名：legacy decide_native 回落序 = 批准后 0 执行（恢复扫描取空）"
    );
    assert_eq!(
        rec.state,
        RunState::Completed,
        "模型直收尾：{:?}",
        rec.state
    );
    let sql_decisions = stores_b
        .steer
        .count_session_decisions(session)
        .await
        .unwrap_or_else(|e| panic!("decisions 计数: {e}"));
    assert_eq!(
        sql_decisions, 0,
        "SQL 决定面恒缺席（decide_native 写内存面，恢复扫描读 SQL 面——割裂锁证）"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑧ F2 复验二轮返工回归（QA item234 同构）：**REST 真链三轮口径**——每轮
// 挂卡（wrapper hold）→ 注入 racy-resume 残迹（held-key begun-no-outcome
// ledger 行：QA 影子行 cause=began_without_outcome 的确定性重建——真机上由
// 双 attempt 竞态的前次恢复重入留下）→ approve_by_call（REST approve native
// 分支同原语）→ wake 恢复 → **断言该轮真执行**。修前：begin_ledgered_call
// 对 begun-no-outcome 键的 begin 冲突 → 防重护栏 outcome_unknown 拒绝 →
// 0 执行（每轮红）；修后：护栏判定面豁免（HeldResumableActionLedger begin
// 时清除 held 键 NULL-outcome 残迹）→ 携带批准决定的合法重入执行 → 3/3。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_approval_resume_rest_three_rounds_executes_despite_ledger_residue() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_cell: std::sync::OnceLock<Arc<approval::ApprovalGateImpl>> =
        std::sync::OnceLock::new();
    let calls_for_registry = Arc::clone(&calls);
    let fx = ClusterFixture::with_toolset_fn(|db| {
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        let inner = Arc::new(CountedApprovalTool {
            name: "gen_file".into(),
            require_confirm: false,
            calls: calls_for_registry,
        });
        let _ = gate_cell.set(Arc::clone(&gate));
        build_registry(vec![Arc::new(tools::gating::GatedTool::new(
            inner,
            gate as Arc<dyn tools::gating::PolicyGate>,
            tools::gating::GatingDomain::FileWrite,
        )) as Arc<dyn adk_core::Tool>])
    })
    .await;
    let gate = gate_cell
        .get()
        .cloned()
        .unwrap_or_else(|| panic!("夹具门未装配"));
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let _ = gate.init_approval_service(Some(Arc::clone(&stores_a.inner_runs) as Arc<_>));
    let node_a = fx.spawn_node_full(
        &cfg,
        stores_a.clone(),
        Arc::new(MapModelProvider::with_default(Arc::new(ScriptedLlm::new(
            "p2-rest-three-rounds",
            vec![
                ScriptedResponse::function_call("gen_file", serde_json::json!({"path": "r0.txt"})),
                ScriptedResponse::text("round-0-done"),
                ScriptedResponse::function_call("gen_file", serde_json::json!({"path": "r1.txt"})),
                ScriptedResponse::text("round-1-done"),
                ScriptedResponse::function_call("gen_file", serde_json::json!({"path": "r2.txt"})),
                ScriptedResponse::text("round-2-done"),
            ],
        )))),
        true,
        None,
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let stores_b = fx.stores().await;
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(Arc::clone(&gate) as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let scope = scope_of(tenant, owner, session);
    for round in 0..3usize {
        // 每轮独立 user turn（QA 真链：批准/恢复后由下一轮对话触发下一次调用）
        let biz = format!("biz-p2-rest-three-rounds-r{round}");
        let sub = control_b
            .submit(
                tenant,
                team_of(&fx, tenant, owner).await,
                owner,
                session,
                &run_input(&biz, "写文件"),
                OnConflict::Reject,
            )
            .await
            .unwrap_or_else(|e| panic!("submit r{round}: {e}"));

        // ── 挂卡（REST 口径前置：approval_requested + 窄卡 + SQL pending）──
        let events = next_terminal(&mut bus_b).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, wire::SseEvent::RunInterrupted { .. })),
            "第 {round} 轮停靠必须发 Held 帧：{events:?}"
        );
        let cards = open_narrow_rows(&fx, session).await;
        assert_eq!(cards.len(), 1, "第 {round} 轮未决卡片恰 1 条：{cards:?}");
        let call_id = cards[0].function_call_id.clone();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            round,
            "第 {round} 轮批准前内层累计执行数"
        );

        // ── 注入 racy-resume 残迹：held-key begun-no-outcome ledger 行
        //    （QA 影子行 cause=began_without_outcome 的确定性重建——真机上由双
        //    attempt 竞态的前次恢复重入留下；指纹取自 SQL pending 在册行）──
        let pendings = stores_b
            .approvals
            .pending(&scope)
            .await
            .unwrap_or_else(|e| panic!("pending: {e}"));
        let fingerprint = pendings
            .iter()
            .find(|p| p.request.function_call_id.as_deref() == Some(call_id.as_str()))
            .map(|p| p.fingerprint.clone())
            .unwrap_or_else(|| panic!("第 {round} 轮 SQL pending 指纹缺失"));
        let poison_key = adk_core::held_call_ledger_key(
            &tenant.to_string(),
            &owner.to_string(),
            &session.to_string(),
            &call_id,
            &fingerprint,
        );
        {
            let pool = stores_b
                .steer
                .sqlite_pool()
                .unwrap_or_else(|| panic!("pool"));
            sqlx::query(
                "INSERT INTO adk_action_ledger \
                 (idempotency_key, tool_name, args_digest, effect, started_at, outcome, completed_at) \
                 VALUES (?, 'gen_file', 'residue', '\"NonIdempotent\"', \
                 '2026-01-01T00:00:00+00:00', NULL, NULL) \
                 ON CONFLICT(idempotency_key) DO NOTHING",
            )
            .bind(&poison_key)
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("残迹注入失败: {e}"));
        }

        // ── REST 批准（native 分支同原语）→ wake 恢复 ──
        let applied = control_b
            .approve_by_call(
                tenant,
                owner,
                session,
                &call_id,
                &tools::ApprovalDecision::Approve { answer: None },
            )
            .await
            .unwrap_or_else(|e| panic!("approve_by_call r{round}: {e}"));
        assert!(applied, "第 {round} 轮 approve 必须受理");

        // ── 恢复轮断言：护栏豁免 → 派发 → 该轮真执行 → RunFinished ──
        let events2 = next_terminal(&mut bus_b).await;
        assert!(
            events2
                .iter()
                .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
            "第 {round} 轮恢复必须真收尾：{events2:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            round + 1,
            "第 {round} 轮批准后必须真执行（F2 签名=0 执行+outcome_unknown；护栏豁免后 3/3）"
        );
        let cards_after = open_narrow_rows(&fx, session).await;
        assert!(
            cards_after.is_empty(),
            "第 {round} 轮收尾后不得留幽灵卡：{cards_after:?}"
        );
        let _ = sub;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3, "三轮 REST 口径 3/3 真执行");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

/// F2 重挂重置单测（QA item234 三轮返工 ③）：`sweep_held_ledger_record` 作废
/// 任意 outcome 的 held-key ledger 记录——含「恢复重入返回 pending 响应被框架
/// completion 误记为 Succeeded」的虚报残迹（already_succeeded 无执行虚报的
/// 制造源）。同键 NULL 残迹与已完成记录一并作废；重挂后由携带批准决定的
/// 恢复重入重新 begin。
#[tokio::test]
async fn sweep_held_ledger_record_removes_any_outcome_row() {
    let dir = std::env::temp_dir().join(format!("adk-ledger-sweep-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("tmp: {e}"));
    let url = format!(
        "sqlite:///{}/ledger-sweep.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    );
    let stores = NativeStores::connect_sqlite(&url)
        .await
        .unwrap_or_else(|e| panic!("stores: {e}"));
    let key = "app/user/session/held/call-x/fnv1a128:deadbeef";
    let pool = stores.steer.sqlite_pool().unwrap_or_else(|| panic!("pool"));
    // 预置两条：Succeeded 虚报残迹 + NULL begun 残迹（不同键）
    sqlx::query(
        "INSERT INTO adk_action_ledger \
         (idempotency_key, tool_name, args_digest, effect, started_at, outcome, completed_at) \
         VALUES (?, 'shell', 'd', '\"NonIdempotent\"', '2026-01-01T00:00:00+00:00', \
         '{\"Succeeded\":{\"resultDigest\":\"fnv1a128:fake\"}}', '2026-01-01T00:00:01+00:00')",
    )
    .bind(key)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("insert succeeded 残迹: {e}"));
    sqlx::query(
        "INSERT INTO adk_action_ledger \
         (idempotency_key, tool_name, args_digest, effect, started_at, outcome, completed_at) \
         VALUES (?, 'shell', 'd2', '\"NonIdempotent\"', '2026-01-01T00:00:00+00:00', NULL, NULL)",
    )
    .bind("app/user/session/held/call-y/fnv1a128:cafe")
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("insert begun 残迹: {e}"));

    stores.sweep_held_ledger_record(key).await;

    let left: Vec<(String,)> = sqlx::query_as("SELECT idempotency_key FROM adk_action_ledger")
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("查询: {e}"));
    assert_eq!(
        left,
        vec![("app/user/session/held/call-y/fnv1a128:cafe".to_string(),)],
        "Succeeded 虚报残迹必须被作废；他键不受影响：{left:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// ⑨ F2 定点复审收窄（崩溃窗口闭合）：非原子窗口时序模拟——ledger complete 后/
//    事件持久化前重挂。判别=transcript 该 call 的最终持久化 function 响应形态
//    （与 QA hasRealStdoutFin 判据同源）：
//    - 真实执行回执已持久化（stdout/exitCode 在案）→ 真 Succeeded 行**幸存**
//      （任何窗口不可清除——机制：sweep 判别读取已持久化终态，Executed 恒不清）；
//    - 最终响应=confirmation_pending（held 回执，重入从未执行）→ Succeeded 行
//      可证虚报 → 清除（重挂重置）。无响应记录（最早窗）→ 保守不清。
// ---------------------------------------------------------------------------

/// 构造带 functionResponse part 的事件（id 精确寻址）。
fn response_event(id: &str, response: serde_json::Value) -> adk_core::Event {
    use adk_core::{Content, FunctionResponseData, Part};
    let mut ev = adk_core::Event::new("root");
    ev.llm_response.content = Some(Content {
        role: "model".into(),
        parts: vec![Part::FunctionResponse {
            function_response: FunctionResponseData {
                name: "shell".into(),
                response,
                inline_data: Vec::new(),
                file_data: Vec::new(),
            },
            id: Some(id.into()),
            annotations: None,
        }],
    });
    ev
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_if_unexecuted_spares_true_executed_row_in_nonatomic_window() {
    let dir = std::env::temp_dir().join(format!("adk-sweep-nona-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("tmp: {e}"));
    let url = format!(
        "sqlite:///{}/sweep-nona.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    );
    let stores = NativeStores::connect_sqlite(&url)
        .await
        .unwrap_or_else(|e| panic!("stores: {e}"));
    let scope = ApprovalScope::new("app", "user", "sess");
    let call_id = "call_nona_true";
    let fingerprint = "fp-true";
    let held_key = adk_core::held_call_ledger_key(
        &scope.app_name,
        &scope.user_id,
        &scope.session_id,
        call_id,
        fingerprint,
    );
    let pool = stores.steer.sqlite_pool().unwrap_or_else(|| panic!("pool"));
    // 预持 SQL pending（park 双视图 ① 形态）
    stores
        .approvals
        .record_pending(
            &scope,
            &ToolConfirmationRequest::new("shell", serde_json::json!({"command": "echo true"}))
                .with_function_call_id(call_id),
        )
        .await
        .unwrap_or_else(|e| panic!("record_pending: {e}"));
    // 注入「真执行 Succeeded」行（digest=真实执行产物 fnv——非 pending 响应摘要）
    sqlx::query(
        "INSERT INTO adk_action_ledger \
         (idempotency_key, tool_name, args_digest, effect, started_at, outcome, completed_at) \
         VALUES (?, 'shell', 'real', '\"NonIdempotent\"', '2026-01-01T00:00:00+00:00', \
         '{\"Succeeded\":{\"resultDigest\":\"fnv1a128:realstdout\"}}', \
         '2026-01-01T00:00:01+00:00')",
    )
    .bind(&held_key)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("注入真行: {e}"));
    // transcript 已持久化真实执行响应（非原子窗口的「append 后」侧）
    let events = vec![response_event(
        call_id,
        serde_json::json!({"stdout": "REAL-STDOUT", "exitCode": 0}),
    )];

    let swept = stores
        .sweep_held_ledger_record_if_unexecuted(&events, call_id, &held_key)
        .await;
    assert!(!swept, "真执行行必须幸存（无法证明为虚报）");
    let left: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT idempotency_key, outcome FROM adk_action_ledger WHERE idempotency_key = ?",
    )
    .bind(&held_key)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| panic!("查询: {e}"));
    assert!(
        left.iter().any(|(_, o)| o.is_some()),
        "真 Succeeded 行必须幸存：{left:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_if_unexecuted_removes_provable_falsified_row() {
    let dir = std::env::temp_dir().join(format!("adk-sweep-fals-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("tmp: {e}"));
    let url = format!(
        "sqlite:///{}/sweep-fals.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    );
    let stores = NativeStores::connect_sqlite(&url)
        .await
        .unwrap_or_else(|e| panic!("stores: {e}"));
    let scope = ApprovalScope::new("app", "user", "sess");
    let call_id = "call_fals";
    let fingerprint = "fp-fals";
    let held_key = adk_core::held_call_ledger_key(
        &scope.app_name,
        &scope.user_id,
        &scope.session_id,
        call_id,
        fingerprint,
    );
    let pool = stores.steer.sqlite_pool().unwrap_or_else(|| panic!("pool"));
    // transcript 最终响应=confirmation_pending（held 回执——重入从未执行）
    let events = vec![response_event(
        call_id,
        serde_json::json!({"error": "Tool 'shell' awaiting approval: echo x",
                           "status": "confirmation_pending"}),
    )];
    // 虚报 Succeeded 行（digest=未执行 pending 响应摘要——无 side-effect 证据）
    sqlx::query(
        "INSERT INTO adk_action_ledger \
         (idempotency_key, tool_name, args_digest, effect, started_at, outcome, completed_at) \
         VALUES (?, 'shell', 'fake', '\"NonIdempotent\"', '2026-01-01T00:00:00+00:00', \
         '{\"Succeeded\":{\"resultDigest\":\"fnv1a128:fakepending\"}}', \
         '2026-01-01T00:00:01+00:00')",
    )
    .bind(&held_key)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("注入虚报行: {e}"));

    let swept = stores
        .sweep_held_ledger_record_if_unexecuted(&events, call_id, &held_key)
        .await;
    assert!(swept, "可证虚报行必须清除（重挂重置）");
    let left: Vec<(String,)> =
        sqlx::query_as("SELECT idempotency_key FROM adk_action_ledger WHERE idempotency_key = ?")
            .bind(&held_key)
            .fetch_all(pool)
            .await
            .unwrap_or_else(|e| panic!("查询: {e}"));
    assert!(left.is_empty(), "虚报行必须删除：{left:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F2 四轮返工回归（QA item234 r4）：native worker 租约 TTL 必须覆盖审批恢复轮
/// 实际时长。框架 DurableWorker 心跳存在（ttl/3 节奏续租）但 **TTL 30s/节奏
/// 10s 对审批恢复轮（glm 分钟级模型轮+SQLite 写竞争下的心跳 busy 重试）容忍
/// 不足**——任一 ≥TTL 的心跳空窗即过期、由 claim 循环以 epoch+1 重 claim
/// （单机「另一 worker」=claim 循环自身，QA r4 实证 epoch 2→6、lease lost
/// 30s 周期）→ 旧 attempt 以 LeaseLost 中止丢弃执行进度 → 恢复重入重跑 →
/// wrapper 再停靠（30s 重挂循环）→ 烧尽。TTL=300s 把容忍窗放宽到分钟级
/// 恢复轮；真 crash 接管等待=TTL（单机部署无多节点接管面，取舍已登记配置注释）。
#[test]
fn native_worker_lease_ttl_covers_approval_resume_rounds() {
    let cfg = agent::native_kernel::NativeKernelConfig::default();
    assert!(
        cfg.lease_ttl >= Duration::from_secs(300),
        "native lease_ttl 必须 ≥300s（覆盖 glm 恢复轮分钟级时长，杜绝 30s 租约过期\
         → 同 worker epoch+1 重 claim 的 lease lost 循环）：{:?}",
        cfg.lease_ttl
    );
    // 框架 DurableWorkerConfig 继承同一 TTL（worker_config 换算面锁定）
    let wc = cfg.worker_config("lease-ttl-lock");
    let as_secs = wc.lease_ttl.as_secs();
    assert!(
        as_secs >= 300,
        "DurableWorkerConfig.lease_ttl 必须同步 ≥300s：{as_secs}s"
    );
    // 恢复轮安全裕度：TTL ≥ run_timeout 的一半（run_timeout 600s 为单 attempt 上限）
    assert!(
        cfg.lease_ttl >= cfg.run_timeout / 2,
        "lease_ttl 应 ≥ run_timeout/2（恢复轮含模型轮，不得超过租约存活期）：{:?} vs {:?}",
        cfg.lease_ttl,
        cfg.run_timeout
    );
}

/// F2 第五轮回归（QA item234 复验口径④：**租约跨 TTL 存活靠心跳续租**）——
/// 原生 attempt 执行超过 lease_ttl（本测 2s TTL × 5s 长工具轮）时，框架
/// DurableWorker 的并发心跳任务（select 并发臂 + ttl/3 循环续租）必须持续
/// 续租：run 在 TTL 跨期内**不被重 claim**（attempt 恒 1、无 LeaseLost/烧尽
/// 中止）、工具恰执行 1 次、真收尾 Completed。锁死「执行超 TTL → 租约过期 →
/// 同 worker epoch+1 重 claim → LeaseLost 中止丢弃执行」的回归（QA r4
/// lease lost 30s 周期的机制面）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_renewal_survives_ttl_crossing_long_tool_round() {
    struct SleepingTool {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl adk_core::Tool for SleepingTool {
        fn name(&self) -> &str {
            "sleep_long"
        }
        fn description(&self) -> &str {
            "sleeps longer than the lease ttl"
        }
        fn effect(&self) -> ToolEffect {
            ToolEffect::NonIdempotent
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            args: serde_json::Value,
        ) -> adk_core::Result<serde_json::Value> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(serde_json::json!({ "ok": true, "args": args }))
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let inner = Arc::new(SleepingTool {
        calls: Arc::clone(&calls),
    });
    let fx = ClusterFixture::new(build_registry(vec![inner])).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    // TTL 2s（< 工具轮 5s——执行必跨租约窗，心跳续租为唯一存活路径）
    let mut cfg = simple_cfg();
    cfg.lease_ttl = Duration::from_secs(2);
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        stores_a.clone(),
        Arc::new(MapModelProvider::with_default(Arc::new(ScriptedLlm::new(
            "heartbeat-renewal",
            vec![
                ScriptedResponse::function_call("sleep_long", serde_json::json!({"secs": 5})),
                ScriptedResponse::text("long-round-done"),
            ],
        )))),
        true,
        None,
        None,
    );
    let stores_b = fx.stores().await;
    let control_b = fx.node_control_full(&cfg, stores_b.clone(), None);
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-heartbeat-renewal", "长工具轮");
    let sub = control_b
        .submit(
            tenant,
            team_of(&fx, tenant, owner).await,
            owner,
            session,
            &input,
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    // 真收尾：执行跨 TTL 后仍 Completed（心跳续租存活，无过期重 claim）
    let events = collect_until_terminal(&mut bus_b, Duration::from_secs(30)).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "跨 TTL 长轮必须真收尾（租约续租存活）：{events:?}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "长工具轮恰执行 1 次（过期重 claim 会中止/重复）"
    );
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing run"));
    assert_eq!(rec.state, RunState::Completed, "真收尾：{:?}", rec.state);
    assert_eq!(
        rec.attempt, 1,
        "心跳续租下 attempt 恒 1（租约过期重 claim 会 bump attempt）：{:?}",
        rec
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunInterrupted { .. })),
        "续租存活不得出现停靠/中止帧：{events:?}"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
