//! 插件管理端点：压缩包上传安装（zip / tar.gz / tgz）+ 跨团队聚合/团队列表/详情
//! + 启停联动（技能与 MCP 同步生效）+ 卸载硬删级联清理。
//!
//! 门控：沿用本域既有 `SKILL_MANAGE` 团队码（不新增 plugin 码，与菜单一致）。
//! 外部命令型（stdio）MCP 额外要求当前主体在目标团队持有 `mcp:manage` 权限
//!（`allow_stdio_mcp` 透传 PluginService，包内不含 stdio MCP 时无需该码）——
//! 无权限装 stdio MCP 整包拒绝并返回 3001/HTTP 403 明确文案。

use axum::extract::{Multipart, Path, Query, State};
use axum::response::Response;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use crate::context::TeamCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{AppState, Auth};
use auth::authz::perms;

fn svc(state: &AppState) -> Option<std::sync::Arc<plugin::PluginService>> {
    state.plugin.clone()
}

fn db_err2(e: sea_orm::DbErr) -> Response {
    error_response(util::AppError::Database(e.to_string()), &new_trace_id())
}

fn not_found() -> Response {
    error_response(util::AppError::NotFound, &new_trace_id())
}

fn row_json(
    p: &db_entities::plugins::Model,
    skills_count: usize,
    mcp_count: usize,
) -> serde_json::Value {
    serde_json::json!({
        "id": p.id.to_string(),
        "teamId": p.team_id.to_string(),
        "name": p.name,
        "version": p.version,
        "displayName": p.display_name,
        "description": p.description,
        "sourceFormat": p.source_format,
        "status": p.status,
        "ownerUserId": p.owner_user_id.to_string(),
        "hasMcp": p.has_mcp || mcp_count > 0,
        "manifestDigest": p.manifest_digest,
        "skillsCount": skills_count,
        "mcpCount": mcp_count,
        "installedAt": p.installed_at.to_rfc3339(),
        "updatedAt": p.updated_at.to_rfc3339(),
    })
}

/// 为列表批量补齐每行实时 skillsCount / mcpCount（按 `plugin_id` 归属统计）。
async fn rows_to_json(
    state: &AppState,
    rows: &[db_entities::plugins::Model],
) -> Result<Vec<serde_json::Value>, sea_orm::DbErr> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let skills = db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::PluginId.is_in(ids.clone()))
        .all(state.db.conn())
        .await?;
    let mcps = db_entities::mcp_servers::Entity::find()
        .filter(db_entities::mcp_servers::Column::PluginId.is_in(ids))
        .all(state.db.conn())
        .await?;
    Ok(rows
        .iter()
        .map(|p| {
            let sc = skills.iter().filter(|s| s.plugin_id == Some(p.id)).count();
            let mc = mcps.iter().filter(|m| m.plugin_id == Some(p.id)).count();
            row_json(p, sc, mc)
        })
        .collect())
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UploadQuery {
    #[serde(default)]
    pub replace: Option<bool>,
}

