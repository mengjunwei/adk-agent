//! 规则管理端点：shell_rules / approval_rules（§4.1 规则行）。
//! approval_rules 唯一索引用 prefix_digest（sha256，禁原串入索引，§2.1 规范 7）；
//! scope=0（用户级）session_id 用全零哨兵而非 NULL（规范 12）。
use axum::extract::{Path, Query, State};
use axum::response::Response;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::context::TenantCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::db_err;
use crate::state::AppState;

/// scope=0 的 session 哨兵值（规范 12：NULL 免检会令唯一约束对 scope=0 整体失效）。
pub const ZERO_SESSION: Uuid = uuid::uuid!("00000000-0000-0000-0000-000000000000");

/// 团队锚解析与校验（E 件归属标注 ④）：body teamId 可空——空 = 租户全域规则
/// （存量语义）；非法 UUID 400；非本租户团队 404（防探测同形）；本租户团队但
/// 操作者不在其成员集 403（权限模型对齐：团队选择须与操作者团队集一致——
/// 成员集经存活团队解析，与 GLOBALVIEW 聚合列表同一判定源）。
async fn resolve_team_anchor(
    state: &AppState,
    ctx: &TenantCtx,
    team_id: Option<&String>,
) -> Result<Option<Uuid>, Response> {
    let Some(raw) = team_id
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let team = Uuid::parse_str(raw).map_err(|_| {
        error_response(
            util::AppError::Invalid("teamId 非法 UUID".into()),
            &new_trace_id(),
        )
    })?;
    let in_tenant = db_entities::teams::Entity::find_by_id(team)
        .filter(db_entities::teams::Column::TenantId.eq(ctx.tenant_id))
        .one(state.db.conn())
        .await
        .map_err(|e| error_response(db_err(e), &new_trace_id()))?
        .is_some();
    if !in_tenant {
        return Err(error_response(util::AppError::NotFound, &new_trace_id()));
    }
    let member_teams = crate::context::alive_member_teams(state, ctx.principal.user_id)
        .await
        .map_err(|e| error_response(e, &new_trace_id()))?;
    if !member_teams.contains(&team) {
        return Err(error_response(util::AppError::Forbidden, &new_trace_id()));
    }
    Ok(Some(team))
}

/// 列表过滤参数（camelCase；teamId 缺省 = 全量（含全域与各团队锚定行），
/// 给定 = 仅锚定该团队的行——E 件归属标注 ④ 批准的列表过滤面）。
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuleListQuery {
    #[serde(default)]
    pub team_id: Option<String>,
}

fn list_team_filter(q: &RuleListQuery) -> Result<Option<Uuid>, Response> {
    match q
        .team_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => Ok(None),
        Some(raw) => Uuid::parse_str(raw).map(Some).map_err(|_| {
            error_response(
                util::AppError::Invalid("teamId 非法 UUID".into()),
                &new_trace_id(),
            )
        }),
    }
}

// ---- shell_rules ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellRuleBody {
    pub priority: i32,
    pub pattern: String,
    pub action: i16,
    /// 团队锚（E 件归属标注 ④）：缺省/null = 租户全域规则（存量语义）
    #[serde(default)]
    pub team_id: Option<String>,
    pub enabled: Option<bool>,
}

