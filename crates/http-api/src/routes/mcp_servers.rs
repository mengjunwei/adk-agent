//! MCP 管理端点（mcp feature；V1 供 admin-cli/API 消费，前端页面二期——D6）。
//! 服务挂点 state.mcp 未装配（本节点无管理面）时按 §1.3 连带行为矩阵 404 兜底。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use std::collections::HashMap;
use uuid::Uuid;

use crate::context::{
    ResourceAction, ResourceType, TeamCtx, can_list_resource_row, can_use_resource,
};
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::db_err;
use crate::state::AppState;

/// mcp feature 关闭时域服务类型不存在，恒 None（端点全量 404）。
fn svc(state: &AppState) -> Option<std::sync::Arc<mcp::admin::McpAdminService>> {
    #[cfg(feature = "mcp")]
    {
        state.mcp.clone()
    }
    #[cfg(not(feature = "mcp"))]
    {
        let _ = state;
        None
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpBody {
    pub slug: String,
    /// 显示名（中文名称批：创建必填，列表主列展示，建议中文；slug 小字辅助）
    pub display_name: String,
    pub transport: i16,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// GET /api/mcp-servers（QA-DEF-P3-GLOBALVIEW 二期）：跨团队聚合列表——成员
/// 团队集 × 行级可见性（TEAM ∨ own ∨ 团队 manage ∨ grant）；feature 门镜像
/// （mcp 未编译 = 404 兜底同款）；行内 teamId 标注。
#[derive(serde::Deserialize, Default)]
pub struct AggregateMcpListQuery {
    pub limit: Option<u64>,
}

pub async fn list_aggregate(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    axum::extract::Query(q): axum::extract::Query<AggregateMcpListQuery>,
) -> Response {
    // feature 门兜底（mcp 未编译 = 404，与团队域路由同款）——实体级查询不经
    // service，绑定仅为门判定保留
    let Some(_svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let (member_teams, manage_teams) = match crate::context::member_and_manage_teams(
        &state,
        p.user_id,
        auth::authz::perms::MCP_MANAGE,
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
        let rows = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TeamId.eq(team))
            .all(state.db.conn())
            .await
            .unwrap_or_default();
        for m in rows {
            let mut visible = m.visibility == db_entities::sessions::VISIBILITY_TEAM
                || m.owner_user_id == p.user_id
                || manage_teams.contains(&team);
            if !visible
                && let Some(t) = tenant
                && let Ok(Some(_)) = state
                    .authz
                    .user_relation(t, p.user_id, "mcp_server", m.id)
                    .await
            {
                visible = true;
            }
            if !visible {
                continue;
            }
            items.push(mcp::admin::to_dto(m));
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
    // §5.2：列表与单查 `*:read`（私有行再经 §4.1 行级面过滤）
    if let Err(resp) = ctx.require(auth::authz::perms::MCP_READ) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id()); // 未编译/未装配：404 兜底（§1.3）
    };
    // 行级可见性（§4.1 查看）：团队可见行放行；私有行属主 / 有授权 / `mcp:manage` 放行
    let rows = match db_entities::mcp_servers::Entity::find()
        .filter(db_entities::mcp_servers::Column::TeamId.eq(ctx.team_id))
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
            ResourceType::McpServer,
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

pub async fn create(
    State(state): State<AppState>,
    ctx: TeamCtx,
    axum::Json(body): axum::Json<McpBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::MCP_MANAGE) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    // W-NEW-10 中文名称批：display_name 必填校验（trim 非空，缺省不回退 slug）
    let display_name = body.display_name.trim().to_string();
    if display_name.is_empty() {
        return error_response(
            util::AppError::Invalid("display_name 必填：列表主列展示名（建议中文）".into()),
            &new_trace_id(),
        );
    }
    let input = mcp::admin::McpServerInput {
        slug: body.slug,
        display_name,
        transport: body.transport,
        command: body.command,
        args: body.args,
        env: body.env,
        base_url: body.base_url,
        headers: body.headers,
        enabled: body.enabled.unwrap_or(true),
    };
    match svc
        .upsert(ctx.tenant_id, ctx.team_id, ctx.principal.user_id, input)
        .await
    {
        Ok(id) => ok_json(serde_json::json!({ "id": id.to_string() })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPatchBody {
    /// 显示名（编辑可改，trim 非空校验在 mcp-admin::patch）
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: Option<HashMap<String, String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn patch(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<McpPatchBody>,
) -> Response {
    // §4.1 修改 = `mcp:manage` ∨ 属主 ∨ editor 授权（矩阵门取代纯码门）
    if let Err(e) = can_use_resource(
        &state,
        &ctx,
        ResourceType::McpServer,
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
    let patch = mcp::admin::McpServerPatch {
        display_name: body.display_name,
        command: body.command,
        args: body.args,
        env: body.env,
        base_url: body.base_url,
        headers: body.headers,
        enabled: body.enabled,
    };
    match svc.patch(ctx.tenant_id, id, patch).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn delete(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    // §4.1 删除 = `mcp:manage` ∨ 属主（editor 授权不含删除）
    if let Err(e) = can_use_resource(
        &state,
        &ctx,
        ResourceType::McpServer,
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

/// probe：http 传输先过 egress 守卫（私网拦截 403）；stdio 仅本机命令（管理员权限
/// 已校验，不外联）。probe 结论折叠语义见 svc.probe（不向上抛错）。
pub async fn probe(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::MCP_MANAGE) {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    if let Ok(cfg) = svc.get_config_by_id_for_guard(ctx.tenant_id, id).await
        && let Some(base) = &cfg.base_url
    {
        // 审查 I2：host 提取剥 path/query/fragment——带 /v1 等路径的 base_url
        // 整体送去解析会失败被误拦
        let host = crate::egress::url_host(base);
        if !crate::egress::is_public_egress(host) {
            return error_response(util::AppError::Forbidden, &new_trace_id());
        }
    }
    match svc.probe(ctx.tenant_id, id).await {
        Ok(report) => ok_json(report),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
