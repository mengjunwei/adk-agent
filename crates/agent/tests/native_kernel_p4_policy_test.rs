//! P4-M3 全类型会话 native 全链测试：`auto_approve` / `ask_when_needed` / `always_confirm`
//! 三档策略各一（run → 工具确认挂卡 → approve/deny → 恢复收尾）。
//!
//! 车辆选择：三档策略的裁决面是 `tools::gating::GatedTool`（MCP/FileWrite/Subagent
//! 域统一 PolicyGate 会话策略裁决；生产装配对 write_file/edit_file/MCP/subagent 四类
//! 同款包装）——本文件以 FileWrite 域 GatedTool 包计数工具为真实形状载体。框架级
//! `requires_confirmation` 挂起链（与策略档正交）已由 `native_kernel_p2_approval_test`
//! 深度覆盖（默认 ask_when_needed 档 park→卡→approve/deny→恢复全链）。
//! 全离线脚本假模型，零外部 LLM 调用。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::run_store::RunState;
use adk_core::{ApprovalScope, Llm, OnConflict, RunCheckpointRef};
use adk_model::{ScriptedLlm, ScriptedResponse};
use agent::native_kernel::NativeKernelConfig;
use agent::native_kernel::{NativeControlPlane, NativeModelProvider};
use harness::*;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};

/// FileWrite 域 GatedTool 包裹的计数工具（策略三档裁决的真实生产形状）。
struct CountingInner {
    name: String,
    calls: Arc<AtomicUsize>,
}

impl std::fmt::Debug for CountingInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CountingInner")
            .field("name", &self.name)
            .finish()
    }
}

#[async_trait::async_trait]
impl adk_core::Tool for CountingInner {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "计数测试工具（策略链载体）"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({ "ok": true, "args": args }))
    }
}

fn gated_registry(
    gate: &Arc<approval::ApprovalGateImpl>,
    calls: Arc<AtomicUsize>,
) -> Arc<dyn adk_core::Toolset> {
    let inner = Arc::new(CountingInner {
        name: "policy_probe_step".into(),
        calls,
    });
    let mut reg = tools::ToolRegistry::new().with_name("p4-policy-tools");
    reg.register(Arc::new(tools::gating::GatedTool::new(
        inner,
        gate.clone() as Arc<dyn tools::gating::PolicyGate>,
        tools::gating::GatingDomain::FileWrite,
    )));
    Arc::new(reg)
}

fn simple_cfg() -> NativeKernelConfig {
    NativeKernelConfig {
        enabled: true,
        queue: format!("native-p4-{}", uuid::Uuid::now_v7().simple()),
        lease_ttl: Duration::from_secs(6),
        poll_interval: Duration::from_millis(25),
        max_attempts: 3,
        run_timeout: Duration::from_secs(30),
        ..NativeKernelConfig::default()
    }
}

async fn set_policy(fx: &ClusterFixture, session: uuid::Uuid, policy: &str) {
    let mut m: db_entities::sessions::ActiveModel =
        db_entities::sessions::Entity::find_by_id(session)
            .one(fx.db.conn())
            .await
            .unwrap_or_else(|e| panic!("find session: {e}"))
            .unwrap_or_else(|| panic!("session missing"))
            .into();
    m.settings = Set(Some(serde_json::json!({ "approvalPolicy": policy })));
    m.update(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("update settings: {e}"));
}

async fn open_narrow_rows(
    fx: &ClusterFixture,
    session: uuid::Uuid,
) -> Vec<db_entities::approval_pending::Model> {
    db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(session))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("窄表查询失败: {e}"))
}

