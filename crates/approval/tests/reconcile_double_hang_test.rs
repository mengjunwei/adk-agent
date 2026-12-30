//! P2-A1 双重挂卡同指纹幽灵卡回归锁（集群批次 2 设计 §A-1「配套」单测）：
//!
//! 同会话第二次挂起**同参数**调用（同指纹）时，首个已批准卡的宽视图条目在旧
//! 判定①（指纹匹配）下被框架面新 pending 永久豁免——幽灵卡永不被收口。修复后
//! 判定①按 **function_call_id** 匹配：同指纹新卡在框架面是 decide 清行后重登记
//! 的**新 call_id** 新 pending 行（存储层同指纹幂等保留原行：框架 SQL
//! `ON CONFLICT DO NOTHING` / 本仓宽视图 `or_insert_with` 同语义），同指纹新卡
//! 不再豁免旧残留——对账应收口第一卡、保护第二卡。
//!
//! 双 gate 模拟集群两节点（native_kernel_p3_ghost_test 同款形态）：gate_a =
//! 执行节点（宽视图持有方），gate_b = 决定节点（只写共享面，绝不触碰 gate_a
//! 内存宽视图）；共享同一业务 DB（窄表为跨节点事实源）。框架面用
//! `adk_core::InMemoryApprovalStore`（其 record_pending 同指纹 or_insert 保留
//! 原行，与生产 `adk_session::SqliteApprovalStore` 的 ON CONFLICT DO NOTHING
//! 幂等语义同形）。全离线，无需 node/worker。
use approval::ApprovalGateImpl;
use uuid::Uuid;

/// 临时文件 SQLite + 全表迁移，双 gate 共享同一 DB（决定跨节点可见）。
async fn setup() -> (
    ApprovalGateImpl,
    ApprovalGateImpl,
    adk_core::InMemoryApprovalStore,
) {
    let file =
        std::env::temp_dir().join(format!("adk-approval-p2a1-{}.db", Uuid::now_v7().simple()));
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
    (
        ApprovalGateImpl::new(db.clone()),
        ApprovalGateImpl::new(db),
        adk_core::InMemoryApprovalStore::new(),
    )
}

/// 停靠调用样本（inbox_native_test 同款形态）：同工具同参数 → 同指纹，仅
/// function_call_id 不同（一次调用一 id）。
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

/// 业务窄表行样本（执行节点 park_for_approval ② 面投影）。
fn narrow_pending(
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    run_id: Uuid,
    call_id: &str,
) -> tools::ApprovalRequest {
    tools::ApprovalRequest {
        request_id: Uuid::now_v7(),
        tenant_id: tenant,
        session_id: session,
        owner_user_id: owner,
        run_id: run_id.to_string(),
        function_call_id: call_id.into(),
        tool: "bash".into(),
        preview: r#"{"command":"cargo test"}"#.into(),
        created_at: chrono::Utc::now(),
    }
}

async fn inbox(gate: &ApprovalGateImpl, session: Uuid) -> Vec<approval::InboxItem> {
    gate.inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("收件箱视图失败: {e}"))
}

