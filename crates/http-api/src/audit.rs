//! 审计协议：trait 定义在 http-api（设计 §1.2 钦定分层例外），audit crate（Task 8）
//! 实现并经 inventory 注册；feature 关闭时无注册者 → collect_recorder 返回
//! NoopRecorder（自动 no-op，§1.3 连带行为矩阵）。
use futures::future::BoxFuture;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub tenant_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    /// "sessions.create" 等 域.动作 点分式
    pub operation: String,
    pub resource_type: String,
    pub resource_id: Option<Uuid>,
    pub detail: Option<serde_json::Value>,
    pub ip: String,
    /// 关联 trace（与 ErrorEnvelope.trace_id 同源口径；审查 M-6 补充，
    /// Task 8 audit crate 按此协议落库与串链）
    pub trace_id: String,
    /// 事件时间（采集侧打点，chrono Utc；审查 M-6 补充）
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

/// 目标签名用 BoxFuture 保持 dyn 兼容（原生 async fn in trait 不可 dyn）。
pub trait AuditRecorder: Send + Sync {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>>;
}

#[derive(Debug, Clone)]
pub struct NoopRecorder;

impl AuditRecorder for NoopRecorder {
    fn record(&self, _entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>> {
        Box::pin(async { Ok(()) })
    }
}

/// inventory 注册项：make 从 AppState 构造 recorder（audit crate 提交，装配时收集）。
pub struct AuditRecorderDef {
    pub make: fn(&crate::AppState) -> Option<Arc<dyn AuditRecorder>>,
}

inventory::collect!(AuditRecorderDef);

/// 收集第一个可用注册者；无注册者 no-op（audit crate 未落地/feature 关闭自动降级）。
pub fn collect_recorder(state: &crate::AppState) -> Arc<dyn AuditRecorder> {
    for def in inventory::iter::<AuditRecorderDef> {
        if let Some(r) = (def.make)(state) {
            return r;
        }
    }
    Arc::new(NoopRecorder)
}
