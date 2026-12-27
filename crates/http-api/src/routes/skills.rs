//! skill 管理端点（skill feature；二期 skill P2 Task 4）。V1 前端无管理页——
//! 管理 API 供 admin-cli/二期页面消费（设计 §4.1 MCP 行同款措辞）。服务挂点
//! state.skill 未装配（本节点无管理面/kill switch 关）时按 §1.3 连带行为矩阵
//! 404 兜底；权限门按 §4.1/§5.2：列表 `skill:read`（私有行行级过滤）、新建
//! `skill:manage`、修改/删除走属主与 editor 例外矩阵；校验失败（frontmatter
//! 格式/name 规则/上限/列宽）走 error_map 既有参数段映射出 422 语义错误信封——
//! 无独立 probe 端点（create/update 即解析校验，设计裁剪表）。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use crate::context::{
    ResourceAction, ResourceType, TeamCtx, can_list_resource_row, can_use_resource,
};
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::db_err;
use crate::state::AppState;

/// skill feature 关闭时域服务类型不存在，恒 None（端点全量 404）。
fn svc(state: &AppState) -> Option<std::sync::Arc<skill::SkillAdminService>> {
    #[cfg(feature = "skill")]
    {
        state.skill.clone()
    }
    #[cfg(not(feature = "skill"))]
    {
        let _ = state;
        None
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillBody {
    pub slug: String,
    /// 显示名（中文名称批：创建必填，列表主列展示，建议中文；slug 小字辅助）
    #[serde(default)]
    pub display_name: String,
    /// `.md` 全文（frontmatter + body——DB 单一事实源，物化写穿落盘）
    pub content: String,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 租户 skill 列表（wire SkillDto 摘要——无 content 全文）。列表按团队面
///（组织基座 Task 3.2：团队是资源归属域）；门控 `skill:read`（§5.2 列表与单查
/// `*:read`），私有行经 §4.1 行级可见性过滤。
/// GET /api/skills（QA-DEF-P3-GLOBALVIEW 二期）：跨团队聚合列表——成员团队集
/// × 行级可见性（TEAM ∨ own ∨ 团队 manage ∨ grant，can_list_resource_row 同源
/// 判定）；feature 门镜像（skill 未编译 = 404 兜底同款）；行内 teamId 标注。
#[derive(serde::Deserialize, Default)]
pub struct AggregateSkillListQuery {
    pub limit: Option<u64>,
}

pub async fn list_aggregate(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    axum::extract::Query(q): axum::extract::Query<AggregateSkillListQuery>,
) -> Response {
    // feature 门兜底（skill/mcp 未编译 = 404，与团队域路由同款）——实体级查询
    // 不经 service，此绑定仅为门判定
    let Some(_svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let (member_teams, manage_teams) = match crate::context::member_and_manage_teams(
        &state,
        p.user_id,
        auth::authz::perms::SKILL_MANAGE,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let mut items = Vec::new();
    for team in member_teams {
        let tenant = db_entities::teams::Entity::find_by_id(team)
            .one(state.db.conn())
            .await
            .ok()
            .flatten()
            .map(|t| t.tenant_id);
        let rows = db_entities::skills::Entity::find()
            .filter(db_entities::skills::Column::TeamId.eq(team))
            .all(state.db.conn())
            .await
            .unwrap_or_default();
        for m in rows {
            let mut visible = m.visibility == db_entities::sessions::VISIBILITY_TEAM
                || m.owner_user_id == p.user_id
                || manage_teams.contains(&team);
            if !visible
                && let Some(t) = tenant
                && let Ok(Some(_)) = state.authz.user_relation(t, p.user_id, "skill", m.id).await
            {
                visible = true;
            }
            if !visible {
                continue;
            }
            items.push(skill::to_dto(m));
            if let Some(cap) = q.limit
                && items.len() >= cap as usize
            {
                return ok_json(serde_json::json!({ "items": items }));
            }
        }
    }
    ok_json(serde_json::json!({ "items": items }))
}

pub async fn list(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SKILL_READ) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id()); // 未编译/未装配：404 兜底（§1.3）
    };
    let rows = match db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::TeamId.eq(ctx.team_id))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => rows,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let mut visible = std::collections::HashSet::new();
    for m in rows {
        match can_list_resource_row(
            &state,
            &ctx,
            ResourceType::Skill,
            m.id,
            m.owner_user_id,
            m.visibility,
        )
        .await
        {
            Ok(true) => {
                visible.insert(m.id.to_string());
            }
            Ok(false) => {}
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    match svc.list(ctx.team_id).await {
        Ok(items) => ok_json(
            items
                .into_iter()
                .filter(|d| visible.contains(&d.id))
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 创建（body: slug/content/enabled?）——校验链全 422 面（框架名规则/解析/
/// 双名一致/字节上限/租户数上限），写穿先文件后行。
pub async fn create(
    State(state): State<AppState>,
    ctx: TeamCtx,
    axum::Json(body): axum::Json<SkillBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SKILL_MANAGE) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    // W-NEW-10 中文名称批：display_name 创建必填（trim 非空校验，缺省回退 slug
    // 会复活隐性行为漂移——必填报错口径同 create_role scope）
    let display_name = body.display_name.trim().to_string();
    if display_name.is_empty() {
        return error_response(
            util::AppError::Invalid("display_name 必填：列表主列展示名（建议中文）".into()),
            &new_trace_id(),
        );
    }
    let input = skill::SkillInput {
        slug: body.slug,
        display_name,
        content: body.content,
        enabled: body.enabled.unwrap_or(true),
    };
    match svc
        .create(ctx.tenant_id, ctx.team_id, ctx.principal.user_id, input)
        .await
    {
        Ok(id) => ok_json(serde_json::json!({ "id": id.to_string() })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillPatchBody {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub version: Option<String>,
    /// 显示名（中文名称批：编辑可改，trim 非空校验在 skill::update）
    #[serde(default)]
    pub display_name: Option<String>,
}

/// 更新（body: content?/enabled?/version?）——content 变更重解析刷新冗余列 +
/// 物化重写；slug 不可改（V1 裁剪——改名即删除重建）。
pub async fn patch(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<SkillPatchBody>,
) -> Response {
    // §4.1 修改 = `skill:manage` ∨ 属主 ∨ editor 授权（矩阵门取代纯码门；
    // builtin 保护仍由域服务 4702 兜底）
    if let Err(e) = can_use_resource(
        &state,
        &ctx,
        ResourceType::Skill,
        ResourceAction::Update,
        id,
    )
    .await
    {
        return error_response(e, &new_trace_id());
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let patch = skill::SkillPatch {
        content: body.content,
        enabled: body.enabled,
        version: body.version,
        display_name: body.display_name,
    };
    match svc.update(ctx.tenant_id, id, patch).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 删除（builtin 保护拒删；删行 + 删物化文件）。
pub async fn delete(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    // §4.1 删除 = `skill:manage` ∨ 属主（editor 授权不含删除；builtin 4702 由
    // 域服务兜底）
    if let Err(e) = can_use_resource(
        &state,
        &ctx,
        ResourceType::Skill,
        ResourceAction::Delete,
        id,
    )
    .await
    {
        return error_response(e, &new_trace_id());
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    match svc.delete(ctx.tenant_id, id).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// `.md` 全文回读（列表 DTO 不带 content——专用回读入口，管理面查看/编辑起点）。
pub async fn get_content(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SKILL_READ) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    match svc.get_content(ctx.tenant_id, id).await {
        Ok(content) => ok_json(serde_json::json!({ "content": content })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SkillUploadQuery {
    #[serde(default)]
    pub replace: Option<bool>,
}

/// POST /api/teams/{team_id}/skills/upload —— 技能压缩包上传安装（zip / tar.gz / tgz）。
/// multipart 字段 `file`（必传），`replace`（"true"/"1"，或 query `?replace=true`），
/// 可选 `displayName`。冲突未开 replace 返回 409 + code 4804 明确冲突文案；
/// 缺 SKILL.md / 格式伪装 / Zip Slip / 超限返回对应压缩包段错误码信封。
/// 权限：`skill:manage`（与 create 同码，team_id 来自路径团队，审计作用域自动登记）。
pub async fn upload_archive(
    State(state): State<AppState>,
    ctx: TeamCtx,
    axum::extract::Query(q): axum::extract::Query<SkillUploadQuery>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SKILL_MANAGE) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let max_archive = state.cfg.skill.max_archive_bytes;
    let fields = match crate::routes::read_archive_multipart(&mut multipart, max_archive).await {
        Ok(f) => f,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let replace = q.replace.unwrap_or(fields.replace);
    match svc
        .install_archive(skill::SkillArchiveInstall {
            tenant_id: ctx.tenant_id,
            team_id: ctx.team_id,
            owner_user_id: ctx.principal.user_id,
            filename: fields.filename,
            bytes: fields.bytes,
            display_name: fields.display_name,
            replace,
        })
        .await
    {
        Ok(dto) => ok_json(serde_json::json!(dto)),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
