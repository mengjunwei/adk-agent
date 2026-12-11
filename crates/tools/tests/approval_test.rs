//! 审批窄 trait 与 adk 桥：ToolConfirmationRequest → 窄 ApprovalStore → Decision。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{ToolConfirmationDecision, ToolConfirmationHandler};
use tools::{AdkConfirmationBridge, ApprovalCtx, ApprovalDecision, ApprovalRequest, ApprovalStore};

#[derive(Default)]
struct MemApproval {
    rows: std::sync::Mutex<Vec<ApprovalRequest>>,
    decided: std::sync::Mutex<std::collections::HashMap<String, ApprovalDecision>>,
}

#[async_trait::async_trait]
impl ApprovalStore for MemApproval {
    // upsert：同 function_call_id 重复登记不产生第二条（桥重试/恢复场景幂等）。
    async fn record_pending(&self, req: ApprovalRequest) -> util::AppResult<()> {
        let mut rows = self.rows.lock().unwrap_or_else(|p| p.into_inner());
        match rows
            .iter_mut()
            .find(|r| r.function_call_id == req.function_call_id)
        {
            Some(slot) => *slot = req,
            None => rows.push(req),
        }
        Ok(())
    }
    async fn list_pending(
        &self,
        tenant_id: uuid::Uuid,
        session_id: Option<uuid::Uuid>,
    ) -> util::AppResult<Vec<ApprovalRequest>> {
        Ok(self
            .rows
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|r| r.tenant_id == tenant_id && session_id.is_none_or(|s| r.session_id == s))
            .cloned()
            .collect())
    }
    async fn take_decision(
        &self,
        function_call_id: &str,
    ) -> util::AppResult<Option<ApprovalDecision>> {
        Ok(self
            .decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(function_call_id))
    }
    async fn decide(
        &self,
        request_id: uuid::Uuid,
        decision: ApprovalDecision,
    ) -> util::AppResult<bool> {
        let mut rows = self.rows.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pos) = rows.iter().position(|r| r.request_id == request_id) else {
            return Ok(false);
        };
        let req = rows.remove(pos);
        self.decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(req.function_call_id.clone(), decision);
        Ok(true)
    }
    async fn decide_by_call(
        &self,
        function_call_id: &str,
        decision: ApprovalDecision,
    ) -> util::AppResult<bool> {
        let rows = self.rows.lock().unwrap_or_else(|p| p.into_inner());
        if rows.iter().any(|r| r.function_call_id == function_call_id) {
            self.decided
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(function_call_id.to_string(), decision);
            Ok(true)
        } else {
            Ok(false)
        }
    }
    async fn ownership_by_call(
        &self,
        function_call_id: &str,
    ) -> util::AppResult<Option<(uuid::Uuid, uuid::Uuid, uuid::Uuid)>> {
        Ok(self
            .rows
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|r| r.function_call_id == function_call_id)
            .map(|r| (r.tenant_id, r.owner_user_id, r.session_id)))
    }
    async fn pending_count(&self, tenant_id: uuid::Uuid) -> util::AppResult<u64> {
        Ok(self
            .rows
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|r| r.tenant_id == tenant_id)
            .count() as u64)
    }
    async fn cancel_pending(&self, function_call_id: &str) -> util::AppResult<bool> {
        let mut rows = self.rows.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pos) = rows
            .iter()
            .position(|r| r.function_call_id == function_call_id)
        else {
            return Ok(false);
        };
        rows.remove(pos);
        Ok(true)
    }
    async fn ownership(
        &self,
        request_id: uuid::Uuid,
    ) -> util::AppResult<Option<(uuid::Uuid, uuid::Uuid, uuid::Uuid)>> {
        Ok(self
            .rows
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|r| r.request_id == request_id)
            .map(|r| (r.tenant_id, r.owner_user_id, r.session_id)))
    }
}

/// 审批无超时（docs/approval-timeout-semantics.md）：桥 decide 无内建 deadline——
/// 等待窗过后仍在等待、**不返回 Deny**、pending 行不被 cancel（它是 REST approve
/// 回填的寻址事实源，cancel 会把挂起调用变成无法回填的孤儿）；决定到达才返回。
/// 框架侧 `tool_confirmation_timeout` 到点 drop 本 future 并把调用转 held。
#[tokio::test]
async fn bridge_waits_past_any_timeout_without_denying() {
    let store = Arc::new(MemApproval::default());
    let ctx = ApprovalCtx {
        tenant_id: uuid::Uuid::now_v7(),
        owner_user_id: uuid::Uuid::now_v7(),
        session_id: uuid::Uuid::now_v7(),
        run_id: "run-1".into(),
    };
    let tenant = ctx.tenant_id;
    let bridge = AdkConfirmationBridge::new(store.clone(), ctx)
        .with_poll_interval(Duration::from_millis(20));
    let req = adk_core::ToolConfirmationRequest::new(
        "shell",
        serde_json::json!({"cmd": "rm -rf /tmp/x"}),
    )
    .with_function_call_id("call-1");
    let handle = tokio::spawn(async move { bridge.decide(&req).await });
    // 越过旧超时窗（20ms）留足余量：无内建 deadline——仍在等待
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !handle.is_finished(),
        "无内建 deadline：超时窗过后仍在等待，绝不自动 Deny"
    );
    assert_eq!(
        store.pending_count(tenant).await.unwrap_or(u64::MAX),
        1,
        "等待行保留——不因时长 cancel（REST 回填的寻址事实源）"
    );
    // 用户决定到达 → 桥取走返回（不是超时拒绝）
    store
        .decide_by_call("call-1", ApprovalDecision::Approve { answer: None })
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 失败: {e}"));
    let decision = handle
        .await
        .unwrap_or_else(|e| panic!("桥任务 join 失败: {e}"))
        .unwrap_or_else(|e| panic!("桥 decide 失败: {}", e.message));
    assert_eq!(
        decision,
        ToolConfirmationDecision::Approve,
        "决定到达才返回——绝不超时 Deny"
    );
}