#[tokio::test]
async fn double_hang_same_fingerprint_reconciles_stale_first_card_and_keeps_second() {
    let (gate_a, gate_b, fw) = setup().await;
    gate_a
        .init_approval_service(None)
        .unwrap_or_else(|e| panic!("服务装配 a: {e}"));
    gate_b
        .init_approval_service(None)
        .unwrap_or_else(|e| panic!("服务装配 b: {e}"));
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    let run_id = Uuid::now_v7();
    let scope =
        adk_core::ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    // gate_a = 执行节点窄面视图（卡片登记面）；gate_b = 决定节点窄面视图（共享 DB）。
    let narrow_a = gate_a.for_session(tenant, session, owner);
    let narrow_b = gate_b.for_session(tenant, session, owner);

    // ── 回合 1：同参调用挂卡 1（三面登记：窄行 + 宽视图 + 框架面）──
    tools::ApprovalStore::record_pending(
        narrow_a.as_ref(),
        narrow_pending(tenant, owner, session, run_id, "call-1"),
    )
    .await
    .unwrap_or_else(|e| panic!("窄行登记 call-1: {e}"));
    assert!(
        tools::ApprovalStore::submit_inbox(&gate_a, held_call(tenant, owner, session, "call-1"))
            .await
            .unwrap_or_else(|e| panic!("收件箱提交 call-1: {e}")),
        "宽视图登记 call-1"
    );
    let req1 = held_call(tenant, owner, session, "call-1").request;
    adk_core::ApprovalStore::record_pending(&fw, &scope, &req1)
        .await
        .unwrap_or_else(|e| panic!("框架面登记 call-1: {e}"));
    let fingerprint = req1.fingerprint();

    // 活卡保护（修后口径不回归）：框架面挂起 call-1 == 条目 call-1 → 判定①命中
    // 豁免，对账零收口。
    let withdrawn_live = gate_a
        .reconcile_session_wide_view_with(session, &fw)
        .await
        .unwrap_or_else(|e| panic!("活卡对账: {e}"));
    assert_eq!(withdrawn_live, 0, "挂起中的活卡绝不被误收口");

    // ── 跨节点批准卡 1（决定节点 gate_b 只写共享面：窄表 CAS + 框架 decide；
    //    gate_a 内存宽视图无人触碰——幽灵卡前提）──
    assert!(
        tools::ApprovalStore::decide_by_call(
            narrow_b.as_ref(),
            "call-1",
            tools::ApprovalDecision::Approve { answer: None }
        )
        .await
        .unwrap_or_else(|e| panic!("窄表批准 call-1: {e}")),
        "跨节点窄表批准 call-1 命中"
    );
    adk_core::ApprovalStore::decide(&fw, &scope, &fingerprint, adk_core::ToolApproval::approve())
        .await
        .unwrap_or_else(|e| panic!("框架面决定 call-1: {e}"));

    // ── 回合 2：同参同指纹再挂卡 2（新 call-2；框架面旧 pending 已被 decide
    //    清行，重登记为新 call_id 新行；宽视图 adk_pending slot 幂等保留 call-1
    //    ——QA 幽灵卡形态）──
    tools::ApprovalStore::record_pending(
        narrow_a.as_ref(),
        narrow_pending(tenant, owner, session, run_id, "call-2"),
    )
    .await
    .unwrap_or_else(|e| panic!("窄行登记 call-2: {e}"));
    assert!(
        tools::ApprovalStore::submit_inbox(&gate_a, held_call(tenant, owner, session, "call-2"))
            .await
            .unwrap_or_else(|e| panic!("收件箱提交 call-2: {e}")),
        "宽视图重登记同指纹 call-2"
    );
    let req2 = held_call(tenant, owner, session, "call-2").request;
    assert_eq!(req2.fingerprint(), fingerprint, "同参重挂必须同指纹");
    adk_core::ApprovalStore::record_pending(&fw, &scope, &req2)
        .await
        .unwrap_or_else(|e| panic!("框架面登记 call-2: {e}"));

    // 幽灵形态复现：宽视图两张卡——call-1（已决残留）+ call-2（未决活卡，窄面
    // 兜底并入）。
    let ghost = inbox(&gate_a, session).await;
    assert_eq!(ghost.len(), 2, "双重挂卡形态：{ghost:?}");
    assert!(ghost.iter().any(|c| c.call_id == "call-1"), "已决首卡残留");
    assert!(
        ghost.iter().any(|c| c.call_id == "call-2"),
        "同指纹新卡在场"
    );

    // ── 修后对账：收口第一卡（框架面 pending 是 call-2 ≠ 条目 call-1，指纹不再
    //    豁免；窄行 call-1 已决）、保护第二卡 ──
    let withdrawn = gate_a
        .reconcile_session_wide_view_with(session, &fw)
        .await
        .unwrap_or_else(|e| panic!("幽灵对账: {e}"));
    assert!(withdrawn >= 1, "对账必须收口已决首卡：{withdrawn}");
    let after = inbox(&gate_a, session).await;
    assert!(
        after.iter().all(|c| c.call_id != "call-1"),
        "已决首卡必须消失：{after:?}"
    );
    assert!(
        after.iter().any(|c| c.call_id == "call-2"),
        "同指纹新卡必须保留（对账不收活卡）：{after:?}"
    );

    // 第二卡可用性不受影响：批准 call-2 闭环，再对账零残留。
    assert!(
        tools::ApprovalStore::decide_by_call(
            narrow_b.as_ref(),
            "call-2",
            tools::ApprovalDecision::Approve { answer: None }
        )
        .await
        .unwrap_or_else(|e| panic!("窄表批准 call-2: {e}")),
        "跨节点窄表批准 call-2 命中"
    );
    adk_core::ApprovalStore::decide(&fw, &scope, &fingerprint, adk_core::ToolApproval::approve())
        .await
        .unwrap_or_else(|e| panic!("框架面决定 call-2: {e}"));
    let withdrawn_final = gate_a
        .reconcile_session_wide_view_with(session, &fw)
        .await
        .unwrap_or_else(|e| panic!("收尾对账: {e}"));
    let final_view = inbox(&gate_a, session).await;
    assert!(
        final_view.is_empty(),
        "两卡全决后宽视图必须清空（withdrawn={withdrawn_final}）：{final_view:?}"
    );
}
