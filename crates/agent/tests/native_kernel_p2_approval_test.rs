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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{
    ApprovalScope, Llm, OnConflict, RunCheckpointRef, RunState, ToolApproval,
    ToolConfirmationRequest,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use agent::native_kernel::NativeStores;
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
