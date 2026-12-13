//! 租户管理域端点（spec §5.2 租户段）：`/api/tenants/{tenant_id}/teams`、
//! `.../members`、`.../roles`——`TenantCtx` + 租户作用域权限码门控。
use axum::extract::{Path, State};
use axum::response::Response;
use uuid::Uuid;

use sea_orm::EntityTrait;

use crate::context::TenantCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::AppState;

fn org_err(e: util::AppError) -> Response {
    error_response(e, &new_trace_id())
}

pub(crate) fn member_json(m: &authz::tenant_team::MemberRow) -> serde_json::Value {
    serde_json::json!({
        "userId": m.user_id.to_string(),
        "username": m.username,
        "displayName": m.display_name,
        "roleId": m.role_id.to_string(),
        "roleCode": m.role_code,
        "roleName": m.role_name,
        "joinedAt": m.joined_at.to_rfc3339(),
    })
}

pub(crate) fn role_json(r: &authz::tenant_team::RoleRow) -> serde_json::Value {
    serde_json::json!({
        "id": r.id.to_string(),
        "code": r.code,
        "name": r.name,
        "scope": r.scope.code(),
        "builtin": r.builtin,
        "menuPerms": r.menu_perms,
        "resourcePerms": r.resource_perms,
    })
}

// ---- 团队 ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTeamBody {
    pub name: String,
}

pub async fn list_teams(State(state): State<AppState>, ctx: TenantCtx) -> Response {
    if let Err(resp) = ctx.require(authz::perms::TEAM_MANAGE) {
        return resp;
    }
    match state.tenant_team.list_teams(ctx.tenant_id).await {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(),
                        "tenantId": m.tenant_id.to_string(),
                        "name": m.name,
                        "createdAt": m.created_at.to_rfc3339(),
                        "archivedAt": m.archived_at.map(|v| v.to_rfc3339()),
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => org_err(e),
    }
}

pub async fn create_team(
    State(state): State<AppState>,
    ctx: TenantCtx,
    axum::Json(body): axum::Json<CreateTeamBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::TEAM_MANAGE) {
        return resp;
    }
    match state
        .tenant_team
        .create_team(ctx.tenant_id, &body.name, ctx.principal.user_id)
        .await
    {
        Ok(m) => ok_json(serde_json::json!({
            "id": m.id.to_string(),
            "tenantId": m.tenant_id.to_string(),
            "name": m.name,
            "createdAt": m.created_at.to_rfc3339(),
            "archivedAt": m.archived_at.map(|v| v.to_rfc3339()),
        })),
        Err(e) => org_err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchTeamBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub archived: Option<bool>,
}

pub async fn patch_team(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, team_id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<PatchTeamBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::TEAM_MANAGE) {
        return resp;
    }
    match state
        .tenant_team
        .update_team(ctx.tenant_id, team_id, body.name.as_deref(), body.archived)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

// ---- 成员 ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTenantMemberBody {
    pub username: String,
    pub role_code: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

pub async fn list_tenant_members(State(state): State<AppState>, ctx: TenantCtx) -> Response {
    if let Err(resp) = ctx.require(authz::perms::MEMBER_MANAGE) {
        return resp;
    }
    match state.tenant_team.list_tenant_members(ctx.tenant_id).await {
        Ok(rows) => ok_json(rows.iter().map(member_json).collect::<Vec<_>>()),
        Err(e) => org_err(e),
    }
}

