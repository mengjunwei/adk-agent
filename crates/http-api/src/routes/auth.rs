//! 认证端点：login/refresh/pairing 无鉴权（失败统一 2003 防探测）；logout/me 需 Bearer。
//! 组织与权限基座（Task 4.4）：login 只凭全局用户名（users 全局化）；me 一次返回
//! MeDto（tenants[].perms 租户作用域、teams[].perms 合并后的团队作用域——前端菜单
//! /路由/按钮显隐唯一数据源，spec §5.3）；配对拆分为 consume → first_active_user →
//! issue_for_user（空系统同 bootstrap：租户 local + local-user 随机口令 + 平台管理员）。
use axum::extract::State;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use uuid::Uuid;

use crate::error_map::{auth_error_response, error_response, new_trace_id};
use crate::state::AppState;

/// 登录（spec §5.3：只凭全局用户名；停用账号与密码错误同一文案）。
pub async fn login(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<wire::dto::LoginRequest>,
) -> axum::response::Response {
    match state.auth.login(&body.username, &body.password).await {
        Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
            access_token: sess.access_token,
            refresh_token: sess.refresh_token,
            token_type: sess.token_type.to_string(),
            expires_in: sess.expires_in,
        }),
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
) -> axum::response::Response {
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
) -> axum::response::Response {
    let _ = p; // 登出按 refresh token 撤销，principal 仅作鉴权闸
    match state.auth.logout(&body.refresh_token).await {
        Ok(()) => crate::envelope::ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// `GET /api/auth/me`（spec §5.3）：user 全局身份 + is_platform_admin + tenants[]
/// （各带租户作用域权限集）+ teams[]（各带合并后的团队作用域权限集）。
pub async fn me(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
) -> axum::response::Response {
    let user = db_entities::users::Entity::find_by_id(p.user_id)
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .one(state.db.conn())
        .await;
    let Some(user) = user.ok().flatten() else {
        return error_response(util::AppError::Unauthenticated, &new_trace_id());
    };
    // 租户成员关系 → tenants[]（角色 + tenant_access 权限集汇总）
    let mut tenants = Vec::new();
    if let Ok(memberships) = db_entities::tenant_members::Entity::find()
        .filter(db_entities::tenant_members::Column::UserId.eq(p.user_id))
        .all(state.db.conn())
        .await
    {
        for m in memberships {
            let tenant = db_entities::tenants::Entity::find_by_id(m.tenant_id)
                .one(state.db.conn())
                .await
                .ok()
                .flatten();
            let perms = state
                .authz
                .tenant_access(p.user_id, m.tenant_id)
                .await
                .ok()
                .flatten()
                .map(|set| set.iter().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            let (role_code, role_name) = role_of(&state, m.role_id).await;
            tenants.push(wire::dto::MeTenant {
                id: m.tenant_id.to_string(),
                name: tenant.map(|t| t.name).unwrap_or_default(),
                role_code,
                role_name,
                perms,
            });
        }
    }
    // 团队可入集 → teams[]（spec §5.3：teams[] 供前端枚举可切换团队——须含经
    // 租户级角色获得准入的团队，不能只看 team_members 显式行；未归档；
    // 合并权限集 = team_access 输出（团队角色 ∪ 租户角色，Task 4.4 收口修正））
    let mut teams = Vec::new();
    let mut seen_teams = std::collections::HashSet::new();
    // 显式团队成员行优先（role_code/role_name 取成员行角色）
    let mut team_sources: Vec<(Uuid, Option<Uuid>)> = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(p.user_id))
        .all(state.db.conn())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.team_id, Some(m.role_id)))
        .collect();
    // 补充：所在租户下的其余未归档团队（经 team_access 判定准入）
    let tenant_ids: Vec<Uuid> = db_entities::tenant_members::Entity::find()
        .filter(db_entities::tenant_members::Column::UserId.eq(p.user_id))
        .select_only()
        .column(db_entities::tenant_members::Column::TenantId)
        .into_tuple()
        .all(state.db.conn())
        .await
        .unwrap_or_default();
    for tenant_id in &tenant_ids {
        let team_ids: Vec<Uuid> = db_entities::teams::Entity::find()
            .select_only()
            .column(db_entities::teams::Column::Id)
            .filter(db_entities::teams::Column::TenantId.eq(*tenant_id))
            .into_tuple()
            .all(state.db.conn())
            .await
            .unwrap_or_default();
        for team_id in team_ids {
            if seen_teams.insert(team_id) {
                team_sources.push((team_id, None));
            }
        }
    }
    for (team_id_, role_id) in &team_sources {
        let Some(team) = db_entities::teams::Entity::find_by_id(*team_id_)
            .one(state.db.conn())
            .await
            .ok()
            .flatten()
        else {
            continue;
        };
        if team.archived_at.is_some() {
            continue; // 归档团队不出现在 me（前端切换器不可选）
        }
        let access = state
            .authz
            .team_access(p.user_id, *team_id_)
            .await
            .ok()
            .flatten();
        let Some(access) = access else {
            continue; // team_access None = 无准入（防探测口径，与 TeamCtx 一致）
        };
        let perms: Vec<String> = access.perms.iter().cloned().collect();
        let (role_code, role_name) = match role_id {
            Some(rid) => role_of(&state, *rid).await,
            // 隐式准入（租户级角色覆盖）的团队：角色展示回退到其租户角色
            None => {
                let tr =
                    db_entities::tenant_members::Entity::find_by_id((team.tenant_id, p.user_id))
                        .one(state.db.conn())
                        .await
                        .ok()
                        .flatten();
                match tr {
                    Some(m) => role_of(&state, m.role_id).await,
                    None => (String::new(), String::new()),
                }
            }
        };
        let tenant_name = db_entities::tenants::Entity::find_by_id(team.tenant_id)
            .one(state.db.conn())
            .await
            .ok()
            .flatten()
            .map(|t| t.name)
            .unwrap_or_default();
        teams.push(wire::dto::MeTeam {
            id: team_id_.to_string(),
            tenant_id: team.tenant_id.to_string(),
            tenant_name,
            name: team.name.clone(),
            role_code,
            role_name,
            perms,
        });
    }
    crate::envelope::ok_json(wire::dto::MeDto {
        user: wire::dto::MeUser {
            id: p.user_id.to_string(),
            username: user.username.unwrap_or_default(),
            display_name: user.display_name,
        },
        is_platform_admin: p.is_platform_admin,
        tenants,
        teams,
    })
}

