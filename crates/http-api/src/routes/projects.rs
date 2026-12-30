//! 项目域管理端点（P2 项目域批 2，owner 需求「项目挂在团队下，会话/任务新建选项目」）。
//! 路由族 `/api/teams/{team_id}/projects[...]`，提取器复用 [`TeamCtx`]（项目无
//! per-project 权限矩阵——行内 team_id 校验即全部防探测语义，异团队 → 404 同形合并）。
//! 权限门：列表/详情 `project:read`；新建/修改/删除 `project:manage`。删除 = 硬删
//! （2026-12-20 owner 裁定：全平台删除一律硬删——事务内先把绑定会话移入团队默认
//! 项目再删行，无归档态）。同团队重名走 `UNIQUE(team_id, name)` 与既有「名称已存在」
//! 参数错误惯例（1001）。
use axum::extract::{Path, State};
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
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
    }
}

/// 行取数（异团队 / 不存在 / 防探测合并 → 404；硬删裁定后行非在即无）。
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
/// 兜底选项——删除/改名都会掏空选择器或断开迁移回填锚，一律拒绝（1001 参数段，
/// 与「名称已存在」同段；对齐默认团队的 bootstrap 幂等保护先例）。
fn guard_default_project(name: &str, action: &str) -> Result<(), Response> {
    if name == auth::authz::tenant_team::DEFAULT_PROJECT_NAME {
        return Err(error_response(
            util::AppError::Invalid(format!("默认项目不可{action}")),
            &new_trace_id(),
        ));
    }
    Ok(())
}

