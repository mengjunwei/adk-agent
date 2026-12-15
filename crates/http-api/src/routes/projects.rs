//! 项目域管理端点（P2 项目域批 2，owner 需求「项目挂在团队下，会话/任务新建选项目」）。
//! 路由族 `/api/teams/{team_id}/projects[...]`，提取器复用 [`TeamCtx`]（项目无
//! per-project 权限矩阵——行内 team_id 校验即全部防探测语义，异团队 → 404 同形合并）。
//! 权限门：列表/详情 `project:read`；新建/修改/归档 `project:manage`。归档 = 软删
//! （archived_at，V1 无硬删）；列表默认不含归档行，`?include_archived=true` 显式可查。
//! 同团队重名走 `UNIQUE(team_id, name)` 与既有「名称已存在」参数错误惯例（1001）。
use axum::extract::{Path, Query, State};
use axum::response::Response;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, Set,
    TransactionTrait,
};
use uuid::Uuid;

use crate::context::TeamCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::db_err;
use crate::state::AppState;

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProjectListQuery {
    /// true = 含归档行（默认只列未归档）
    pub include_archived: Option<bool>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCreateBody {
    pub name: String,
    pub description: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPatchBody {
    pub name: Option<String>,
    /// 显式 `null` = 清空描述（双 Option 捕获——缺失 = 不动）。
    #[serde(default, deserialize_with = "deserialize_some")]
    pub description: Option<Option<String>>,
}

/// 双 Option serde 捕获（wire::dto 同款形态；路由层局部复制避免协议面扩散）。
fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

fn to_dto(m: db_entities::projects::Model) -> wire::dto::ProjectDto {
    wire::dto::ProjectDto {
        id: m.id.to_string(),
        tenant_id: m.tenant_id.to_string(),
        team_id: m.team_id.to_string(),
        name: m.name,
        description: m.description,
        created_by: m.created_by.to_string(),
        archived_at: m.archived_at.map(|v| v.to_rfc3339()),
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
    }
}

/// 归档行不外泄的行取数（异团队 / 不存在 / 防探测合并 → 404；archived 详情可查——
/// 归档不是删除，`?include_archived` 列表含之，单查同样可达）。
async fn find_team_project(
    state: &AppState,
    ctx: &TeamCtx,
    id: Uuid,
) -> Result<db_entities::projects::Model, Response> {
    db_entities::projects::Entity::find_by_id(id)
        .filter(db_entities::projects::Column::TeamId.eq(ctx.team_id))
        .filter(db_entities::projects::Column::TenantId.eq(ctx.tenant_id))
        .one(state.db.conn())
        .await
        .map_err(|e| error_response(db_err(e), &new_trace_id()))?
        .ok_or_else(|| error_response(util::AppError::NotFound, &new_trace_id()))
}

/// 默认项目保护（QA 边界格 A 定稿·方案 a）：必选语义下默认项目是新建会话的
/// 兜底选项——归档/改名都会掏空选择器或断开迁移回填锚，一律拒绝（1001 参数段，
/// 与「名称已存在」同段；对齐默认团队的 bootstrap 幂等保护先例）。
fn guard_default_project(name: &str, action: &str) -> Result<(), Response> {
    if name == authz::tenant_team::DEFAULT_PROJECT_NAME {
        return Err(error_response(
            util::AppError::Invalid(format!("默认项目不可{action}")),
            &new_trace_id(),
        ));
    }
    Ok(())
}

/// 同团队重名检查（改名/新建共用；归档行同占名——UNIQUE 不区分归档态，teams 同款）。
/// 返回 1001 参数错误（「名称已存在」惯例——authz create_team 同款）。
async fn assert_project_name_free(
    state: &AppState,
    ctx: &TeamCtx,
    name: &str,
    except: Option<Uuid>,
) -> Result<(), Response> {
    let taken = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(ctx.team_id))
        .filter(db_entities::projects::Column::Name.eq(name))
        .all(state.db.conn())
        .await
        .map_err(|e| error_response(db_err(e), &new_trace_id()))?
        .into_iter()
        .any(|p| Some(p.id) != except);
    if taken {
        return Err(error_response(
            util::AppError::Invalid(format!("项目名 {name} 已存在")),
            &new_trace_id(),
        ));
    }
    Ok(())
}

/// 列表（`project:read`；纯成员语义——TeamCtx 即准入，非成员 404 防探测）。
pub async fn list(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Query(q): Query<ProjectListQuery>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::PROJECT_READ) {
        return resp;
    }
    let mut query = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(ctx.team_id))
        .filter(db_entities::projects::Column::TenantId.eq(ctx.tenant_id));
    if !q.include_archived.unwrap_or(false) {
        query = query.filter(db_entities::projects::Column::ArchivedAt.is_null());
    }
    match query
        .order_by_asc(db_entities::projects::Column::CreatedAt)
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(rows.into_iter().map(to_dto).collect::<Vec<_>>()),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// 新建（`project:manage`；重名 1001）。
pub async fn create(
    State(state): State<AppState>,
    ctx: TeamCtx,
    axum::Json(body): axum::Json<ProjectCreateBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::PROJECT_MANAGE) {
        return resp;
    }
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 256 {
        return error_response(
            util::AppError::Validation("项目名长度须在 1..=256".into()),
            &new_trace_id(),
        );
    }
    if let Err(resp) = assert_project_name_free(&state, &ctx, name, None).await {
        return resp;
    }
    let now = chrono::Utc::now();
    let row = db_entities::projects::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(ctx.tenant_id),
        team_id: Set(ctx.team_id),
        name: Set(name.to_string()),
        description: Set(body.description),
        created_by: Set(ctx.principal.user_id),
        archived_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    };
    match row.insert(state.db.conn()).await {
        Ok(m) => ok_json(to_dto(m)),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// 详情（`project:read`；异团队 404 防探测）。
pub async fn get_one(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::PROJECT_READ) {
        return resp;
    }
    match find_team_project(&state, &ctx, id).await {
        Ok(m) => ok_json(to_dto(m)),
        Err(resp) => resp,
    }
}