#[tokio::test]
async fn ctx_injected_and_duplicate_call_id_upserted() {
    let store = Arc::new(MemApproval::default());
    let ctx = ApprovalCtx {
        tenant_id: uuid::Uuid::now_v7(),
        owner_user_id: uuid::Uuid::now_v7(),
        session_id: uuid::Uuid::now_v7(),
        run_id: "run-1".into(),
    };
    let (tenant, session) = (ctx.tenant_id, ctx.session_id);
    let bridge = AdkConfirmationBridge::new(store.clone(), ctx)
        .with_poll_interval(Duration::from_millis(5));
    let req = adk_core::ToolConfirmationRequest::new("shell", serde_json::json!({"cmd": "ls"}))
        .with_function_call_id("call-1");

    // 预置决定 → 桥轮询立即取回（不触超时），同 call_id 连续两次 decide。
    for _ in 0..2 {
        store
            .decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert("call-1".into(), ApprovalDecision::Approve { answer: None });
        let decision = bridge.decide(&req).await;
        assert!(
            matches!(decision, Ok(ToolConfirmationDecision::Approve)),
            "take_decision 命中 → Approve"
        );
    }

    // ctx 注入生效：生产 REST 回路按 tenant（+session）可查到记录，且非 nil 占位。
    let pending = store
        .list_pending(tenant, Some(session))
        .await
        .unwrap_or_default();
    assert_eq!(pending.len(), 1, "同 call_id 二次登记 upsert，不产生第二条");
    let row = pending.first();
    assert!(row.is_some(), "list_pending(tenant, session) 命中登记记录");
    if let Some(r) = row {
        assert_eq!(r.tenant_id, tenant, "租户来自 ApprovalCtx，非 nil 占位");
        assert_eq!(r.session_id, session);
        assert_eq!(r.run_id, "run-1");
        assert_eq!(r.tool, "shell");
        assert_eq!(store.pending_count(tenant).await.unwrap_or(u64::MAX), 1);
    }
}

/// 终审 F1 放行回路：桥 decide 挂起（真实 call_id）→ decide_by_call 按 call 键
/// 写决定 → 桥轮询 take_decision 取走 Approve——放行链路闭合（写/取两半分工）。
#[tokio::test]
async fn decide_by_call_writes_and_bridge_takes_decision() {
    let store = Arc::new(MemApproval::default());
    let ctx = ApprovalCtx {
        tenant_id: uuid::Uuid::now_v7(),
        owner_user_id: uuid::Uuid::now_v7(),
        session_id: uuid::Uuid::now_v7(),
        run_id: "run-f1".into(),
    };
    let bridge = AdkConfirmationBridge::new(store.clone(), ctx)
        .with_poll_interval(Duration::from_millis(5));
    let req = adk_core::ToolConfirmationRequest::new("shell", serde_json::json!({"cmd": "rm"}))
        .with_function_call_id("call-f1");
    let handle = tokio::spawn(async move { bridge.decide(&req).await });
    // 等桥登记 pending（轮询 ownership_by_call 命中）
    let mut seen = false;
    for _ in 0..200 {
        if store
            .ownership_by_call("call-f1")
            .await
            .unwrap_or(None)
            .is_some()
        {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seen, "桥必须先按 call_id 登记 pending");
    // REST 侧按 call 键写回决定（查无的 call_id → false 幂等）
    let miss = store
        .decide_by_call("call-ghost", ApprovalDecision::Approve { answer: None })
        .await
        .unwrap_or(true);
    assert!(!miss, "查无 call_id 回填落 false");
    let wrote = store
        .decide_by_call("call-f1", ApprovalDecision::Approve { answer: None })
        .await
        .unwrap_or(false);
    assert!(wrote, "按 call_id 写回决定成功");
    let decision = handle
        .await
        .unwrap_or_else(|e| panic!("桥任务 join 失败: {e}"))
        .unwrap_or_else(|e| panic!("桥 decide 失败: {}", e.message));
    assert!(
        matches!(decision, ToolConfirmationDecision::Approve),
        "桥轮询取到决定 → 放行"
    );
}

#[tokio::test]
async fn decision_mapping_is_bijective() {
    assert!(matches!(
        tools::adk_decision(ToolConfirmationDecision::Approve),
        ApprovalDecision::Approve { answer: None }
    ));
    assert!(matches!(
        tools::adk_decision(ToolConfirmationDecision::Deny),
        ApprovalDecision::Deny { .. }
    ));
    assert!(matches!(
        tools::to_adk(ApprovalDecision::Approve { answer: None }),
        ToolConfirmationDecision::Approve
    ));
    assert!(matches!(
        tools::to_adk(ApprovalDecision::Deny { reason: "x".into() }),
        ToolConfirmationDecision::Deny
    ));
}
