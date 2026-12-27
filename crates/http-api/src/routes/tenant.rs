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

pub(crate) fn member_json(m: &auth::authz::tenant_team::MemberRow) -> serde_json::Value {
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

pub(crate) fn role_json(r: &auth::authz::tenant_team::RoleRow) -> serde_json::Value {
    serde_json::json!({
        "id": r.id.to_string(),
        "code": r.code,
        "name": r.name,
        "scope": r.scope.code(),
        "teamId": r.team_id.map(|v| v.to_string()),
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

#[derive(serde::Deserialize)]
pub struct ListTeamsQuery {
    /// W-NEW-08：缺省/false 仅活跃团队（现语义）；true 含归档行（恢复操作需见）。
    /// 双形态皆收：snake_case 主形态（契约文档）+ camelCase alias（projects 端
    /// `includeArchived` 实际先例——前端两 mock 形态皆兼容）。
    #[serde(default, alias = "includeArchived")]
    pub include_archived: Option<bool>,
}

pub async fn list_teams(
    State(state): State<AppState>,
    ctx: TenantCtx,
    axum::extract::Query(q): axum::extract::Query<ListTeamsQuery>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE) {
        return resp;
    }
    let rows = if q.include_archived.unwrap_or(false) {
        state
            .tenant_team
            .list_teams_with_archived(ctx.tenant_id)
            .await
    } else {
        state.tenant_team.list_teams(ctx.tenant_id).await
    };
    match rows {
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
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE) {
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
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE) {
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

// ---- 成员（QA-DEF-P3-RBAC 派生模型：成员页 = 团队成员并集派生视图，只读；
// add/patch/remove 退役——成员管理统一归团队页 /api/teams/{id}/members）----

pub async fn list_tenant_members(State(state): State<AppState>, ctx: TenantCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::MEMBER_MANAGE) {
        return resp;
    }
    match state.tenant_team.list_tenant_members(ctx.tenant_id).await {
        Ok(rows) => ok_json(
            rows.iter()
                .map(|m| {
                    serde_json::json!({
                        "userId": m.user_id.to_string(),
                        "username": m.username,
                        "displayName": m.display_name,
                        "teamId": m.team_id.to_string(),
                        "teamName": m.team_name,
                        "roleCode": m.role_code,
                        "roleName": m.role_name,
                        "joinedAt": m.joined_at.to_rfc3339(),
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => org_err(e),
    }
}

// ---- 角色 ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRoleBody {
    pub code: String,
    pub name: String,
    /// 1 租户级 / 2 团队级（必填——W-NEW-09 缺省显式拒绝）
    #[serde(default)]
    pub scope: Option<i16>,
    /// 团队锚（E 件归属标注 ③）：仅团队级角色可带——锚定后该角色仅此团队可挂；
    /// 缺省/null = 租户全域（存量语义）。租户级角色带锚 400。
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub perms: Vec<String>,
}

pub async fn list_roles(State(state): State<AppState>, ctx: TenantCtx) -> Response {
    // spec §5.2：GET roles 为 member:manage 或 role:manage
    if ctx.perms.contains(auth::authz::perms::MEMBER_MANAGE)
        || ctx.perms.contains(auth::authz::perms::ROLE_MANAGE)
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
    if let Err(resp) = ctx.require(auth::authz::perms::ROLE_MANAGE) {
        return resp;
    }
    // W-NEW-09 契约强化（PM 批准）：缺 scope 显式拒绝（原静默默认租户级=隐性
    // 行为漂移族——角色建错级别比报错更糟；前端弹窗份已改为必选 scope）
    let scope = match body.scope {
        Some(1) => auth::authz::perms::RoleScope::Tenant,
        Some(2) => auth::authz::perms::RoleScope::Team,
        _ => {
            return org_err(util::AppError::Invalid(
                "scope 必填：仅 1（租户级）/2（团队级）".into(),
            ));
        }
    };
    // 团队锚（E 件归属标注 ③）：解析非法 UUID 即 400；归属/互斥校验交服务层
    let team_id = match body
        .team_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Uuid::parse_str)
    {
        None => None,
        Some(Ok(v)) => Some(v),
        Some(Err(_)) => {
            return org_err(util::AppError::Invalid("teamId 非法 UUID".into()));
        }
    };
    match state
        .tenant_team
        .create_role(
            ctx.tenant_id,
            &body.code,
            &body.name,
            scope,
            &body.perms,
            team_id,
        )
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
    if let Err(resp) = ctx.require(auth::authz::perms::ROLE_MANAGE) {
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
    if let Err(resp) = ctx.require(auth::authz::perms::ROLE_MANAGE) {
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
                    let def = auth::authz::perms::def(&m.code);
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

// ---- 全局用户远程搜索（W-NEW-11：TeamMembersPage UserSelector 候选源——
// 一步化语义的 UI 闭环：搜到即拉入团队）----

#[derive(serde::Deserialize)]
pub struct UserSearchQuery {
    /// 关键词：username/displayName 双字段 contains（复用 auth::list_accounts）。
    #[serde(default)]
    pub q: Option<String>,
    /// 上限（默认 20，封顶 50——远程搜索分页由前端输入收敛）。
    #[serde(default)]
    pub limit: Option<u64>,
}

/// 全局用户远程搜索（挂成员权门控）：TeamMembersPage UserSelector 候选源——
/// 一步化语义（add_team_member 直拉全局账号入团队）的 UI 闭环。投影最小化
/// （id/username/displayName——不含平台管理员标记/账号状态等管理面字段）。
pub async fn search_users(
    State(state): State<AppState>,
    ctx: TenantCtx,
    axum::extract::Query(q): axum::extract::Query<UserSearchQuery>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::TEAM_MANAGE_MEMBERS) {
        return resp;
    }
    let limit = q.limit.unwrap_or(20).min(50);
    match state.auth.list_accounts(q.q.as_deref(), limit).await {
        Ok(rows) => ok_json(
            rows.iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(),
                        "username": m.username,
                        "displayName": m.display_name,
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => org_err(e),
    }
}
