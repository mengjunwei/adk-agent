//! 原生收件箱对齐测试（审批链原生化批）：ApprovalGateImpl 组装 adk-core 原生
//! StoreApprovalService 后的闭环——停靠提交（submit_inbox → 收件箱请求卡片）、
//! 原生决策（decide_native → 决策落宽视图 store + 请求终态 + outcome_applied）、
//! 收件箱会话视图（inbox_by_session）、决策自动唤醒停靠的 durable run
//! （with_run_store 的 apply 唤醒路径——goal 停靠轮恢复的原生覆盖面）。
//! 夹具沿 approval_test.rs 惯例：临时文件 SQLite + 全表迁移。
use std::time::Duration;

use approval::{ApprovalGateImpl, InboxItem, NativeAction};
use uuid::Uuid;

/// 临时文件 SQLite + 全表迁移夹具（approval_test.rs 同款）。
async fn setup() -> ApprovalGateImpl {
    let file = std::env::temp_dir().join(format!(
        "adk-approval-native-{}.db",
        Uuid::now_v7().simple()
    ));
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    ApprovalGateImpl::new(db, Uuid::now_v7())
}

/// 装配原生服务（无 run store 版——决策闭环测试用）。
fn init_service(gate: &ApprovalGateImpl) {
    gate.init_approval_service(None)
        .unwrap_or_else(|e| panic!("服务装配失败: {e}"));
}

/// 停靠调用样本：工具内确认路径的 ApprovalCall 形态（hold_or_take_decision ②b
/// 构造的同款——scope=identity 口径、run_id=None 靠会话扫描兜底唤醒）。
fn held_call(tenant: Uuid, owner: Uuid, session: Uuid, call_id: &str) -> adk_core::ApprovalCall {
    adk_core::ApprovalCall {
        scope: adk_core::ApprovalScope::new(
            tenant.to_string(),
            owner.to_string(),
            session.to_string(),
        ),
        request: adk_core::ToolConfirmationRequest {
            tool_name: "bash".into(),
            function_call_id: Some(call_id.into()),
            args: serde_json::json!({ "command": "cargo test" }),
            acting: None,
            origin: None,
            evidence: Vec::new(),
        },
        reason: "Tool 'bash' requires user approval".into(),
        agent_name: "root".into(),
        invocation_id: "inv-1".into(),
        run_id: None,
        acting: None,
    }
}

/// 提交断言辅助（bool 断言带上下文）。
async fn submit(
    gate: &ApprovalGateImpl,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    call_id: &str,
) -> bool {
    tools::ApprovalStore::submit_inbox(gate, held_call(tenant, owner, session, call_id))
        .await
        .unwrap_or_else(|e| panic!("提交失败: {e}"))
}

/// 收件箱视图辅助（错误即 panic 带上下文）。
async fn inbox(gate: &ApprovalGateImpl, session: Uuid) -> Vec<InboxItem> {
    gate.inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("收件箱视图失败: {e}"))
}

/// submit → inbox → decide(Approve) 闭环：宽视图决定就位（take_approval 取走）+
/// pending 清 + 请求 Approved/applied + 收件箱视图按会话过滤。
#[tokio::test]
async fn native_decide_approve_closes_the_loop() {
    let gate = setup().await;
    init_service(&gate);
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();

    // 停靠提交：submit_inbox（工具内确认 ②b 面）——收件箱产生请求卡片
    assert!(
        submit(&gate, tenant, owner, session, "call-1").await,
        "服务已装配，提交必须走原生面"
    );

    // 收件箱会话视图：条目可见（call_id 反查自停靠调用）；他会话不可见
    let items = inbox(&gate, session).await;
    assert_eq!(items.len(), 1, "本会话一条停靠项");
    assert_eq!(items[0].call_id, "call-1");
    assert_eq!(items[0].tool, "bash");
    assert!(items[0].request_id.starts_with("apr_"), "原生请求 id 形态");
    assert!(inbox(&gate, Uuid::now_v7()).await.is_empty());

    // 原生决策（call_id 寻址——REST approve 主路径）
    let resolved = gate
        .decide_native("call-1", NativeAction::Approve)
        .await
        .unwrap_or_else(|e| panic!("决策失败: {e}"))
        .unwrap_or_else(|| panic!("收件箱有 open 请求，原生路径必须命中"));
    assert_eq!(resolved.state, adk_core::ApprovalState::Approved);
    assert!(resolved.outcome_applied, "决策落 store 后 outcome 已应用");

    // 宽视图：pending 清（决策语义）+ 决定就位（take_approval 消费语义）
    let scope =
        adk_core::ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let pending = adk_core::ApprovalStore::pending(&gate, &scope)
        .await
        .unwrap_or_else(|e| panic!("pending 查询失败: {e}"));
    assert!(pending.is_empty(), "决策已清 pending 条目");
    let fingerprint = held_call(tenant, owner, session, "call-1")
        .request
        .fingerprint();
    let approval = adk_core::ApprovalStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("take_approval 失败: {e}"))
        .unwrap_or_else(|| panic!("决定必须就位"));
    assert_eq!(
        approval.decision,
        adk_core::ToolConfirmationDecision::Approve
    );

    // 收件箱视图：open 请求已终态 + applied，不再列出
    assert!(inbox(&gate, session).await.is_empty());
}

