//! 路由模块：端点组 A（Task 11：auth/sessions/run/uploads）+ 端点组 B
//! （Task 12：providers/models、mcp 管理、规则、审计检索、管理面、静态托管）。
pub mod admin;
pub mod audit_logs;
pub mod auth;
pub mod goals;
pub mod health;
pub mod mcp_servers;
pub mod providers;
pub mod rules;
pub mod run;
pub mod schedules;
pub mod sessions;
#[cfg(feature = "skill")]
pub mod skills;
pub mod static_files;
pub mod subagents;
pub mod uploads;

pub use run::RunRegistry;

/// 权限码门控助手（端点组 B 共用）：持码放行（None），否则 403 信封响应。
/// 管理员经 GrantsBook::has_perm 角色链短路放行；默认拒绝语义与判定域一致。
pub(crate) async fn require_perm(
    state: &crate::AppState,
    p: &authn::AuthPrincipal,
    perm: &str,
) -> Option<axum::response::Response> {
    if state
        .authz
        .has_perm(p.tenant_id, p.user_id, perm)
        .await
        .unwrap_or(false)
    {
        return None;
    }
    Some(crate::error_map::error_response(
        util::AppError::Forbidden,
        &crate::error_map::new_trace_id(),
    ))
}

/// DbErr → AppError 统一映射（auth.rs/sessions.rs 同款惯例；db-core 不提供 map_db_err）。
pub(crate) fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}