/// POST /api/teams/{team_id}/plugins/upload —— multipart file=zip/tar.gz/tgz
///（query 或 multipart 字段 replace=true 覆盖同名插件；可选 displayName 字段）。
pub async fn upload(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Query(q): Query<UploadQuery>,
    mut multipart: Multipart,
) -> Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let max_archive = u64::try_from(state.cfg.skill.max_archive_bytes).unwrap_or(u64::MAX);
    let hard_limit = usize::try_from(max_archive)
        .unwrap_or(usize::MAX)
        .min(512 * 1024 * 1024);
    let fields = match crate::routes::read_archive_multipart(&mut multipart, hard_limit).await {
        Ok(f) => f,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let replace = q.replace.unwrap_or(fields.replace);
    let outcome = match svc
        .install_archive(plugin::PluginArchiveInput {
            tenant_id: ctx.tenant_id,
            team_id: ctx.team_id,
            owner_user_id: ctx.principal.user_id,
            filename: fields.filename,
            bytes: fields.bytes,
            replace,
            allow_stdio_mcp: ctx.perms.contains(perms::MCP_MANAGE),
        })
        .await
    {
        Ok(o) => o,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let skills: Vec<serde_json::Value> = outcome
        .skills
        .iter()
        .map(|s| serde_json::json!({ "id": s.id, "slug": s.slug, "displayName": s.display_name }))
        .collect();
    let mcps: Vec<serde_json::Value> = outcome
        .mcps
        .iter()
        .map(|m| {
            serde_json::json!({
                "id": m.id.to_string(),
                "slug": m.slug,
                "transport": m.transport,
                "command": m.command,
                "baseUrl": m.base_url,
            })
        })
        .collect();
    ok_json(serde_json::json!({
        "id": outcome.id.to_string(),
        "name": outcome.name,
        "version": outcome.version,
        "displayName": outcome.display_name,
        "sourceFormat": outcome.format.db_value(),
        "skillsCount": outcome.skills.len(),
        "mcpCount": outcome.mcps.len(),
        "hasMcp": !outcome.mcps.is_empty(),
        "replaced": outcome.replaced,
        "skills": skills,
        "mcpServers": mcps,
    }))
}

/// GET /api/plugins —— 跨团队聚合插件列表（成员团队集中具备 skill:manage 的团队）。
///
/// 口径登记（item 45 BE-2 / D-1，owner 拍板维持现状）：插件聚合是**管理面特例**——
/// 只聚合成员团队中持 `skill:manage` 的团队（普通成员聚合面恒空），不对齐
/// providers/skills/mcp-servers 的 member 口径；理由：插件属管理员域，UI 入口已由
/// `skill:manage` 门控（`PluginsPage` 菜单/页门）。维持现状并归档、无行为变更；
/// 设计依据：`E:/worker-targets/ownership-labeling/design.md` §2.3 / §5 D-1。
pub async fn list_aggregate(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if svc(&state).is_none() {
        return not_found();
    }
    let (_member_teams, manage_teams) =
        match crate::context::member_and_manage_teams(&state, p.user_id, perms::SKILL_MANAGE).await
        {
            Ok(v) => v,
            Err(e) => return error_response(e, &new_trace_id()),
        };
    let rows = match db_entities::plugins::Entity::find()
        .filter(db_entities::plugins::Column::TeamId.is_in(manage_teams))
        .all(state.db.conn())
        .await
    {
        Ok(r) => r,
        Err(e) => return db_err2(e),
    };
    match rows_to_json(&state, &rows).await {
        Ok(items) => ok_json(serde_json::json!({ "items": items })),
        Err(e) => db_err2(e),
    }
}

/// GET /api/teams/{team_id}/plugins —— 本团队插件列表（裸数组保持既有前端契约）。
pub async fn list(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    if svc(&state).is_none() {
        return not_found();
    }
    let rows = match db_entities::plugins::Entity::find()
        .filter(db_entities::plugins::Column::TeamId.eq(ctx.team_id))
        .all(state.db.conn())
        .await
    {
        Ok(r) => r,
        Err(e) => return db_err2(e),
    };
    match rows_to_json(&state, &rows).await {
        Ok(items) => ok_json(serde_json::json!(items)),
        Err(e) => db_err2(e),
    }
}

/// GET /api/teams/{team_id}/plugins/{id} —— 详情（含已装入技能与 MCP 名单摘要）。
pub async fn get_one(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let row = match db_entities::plugins::Entity::find_by_id(id)
        .filter(db_entities::plugins::Column::TeamId.eq(ctx.team_id))
        .one(state.db.conn())
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => return db_err2(e),
    };
    let skills = db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::PluginId.eq(id))
        .all(state.db.conn())
        .await
        .unwrap_or_default();
    let mcps = db_entities::mcp_servers::Entity::find()
        .filter(db_entities::mcp_servers::Column::PluginId.eq(id))
        .all(state.db.conn())
        .await
        .unwrap_or_default();
    let mut body = row_json(&row, skills.len(), mcps.len());
    body["skills"] = serde_json::json!(
        skills
            .iter()
            .map(|s| serde_json::json!({ "id": s.id.to_string(), "slug": s.slug, "displayName": s.display_name, "enabled": s.enabled }))
            .collect::<Vec<_>>()
    );
    body["mcpServers"] = serde_json::json!(
        mcps
            .iter()
            .map(|m| serde_json::json!({ "id": m.id.to_string(), "slug": m.slug, "displayName": m.display_name, "transport": m.transport, "command": m.command, "enabled": m.enabled }))
            .collect::<Vec<_>>()
    );
    ok_json(body)
}

/// DELETE /api/teams/{team_id}/plugins/{id} —— 卸载硬删级联（DB 行 + UUID 技能目录 +
/// 包缓存 + 归属 MCP 行 + 插件独占存储目录）。
pub async fn delete(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return not_found();
    };
    match svc.uninstall(ctx.team_id, id).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// PATCH /api/teams/{team_id}/plugins/{id} —— 启停（插件级 status + 携带技能与归属 MCP 联动）。
#[derive(serde::Deserialize)]
pub struct StatusBody {
    pub enabled: bool,
}

pub async fn set_status(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<StatusBody>,
) -> Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return not_found();
    };
    match svc
        .set_enabled(ctx.tenant_id, ctx.team_id, id, body.enabled)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({ "status": if body.enabled { 1 } else { 0 } })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
