//! 规则管理端点：shell_rules / approval_rules（§4.1 规则行）。
//! approval_rules 唯一索引用 prefix_digest（sha256，禁原串入索引，§2.1 规范 7）；
//! scope=0（用户级）session_id 用全零哨兵而非 NULL（规范 12）。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::{db_err, require_perm};
use crate::state::{AppState, Auth};

/// scope=0 的 session 哨兵值（规范 12：NULL 免检会令唯一约束对 scope=0 整体失效）。
pub const ZERO_SESSION: Uuid = uuid::uuid!("00000000-0000-0000-0000-000000000000");

// ---- shell_rules ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellRuleBody {
    pub priority: i32,
    pub pattern: String,
    pub action: i16,
    pub enabled: Option<bool>,
}

pub async fn list_shell(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await {
        return resp;
    }
    match db_entities::shell_rules::Entity::find()
        .filter(db_entities::shell_rules::Column::TenantId.eq(p.tenant_id))
        .order_by_asc(db_entities::shell_rules::Column::Priority)
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "priority": m.priority, "pattern": m.pattern,
                        "action": m.action, "enabled": m.enabled
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn create_shell(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<ShellRuleBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await {
        return resp;
    }
    // 审查 M4：pattern 空串会匹配一切命令（glob 空模式语义），必须拒绝
    if body.pattern.is_empty() {
        return error_response(
            util::AppError::Invalid("pattern 必填".into()),
            &new_trace_id(),
        );
    }
    let am = db_entities::shell_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        priority: Set(body.priority),
        pattern: Set(body.pattern),
        action: Set(body.action),
        enabled: Set(body.enabled.unwrap_or(true)),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn delete_shell(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await {
        return resp;
    }
    match db_entities::shell_rules::Entity::delete_by_id(id)
        .filter(db_entities::shell_rules::Column::TenantId.eq(p.tenant_id))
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
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn list_approval(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await {
        return resp;
    }
    match db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "scope": m.scope, "tool": m.tool,
                        "prefix": m.prefix, "enabled": m.enabled
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn create_approval(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<ApprovalRuleBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await {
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
    let am = db_entities::approval_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        user_id: Set(p.user_id),
        scope: Set(body.scope),
        session_id: Set(session_id),
        tool: Set(body.tool),
        prefix: Set(body.prefix),
        prefix_digest: Set(prefix_digest),
        fingerprint: Set(None),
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
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await {
        return resp;
    }
    match db_entities::approval_rules::Entity::delete_by_id(id)
        .filter(db_entities::approval_rules::Column::TenantId.eq(p.tenant_id))
        .exec(state.db.conn())
        .await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
