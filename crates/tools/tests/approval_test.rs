//! 审批窄 trait 与 adk 桥：ToolConfirmationRequest → 窄 ApprovalStore → Decision。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{ToolConfirmationDecision, ToolConfirmationHandler};
use tools::{AdkConfirmationBridge, ApprovalDecision, ApprovalRequest, ApprovalStore};

#[derive(Default)]
struct MemApproval {
    rows: std::sync::Mutex<Vec<ApprovalRequest>>,
    decided: std::sync::Mutex<std::collections::HashMap<String, ApprovalDecision>>,
}

#[async_trait::async_trait]
impl ApprovalStore for MemApproval {
    async fn record_pending(&self, req: ApprovalRequest) -> util::AppResult<()> {
        self.rows
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req);
        Ok(())
    }
    async fn list_pending(
        &self,
        _tenant_id: uuid::Uuid,
        _session_id: Option<uuid::Uuid>,
    ) -> util::AppResult<Vec<ApprovalRequest>> {
        Ok(self.rows.lock().unwrap_or_else(|p| p.into_inner()).clone())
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
    async fn pending_count(&self, _tenant_id: uuid::Uuid) -> util::AppResult<u64> {
        Ok(self.rows.lock().unwrap_or_else(|p| p.into_inner()).len() as u64)
    }
}

#[tokio::test]
async fn bridge_denies_when_no_decision_within_timeout() {
    let store = Arc::new(MemApproval::default());
    let bridge = AdkConfirmationBridge::new(store.clone(), Duration::from_millis(20));
    let req = adk_core::ToolConfirmationRequest::new(
        "shell",
        serde_json::json!({"cmd": "rm -rf /tmp/x"}),
    )
    .with_function_call_id("call-1");
    let decision = bridge.decide(&req).await;
    assert!(
        matches!(decision, Ok(ToolConfirmationDecision::Deny) | Err(_)),
        "超时未决 → 拒绝/超时错误"
    );
    assert_eq!(
        store.pending_count(uuid::Uuid::nil()).await.unwrap_or(0),
        1,
        "登记了待审批记录"
    );
}

#[tokio::test]
async fn decision_mapping_is_bijective() {
    assert!(matches!(
        tools::adk_decision(ToolConfirmationDecision::Approve),
        ApprovalDecision::Approve
    ));
    assert!(matches!(
        tools::to_adk(ApprovalDecision::Deny { reason: "x".into() }),
        ToolConfirmationDecision::Deny
    ));
}
