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
    let mut am = m.into_active_model();
    am.archived_at = Set(Some(chrono::Utc::now()));
    am.updated_at = Set(chrono::Utc::now());
    match am.update(state.db.conn()).await {
        Ok(m) => ok_json(to_dto(m)),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