async fn submit_from(
    control: &Arc<NativeControlPlane>,
    tenant: uuid::Uuid,
    team: uuid::Uuid,
    owner: uuid::Uuid,
    session: uuid::Uuid,
    biz: &str,
) -> agent::native_kernel::SubmittedNativeRun {
    control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input(biz, "触发策略门工具"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"))
}

/// ① `auto_approve`（免确认档）：策略门直接放行——run 全程无挂卡、无 Held 帧，
/// 工具恰执行 1 次、`RunFinished` 正常收尾（`concurrency_key` 下零人工介入全链）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p4_auto_approve_policy_gated_tool_runs_without_card() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_slot: std::sync::Mutex<Option<Arc<approval::ApprovalGateImpl>>> =
        std::sync::Mutex::new(None);
    let fx = ClusterFixture::with_toolset_fn(|db| {
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        *gate_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate.clone());
        gated_registry(&gate, Arc::clone(&calls))
    })
    .await;
    let gate = gate_slot
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_else(|| panic!("夹具工厂必须产出审批门"));

    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    set_policy(&fx, session, "auto_approve").await;

    let llm = Arc::new(ScriptedLlm::new(
        "p4-auto",
        vec![
            ScriptedResponse::function_call(
                "policy_probe_step",
                serde_json::json!({"step": 1, "path": "p4/auto.txt"}),
            ),
            ScriptedResponse::text("auto-done"),
        ],
    ));
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node = fx.spawn_node_full(
        &cfg,
        stores.clone(),
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control: Arc<NativeControlPlane> = fx.node_control_full(
        &cfg,
        stores.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut rx = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let sub = submit_from(&control, tenant, team, owner, session, "biz-p4-auto").await;
    let events = collect_until_terminal(&mut rx, Duration::from_secs(20)).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "auto_approve 会话必须以 RunFinished 收尾：{events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(
            e,
            wire::SseEvent::RunInterrupted { reason, .. } if reason == wire::RUN_HELD_REASON
        )),
        "免确认档不得出现 Held 挂起帧：{events:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "策略门放行工具恰执行 1 次");
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "免确认档全程零审批卡"
    );
    let rec = stores
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing run"));
    assert_eq!(rec.state, RunState::Completed, "auto 档 run 正常收尾");

    if let Some(w) = node.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

