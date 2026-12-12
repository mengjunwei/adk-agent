//! skill 管理端点（skill feature；二期 skill P2 Task 4）。V1 前端无管理页——
//! 管理 API 供 admin-cli/二期页面消费（设计 §4.1 MCP 行同款措辞）。服务挂点
//! state.skill 未装配（本节点无管理面/kill switch 关）时按 §1.3 连带行为矩阵
//! 404 兜底；权限门全 SKILL_MANAGE；校验失败（frontmatter 格式/name 规则/上限/
//! 列宽）走 error_map 既有参数段映射出 422 语义错误信封——无独立 probe 端点
//!（create/update 即解析校验，设计裁剪表）。
use axum::extract::{Path, State};
use axum::response::Response;
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::{default_team, require_perm};
use crate::state::{AppState, Auth};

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
    /// `.md` 全文（frontmatter + body——DB 单一事实源，物化写穿落盘）
    pub content: String,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 租户 skill 列表（wire SkillDto 摘要——无 content 全文）。列表按团队面
///（组织基座 Task 3.2：团队是资源归属域；过渡期取默认团队——路径参数上线后取代）。
pub async fn list(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::SKILL_MANAGE).await {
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

/// 创建（body: slug/content/enabled?）——校验链全 422 面（框架名规则/解析/
/// 双名一致/字节上限/租户数上限），写穿先文件后行。
pub async fn create(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<SkillBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::SKILL_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let input = skill::SkillInput {
        slug: body.slug,
        content: body.content,
        enabled: body.enabled.unwrap_or(true),
    };
    let team_id = match default_team(&state, p.tenant_id).await {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    match svc.create(p.tenant_id, team_id, p.user_id, input).await {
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
}

/// 更新（body: content?/enabled?/version?）——content 变更重解析刷新冗余列 +
/// 物化重写；slug 不可改（V1 裁剪——改名即删除重建）。
pub async fn patch(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<SkillPatchBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::SKILL_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let patch = skill::SkillPatch {
        content: body.content,
        enabled: body.enabled,
        version: body.version,
    };
    match svc.update(p.tenant_id, id, patch).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 删除（builtin 保护拒删；删行 + 删物化文件）。
pub async fn delete(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::SKILL_MANAGE).await {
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

/// `.md` 全文回读（列表 DTO 不带 content——专用回读入口，管理面查看/编辑起点）。
pub async fn get_content(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::SKILL_MANAGE).await {
        return resp;
    }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    match svc.get_content(p.tenant_id, id).await {
        Ok(content) => ok_json(serde_json::json!({ "content": content })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