pub async fn list_shell(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Query(q): Query<RuleListQuery>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::RULES_MANAGE) {
        return resp;
    }
    let team = match list_team_filter(&q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let mut query = db_entities::shell_rules::Entity::find()
        .filter(db_entities::shell_rules::Column::TenantId.eq(ctx.tenant_id))
        .order_by_asc(db_entities::shell_rules::Column::Priority);
    if let Some(team) = team {
        query = query.filter(db_entities::shell_rules::Column::TeamId.eq(team));
    }
    match query.all(state.db.conn()).await {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "priority": m.priority, "pattern": m.pattern,
                        "action": m.action, "teamId": m.team_id.map(|v| v.to_string()),
                        "enabled": m.enabled
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn create_shell(
    State(state): State<AppState>,
    ctx: TenantCtx,
    axum::Json(body): axum::Json<ShellRuleBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::RULES_MANAGE) {
        return resp;
    }
    // 审查 M4：pattern 空串会匹配一切命令（glob 空模式语义），必须拒绝
    if body.pattern.is_empty() {
        return error_response(
            util::AppError::Invalid("pattern 必填".into()),
            &new_trace_id(),
        );
    }
    let team_id = match resolve_team_anchor(&state, &ctx, body.team_id.as_ref()).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let am = db_entities::shell_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(ctx.tenant_id),
        priority: Set(body.priority),
        pattern: Set(body.pattern),
        action: Set(body.action),
        team_id: Set(team_id),
        enabled: Set(body.enabled.unwrap_or(true)),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn delete_shell(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::RULES_MANAGE) {
        return resp;
    }
    match db_entities::shell_rules::Entity::delete_by_id(id)
        .filter(db_entities::shell_rules::Column::TenantId.eq(ctx.tenant_id))
        .exec(state.db.conn())
        .await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

// ---- approval_rules ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRuleBody {
    pub scope: i16, // 0 user / 1 session
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    /// 团队锚（E 件归属标注 ④）：缺省/null = 租户全域规则（存量语义）
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn list_approval(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Query(q): Query<RuleListQuery>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::RULES_MANAGE) {
        return resp;
    }
    let team = match list_team_filter(&q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let mut query = db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(ctx.tenant_id));
    if let Some(team) = team {
        query = query.filter(db_entities::approval_rules::Column::TeamId.eq(team));
    }
    match query.all(state.db.conn()).await {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "scope": m.scope, "tool": m.tool,
                        "prefix": m.prefix, "teamId": m.team_id.map(|v| v.to_string()),
                        "enabled": m.enabled
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn create_approval(
    State(state): State<AppState>,
    ctx: TenantCtx,
    axum::Json(body): axum::Json<ApprovalRuleBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::RULES_MANAGE) {
        return resp;
    }
    // 审查 M4：tool/prefix 双空的规则永不命中（匹配条件为空），只能制造脏数据
    let tool_empty = body.tool.as_deref().is_none_or(str::is_empty);
    let prefix_empty = body.prefix.as_deref().is_none_or(str::is_empty);
    if tool_empty && prefix_empty {
        return error_response(
            util::AppError::Invalid("tool/prefix 至少提供一项".into()),
            &new_trace_id(),
        );
    }
    let session_id = match (body.scope, &body.session_id) {
        (0, _) => ZERO_SESSION, // 哨兵值（规范 12）
        (1, Some(s)) => match Uuid::parse_str(s) {
            Ok(v) if v != ZERO_SESSION => v,
            _ => {
                return error_response(
                    util::AppError::Invalid("sessionId 非法".into()),
                    &new_trace_id(),
                );
            }
        },
        (1, None) => {
            return error_response(
                util::AppError::Invalid("scope=1 必须提供 sessionId".into()),
                &new_trace_id(),
            );
        }
        _ => {
            return error_response(
                util::AppError::Invalid("scope 必须为 0/1".into()),
                &new_trace_id(),
            );
        }
    };
    let prefix_digest = body
        .prefix
        .as_deref()
        .map(|p| Sha256::digest(p.as_bytes()).to_vec());
    let team_id = match resolve_team_anchor(&state, &ctx, body.team_id.as_ref()).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let am = db_entities::approval_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(ctx.tenant_id),
        user_id: Set(ctx.principal.user_id),
        scope: Set(body.scope),
        session_id: Set(session_id),
        tool: Set(body.tool),
        prefix: Set(body.prefix),
        prefix_digest: Set(prefix_digest),
        fingerprint: Set(None),
        team_id: Set(team_id),
        enabled: Set(body.enabled.unwrap_or(true)),
        expires_at: Set(None),
        created_at: Set(chrono::Utc::now()),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn delete_approval(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::RULES_MANAGE) {
        return resp;
    }
    match db_entities::approval_rules::Entity::delete_by_id(id)
        .filter(db_entities::approval_rules::Column::TenantId.eq(ctx.tenant_id))
        .exec(state.db.conn())
        .await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
