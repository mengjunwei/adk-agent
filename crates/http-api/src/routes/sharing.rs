//! 资源共享域端点（spec §5 团队行 resources/...；§4.1–§4.3 矩阵）：团队域资源
//! 与会话的可见性切换与授权（grants）读写。门控：资源走 `can_use_resource`
//! （读 = `*:read` 矩阵 / 写 grants·改可见性 = `*:manage` ∨ 属主 / 改行 =
//! ∨ editor）；会话走 `SessionCtx`（读 grants = `can_read`，写 grants·改可见性
//! = 属主 ∨ `session:manage_any`，§4.2）。被授权人必须是本团队成员（§4）。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use crate::context::{ResourceAction, ResourceType, SessionCtx, TeamCtx, type_tag};
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::AppState;

fn org_err(e: util::AppError) -> Response {
    error_response(e, &new_trace_id())
}

/// 共享路径的资源类别（spec §4.3：type ∈ provider | skill | mcp_server | session；
/// 复数与单数形态都收——前端列表页惯例用复数）。
enum ShareTarget {
    Resource(ResourceType),
    Session,
}

fn target_of(tag: &str) -> Option<ShareTarget> {
    match tag {
        "providers" | "provider" => Some(ShareTarget::Resource(ResourceType::Provider)),
        "skills" | "skill" => Some(ShareTarget::Resource(ResourceType::Skill)),
        "mcp-servers" | "mcp_server" => Some(ShareTarget::Resource(ResourceType::McpServer)),
        "sessions" | "session" => Some(ShareTarget::Session),
        _ => None,
    }
}

/// 会话共享域上下文：读会话行 → 必须属于路径团队（跨团队寻址按不存在，
/// 防探测——与资源门同语义）。
async fn session_ctx_for_sharing(
    state: &AppState,
    ctx: &TeamCtx,
    id: Uuid,
) -> util::AppResult<SessionCtx> {
    let sctx = crate::context::load_session_ctx(state, &ctx.principal, id).await?;
    if sctx.row.team_id != ctx.team_id {
        return Err(util::AppError::NotFound);
    }
    Ok(sctx)
}

/// 被授权人必须是本团队成员（spec §4 授权行约束；无关系即拒，参数段 400）。
async fn require_team_member(
    state: &AppState,
    team_id: Uuid,
    user_id: Uuid,
) -> util::AppResult<()> {
    let hit = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::TeamId.eq(team_id))
        .filter(db_entities::team_members::Column::UserId.eq(user_id))
        .one(state.db.conn())
        .await
        .map_err(crate::routes::db_err)?;
    if hit.is_some() {
        Ok(())
    } else {
        Err(util::AppError::Invalid("被授权人必须是本团队成员".into()))
    }
}

/// 授权行清单（spec GrantDto：userId/username/displayName/relation——用户投影
/// join users 行；软删用户 username 为 NULL）。
pub async fn list_grants(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, tag, id)): Path<(Uuid, String, Uuid)>,
) -> Response {
    let Some(target) = target_of(&tag) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    match target {
        ShareTarget::Resource(t) => {
            if let Err(e) =
                crate::context::can_use_resource(&state, &ctx, t, ResourceAction::Read, id).await
            {
                return error_response(e, &new_trace_id());
            }
        }
        ShareTarget::Session => {
            // 读授权清单 = 可读会话（属主 / manage_any / 授权，§4.2 查看行）
            let sctx = match session_ctx_for_sharing(&state, &ctx, id).await {
                Ok(c) => c,
                Err(e) => return error_response(e, &new_trace_id()),
            };
            if !sctx.can_read() {
                return error_response(util::AppError::Forbidden, &new_trace_id());
            }
        }
    }
    render_grants(&state, &ctx, &tag, id).await
}

