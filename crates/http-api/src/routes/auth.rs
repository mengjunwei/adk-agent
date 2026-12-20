//! 认证端点：login/refresh/pairing 无鉴权（失败统一 2003 防探测）；logout/me 需 Bearer。
//! 组织与权限基座（Task 4.4）：login 只凭全局用户名（users 全局化）；me 一次返回
//! MeDto（tenants[].perms 租户作用域、teams[].perms 合并后的团队作用域——前端菜单
//! /路由/按钮显隐唯一数据源，spec §5.3）；配对拆分为 consume → first_active_user →
//! issue_for_user（空系统同 bootstrap：租户 local + local-user 随机口令 + 平台管理员）。
use axum::extract::State;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use crate::error_map::{auth_error_response, error_response, new_trace_id};
use crate::state::AppState;

/// 登录（spec §5.3：只凭全局用户名；停用账号与密码错误同一文案）。
/// 终态门（批③ QA 格②③收口 P1-A/P2-B）：凭据核验**之后**判定所属租户存活——
/// 非平台管理员且无存活租户（status=1 且未软删）→ 显式拒绝 4707。判定放在凭据
/// 核验成功之后（未通过凭据一律 2003，租户终态不前泄——防探测顺序不可倒置）。
pub async fn login(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<wire::dto::LoginRequest>,
) -> axum::response::Response {
    let sess = match state.auth.login(&body.username, &body.password).await {
        Ok(s) => s,
        Err(e) => return auth_error_response(e),
    };
    let user = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq(&body.username))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .one(state.db.conn())
        .await;
    let Some(user) = user.ok().flatten() else {
        return error_response(util::AppError::Unauthenticated, &new_trace_id());
    };
    if !user.is_platform_admin {
        match state.tenant_team.has_alive_tenancy(user.id).await {
            Ok(true) => {}
            Ok(false) => {
                return error_response(
                    util::AppError::Org(
                        util::error::ErrorCode::TENANT_INACTIVE,
                        "所属租户已停用或已删除，无法登录".into(),
                    ),
                    &new_trace_id(),
                );
            }
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    crate::envelope::ok_json(wire::dto::TokenPair {
        access_token: sess.access_token,
        refresh_token: sess.refresh_token,
        token_type: sess.token_type.to_string(),
        expires_in: sess.expires_in,
    })
}

/// refresh/logout 请求体（wire 契约统一 camelCase 键）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshBody {
    pub refresh_token: String,
}

