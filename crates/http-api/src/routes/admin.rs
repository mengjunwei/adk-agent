//! 管理面端点（§4.1 管理行）：org-units/roles/users/tenants/grants CRUD +
//! perm-tree 只读。V1 由 admin-cli 与运维消费，前端页面二期。
//! users 删除为软删（username 迁 deleted_username，规范 12 三库通吃唯一）。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::{db_err, require_perm};
use crate::state::{AppState, Auth};

// ---- users ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserBody {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

pub async fn create_user(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<CreateUserBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    let hash = match util_crypto::password::hash_password(&body.password) {
        Ok(h) => h,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let am = db_entities::users::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        username: Set(Some(body.username)),
        deleted_username: Set(None),
        password_hash: Set(hash),
        display_name: Set(body.display_name.unwrap_or_default()),
        is_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn list_users(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    match db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(p.tenant_id))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "username": m.username,
                        "displayName": m.display_name, "isAdmin": m.is_admin
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// 软删：username 原值迁 deleted_username、username 置 NULL（规范 12——UNIQUE 的
/// NULL 免检三库行为一致，同 username 可在删除后重新注册）。
pub async fn delete_user(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    let m = match db_entities::users::Entity::find_by_id(id)
        .filter(db_entities::users::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn())
        .await
    {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let username_old = m.username.clone();
    let mut am = m.into_active_model();
    am.deleted_username = Set(username_old);
    am.username = Set(None);
    am.deleted_at = Set(Some(chrono::Utc::now()));
    match am.update(state.db.conn()).await {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

// ---- tenants ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TenantBody {
    pub name: String,
}

pub async fn create_tenant(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<TenantBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::TENANT_MANAGE).await {
        return resp;
    }
    let am = db_entities::tenants::ActiveModel {
        id: Set(Uuid::now_v7()),
        name: Set(body.name),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn list_tenants(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::TENANT_MANAGE).await {
        return resp;
    }
    match db_entities::tenants::Entity::find()
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "name": m.name
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

// ---- org-units ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgUnitBody {
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<String>,
}

pub async fn create_org_unit(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<OrgUnitBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    let parent = body
        .parent_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok());
    let am = db_entities::org_units::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        parent_id: Set(parent),
        name: Set(body.name),
        is_leaf: Set(true),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn list_org_units(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    match db_entities::org_units::Entity::find()
        .filter(db_entities::org_units::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(),
                        "parentId": m.parent_id.map(|v| v.to_string()),
                        "name": m.name
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

// ---- roles ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleBody {
    pub code: String,
}

pub async fn create_role(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<RoleBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    let am = db_entities::roles::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        code: Set(body.code),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn list_roles(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    match db_entities::roles::Entity::find()
        .filter(db_entities::roles::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "code": m.code
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn delete_role(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    match db_entities::roles::Entity::delete_by_id(id)
        .filter(db_entities::roles::Column::TenantId.eq(p.tenant_id))
        .exec(state.db.conn())
        .await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

// ---- grants ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantBody {
    /// "user" | "role" | "org_unit"（subject_type_code 收口校验）
    pub subject_type: String,
    pub subject_id: String,
    pub resource_type: String,
    pub resource_id: String,
    pub relation: String,
}

pub async fn create_grant(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<GrantBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    let (Ok(subject), Ok(resource)) = (
        Uuid::parse_str(&body.subject_id),
        Uuid::parse_str(&body.resource_id),
    ) else {
        return error_response(
            util::AppError::Invalid("subjectId/resourceId 非法".into()),
            &new_trace_id(),
        );
    };
    match state
        .authz
        .grant(
            p.tenant_id,
            &body.subject_type,
            subject,
            &body.resource_type,
            resource,
            &body.relation,
            p.user_id,
        )
        .await
    {
        Ok(id) => ok_json(serde_json::json!({ "id": id.to_string() })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn list_grants(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await {
        return resp;
    }
    match db_entities::grants::Entity::find()
        .filter(db_entities::grants::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "subjectType": m.subject_type,
                        "subjectId": m.subject_id.to_string(),
                        "resourceType": m.resource_type,
                        "resourceId": m.resource_id.to_string(), "relation": m.relation,
                        "createdAt": m.created_at.to_string()
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

// ---- perm-tree：只读（维护只经迁移/bootstrap，§4.1 权限码行）----

pub async fn perm_tree(State(state): State<AppState>, Auth(p): Auth) -> Response {
    let _ = p; // 登录即可读（树本身无租户语义；码清单恒定）
    match db_entities::perm_items::Entity::find()
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "code": m.code,
                        "parentId": m.parent_id.map(|v| v.to_string())
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
