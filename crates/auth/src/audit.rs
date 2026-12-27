//! 审计协议面（原 http-api/src/audit.rs，item 170 期 3 随 audit crate 并入 auth——
//! 上游 adk-auth「authn+authz+audit 一 crate」精确同形；唯一 L 层逆向边
//! audit→http-api 消灭）。http-api 侧 `pub use auth::audit::{…}` 兼容 re-export
//! 保 AuditRecorder 全部 call site 零改动。
//!
//! 装配形态（ledger ⑤ 定稿）：inventory 注册链是死路（trait 归属例外使 http-api
//! 无法反向依赖 audit 实现面，且 inventory 注册在 gc-sections 下可能被丢弃）——
//! server-core 直接以 auth/audit feature 门控的实现构造填 `Inner.audit` /
//! `Inner.audit_query`（直填 = 直接链接，天然防丢弃），本模块只承载协议面。
//! 实现面（AuditRecorderImpl / AdkAuditBridge）见 [`recorder`]，由 feature
//! "audit" 门控（server-core/audit 透传开启，kill-switch 语义等价平移）。
use futures::future::BoxFuture;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub tenant_id: Option<Uuid>,
    /// 行内团队归宿（E 件归属标注 ②：TeamCtx 路由写行时经 AuditScopeCell 透出；
    /// 租户级/平台级操作无团队解析面为 None）
    pub team_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    /// "sessions.create" 等 域.动作 点分式
    pub operation: String,
    pub resource_type: String,
    pub resource_id: Option<Uuid>,
    pub detail: Option<serde_json::Value>,
    pub ip: String,
    /// 关联 trace（与 ErrorEnvelope.trace_id 同源口径；审查 M-6 补充，
    /// 审计实现按此协议落库与串链）
    pub trace_id: String,
    /// 事件时间（采集侧打点，chrono Utc；审查 M-6 补充）
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

/// 目标签名用 BoxFuture 保持 dyn 兼容（原生 async fn in trait 不可 dyn）。
pub trait AuditRecorder: Send + Sync {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>>;
}

/// 审计检索行（与审计实现的 AuditLogDto 同形 camelCase；端点直出 JSON，
/// 类型随协议面归 auth::audit）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogRow {
    pub id: String,
    pub created_at: String,
    /// 行内团队归宿（camelCase；None = 无团队上下文的行）
    pub team_id: Option<String>,
    pub user_id: Option<String>,
    pub operation: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub detail: Option<serde_json::Value>,
    pub ip: String,
}

/// 审计检索过滤（camelCase query 参数的服务端形态；before 为 RFC3339 增量翻页游标）。
#[derive(Debug, Clone, Default)]
pub struct AuditQueryFilter {
    pub user_id: Option<Uuid>,
    pub operation: Option<String>,
    pub before: Option<String>,
    pub limit: u64,
}

/// 审计检索协议（Task 13 解除 audit_query 挂点死路）：AuditRecorderImpl 实现并经
/// server-core 装配填 `Inner.audit_query`。
pub trait AuditQueryProvider: Send + Sync {
    fn query(
        &self,
        tenant_id: Uuid,
        filter: AuditQueryFilter,
    ) -> BoxFuture<'static, util::AppResult<Vec<AuditLogRow>>>;
}

/// 未装配降级（audit feature 关闭 / minimal_state）：记录 no-op、检索恒 404 兜底
/// （§1.3 连带行为矩阵）。
#[derive(Debug, Clone)]
pub struct NoopRecorder;

impl AuditRecorder for NoopRecorder {
    fn record(&self, _entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>> {
        Box::pin(async { Ok(()) })
    }
}

/// 实现面（原 audit crate，item 170 期 3 并入；feature "audit" 门控——协议面
/// 无条件编译供 http-api re-export，实现面关闭时不编译，等价平移原 dep:audit
/// 可选编译面）。
#[cfg(feature = "audit")]
pub mod recorder;
#[cfg(feature = "audit")]
pub use recorder::{AdkAuditBridge, AuditLogDto, AuditQuery, AuditRecorderImpl};
