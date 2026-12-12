//! 管理面端点（§4.1 管理行）：users/tenants/roles CRUD + perm-tree 只读。V1 由
//! admin-cli 与运维消费，前端页面二期。users 删除为软删（username 迁 deleted_username，
//! 规范 12 三库通吃唯一）。
//!
//! 过渡说明：路由按平台 / 租户 / 团队上下文重组（`/api/platform/...`、
//! `/api/tenants/{id}/...`）之前，这里仍以请求租户为上下文、经 `require_perm` 判定；
//! 写入一律经 `OrgService`（成员关系、内置角色播种、保护规则都在那里）。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::{db_err, require_perm};
use crate::state::{AppState, Auth};

fn org_err(e: util::AppError) -> Response {
    error_response(e, &new_trace_id())
}

// ---- users ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserBody {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// 建号即加入本租户（挂无权限的基础角色 `tenant_member`；进团队由团队管理员另行拉入）。
pub async fn create_user(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<CreateUserBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MEMBER_MANAGE).await {
        return resp;
    }
    let hash = match util_crypto::password::hash_password(&body.password) {
        Ok(h) => h,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let id = Uuid::now_v7();
    let created = db_entities::users::ActiveModel {
        id: Set(id),
        tenant_id: Set(p.tenant_id),
        username: Set(Some(body.username)),
        deleted_username: Set(None),
        password_hash: Set(hash),
        display_name: Set(body.display_name.unwrap_or_default()),
        is_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
    }
    .insert(state.db.conn())
    .await;
    match created {
        Ok(_) => {}
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    }
    match state
        .org
        .add_tenant_member(p.tenant_id, id, authz::perms::TENANT_MEMBER, p.user_id)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({ "id": id.to_string() })),
        Err(e) => org_err(e),
    }
}

pub async fn list_users(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MEMBER_MANAGE).await {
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
/// NULL 免检三库行为一致，同 username 可在删除后重新注册）。先清成员关系（该用户
/// 若是最后一个租户管理员会被拒），再软删。
pub async fn delete_user(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MEMBER_MANAGE).await {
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
    if let Err(e) = state.org.remove_user_everywhere(id).await {
        return org_err(e);
    }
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

/// 建租户（原子：租户行 + 内置角色播种）。平台码门控；不带首个管理员——
/// 管理员由成员端点指派。
pub async fn create_tenant(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<TenantBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::TENANT_MANAGE).await {
        return resp;
    }
    match state.org.init_tenant(&body.name, None).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => org_err(e),
    }
}

pub async fn list_tenants(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::TENANT_MANAGE).await {
        return resp;
    }
    match state.org.list_tenants().await {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(), "name": m.name
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => org_err(e),
    }
}

// ---- roles ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleBody {
    pub code: String,
}

fn role_json(r: &authz::org::RoleRow) -> serde_json::Value {
    serde_json::json!({
        "id": r.id.to_string(),
        "code": r.code,
        "name": r.name,
        "scope": r.scope.code(),
        "builtin": r.builtin,
        "menuPerms": r.menu_perms,
        "resourcePerms": r.resource_perms,
    })
}

/// 自定义角色（租户级、无权限码起步——权限集由角色编辑端点维护，随路由重组上线）。
pub async fn create_role(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<RoleBody>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ROLE_MANAGE).await {
        return resp;
    }
    match state
        .org
        .create_role(
            p.tenant_id,
            &body.code,
            &body.code,
            authz::perms::RoleScope::Tenant,
            &[],
        )
        .await
    {
        Ok(r) => ok_json(role_json(&r)),
        Err(e) => org_err(e),
    }
}

pub async fn list_roles(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ROLE_MANAGE).await {
        return resp;
    }
    match state.org.list_roles(p.tenant_id, None).await {
        Ok(rows) => ok_json(rows.iter().map(role_json).collect::<Vec<_>>()),
        Err(e) => org_err(e),
    }
}

pub async fn delete_role(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ROLE_MANAGE).await {
        return resp;
    }
    match state.org.delete_role(p.tenant_id, id).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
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
                    // kind / scope 取目录定义（目录外的历史码不暴露 scope）
                    let def = authz::perms::def(&m.code);
                    serde_json::json!({
                        "code": m.code,
                        "parentId": m.parent_id.map(|v| v.to_string()),
                        "kind": def.map(|d| d.kind.code()).unwrap_or(m.kind),
                        "scope": def.map(|d| d.scope.as_str()),
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