/// ② `always_confirm`（每次确认档）：GatedTool 一律 Ask → 挂卡（窄表 + 框架
/// pending）→ park Waiting + Held 帧 → approve_by_call 回填 → 唤醒恢复 → 工具恰
/// 执行 1 次、RunFinished 收尾。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p4_always_confirm_parks_card_and_approve_resumes() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_slot: std::sync::Mutex<Option<Arc<approval::ApprovalGateImpl>>> =
        std::sync::Mutex::new(None);
    let fx = ClusterFixture::with_toolset_fn(|db| {
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        *gate_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate.clone());
        gated_registry(&gate, Arc::clone(&calls))
    })
    .await;
    let gate = gate_slot
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_else(|| panic!("夹具工厂必须产出审批门"));

    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    set_policy(&fx, session, "always_confirm").await;

    let llm = Arc::new(ScriptedLlm::new(
        "p4-always",
        vec![
            ScriptedResponse::function_call(
                "policy_probe_step",
                serde_json::json!({"step": 1, "path": "p4/always.txt"}),
            ),
            ScriptedResponse::text("approved-and-done"),
        ],
    ));
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_node = fx.stores().await;
    let stores_ctl = fx.stores().await;
    let node = fx.spawn_node_full(
        &cfg,
        stores_node.clone(),
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control: Arc<NativeControlPlane> = fx.node_control_full(
        &cfg,
        stores_ctl.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut rx = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let sub = submit_from(&control, tenant, team, owner, session, "biz-p4-always").await;

    // ── park：Held 帧（legacy 同形） + approval_requested ──
    let events = collect_until_terminal(&mut rx, Duration::from_secs(20)).await;
    let held = events
        .iter()
        .find_map(|e| match e {
            wire::SseEvent::RunInterrupted { run_id, reason } => {
                Some((run_id.clone(), reason.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("always_confirm 必须挂起：{events:?}"));
    assert_eq!(held.0, "biz-p4-always");
    assert_eq!(
        held.1,
        wire::RUN_HELD_REASON,
        "挂起帧 reason = RUN_HELD_REASON"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::ApprovalRequested { .. })),
        "挂起必须同时下发 approval_requested 卡片帧：{events:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "恢复前工具 0 执行");

    // ── run 行：Waiting + AwaitingApproval checkpoint；框架 pending 在册 ──
    let rec = stores_ctl
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing run"));
    assert_eq!(rec.state, RunState::Waiting, "park 必须落 Waiting");
    assert!(
        matches!(
            &rec.checkpoint,
            Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. }) if !fingerprints.is_empty()
        ),
        "checkpoint 必须是 AwaitingApproval：{:?}",
        rec.checkpoint
    );
    let scope = ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let pending = stores_ctl
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert_eq!(pending.len(), 1, "框架 pending 恰 1 条：{pending:?}");
    let call_id = pending[0]
        .request
        .function_call_id
        .clone()
        .unwrap_or_else(|| panic!("pending 必须带 function_call_id"));
    assert_eq!(
        pending[0].request.tool_name, "policy_probe_step",
        "pending 工具名精确（策略门载体的卡）"
    );
    assert_eq!(
        open_narrow_rows(&fx, session).await.len(),
        1,
        "窄表卡恰 1 条"
    );

    // ── 回填 approve → 唤醒恢复 → 工具恰执行 1 次 → RunFinished ──
    let applied = control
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
    let events2 = collect_until_terminal(&mut rx, Duration::from_secs(20)).await;
    assert!(
        events2
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "恢复轮必须以 RunFinished 收尾：{events2:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "获批工具恰执行 1 次");
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "已点卡片必须从未决集消失"
    );
    let rec2 = stores_ctl
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get2: {e}"))
        .unwrap_or_else(|| panic!("missing2"));
    assert_eq!(
        rec2.state,
        RunState::Completed,
        "恢复后同一 durable run 收尾"
    );
    assert_eq!(rec2.attempt, 1, "唤醒恢复不增 attempt");

    if let Some(w) = node.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

/// ③ `ask_when_needed`（默认档）× deny：GatedTool Ask → 挂卡 → deny 回填 →
/// 工具 0 执行、模型收到拒绝原因、run 正常收尾、卡片清理。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p4_ask_policy_deny_parks_card_and_resumes_with_denial() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_slot: std::sync::Mutex<Option<Arc<approval::ApprovalGateImpl>>> =
        std::sync::Mutex::new(None);
    let fx = ClusterFixture::with_toolset_fn(|db| {
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        *gate_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate.clone());
        gated_registry(&gate, Arc::clone(&calls))
    })
    .await;
    let gate = gate_slot
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_else(|| panic!("夹具工厂必须产出审批门"));

    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    set_policy(&fx, session, "ask_when_needed").await;

    let llm = Arc::new(ScriptedLlm::new(
        "p4-ask-deny",
        vec![
            ScriptedResponse::function_call(
                "policy_probe_step",
                serde_json::json!({"step": 1, "path": "p4/ask.txt"}),
            ),
            ScriptedResponse::text("denied-but-finished"),
        ],
    ));
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_node = fx.stores().await;
    let stores_ctl = fx.stores().await;
    let node = fx.spawn_node_full(
        &cfg,
        stores_node.clone(),
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control: Arc<NativeControlPlane> = fx.node_control_full(
        &cfg,
        stores_ctl.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut rx = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let sub = submit_from(&control, tenant, team, owner, session, "biz-p4-ask-deny").await;

    // ── park：Held + 卡（策略 ask + 工具需确认 → 挂起） ──
    let events = collect_until_terminal(&mut rx, Duration::from_secs(20)).await;
    assert!(
        events.iter().any(|e| matches!(e,
            wire::SseEvent::RunInterrupted { reason, .. } if reason == wire::RUN_HELD_REASON)),
        "ask 档 + GatedTool Ask 必须挂起：{events:?}"
    );
    let scope = ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let pending = stores_ctl
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert_eq!(pending.len(), 1, "框架 pending 恰 1 条：{pending:?}");
    let call_id = pending[0]
        .request
        .function_call_id
        .clone()
        .unwrap_or_else(|| panic!("pending 必须带 function_call_id"));
    assert_eq!(
        open_narrow_rows(&fx, session).await.len(),
        1,
        "窄表卡恰 1 条"
    );

    // ── deny 回填 → 工具 0 执行 → 模型收到拒绝原因 → RunFinished ──
    let applied = control
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Deny {
                reason: "policy test denies".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("deny_by_call: {e}"));
    assert!(applied, "合法 deny 必须受理");
    let events2 = collect_until_terminal(&mut rx, Duration::from_secs(20)).await;
    assert!(
        events2
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "deny 恢复轮仍以 RunFinished 收尾（模型收到拒绝继续作答）：{events2:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "被拒工具 0 执行");
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "deny 后卡片必须清理"
    );
    let rec2 = stores_ctl
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get2: {e}"))
        .unwrap_or_else(|| panic!("missing2"));
    assert_eq!(rec2.state, RunState::Completed, "deny 后 run 正常收尾");

    if let Some(w) = node.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// P4 准入面锚：默认 cfg（enabled=true / rollout=100）下三档策略会话恒可进 native
//（默认值翻转 + 全类型准入的联动回归；双态装配本身见 server-core native_assembly_test）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p4_default_gate_admits_all_policy_sessions() {
    let fx = ClusterFixture::new(build_registry(Vec::new())).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let gate = Arc::new(agent::native_kernel::NativeAdmissionGate::new(
        &cfg,
        fx.db.clone(),
        stores.inner_runs.clone(),
    ));
    for policy in ["auto_approve", "ask_when_needed", "always_confirm"] {
        let session = fx.session(tenant, owner).await;
        set_policy(&fx, session, policy).await;
        assert!(
            gate.use_native(session).await,
            "P4 默认准入：{policy} 档会话必须可进 native"
        );
    }
    fx.cleanup().await;
}
