//! MCP 管理端点（mcp feature；V1 供 admin-cli/API 消费，前端页面二期——D6）。
//! 服务挂点 state.mcp 未装配（本节点无管理面）时按 §1.3 连带行为矩阵 404 兜底。
use axum::extract::{Path, State};
use axum::response::Response;
use std::collections::HashMap;
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::{default_team, require_perm};
use crate::state::{AppState, Auth};

/// mcp feature 关闭时域服务类型不存在，恒 None（端点全量 404）。
fn svc(state: &AppState) -> Option<std::sync::Arc<mcp_admin::McpAdminService>> {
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

pub async fn list(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id()); // 未编译/未装配：404 兜底（§1.3）
    };
    let team_id = match default_team(&state, p.tenant_id).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    match svc.list(team_id).await {
        Ok(items) => ok_json(items),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn create(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<McpBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let input = mcp_admin::McpServerInput {
        slug: body.slug,
        transport: body.transport,
        command: body.command,
        args: body.args,
        env: body.env,
        base_url: body.base_url,
        headers: body.headers,
        enabled: body.enabled.unwrap_or(true),
    };
    let team_id = match default_team(&state, p.tenant_id).await {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    match svc.upsert(p.tenant_id, team_id, p.user_id, input).await {
        Ok(id) => ok_json(serde_json::json!({ "id": id.to_string() })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPatchBody {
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
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<McpPatchBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let patch = mcp_admin::McpServerPatch {
        command: body.command,
        args: body.args,
        env: body.env,
        base_url: body.base_url,
        headers: body.headers,
        enabled: body.enabled,
    };
    match svc.patch(p.tenant_id, id, patch).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn delete(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    match svc.delete(p.tenant_id, id).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// probe：http 传输先过 egress 守卫（私网拦截 403）；stdio 仅本机命令（管理员权限
/// 已校验，不外联）。probe 结论折叠语义见 svc.probe（不向上抛错）。
pub async fn probe(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    if let Ok(cfg) = svc.get_config_by_id_for_guard(p.tenant_id, id).await
        && let Some(base) = &cfg.base_url
    {
        // 审查 I2：host 提取剥 path/query/fragment——带 /v1 等路径的 base_url
        // 整体送去解析会失败被误拦
        let host = crate::egress::url_host(base);
        if !crate::egress::is_public_egress(host) {
            return error_response(util::AppError::Forbidden, &new_trace_id());
        }
    }
    match svc.probe(p.tenant_id, id).await {
        Ok(report) => ok_json(report),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