/// grants 行 → JSON（资源与会话共用渲染；resource_type 与判定面同串：
/// 资源 = type_tag，会话 = "session"）。
async fn render_grants(state: &AppState, ctx: &TeamCtx, tag: &str, id: Uuid) -> Response {
    let resource_type = match target_of(tag) {
        Some(ShareTarget::Resource(t)) => type_tag(t).to_string(),
        _ => "session".to_string(),
    };
    let rows = match state
        .authz
        .grants_for(ctx.tenant_id, &resource_type, id)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return org_err(e),
    };
    let mut out = Vec::with_capacity(rows.len());
    for g in rows {
        let user = db_entities::users::Entity::find_by_id(g.subject_id)
            .one(state.db.conn())
            .await
            .ok()
            .flatten();
        out.push(serde_json::json!({
            "userId": g.subject_id.to_string(),
            "username": user.as_ref().and_then(|u| u.username.clone()),
            "displayName": user.map(|u| u.display_name).unwrap_or_default(),
            "relation": g.relation,
        }));
    }
    ok_json(out)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantsBody {
    pub grants: Vec<GrantEntryBody>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantEntryBody {
    pub user_id: String,
    /// "viewer" | "editor"
    pub relation: String,
}

/// 全量覆写授权（PUT 语义：body 即该资源的完整授权清单——先清后写）。门控：
/// 资源 = 属主 / `*:manage`（§4.1 共享行）；会话 = 属主 / `session:manage_any`
/// （§4.2 共享行，editor 授权不含）。被授权人必须是本团队成员。
pub async fn put_grants(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, tag, id)): Path<(Uuid, String, Uuid)>,
    axum::Json(body): axum::Json<GrantsBody>,
) -> Response {
    let Some(target) = target_of(&tag) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    match target {
        ShareTarget::Resource(t) => {
            if let Err(e) =
                crate::context::can_use_resource(&state, &ctx, t, ResourceAction::Share, id).await
            {
                return error_response(e, &new_trace_id());
            }
        }
        ShareTarget::Session => {
            let sctx = match session_ctx_for_sharing(&state, &ctx, id).await {
                Ok(c) => c,
                Err(e) => return error_response(e, &new_trace_id()),
            };
            if !sctx.can_share() {
                return error_response(util::AppError::Forbidden, &new_trace_id());
            }
        }
    }
    let mut parsed = Vec::with_capacity(body.grants.len());
    for entry in &body.grants {
        let Ok(user_id) = Uuid::parse_str(&entry.user_id) else {
            return org_err(util::AppError::Invalid("userId 非法".into()));
        };
        if entry.relation != "viewer" && entry.relation != "editor" {
            return org_err(util::AppError::Invalid(
                "relation 仅 viewer / editor".into(),
            ));
        }
        if let Err(e) = require_team_member(&state, ctx.team_id, user_id).await {
            return org_err(e);
        }
        parsed.push((user_id, entry.relation.clone()));
    }
    let resource_type = match target {
        ShareTarget::Resource(t) => type_tag(t).to_string(),
        ShareTarget::Session => "session".to_string(),
    };
    // 全量覆写：先清既有授权再逐条写（同资源小清单，无并发写者——共享端点
    // 由门控收敛到属主/管理码持有者）
    let existing = match state
        .authz
        .grants_for(ctx.tenant_id, &resource_type, id)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return org_err(e),
    };
    for g in existing {
        if let Err(e) = state.authz.revoke(ctx.tenant_id, g.id).await {
            return org_err(e);
        }
    }
    for (user_id, relation) in parsed {
        if let Err(e) = state
            .authz
            .grant(
                ctx.tenant_id,
                user_id,
                &resource_type,
                id,
                &relation,
                ctx.principal.user_id,
            )
            .await
        {
            return org_err(e);
        }
    }
    ok_json(serde_json::json!({}))
}

/// 单条授权移除（body: {userId, relation?}；按 user 维度清该资源授权）。
pub async fn delete_grants(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, tag, id)): Path<(Uuid, String, Uuid)>,
    axum::Json(body): axum::Json<GrantEntryBody>,
) -> Response {
    let Some(target) = target_of(&tag) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let resource_type = match target {
        ShareTarget::Resource(t) => {
            if let Err(e) =
                crate::context::can_use_resource(&state, &ctx, t, ResourceAction::Share, id).await
            {
                return error_response(e, &new_trace_id());
            }
            type_tag(t).to_string()
        }
        ShareTarget::Session => {
            let sctx = match session_ctx_for_sharing(&state, &ctx, id).await {
                Ok(c) => c,
                Err(e) => return error_response(e, &new_trace_id()),
            };
            if !sctx.can_share() {
                return error_response(util::AppError::Forbidden, &new_trace_id());
            }
            "session".to_string()
        }
    };
    let Ok(user_id) = Uuid::parse_str(&body.user_id) else {
        return org_err(util::AppError::Invalid("userId 非法".into()));
    };
    let rows = match state
        .authz
        .grants_for(ctx.tenant_id, &resource_type, id)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return org_err(e),
    };
    for g in rows.into_iter().filter(|g| g.subject_id == user_id) {
        if let Err(e) = state.authz.revoke(ctx.tenant_id, g.id).await {
            return org_err(e);
        }
    }
    ok_json(serde_json::json!({}))
}