/// refresh（轮换换新对）。终态门（PM 裁定并入，批③格②③续）：与 login 同语义——
/// refresh token 轮换核验**之后**判定（凭据前不判定，租户终态不前泄）；非平台
/// 管理员且无存活租户（status=1 且未软删）→ 显式拒绝 4707。身份经新签 access
/// token 回查 principal（user_id + is_platform_admin 一次取齐；verify_access 自带
/// 软删/停用即时失效，与本门语义同源）。
pub async fn refresh(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<RefreshBody>,
) -> axum::response::Response {
    let sess = match state.auth.refresh(&body.refresh_token).await {
        Ok(s) => s,
        Err(e) => return auth_error_response(e),
    };
    let principal = match state.auth.verify_access(&sess.access_token).await {
        Ok(p) => p,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !principal.is_platform_admin {
        match state.tenant_team.has_alive_tenancy(principal.user_id).await {
            Ok(true) => {}
            Ok(false) => {
                return error_response(
                    util::AppError::Org(
                        util::error::ErrorCode::TENANT_INACTIVE,
                        "所属租户已停用或已删除，无法登录".into(),
                    ),
                    &new_trace_id(),
                );
            }
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    crate::envelope::ok_json(wire::dto::TokenPair {
        access_token: sess.access_token,
        refresh_token: sess.refresh_token,
        token_type: sess.token_type.to_string(),
        expires_in: sess.expires_in,
    })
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
    // QA-DEF-P3-RBAC 派生模型：租户 = 用户所在团队（team_members join teams）
    // 的租户集合（tenant_members 表退役——成员归属一律落团队）。tenant_access
    // 已切派生解析，权限集口径不变。
    let memberships: Vec<(Uuid, Option<Uuid>)> = {
        let rows = db_entities::team_members::Entity::find()
            .filter(db_entities::team_members::Column::UserId.eq(p.user_id))
            .all(state.db.conn())
            .await
            .unwrap_or_default();
        let team_tenant: std::collections::HashMap<Uuid, Uuid> = db_entities::teams::Entity::find()
            .all(state.db.conn())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|t| (t.id, t.tenant_id))
            .collect();
        let mut out: Vec<(Uuid, Option<Uuid>)> = Vec::new();
        let mut seen: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
        for m in rows {
            if let Some(t) = team_tenant.get(&m.team_id)
                && seen.insert(*t)
            {
                out.push((*t, Some(m.role_id)));
            }
        }
        out
    };
    let mut tenants = Vec::new();
    for (tenant_id, role_id) in &memberships {
        let tenant = db_entities::tenants::Entity::find_by_id(*tenant_id)
            .one(state.db.conn())
            .await
            .ok()
            .flatten();
        // 终态门（批③ QA 格②③ P1-A/P2-B）：停用/软删租户不出现在 me——me 是前端
        // 切租器/菜单唯一数据源，停用租户全上下文回显即 QA 格②缺陷形态。
        let Some(tenant) = tenant.filter(authz::tenant_is_alive) else {
            continue;
        };
        let perms = state
            .authz
            .tenant_access(p.user_id, *tenant_id)
            .await
            .ok()
            .flatten()
            .map(|set| set.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let (role_code, role_name) = match role_id {
            Some(rid) => role_of(&state, *rid).await,
            None => (String::new(), String::new()),
        };
        tenants.push(wire::dto::MeTenant {
            id: tenant_id.to_string(),
            name: tenant.name,
            role_code,
            role_name,
            perms,
        });
    }
    // 团队可入集 → teams[]（QA-DEF-P2-13 派生模型：teams = 用户所在团队的
    // 未归档集合——「经租户级角色获得准入」的补充臂随 tenant_members 退役一并
    // 废除：成员归属一律落团队，team_members 显式行即全集；合并权限集 =
    // team_access 输出）
    let mut teams = Vec::new();
    let team_sources: Vec<(Uuid, Option<Uuid>)> = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(p.user_id))
        .all(state.db.conn())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.team_id, Some(m.role_id)))
        .collect();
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
        // 终态门（批③ QA 格②③ P1-A/P2-B）：所属租户停用/软删 → 团队一并隐去
        // （成员归属经团队派生，租户终态必须拦在团队投影之前）
        let tenant_row = db_entities::tenants::Entity::find_by_id(team.tenant_id)
            .one(state.db.conn())
            .await
            .ok()
            .flatten();
        let Some(tenant_row) = tenant_row.filter(authz::tenant_is_alive) else {
            continue;
        };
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
            None => (String::new(), String::new()),
        };
        teams.push(wire::dto::MeTeam {
            id: team_id_.to_string(),
            tenant_id: team.tenant_id.to_string(),
            tenant_name: tenant_row.name,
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

/// 空系统首启兜底（桌面零配置）：`local-user`（随机口令、平台管理员）→ `local`
/// 租户。QA-DEF-P3-RBAC 派生模型：init_tenant 带 admin=(user,user)——created_by
/// 锚（租户管理员码）+ 默认团队 + team_admin 成员行一次落位（锚缺位则本机
/// 管理员的租户作用域码恒空集——桌面管理面全瘫）。
async fn bootstrap_local_org(state: &AppState) -> util::AppResult<Uuid> {
    let password = uuid::Uuid::now_v7().simple().to_string();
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
    let _tenant = state
        .tenant_team
        .init_tenant("local", Some((user_id, user_id)))
        .await
        .map_err(|e| util::AppError::Internal(format!("本地组织初始化失败：{e}")))?;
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
