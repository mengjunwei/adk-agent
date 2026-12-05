//! 认证端点：login/refresh/pairing 无鉴权（失败统一 2003 防探测）；logout/me 需 Bearer。
use axum::extract::State;
use axum::response::Response;
use sea_orm::EntityTrait;
use util::AppResult;
use uuid::Uuid;

use crate::error_map::{auth_error_response, error_response, new_trace_id};
use crate::state::AppState;

/// 登录体 = wire::dto::LoginRequest{username,password}（phase3 定稿无 tenant 字段）。
pub async fn login(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<wire::dto::LoginRequest>,
) -> Response {
    match resolve_default_tenant(&state).await {
        Ok(tenant) => match state
            .auth
            .login(tenant, &body.username, &body.password)
            .await
        {
            Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
                access_token: sess.access_token,
                refresh_token: sess.refresh_token,
                token_type: sess.token_type.to_string(),
                expires_in: sess.expires_in,
            }),
            Err(e) => auth_error_response(e),
        },
        Err(e) => auth_error_response(e),
    }
}

/// refresh/logout 请求体（wire 契约统一 camelCase 键）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshBody {
    pub refresh_token: String,
}

pub async fn refresh(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<RefreshBody>,
) -> Response {
    match state.auth.refresh(&body.refresh_token).await {
        Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
            access_token: sess.access_token,
            refresh_token: sess.refresh_token,
            token_type: sess.token_type.to_string(),
            expires_in: sess.expires_in,
        }),
        Err(e) => auth_error_response(e),
    }
}

pub async fn logout(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    axum::Json(body): axum::Json<RefreshBody>,
) -> Response {
    let _ = p; // 登出按 refresh token 撤销，principal 仅作鉴权闸
    match state.auth.logout(&body.refresh_token).await {
        Ok(()) => crate::envelope::ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn me(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
) -> Response {
    let username = db_entities::users::Entity::find_by_id(p.user_id)
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_default();
    // Me 响应不新增 wire 类型（phase3 dto 定稿无 MeDto）：最简内联 JSON 结构
    crate::envelope::ok_json(serde_json::json!({
        "userId": p.user_id.to_string(),
        "tenantId": p.tenant_id.to_string(),
        "username": username,
        "isAdmin": p.is_admin,
    }))
}

#[derive(serde::Deserialize)]
pub struct PairingLoginBody {
    pub code: String,
}

/// 桌面首次启动取码（无鉴权）：一次性、5 分钟时效。
pub async fn pairing_code(State(state): State<AppState>) -> Response {
    match state.auth.pairing_code().await {
        Ok(code) => crate::envelope::ok_json(code),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 配对登录（无鉴权）：{code} -> Envelope<TokenPair>（首次自动创建/绑定本机单用户）。
pub async fn pairing_login(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<PairingLoginBody>,
) -> Response {
    match state.auth.pairing_login(&body.code).await {
        Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
            access_token: sess.access_token,
            refresh_token: sess.refresh_token,
            token_type: sess.token_type.to_string(),
            expires_in: sess.expires_in,
        }),
        Err(e) => auth_error_response(e),
    }
}

/// 缺省租户解析：取首个租户（solo 单租户体验；登录体无 tenant 字段——多租户路由由
/// 网关/子域承载，§4.1）。
async fn resolve_default_tenant(state: &AppState) -> AppResult<Uuid> {
    db_entities::tenants::Entity::find()
        .one(state.db.conn())
        .await
        .map_err(db_err)?
        .map(|t| t.id)
        .ok_or(util::AppError::Invalid(
            "系统未初始化（先执行 admin-cli bootstrap）".into(),
        ))
}

/// DbErr → AppError 统一映射（域 crate 同款惯例；db-core 不提供 map_db_err）。
fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}