/// 原生决策 Reject：请求 Rejected、宽视图决定 deny+reason（message 到达模型面）。
#[tokio::test]
async fn native_decide_reject_carries_reason() {
    let gate = setup().await;
    init_service(&gate);
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    assert!(submit(&gate, tenant, owner, session, "call-2").await);
    let resolved = gate
        .decide_native(
            "call-2",
            NativeAction::Reject {
                reason: "too risky".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("决策失败: {e}"))
        .unwrap_or_else(|| panic!("原生路径命中"));
    assert_eq!(resolved.state, adk_core::ApprovalState::Rejected);
    let scope =
        adk_core::ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let fingerprint = held_call(tenant, owner, session, "call-2")
        .request
        .fingerprint();
    let approval = adk_core::ApprovalStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("take_approval 失败: {e}"))
        .unwrap_or_else(|| panic!("拒绝决定必须就位"));
    assert_eq!(approval.decision, adk_core::ToolConfirmationDecision::Deny);
    assert!(
        approval
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("too risky"),
        "拒绝 reason 经 message 到达模型面：{:?}",
        approval.message
    );
}

/// 原生决策 Respond（ask 文本）：请求 Responded、outcome deny+文本。
#[tokio::test]
async fn native_decide_respond_carries_answer_text() {
    let gate = setup().await;
    init_service(&gate);
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    assert!(submit(&gate, tenant, owner, session, "call-3").await);
    let resolved = gate
        .decide_native(
            "call-3",
            NativeAction::Respond {
                text: "use blue".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("决策失败: {e}"))
        .unwrap_or_else(|| panic!("原生路径命中"));
    assert_eq!(resolved.state, adk_core::ApprovalState::Responded);
    let scope =
        adk_core::ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let fingerprint = held_call(tenant, owner, session, "call-3")
        .request
        .fingerprint();
    let approval = adk_core::ApprovalStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("take_approval 失败: {e}"))
        .unwrap_or_else(|| panic!("Respond 决定必须就位"));
    assert_eq!(approval.decision, adk_core::ToolConfirmationDecision::Deny);
    assert!(
        approval
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("use blue"),
        "ask 答案文本经 message 到达模型面：{:?}",
        approval.message
    );
}

/// 服务未装配：submit_inbox 返回 false、decide_native 返回 None——窄面单轨
/// 行为与原生化之前一致（兜底路径的编译期锁定）。
#[tokio::test]
async fn uninit_service_falls_back_to_narrow_path() {
    let gate = setup().await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    assert!(!submit(&gate, tenant, owner, session, "call-4").await);
    assert!(
        gate.decide_native("call-4", NativeAction::Approve)
            .await
            .unwrap_or_else(|e| panic!("决策失败: {e}"))
            .is_none()
    );
    // 收件箱视图为空（宽面无请求）
    assert!(inbox(&gate, session).await.is_empty());
}

