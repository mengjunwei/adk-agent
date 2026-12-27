//! P3 审批幽灵卡三项一次清（R2-1 / R2-2a / R2-2b 同根因）agent 层验收：
//! ① R2-1：跨节点已决/已清后，执行节点内存宽视图经 `reconcile_session_wide_view`
//!    对账收口——`GET /approvals` 三节点视图一致（挂起卡三节点都能看到、已决卡
//!    三节点都消失）；
//! ② 活卡保护：共享框架面仍挂起或窄表仍未决的条目绝不被误收口；
//! ③ 对账不破坏审批闭环（收口后恢复轮照常消费决定完成 run）。
//!
//! 双 gate 模拟集群两节点：各自独立的 `ApprovalGateImpl`（互不相通的内存宽视图）
//! 共享同一业务 DB（窄表/框架面为跨节点事实源）。全离线脚本假模型。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, OnConflict, RunState};
use adk_model::{ScriptedLlm, ScriptedResponse};
use harness::*;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

struct LateToolset(std::sync::OnceLock<Arc<dyn adk_core::Toolset>>);

#[async_trait::async_trait]
impl adk_core::Toolset for LateToolset {
    fn name(&self) -> &str {
        "late-toolset-p3"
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

fn ask_user_registry(gate: &Arc<approval::ApprovalGateImpl>) -> Arc<dyn adk_core::Toolset> {
    build_registry(vec![tools::builtin::ask_user_tool(Some(
        gate.clone() as Arc<dyn tools::ApprovalStore>
    ))])
}

async fn open_narrow_rows(
    fx: &ClusterFixture,
    session: uuid::Uuid,
) -> Vec<db_entities::approval_pending::Model> {
    db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(session))
        .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查卡片: {e}"))
}

async fn team_of(fx: &ClusterFixture, tenant: uuid::Uuid, owner: uuid::Uuid) -> uuid::Uuid {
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

async fn next_terminal(
    rx: &mut tokio::sync::mpsc::Receiver<wire::SseEvent>,
) -> Option<wire::SseEvent> {
    let mut out = None;
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(ev) = rx.recv().await {
            if is_terminal_ev(&ev) {
                out = Some(ev);
                break;
            }
        }
    })
    .await;
    out
}