/// 修改（`project:manage`；异团队 404；重名 1001；description 显式 null = 清空）。
pub async fn patch(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<ProjectPatchBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::PROJECT_MANAGE) {
        return resp;
    }
    let m = match find_team_project(&state, &ctx, id).await {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let current_name = m.name.clone();
    let mut am = m.into_active_model();
    if let Some(name) = &body.name {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 256 {
            return error_response(
                util::AppError::Validation("项目名长度须在 1..=256".into()),
                &new_trace_id(),
            );
        }
        // 默认项目锚定保护：改名会让迁移回填/兜底挂点失锚（QA 边界格 A）
        if let Err(resp) = guard_default_project(&current_name, "改名") {
            return resp;
        }
        if let Err(resp) = guard_default_project(name, "改名") {
            return resp;
        }
        if let Err(resp) = assert_project_name_free(&state, &ctx, name, Some(id)).await {
            return resp;
        }
        am.name = Set(name.to_string());
    }
    if let Some(desc) = body.description {
        am.description = Set(desc);
    }
    am.updated_at = Set(chrono::Utc::now());
    match am.update(state.db.conn()).await {
        Ok(m) => ok_json(to_dto(m)),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// 归档（`project:manage`；软删幂等——已归档再归档无副作用）。已挂会话不阻断归档
/// （挂点保留，历史可溯；V1 无硬删故无引用清理）。
/// GET /api/projects（QA-DEF-P3-GLOBALVIEW 一期）：跨团队聚合列表——用户所在
/// 团队集的项目（成员语义：团队项目全员可见），默认不含归档（includeArchived
/// 同团队域口径）。行内 tenantId/teamId 已在 ProjectDto（前端 join 名称；单租户
/// 隐藏租户列、单团队隐藏团队标注——数据驱动显隐，owner 裁定）。
#[derive(serde::Deserialize, Default)]
pub struct AggregateProjectListQuery {
    pub include_archived: Option<bool>,
}

pub async fn list_aggregate(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    axum::extract::Query(q): axum::extract::Query<AggregateProjectListQuery>,
) -> Response {
    use sea_orm::QueryOrder;
    let memberships = match db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(p.user_id))
        .all(state.db.conn())
        .await
    {
        Ok(v) => v,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let team_ids: Vec<Uuid> = memberships.iter().map(|m| m.team_id).collect();
    if team_ids.is_empty() {
        return ok_json(wire::dto::Page::<wire::dto::ProjectDto> {
            items: Vec::new(),
            next_cursor: None,
        });
    }
    let mut query = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.is_in(team_ids))
        .order_by_desc(db_entities::projects::Column::UpdatedAt);
    if !q.include_archived.unwrap_or(false) {
        query = query.filter(db_entities::projects::Column::ArchivedAt.is_null());
    }
    let rows = match query.all(state.db.conn()).await {
        Ok(rows) => rows,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let items: Vec<wire::dto::ProjectDto> = rows.into_iter().map(to_dto).collect();
    ok_json(wire::dto::Page {
        items,
        next_cursor: None,
    })
}

pub async fn delete(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::PROJECT_MANAGE) {
        return resp;
    }
    let m = match find_team_project(&state, &ctx, id).await {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    if let Err(resp) = guard_default_project(&m.name, "归档") {
        return resp;
    }
    if m.archived_at.is_some() {
        return ok_json(to_dto(m)); // 幂等：已归档原样返回
    }
    // QA-DEF-P2-10（owner 定案：删项目不应把会话晾成「未分组」）：归档事务内把
    // 绑定会话**批量移入团队默认项目**——项目是组织容器，会话跟着团队走（供应商
    // 是运行时依赖所以 P2-09 走显式重选，两者出路不同各有道理）；默认项目缺失时
    // 按 authz/迁移播种同款规则现建（「默认项目」字面量三处一致）。
    let txn = match state.db.conn().begin().await {
        Ok(t) => t,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let default_project =
        match ensure_default_project(&txn, ctx.tenant_id, ctx.team_id, ctx.principal.user_id).await
        {
            Ok(p) => p,
            Err(e) => return error_response(e, &new_trace_id()),
        };
    let moved = match db_entities::sessions::Entity::update_many()
        .col_expr(
            db_entities::sessions::Column::ProjectId,
            sea_orm::sea_query::Expr::value(default_project.id),
        )
        .col_expr(
            db_entities::sessions::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(chrono::Utc::now()),
        )
        .filter(db_entities::sessions::Column::ProjectId.eq(m.id))
        .filter(db_entities::sessions::Column::TeamId.eq(ctx.team_id))
        .exec(&txn)
        .await
    {
        Ok(r) => r.rows_affected,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let mut am = m.clone().into_active_model();
    am.archived_at = Set(Some(chrono::Utc::now()));
    am.updated_at = Set(chrono::Utc::now());
    let archived = match am.update(&txn).await {
        Ok(m) => m,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    if let Err(e) = txn.commit().await {
        return error_response(db_err(e), &new_trace_id());
    }
    ok_json(serde_json::json!({
        "project": to_dto(archived),
        "movedSessions": moved,
    }))
}

/// 团队默认项目**缺行自愈**（QA-DEF-P2-10）：查「默认项目」（team 内唯一，语义与
/// authz `seed_default_project` / 迁移播种同源——session-store fallback_project
/// 同款防御），无则现建；并发冲突以库内重查为准。
async fn ensure_default_project<C: sea_orm::ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    team_id: Uuid,
    actor: Uuid,
) -> Result<db_entities::projects::Model, util::AppError> {
    if let Some(p) = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team_id))
        .filter(db_entities::projects::Column::Name.eq(authz::tenant_team::DEFAULT_PROJECT_NAME))
        .one(conn)
        .await
        .map_err(db_err)?
    {
        return Ok(p);
    }
    let now = chrono::Utc::now();
    let inserted = db_entities::projects::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant_id),
        team_id: Set(team_id),
        name: Set(authz::tenant_team::DEFAULT_PROJECT_NAME.into()),
        description: Set(None),
        created_by: Set(actor),
        archived_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(conn)
    .await;
    match inserted {
        Ok(p) => Ok(p),
        Err(_) => {
            // 并发撞 UNIQUE(team_id, name) → 重查
            db_entities::projects::Entity::find()
                .filter(db_entities::projects::Column::TeamId.eq(team_id))
                .filter(
                    db_entities::projects::Column::Name
                        .eq(authz::tenant_team::DEFAULT_PROJECT_NAME),
                )
                .one(conn)
                .await
                .map_err(db_err)?
                .ok_or_else(|| util::AppError::Internal("默认项目现建失败且重查缺失".into()))
        }
    }
}

/// GET /teams/{team}/projects/{id}/bound-sessions（QA-DEF-P2-10）：项目的绑定
/// 会话清单——归档确认弹窗「影响面展开」数据源。可见性三重过滤与 sessions list
/// 同源；已归档会话不出（与 sessions list 口径一致）。
pub async fn list_project_bound_sessions(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::PROJECT_READ) {
        return resp;
    }
    let m = match find_team_project(&state, &ctx, id).await {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let manage_any = ctx.perms.contains(authz::perms::SESSION_MANAGE_ANY);
    let (owner, grant_ids) = if manage_any {
        (None, Vec::new())
    } else {
        let grant_ids = match db_entities::grants::Entity::find()
            .filter(db_entities::grants::Column::TenantId.eq(ctx.tenant_id))
            .filter(db_entities::grants::Column::SubjectId.eq(ctx.principal.user_id))
            .filter(db_entities::grants::Column::ResourceType.eq("session"))
            .all(state.db.conn())
            .await
        {
            Ok(rows) => rows.into_iter().map(|g| g.resource_id).collect(),
            Err(e) => return error_response(db_err(e), &new_trace_id()),
        };
        (Some(ctx.principal.user_id), grant_ids)
    };
    let mut q = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::TeamId.eq(ctx.team_id))
        .filter(db_entities::sessions::Column::ProjectId.eq(m.id))
        .filter(db_entities::sessions::Column::ArchivedAt.is_null())
        .filter(sea_orm::sea_query::Expr::cust(
            "COALESCE(json_extract(settings, '$.ctx_origin'), '') != 'subagent'",
        ))
        .order_by_desc(db_entities::sessions::Column::LastActiveAt);
    if owner.is_some() || !grant_ids.is_empty() {
        let mut cond = sea_orm::Condition::any();
        if let Some(owner) = owner {
            cond = cond.add(db_entities::sessions::Column::OwnerUserId.eq(owner));
        }
        if !grant_ids.is_empty() {
            cond = cond.add(db_entities::sessions::Column::Id.is_in(grant_ids));
        }
        q = q.filter(cond);
    }
    match q.all(state.db.conn()).await {
        Ok(rows) => ok_json(
            serde_json::to_value(rows.into_iter().map(session::to_dto).collect::<Vec<_>>())
                .unwrap_or_default(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
