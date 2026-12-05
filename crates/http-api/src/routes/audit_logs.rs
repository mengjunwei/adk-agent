//! 审计检索（audit:read 权限；§4.1 审计行）。
//! Task 13 解除挂点死路：查询走 `Inner.audit_query`（server-core 以 audit crate 实现
//! 直填，trait 归本 crate trait 面）；未装配时维持 §1.3 连带行为矩阵的 404 兜底。
use axum::extract::{Query, State};
use axum::response::Response;

use crate::audit::AuditQueryFilter;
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
    let Some(provider) = state.audit_query.clone() else {
        // 本节点未装配审计检索（audit feature 关闭）：404 兜底（权限闸已先行生效）
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let filter = AuditQueryFilter {
        user_id: q.user_id.and_then(|v| uuid::Uuid::parse_str(&v).ok()),
        operation: q.operation,
        before: q.before,
        limit: q.limit.unwrap_or(50).min(200),
    };
    match provider.query(p.tenant_id, filter).await {
        Ok(rows) => crate::envelope::ok_json(rows),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
