//! 审计检索（audit feature；audit:read 权限，§4.1 审计行）。
//! 挂点死路说明（ledger 已记，Task 13 处理）：http-api 的 audit feature 尚未挂
//! dep:audit-crate（Cargo.toml 预留注释），且 audit crate 反向依赖本 crate（trait
//! 所有权设计例外）——本端点当前无法直连 audit::AuditQuery/AuditRecorderImpl 类型，
//! state.audit_query 亦无从填充。挂点接通前按 §1.3 连带行为矩阵落 404 兜底
//! （audit:read 权限闸先行生效）；Task 13 解除死路后仅需替换本函数查询体。
use axum::extract::{Query, State};
use axum::response::Response;

use crate::error_map::{error_response, new_trace_id};
use crate::routes::require_perm;
use crate::state::{AppState, Auth};

/// 检索过滤参数（camelCase query；before 为 RFC3339 增量翻页游标）。
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AuditQueryParams {
    pub user_id: Option<String>,
    pub operation: Option<String>,
    pub before: Option<String>,
    pub limit: Option<u64>,
}

pub async fn list(
    State(state): State<AppState>,
    Auth(p): Auth,
    Query(q): Query<AuditQueryParams>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::AUDIT_READ).await {
        return resp;
    }
    // Task 13 接通形态（占位保留参数契约）：
    //   let filter = audit::AuditQuery { user_id: q.user_id.and_then(|v| Uuid::parse_str(&v).ok()),
    //       operation: q.operation, before: q.before, limit: q.limit.unwrap_or(50).min(200) };
    //   state.audit_query.query(p.tenant_id, filter).await
    let _ = (state, q);
    error_response(util::AppError::NotFound, &new_trace_id())
}