// ---------------------------------------------------------------------------
// ① R2-1：跨节点批准（另一 gate 只写共享面）后，执行节点宽视图幽灵卡被对账收口
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p3_cross_node_approve_ghost_card_reconciled_from_executor_wide_view() {
    let late = Arc::new(LateToolset(std::sync::OnceLock::new()));
    let fx = ClusterFixture::new(late.clone()).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    // gate_a = 执行节点（宽视图 + ask_user 停靠提交面）；gate_b = 决定节点（只写共享面）。
    let gate_a = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));
    gate_a
        .init_approval_service(None)
        .unwrap_or_else(|e| panic!("init service a: {e}"));
    let gate_b = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));
    gate_b
        .init_approval_service(None)
        .unwrap_or_else(|e| panic!("init service b: {e}"));
    assert!(late.0.set(ask_user_registry(&gate_a)).is_ok());

    let llm = Arc::new(ScriptedLlm::new(
        "p3-ghost",
        vec![
            ScriptedResponse::function_call(
                "ask_user",
                serde_json::json!({"question": "P3_GHOST_Q"}),
            ),
            ScriptedResponse::text("resumed-after-reconcile"),
        ],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    // 执行节点先跑 park（attempt 1），随后 abort——跨节点批准后的恢复轮留待收口后
    // 由新 worker 节点跑（宽视图收口不得破坏恢复消费链）。
    let node_a = fx.spawn_node_full(
        &cfg,
        stores.clone(),
        models.clone(),
        true,
        None,
        Some(gate_a.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control_a = node_a.control.clone();
    let control_b = fx.node_control_full(
        &cfg,
        fx.stores().await,
        Some(gate_b.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let input = run_input("biz-p3-ghost", "幽灵卡对账");
    control_b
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
    let held = next_terminal(&mut bus_b).await;
    assert!(
        held.is_some(),
        "ask_user 挂起帧（Held RunInterrupted）未到达"
    );
    let cards = open_narrow_rows(&fx, session).await;
    assert_eq!(cards.len(), 1, "挂起 1 张窄表卡");
    let call_id = cards[0].function_call_id.clone();

    // 执行节点宽视图确有该卡（own 视图）。
    let own_view = gate_a
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox a: {e}"));
    assert_eq!(own_view.len(), 1, "执行节点自有视图 1 卡");
    assert_eq!(own_view[0].call_id, call_id);

    // 停掉执行 worker：跨节点批准后的恢复轮不在执行节点消费（QA 拓扑：恢复轮跑在
    // 第三节点，执行节点宽视图无人收口 → 幽灵卡）。
    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }

    // 跨节点批准（gate_b 只经共享层 CAS + 框架 decide + wake——绝不触碰 gate_a 宽视图）。
    let decided = control_b
        .approve_by_call(
            tenant,
            owner,
            session,
            &call_id,
            &tools::ApprovalDecision::Approve {
                answer: Some("CROSS_ANSWER".into()),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("approve: {e}"));
    assert!(decided, "跨节点批准成功");

    // R2-1 幽灵卡：共享面已决（窄行已决/框架 pending 已清），执行节点宽视图仍显示卡。
    let ghost = gate_a
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox ghost: {e}"));
    assert_eq!(
        ghost.len(),
        1,
        "跨节点批准后执行节点宽视图残留幽灵卡（复现 QA R2-1）"
    );

    // 新代码：宽视图对账收口（旧代码无此路径——GET /approvals 持续返回幽灵卡）。
    let withdrawn = control_a
        .reconcile_session_wide_view(session)
        .await
        .unwrap_or_else(|e| panic!("reconcile: {e}"));
    assert!(withdrawn >= 1, "对账收口幽灵卡：{withdrawn}");
    let after = gate_a
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox after: {e}"));
    assert!(
        after.is_empty(),
        "收口后执行节点视图不再显示已决卡（三节点视图一致）：{after:?}"
    );

    // 收口只清宽视图条目（withdraw 关单），共享决定面完好：新 worker 节点（gate_b
    // 视图）恢复轮照常消费窄表决定完成 run。
    let node_c = fx.spawn_node_full(
        &cfg,
        fx.stores().await,
        models,
        true,
        None,
        Some(gate_b.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let _ = next_terminal(&mut bus_b).await;
    let queue = cfg.queue.clone();
    wait_until("恢复轮完成", Duration::from_secs(15), || {
        let runs = stores.inner_runs.clone();
        let queue = queue.clone();
        async move {
            let list = runs
                .list(
                    adk_core::RunFilter::default()
                        .queue(queue)
                        .session_id(session.to_string()),
                )
                .await
                .unwrap_or_default();
            !list.is_empty() && list.iter().all(|r| r.state == RunState::Completed)
        }
    })
    .await;
    assert!(
        open_narrow_rows(&fx, session).await.is_empty(),
        "恢复消费后窄表卡清空"
    );

    if let Some(w) = node_c.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ② 活卡保护：共享框架面挂起 / 窄表未决的条目绝不被误收口
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p3_wide_view_reconcile_preserves_live_pending_cards() {
    let late = Arc::new(LateToolset(std::sync::OnceLock::new()));
    let fx = ClusterFixture::new(late.clone()).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let gate_a = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));
    gate_a
        .init_approval_service(None)
        .unwrap_or_else(|e| panic!("init service: {e}"));
    assert!(late.0.set(ask_user_registry(&gate_a)).is_ok());
    let llm = Arc::new(ScriptedLlm::new(
        "p3-live-card",
        vec![ScriptedResponse::function_call(
            "ask_user",
            serde_json::json!({"question": "P3_LIVE_Q"}),
        )],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        stores,
        models,
        true,
        None,
        Some(gate_a.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let control_a = node_a.control.clone();
    let mut bus = control_a
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let input = run_input("biz-p3-live", "活卡保护");
    control_a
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
    assert_eq!(open_narrow_rows(&fx, session).await.len(), 1, "挂起 1 卡");

    // 挂起未决态跑对账：框架 pending 在 + 窄行未决 → 零收口，视图照常出卡。
    let withdrawn = control_a
        .reconcile_session_wide_view(session)
        .await
        .unwrap_or_else(|e| panic!("reconcile: {e}"));
    assert_eq!(withdrawn, 0, "活卡绝不被误收口");
    let view = gate_a
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox: {e}"));
    assert_eq!(view.len(), 1, "挂起卡照常显示");
    let st = control_a
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st: {e}"));
    assert_eq!(st.state, Some(RunState::Waiting), "run 保持停靠");
    // 全会话扫描口径同样零收口。
    let withdrawn_all = control_a
        .reconcile_ghost_approvals(16)
        .await
        .unwrap_or_else(|e| panic!("reconcile all: {e}"));
    assert_eq!(withdrawn_all, 0, "全会话对账同样不收活卡");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
