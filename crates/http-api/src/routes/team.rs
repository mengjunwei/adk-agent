//! 团队管理域端点（spec §5.2 团队段）：`/api/teams/{team_id}/members`、
//! `.../roles`——`TeamCtx` + `team:manage_members` 门控。资源端点
//! （providers/models/skills/mcp-servers/sessions/uploads）随路由表迁移挂同前缀。
use axum::extract::{Path, State};
use axum::response::Response;
use uuid::Uuid;

use crate::context::TeamCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::tenant::{member_json, role_json};
use crate::state::AppState;

fn org_err(e: util::AppError) -> Response {
    error_response(e, &new_trace_id())
}

pub async fn list_team_members(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE_MEMBERS) {
        return resp;
    }
    match state.tenant_team.list_team_members(ctx.team_id).await {
        Ok(rows) => ok_json(rows.iter().map(member_json).collect::<Vec<_>>()),
        Err(e) => org_err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTeamMemberBody {
    pub user_id: String,
    pub role_id: String,
}

/// 添加团队成员（spec §5.2）：只能添加本租户已有成员（4705 由 TenantTeamService 保护
/// 规则拒绝——团队成员必须是租户成员）；roleId 为本租户团队级角色。
pub async fn add_team_member(
    State(state): State<AppState>,
    ctx: TeamCtx,
    axum::Json(body): axum::Json<AddTeamMemberBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE_MEMBERS) {
        return resp;
    }
    let Ok(user_id) = Uuid::parse_str(&body.user_id) else {
        return org_err(util::AppError::Invalid("userId 非法".into()));
    };
    let Ok(role_id) = Uuid::parse_str(&body.role_id) else {
        return org_err(util::AppError::Invalid("roleId 非法".into()));
    };
    match state
        .tenant_team
        .add_team_member(ctx.team_id, user_id, role_id, ctx.principal.user_id)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchTeamMemberBody {
    pub role_id: String,
}

pub async fn patch_team_member(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, user_id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<PatchTeamMemberBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE_MEMBERS) {
        return resp;
    }
    let Ok(role_id) = Uuid::parse_str(&body.role_id) else {
        return org_err(util::AppError::Invalid("roleId 非法".into()));
    };
    match state
        .tenant_team
        .set_team_member_role(ctx.team_id, user_id, role_id)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

pub async fn remove_team_member(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, user_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE_MEMBERS) {
        return resp;
    }
    match state
        .tenant_team
        .remove_team_member(ctx.team_id, user_id)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

/// 团队可分配角色（spec §5.2）：本租户的团队级角色清单（scope=Team）。
pub async fn list_team_roles(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE_MEMBERS) {
        return resp;
    }
    match state
        .tenant_team
        .list_roles(ctx.tenant_id, Some(auth::authz::perms::RoleScope::Team))
        .await
    {
        Ok(rows) => ok_json(rows.iter().map(role_json).collect::<Vec<_>>()),
        Err(e) => org_err(e),
    }
}

/// 团队全体成员（spec §4.3 共享选人面）：任何团队成员可读——`TeamCtx` 提取
/// 成功即成员证明，无权限码门。
pub async fn people(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    match state.tenant_team.list_team_members(ctx.team_id).await {
        Ok(rows) => ok_json(rows.iter().map(member_json).collect::<Vec<_>>()),
        Err(e) => org_err(e),
    }
}