/// 决策自动唤醒停靠的 durable run（with_run_store 的 apply 唤醒路径）：
/// pause 档停靠轮形态（Waiting + checkpoint AwaitingApproval 指纹命中）在
/// decide_native 后被原生 wake——goal 停靠轮恢复的原生覆盖面（wake_session_parked
/// 钩子退役的等价性证据）。镜像框架 approval.rs
/// resolving_a_request_wakes_a_later_run_parked_on_the_call 场景。
#[tokio::test]
async fn native_decide_wakes_the_run_parked_on_the_call() {
    use adk_core::{DurableRunStore, InMemoryRunStore, NewRun, RunCheckpointRef};

    let gate = setup().await;
    let runs = std::sync::Arc::new(InMemoryRunStore::new());
    gate.init_approval_service(Some(runs.clone()))
        .unwrap_or_else(|e| panic!("服务装配失败: {e}"));
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();

    // 停靠轮形态（goal worker.rs set_checkpoint(AwaitingApproval) + wait 同款）
    let new = NewRun::new(
        "goal",
        tenant.to_string(),
        owner.to_string(),
        "root",
        serde_json::json!({}),
    )
    .with_session_id(session.to_string());
    let run_id = runs
        .enqueue(new)
        .await
        .unwrap_or_else(|e| panic!("enqueue 失败: {e}"))
        .record()
        .unwrap_or_else(|| panic!("enqueue 记录缺失"))
        .run_id
        .clone();
    let claim = runs
        .claim("goal", "worker", Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("claim 失败: {e}"))
        .unwrap_or_else(|| panic!("停靠轮应可被 claim"));
    let fingerprint = held_call(tenant, owner, session, "call-5")
        .request
        .fingerprint();
    runs.set_checkpoint(
        &run_id,
        claim.epoch,
        RunCheckpointRef::AwaitingApproval {
            session_id: session.to_string(),
            invocation_id: None,
            fingerprints: vec![fingerprint],
            expires_at: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("set_checkpoint 失败: {e}"));
    runs.wait(&run_id, claim.epoch, None)
        .await
        .unwrap_or_else(|e| panic!("wait 停靠失败: {e}"));

    // 停靠提交（run_id=None——工具层拿不到 durable run id，靠会话扫描兜底）+ 决策
    assert!(submit(&gate, tenant, owner, session, "call-5").await);
    gate.decide_native("call-5", NativeAction::Approve)
        .await
        .unwrap_or_else(|e| panic!("决策失败: {e}"))
        .unwrap_or_else(|| panic!("原生路径命中"));

    // 原生 apply 已唤醒停靠轮（指纹命中的 Waiting run）
    let woken = runs
        .claim("goal", "worker", Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("claim 失败: {e}"));
    assert_eq!(
        woken.map(|c| c.record.run_id),
        Some(run_id),
        "决策后停靠轮被原生 apply 唤醒"
    );
}

/// 重复决策幂等（端到端口径）：首次决策已闭环（pending 清 + 请求终态 + applied）
/// 后，decide_native 的两路寻址（请求 id / call_id 反查 adk_pending）均未命中返回
/// None——REST 层回落窄面（decide_by_call 同样 miss）落 4101 幂等回执，不泄露
/// 存在性。decide_native 内部的 already_resolved 分支只覆盖"决策前一瞬并发终态"
/// 的窗口（重读命中已终态请求时按幂等成功返回当前形态）。
#[tokio::test]
async fn native_decide_is_idempotent_after_resolution() {
    let gate = setup().await;
    init_service(&gate);
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    assert!(submit(&gate, tenant, owner, session, "call-6").await);
    let first = gate
        .decide_native("call-6", NativeAction::Approve)
        .await
        .unwrap_or_else(|e| panic!("决策失败: {e}"))
        .unwrap_or_else(|| panic!("首次决策命中"));
    assert_eq!(first.state, adk_core::ApprovalState::Approved);
    // 二次决策：原生面已闭环——寻址 miss 返回 None（REST 层由此回落窄面 → 4101）
    assert!(
        gate.decide_native("call-6", NativeAction::Approve)
            .await
            .unwrap_or_else(|e| panic!("决策失败: {e}"))
            .is_none()
    );
    // 请求 id 寻址已终态请求同样不重开决策面（is_open=false）
    assert!(
        gate.decide_native(&first.id, NativeAction::Approve)
            .await
            .unwrap_or_else(|e| panic!("决策失败: {e}"))
            .is_none(),
        "已终态请求不再进入决策面（is_open=false），重复请求由 REST 4101 承载"
    );
}