/// 角色行 code/name 投影（成员行 → 角色；缺行回空——脏数据防御）。
async fn role_of(state: &AppState, role_id: Uuid) -> (String, String) {
    db_entities::roles::Entity::find_by_id(role_id)
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .map(|r| (r.code.clone(), r.name.clone()))
        .unwrap_or_else(|| (String::new(), String::new()))
}

#[derive(serde::Deserialize)]
pub struct PairingLoginBody {
    pub code: String,
}

/// 桌面首次启动取码（无鉴权）：一次性、5 分钟时效。
/// 模式门控（Task 13 ledger ③）：配对登录在服务器模式是越权面——取码无鉴权且
/// 会绑定/创建本机管理员；仅桌面内嵌（embedded，仅 127.0.0.1 监听）放行，服务器
/// 模式落与统一回退一致的 404 信封（不泄露端点）。
pub async fn pairing_code(State(state): State<AppState>) -> axum::response::Response {
    if !state.embedded {
        return crate::fallback_not_found().await;
    }
    match state.auth.pairing_code().await {
        Ok(code) => crate::envelope::ok_json(code),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 配对登录（无鉴权）：消费码 → 绑定首个活跃用户 → 签发令牌对（spec §5.3 /
/// Task 4.5 桌面语义）。系统为空时同 bootstrap：租户 `local` + 用户 `local-user`
/// （随机口令、平台管理员）+ 内置角色与默认团队 + 成员关系。模式门控同 pairing_code。
pub async fn pairing_login(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<PairingLoginBody>,
) -> axum::response::Response {
    if !state.embedded {
        return crate::fallback_not_found().await;
    }
    if let Err(e) = state.auth.consume_pairing_code(&body.code).await {
        return auth_error_response(e);
    }
    let user_id = match state.auth.first_active_user().await {
        Ok(Some(id)) => id,
        Ok(None) => match bootstrap_local_org(&state).await {
            Ok(id) => id,
            Err(e) => return error_response(e, &new_trace_id()),
        },
        Err(e) => return error_response(e, &new_trace_id()),
    };
    match state.auth.issue_for_user(user_id).await {
        Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
            access_token: sess.access_token,
            refresh_token: sess.refresh_token,
            token_type: sess.token_type.to_string(),
            expires_in: sess.expires_in,
        }),
        Err(e) => auth_error_response(e),
    }
}

/// 空系统首启兜底（桌面零配置）：`local` 租户 + `local-user`（随机口令、平台
/// 管理员）+ 内置角色播种与默认团队 + 双级成员关系（TenantTeamService.init_tenant）。
async fn bootstrap_local_org(state: &AppState) -> util::AppResult<Uuid> {
    let password = uuid::Uuid::now_v7().simple().to_string();
    let tenant = state
        .tenant_team
        .init_tenant("local", None)
        .await
        .map_err(|e| util::AppError::Internal(format!("本地组织初始化失败：{e}")))?;
    let user_id = state
        .auth
        .create_account_on(
            state.db.conn(),
            "local-user",
            &password,
            Some("本机用户"),
            true,
        )
        .await?;
    // 双级成员关系：租户管理员 + 默认团队团队管理员
    state
        .tenant_team
        .grant_tenant_admin(tenant.id, user_id, user_id)
        .await
        .map_err(|e| util::AppError::Internal(format!("成员关系回填失败：{e}")))?;
    Ok(user_id)
}

/// OIDC 回调（feature "oidc"；§4.1 认证行）。V1 设计钦定的接口预留：trait 与配置
/// 已就位、无默认实现方——已配置实现方时报内部错误（code 交换链路未落地），
/// 未配置时落参数段 1001"OIDC 未配置"（设计未定义 4701 码，不启用）。
#[cfg(feature = "oidc")]
pub async fn oidc_callback(State(state): State<AppState>) -> axum::response::Response {
    match state.oidc_provider() {
        Some(_) => error_response(
            util::AppError::Internal("OIDC 实现方未完成 code 交换".into()),
            &new_trace_id(),
        ),
        None => error_response(
            util::AppError::Invalid("OIDC 未配置".into()),
            &new_trace_id(),
        ),
    }
}