/// 可见性切换（§4.1 资源 / §4.2 会话：属主 / `*:manage`（资源）· 属主 /
/// `session:manage_any`（会话）——editor 授权不含；写穿资源行 visibility 列）。
pub async fn patch_visibility(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, tag, id)): Path<(Uuid, String, Uuid)>,
    axum::Json(body): axum::Json<VisibilityBody>,
) -> Response {
    let Some(target) = target_of(&tag) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    if body.visibility != 1 && body.visibility != 2 {
        return org_err(util::AppError::Invalid(
            "visibility 仅 1（团队）/2（私有）".into(),
        ));
    }
    match target {
        ShareTarget::Resource(t) => {
            if let Err(e) =
                crate::context::can_use_resource(&state, &ctx, t, ResourceAction::Share, id).await
            {
                return error_response(e, &new_trace_id());
            }
            let result = match t {
                ResourceType::Provider => db_entities::llm_providers::Entity::update_many()
                    .col_expr(
                        db_entities::llm_providers::Column::Visibility,
                        sea_orm::sea_query::Expr::value(body.visibility),
                    )
                    .filter(db_entities::llm_providers::Column::Id.eq(id))
                    .filter(db_entities::llm_providers::Column::TeamId.eq(ctx.team_id))
                    .exec(state.db.conn())
                    .await
                    .map(|_| ()),
                ResourceType::Skill => db_entities::skills::Entity::update_many()
                    .col_expr(
                        db_entities::skills::Column::Visibility,
                        sea_orm::sea_query::Expr::value(body.visibility),
                    )
                    .filter(db_entities::skills::Column::Id.eq(id))
                    .filter(db_entities::skills::Column::TeamId.eq(ctx.team_id))
                    .exec(state.db.conn())
                    .await
                    .map(|_| ()),
                ResourceType::McpServer => db_entities::mcp_servers::Entity::update_many()
                    .col_expr(
                        db_entities::mcp_servers::Column::Visibility,
                        sea_orm::sea_query::Expr::value(body.visibility),
                    )
                    .filter(db_entities::mcp_servers::Column::Id.eq(id))
                    .filter(db_entities::mcp_servers::Column::TeamId.eq(ctx.team_id))
                    .exec(state.db.conn())
                    .await
                    .map(|_| ()),
            };
            match result {
                Ok(()) => ok_json(serde_json::json!({ "visibility": body.visibility })),
                Err(e) => org_err(crate::routes::db_err(e)),
            }
        }
        ShareTarget::Session => {
            let sctx = match session_ctx_for_sharing(&state, &ctx, id).await {
                Ok(c) => c,
                Err(e) => return error_response(e, &new_trace_id()),
            };
            if !sctx.can_share() {
                return error_response(util::AppError::Forbidden, &new_trace_id());
            }
            let result = db_entities::sessions::Entity::update_many()
                .col_expr(
                    db_entities::sessions::Column::Visibility,
                    sea_orm::sea_query::Expr::value(body.visibility),
                )
                .filter(db_entities::sessions::Column::Id.eq(id))
                .filter(db_entities::sessions::Column::TeamId.eq(ctx.team_id))
                .exec(state.db.conn())
                .await;
            match result {
                Ok(_) => ok_json(serde_json::json!({ "visibility": body.visibility })),
                Err(e) => org_err(crate::routes::db_err(e)),
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisibilityBody {
    /// 1 团队可见 / 2 私有
    pub visibility: i16,
}