/// 添加租户成员（spec §5.2）：`roleCode` 必填；用户名不存在则建号（`password`
/// 必填），已存在则直接加入。
pub async fn add_tenant_member(
    State(state): State<AppState>,
    ctx: TenantCtx,
    axum::Json(body): axum::Json<AddTenantMemberBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::MEMBER_MANAGE) {
        return resp;
    }
    let user_id = match state.auth.find_active_by_username(&body.username).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            let Some(password) = body.password.as_deref() else {
                return org_err(util::AppError::Invalid(
                    "新成员账号必须携带 password".into(),
                ));
            };
            if password.len() < 8 {
                return org_err(util::AppError::Invalid("口令至少 8 位".into()));
            }
            match state
                .auth
                .create_account_on(
                    state.db.conn(),
                    &body.username,
                    password,
                    body.display_name.as_deref(),
                    false,
                )
                .await
            {
                Ok(id) => id,
                Err(e) => return org_err(e),
            }
        }
        Err(e) => return org_err(e),
    };
    match state
        .tenant_team
        .add_tenant_member(
            ctx.tenant_id,
            user_id,
            &body.role_code,
            ctx.principal.user_id,
        )
        .await
    {
        Ok(()) => ok_json(serde_json::json!({ "userId": user_id.to_string() })),
        Err(e) => org_err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchTenantMemberBody {
    pub role_code: String,
}

pub async fn patch_tenant_member(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, user_id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<PatchTenantMemberBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::MEMBER_MANAGE) {
        return resp;
    }
    match state
        .tenant_team
        .set_tenant_member_role(ctx.tenant_id, user_id, &body.role_code)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

/// 移除租户成员（spec §5.2）：同时移除其在本租户全部团队的成员关系（TenantTeamService
/// 保护规则：最后一个 tenant_admin 4701）。
pub async fn remove_tenant_member(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, user_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::MEMBER_MANAGE) {
        return resp;
    }
    match state
        .tenant_team
        .remove_tenant_member(ctx.tenant_id, user_id)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

// ---- 角色 ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRoleBody {
    pub code: String,
    pub name: String,
    /// 1 租户级 / 2 团队级（缺省租户级）
    #[serde(default)]
    pub scope: Option<i16>,
    #[serde(default)]
    pub perms: Vec<String>,
}

pub async fn list_roles(State(state): State<AppState>, ctx: TenantCtx) -> Response {
    // spec §5.2：GET roles 为 member:manage 或 role:manage
    if ctx.perms.contains(authz::perms::MEMBER_MANAGE)
        || ctx.perms.contains(authz::perms::ROLE_MANAGE)
    {
    } else {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    match state.tenant_team.list_roles(ctx.tenant_id, None).await {
        Ok(rows) => ok_json(rows.iter().map(role_json).collect::<Vec<_>>()),
        Err(e) => org_err(e),
    }
}

pub async fn create_role(
    State(state): State<AppState>,
    ctx: TenantCtx,
    axum::Json(body): axum::Json<CreateRoleBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::ROLE_MANAGE) {
        return resp;
    }
    let scope = match body.scope.unwrap_or(1) {
        1 => authz::perms::RoleScope::Tenant,
        2 => authz::perms::RoleScope::Team,
        _ => {
            return org_err(util::AppError::Invalid(
                "scope 仅 1（租户级）/2（团队级）".into(),
            ));
        }
    };
    match state
        .tenant_team
        .create_role(ctx.tenant_id, &body.code, &body.name, scope, &body.perms)
        .await
    {
        Ok(r) => ok_json(role_json(&r)),
        Err(e) => org_err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchRoleBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub perms: Option<Vec<String>>,
}

pub async fn patch_role(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, role_id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<PatchRoleBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::ROLE_MANAGE) {
        return resp;
    }
    match state
        .tenant_team
        .update_role(
            ctx.tenant_id,
            role_id,
            body.name.as_deref(),
            body.perms.as_deref(),
        )
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

/// 删角色（内置 4702 / 仍被成员引用 4703 由 TenantTeamService 保护规则拒绝）。
pub async fn delete_role(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, role_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::ROLE_MANAGE) {
        return resp;
    }
    match state.tenant_team.delete_role(ctx.tenant_id, role_id).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

// ---- perm-tree（只读，登录即可——spec §5 表只读行）----

pub async fn perm_tree(
    State(state): State<AppState>,
    crate::state::Auth(_p): crate::state::Auth,
) -> Response {
    match db_entities::perm_items::Entity::find()
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    // kind / scope 取目录定义；目录外历史码 scope 落 None（null，
                    // 升级库存量）——DTO 面单一事实源（Task 4.4 定稿，对齐前端树形）
                    let def = authz::perms::def(&m.code);
                    wire::dto::PermItemDto {
                        code: m.code,
                        parent_id: m.parent_id.map(|v| v.to_string()),
                        kind: def
                            .map(|d| i32::from(d.kind.code()))
                            .unwrap_or(i32::from(m.kind)),
                        scope: def.map(|d| d.scope.as_str().to_string()),
                    }
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(crate::routes::db_err(e), &new_trace_id()),
    }
}
