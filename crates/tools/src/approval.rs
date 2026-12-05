//! 审批域窄接口（接口反转，同 audit 模式）：本层定义、L3 `approval` 域实现。
//! adk 侧的宽接口 `adk_core::ApprovalStore`（11 方法，镜像 governance.rs:1036）由 L3 直接实现；
//! 本层只保留 run 生命周期真正需要的窄面，避免 L2 反向依赖 L3。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{ToolConfirmationDecision, ToolConfirmationHandler, ToolConfirmationRequest};
use serde::{Deserialize, Serialize};
use util::AppResult;
use util_redact::Redactor;
use uuid::Uuid;

/// 审批决定（窄侧；`Deny` 携带原因，adk 侧 `ToolConfirmationDecision::Deny` 无原因字段）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Deny { reason: String },
}

/// 待审批记录（wire::ApprovalDecision 的服务端内核形态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub request_id: Uuid,
    pub tenant_id: Uuid,
    pub session_id: Uuid,
    pub run_id: String,
    pub function_call_id: String,
    pub tool: String,
    /// 工具参数预览（已脱敏，供前端展示）
    pub preview: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// 窄审批存储：L3 `approval::ApprovalGateImpl` 实现（计划 4 消费点）。
#[async_trait::async_trait]
pub trait ApprovalStore: Send + Sync {
    async fn record_pending(&self, req: ApprovalRequest) -> AppResult<()>;
    async fn list_pending(
        &self,
        tenant_id: Uuid,
        session_id: Option<Uuid>,
    ) -> AppResult<Vec<ApprovalRequest>>;
    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>>;
    async fn decide(&self, request_id: Uuid, decision: ApprovalDecision) -> AppResult<bool>;
    async fn pending_count(&self, tenant_id: Uuid) -> AppResult<u64>;
}

/// adk → 窄侧决定映射。
pub fn adk_decision(d: ToolConfirmationDecision) -> ApprovalDecision {
    match d {
        ToolConfirmationDecision::Approve => ApprovalDecision::Approve,
        ToolConfirmationDecision::Deny => ApprovalDecision::Deny {
            reason: "拒绝".into(),
        },
    }
}

/// 窄侧 → adk 决定映射（reason 只留窄侧/审计，adk 侧丢弃）。
pub fn to_adk(d: ApprovalDecision) -> ToolConfirmationDecision {
    match d {
        ApprovalDecision::Approve => ToolConfirmationDecision::Approve,
        ApprovalDecision::Deny { reason } => {
            tracing::debug!(reason, "审批拒绝原因仅保留窄侧/审计，adk 侧决定为 Deny");
            ToolConfirmationDecision::Deny
        }
    }
}

/// 审批桥：把 `ToolConfirmationHandler::decide` 接到窄 `ApprovalStore`。
///
/// 回路（设计 §4.1/§5）：工具触发确认 → 落 APPROVAL_REQUESTED + SSE `approval_requested`
/// → REST approve 写回 store → 桥在 timeout 内轮询 `take_decision` → 决定注入下一轮
/// `RunConfig::tool_confirmation_decisions`。
pub struct AdkConfirmationBridge {
    store: Arc<dyn ApprovalStore>,
    timeout: Duration,
    poll_interval: Duration,
}

impl AdkConfirmationBridge {
    pub fn new(store: Arc<dyn ApprovalStore>, timeout: Duration) -> Self {
        Self {
            store,
            timeout,
            poll_interval: Duration::from_millis(50),
        }
    }
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }
}

impl std::fmt::Debug for AdkConfirmationBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdkConfirmationBridge")
            .finish_non_exhaustive()
    }
}

/// store 侧错误（util::AppError）→ adk 错误。
fn store_err(e: util::AppError) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Agent,
        adk_core::ErrorCategory::Internal,
        "approval.store.failed",
        e.to_string(),
    )
}

#[async_trait::async_trait]
impl ToolConfirmationHandler for AdkConfirmationBridge {
    async fn decide(
        &self,
        request: &ToolConfirmationRequest,
    ) -> adk_core::Result<ToolConfirmationDecision> {
        let call_id = request
            .function_call_id
            .clone()
            .unwrap_or_else(|| format!("anon-{}", Uuid::now_v7()));
        // 先落待审批记录（APPROVAL_REQUESTED）；预览参数脱敏后供前端展示。
        // 桥层拿不到租户/会话维度（ToolConfirmationRequest 不携带），置 nil 占位；
        // run 侧 L3 ApprovalGateImpl 持真实租户上下文写同一 store。
        let pending = ApprovalRequest {
            request_id: Uuid::now_v7(),
            tenant_id: Uuid::nil(),
            session_id: Uuid::nil(),
            run_id: String::new(),
            function_call_id: call_id.clone(),
            tool: request.tool_name.clone(),
            preview: Redactor::new().redact(&request.args.to_string()),
            created_at: chrono::Utc::now(),
        };
        self.store
            .record_pending(pending)
            .await
            .map_err(store_err)?;
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            match self.store.take_decision(&call_id).await {
                Ok(Some(d)) => return Ok(to_adk(d)),
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        return Ok(ToolConfirmationDecision::Deny);
                    }
                    tokio::time::sleep(self.poll_interval).await;
                }
                Err(e) => return Err(store_err(e)),
            }
        }
    }
}