/// 同团队重名检查（改名/新建共用；全行占名——UNIQUE 不区分任何状态，teams 同款）。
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
pub async fn list(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROJECT_READ) {
        return resp;
    }
    let query = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(ctx.team_id))
        .filter(db_entities::projects::Column::TenantId.eq(ctx.tenant_id));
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
    if let Err(resp) = ctx.require(auth::authz::perms::PROJECT_MANAGE) {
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
        created_at: Set(now),
        updated_at: Set(now),
        // 工作区 provision 元数据（item229 P1）——未预置 NULL
        workspace: Set(None),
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
    if let Err(resp) = ctx.require(auth::authz::perms::PROJECT_READ) {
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
    if let Err(resp) = ctx.require(auth::authz::perms::PROJECT_MANAGE) {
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

/// GET /api/projects（QA-DEF-P3-GLOBALVIEW 一期）：跨团队聚合列表——用户所在
/// 团队集的项目（成员语义：团队项目全员可见）。行内 tenantId/teamId 已在
/// ProjectDto（前端 join 名称；单租户隐藏租户列、单团队隐藏团队标注——数据驱动
/// 显隐，owner 裁定）。
pub async fn list_aggregate(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
) -> Response {
    use sea_orm::QueryOrder;
    // QA 补漏 D-1 终态门：成员团队集经 alive_member_teams（死租户团队不产生
    // 聚合可见臂——原实现直用 team_members 原始行，死租户成员仍见聚合项目行）
    let team_ids = match crate::context::alive_member_teams(&state, p.user_id).await {
        Ok(v) => v,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if team_ids.is_empty() {
        return ok_json(wire::dto::Page::<wire::dto::ProjectDto> {
            items: Vec::new(),
            next_cursor: None,
        });
    }
    let rows = match db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.is_in(team_ids))
        .order_by_desc(db_entities::projects::Column::UpdatedAt)
        .all(state.db.conn())
        .await
    {
        Ok(rows) => rows,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let items: Vec<wire::dto::ProjectDto> = rows.into_iter().map(to_dto).collect();
    ok_json(wire::dto::Page {
        items,
        next_cursor: None,
    })
}

/// 删除（`project:manage`；硬删——2026-12-20 owner 裁定：全平台删除一律硬删）。
/// QA-DEF-P2-10（owner 定案：删项目不应把会话晾成「未分组」）：删除事务内把绑定
/// 会话**批量移入团队默认项目**——项目是组织容器，会话跟着团队走（供应商是运行时
/// 依赖所以 P2-09 走显式重选，两者出路不同各有道理）；默认项目缺失时按 authz/
/// 迁移播种同款规则现建（「默认项目」字面量三处一致）。会话移挂先行
/// （sessions.project_id FK Restrict）后删行，单事务原子；回体仅 movedSessions
/// （归档回体的 project 字段随归档态退役）。
/// item229 P3 硬删级联（D-2）：行删提交后同批删除受管工作区目录（glue 挂点）+
/// 独立审计行 `workspace.purge`（detail 含级联结果，数据目录相对形态）；
/// `workspacePurge` 回执字段 additive（null = 挂点缺席）。
pub async fn delete(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROJECT_MANAGE) {
        return resp;
    }
    let m = match find_team_project(&state, &ctx, id).await {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    if let Err(resp) = guard_default_project(&m.name, "删除") {
        return resp;
    }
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
    match db_entities::projects::Entity::delete_by_id(m.id)
        .exec(&txn)
        .await
    {
        Ok(_) => {}
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    }
    if let Err(e) = txn.commit().await {
        return error_response(db_err(e), &new_trace_id());
    }
    // 硬删级联（item229 P3·D-2 裁定：目录同批硬删+审计）：行删提交后同批删除
    // 受管工作区目录（{data}/projects/{pid} 主仓 + {data}/worktrees/{pid} 会话层）。
    // best-effort——DB 行已删不可逆，目录失败不阻断删除响应（告警 + 审计行记录
    // 失败）；挂点缺席（未装配）跳过级联。审计行 detail 只含数据目录相对形态与
    // 计数（P2 锚化纪律：零宿主绝对路径出面）。
    let purge = match state.project_workspace_cleaner.clone() {
        Some(cleaner) => Some(cleaner.purge_project(m.id).await),
        None => None,
    };
    if let Some(purge) = purge.as_ref() {
        let detail = match purge {
            Ok(o) => serde_json::json!({
                "mainRepoRemoved": o.main_repo_removed,
                "worktreeLayerRemoved": o.worktree_layer_removed,
                "sessionWorktrees": o.session_worktrees,
            }),
            Err(e) => serde_json::json!({ "error": e.to_string() }),
        };
        let entry = crate::audit::AuditEntry {
            tenant_id: Some(ctx.tenant_id),
            team_id: Some(ctx.team_id),
            user_id: Some(ctx.principal.user_id),
            operation: "workspace.purge".into(),
            resource_type: "project".into(),
            resource_id: Some(m.id),
            detail: Some(detail),
            ip: "unknown".into(),
            trace_id: new_trace_id(),
            timestamp: chrono::Utc::now(),
        };
        if let Some(recorder) = state.audit.clone()
            && let Err(e) = recorder.record(entry).await
        {
            tracing::warn!(
                operation = "workspace.purge",
                code = e.code,
                "工作区级联审计落库失败"
            );
        }
    }
    if let Some(Err(e)) = &purge {
        tracing::warn!(
            project = %m.id,
            error = %e,
            "项目工作区级联删除失败（DB 行已删，目录遗留——见 workspace.purge 审计行）"
        );
    }
    let workspace_purge = match purge.as_ref() {
        Some(Ok(o)) => Some(serde_json::json!({
            "mainRepo": o.main_repo_removed,
            "worktreeLayer": o.worktree_layer_removed,
            "sessions": o.session_worktrees,
        })),
        _ => None,
    };
    ok_json(serde_json::json!({
        "movedSessions": moved,
        "workspacePurge": workspace_purge,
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
        .filter(
            db_entities::projects::Column::Name.eq(auth::authz::tenant_team::DEFAULT_PROJECT_NAME),
        )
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
        name: Set(auth::authz::tenant_team::DEFAULT_PROJECT_NAME.into()),
        description: Set(None),
        created_by: Set(actor),
        created_at: Set(now),
        updated_at: Set(now),
        // 工作区 provision 元数据（item229 P1）——未预置 NULL
        workspace: Set(None),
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
                        .eq(auth::authz::tenant_team::DEFAULT_PROJECT_NAME),
                )
                .one(conn)
                .await
                .map_err(db_err)?
                .ok_or_else(|| util::AppError::Internal("默认项目现建失败且重查缺失".into()))
        }
    }
}

/// GET /teams/{team}/projects/{id}/bound-sessions（QA-DEF-P2-10）：项目的绑定
/// 会话清单——删除确认弹窗「影响面展开」数据源。可见性三重过滤与 sessions list
/// 同源。
pub async fn list_project_bound_sessions(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROJECT_READ) {
        return resp;
    }
    let m = match find_team_project(&state, &ctx, id).await {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let manage_any = ctx.perms.contains(auth::authz::perms::SESSION_MANAGE_ANY);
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
        // 方言分支收口 db-core::dialect（返工对照 WSL 发现 #5）
        .filter(db_core::dialect::ctx_origin_not_subagent(
            sea_orm::ConnectionTrait::get_database_backend(state.db.conn()),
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
        Ok(rows) => {
            // 模型感知 thinking 回显（item 110 低项 1：effective 值与实际下发同源）
            let dtos = session::to_dtos_with_models(&state.db, rows).await;
            ok_json(serde_json::to_value(dtos).unwrap_or_default())
        }
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
