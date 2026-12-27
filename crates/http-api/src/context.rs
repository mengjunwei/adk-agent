//! 平台 / 租户 / 团队 / 会话上下文提取器（组织与权限基座 Task 4.3，spec §5.1）。
//!
//! 请求的租户 / 团队上下文一律从路径参数取（不信任请求体）；持码与否由处理器经
//! `ctx.require(code)` 判定。失败语义：
//! - `PlatformAdmin`：非平台管理员 → 403；
//! - `TenantCtx`：租户不存在或用户不是该租户成员 → 404（防探测合并）；
//! - `TeamCtx`：团队不存在、已归档或用户不在其中（非成员且租户级角色未授予
//!   任何团队级码）→ 404；
//! - `SessionCtx`：会话不存在 → 404；读/写/共享按 `can_read/can_write/can_share`
//!   布尔判定（属主 / admin / editor / viewer / 授权关系矩阵）。
//!
//! 审计作用域单元格（§6.5）：提取器把解析出的租户写入请求扩展，审计中间件在
//! 处理器返回后读取——平台级操作记 `Uuid::nil()`。
use std::collections::HashSet;
use std::sync::Arc;

use sea_orm::ColumnTrait;
use sea_orm::EntityTrait;
use sea_orm::QueryFilter;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::response::Response;
use uuid::Uuid;

use crate::state::AppState;

/// 按参数名提取路径参数。axum 0.8 的参数集存放于 extensions 的 `UrlParams`
/// （`RawPathParams` 自身不在 extensions，须走其官方提取器读取）——本助手经
/// 官方提取器按名匹配；参数缺失或非 UUID 时回 `nil`（与原 unwrap_or(nil)
/// 防御语义一致，后续 team/tenant_access 对 nil 必然 None → 404 防探测）。
async fn path_param(parts: &mut Parts, state: &AppState, name: &str) -> Uuid {
    let params = match axum::extract::RawPathParams::from_request_parts(parts, state).await {
        Ok(params) => params,
        Err(_) => return Uuid::nil(),
    };
    params
        .iter()
        .find(|(key, _)| **key == *name)
        .and_then(|(_, value)| value.parse::<Uuid>().ok())
        .unwrap_or(Uuid::nil())
}

/// 平台管理员守卫（spec §5.1）：断言 `is_platform_admin`，不足 403。
pub struct PlatformAdmin(pub auth::authn::AuthPrincipal);

impl FromRequestParts<AppState> for PlatformAdmin {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = crate::state::Auth::from_request_parts(parts, _state).await?;
        if !auth.0.is_platform_admin {
            return Err(crate::error_map::error_response(
                util::AppError::Forbidden,
                &crate::error_map::new_trace_id(),
            ));
        }
        Ok(Self(auth.0))
    }
}

/// 租户上下文（spec §5.1）：路径 `tenant_id` + 该用户在此租户的有效权限集。
/// 租户不存在或用户不是成员 → 404（平台管理员无隐式租户访问——显式成员关系
/// 才给权限，platform_admin_has_no_implicit_team_access 语义）。
pub struct TenantCtx {
    pub principal: auth::authn::AuthPrincipal,
    pub tenant_id: Uuid,
    pub perms: Arc<HashSet<String>>,
}

impl TenantCtx {
    /// 持码断言（不足 403；码集合判定——平台/租户/团队合并集由 GrantsBook 决定）。
    pub fn require(&self, code: &str) -> Result<(), Response> {
        if self.perms.contains(code) {
            Ok(())
        } else {
            Err(crate::error_map::error_response(
                util::AppError::Forbidden,
                &crate::error_map::new_trace_id(),
            ))
        }
    }
}

impl FromRequestParts<AppState> for TenantCtx {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = crate::state::Auth::from_request_parts(parts, state).await?;
        // 路径参数按名提取（Path<HashMap>）：多参数路由下单值 Path<Uuid> 反序列化
        // 会失败（serde 对多段参数产出 map），unwrap_or(nil) 曾把失败吞成 nil 租户
        // ——param-404 簇根因，本处改为按名取值（Task 4.4 收口修复）
        let tenant_id = path_param(parts, state, "tenant_id").await;
        let perms = state
            .authz
            .tenant_access(auth.0.user_id, tenant_id)
            .await
            .map_err(|e| crate::error_map::error_response(e, &crate::error_map::new_trace_id()))?
            .ok_or_else(|| {
                // 租户不存在或非成员：同 404（防探测合并）
                crate::error_map::error_response(
                    util::AppError::NotFound,
                    &crate::error_map::new_trace_id(),
                )
            })?;
        // 审计作用域登记（中间件返回后读取）
        if let Some(cell) = parts
            .extensions
            .get::<crate::middleware::audit_mw::AuditScopeCell>()
        {
            cell.set_tenant(tenant_id);
        }
        Ok(Self {
            principal: auth.0,
            tenant_id,
            perms,
        })
    }
}

/// 团队上下文（spec §5.1）：路径 `team_id` + 租户归属（团队反查，不信任请求体）
/// + 合并后的团队作用域权限集（团队角色码 ∪ 租户角色码）。
pub struct TeamCtx {
    pub principal: auth::authn::AuthPrincipal,
    pub team_id: Uuid,
    pub tenant_id: Uuid,
    pub perms: Arc<HashSet<String>>,
}

impl TeamCtx {
    pub fn require(&self, code: &str) -> Result<(), Response> {
        if self.perms.contains(code) {
            Ok(())
        } else {
            Err(crate::error_map::error_response(
                util::AppError::Forbidden,
                &crate::error_map::new_trace_id(),
            ))
        }
    }
}

impl FromRequestParts<AppState> for TeamCtx {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = crate::state::Auth::from_request_parts(parts, state).await?;
        // 同 TenantCtx：按名提取路径参数（多参数路由下单值 Path 反序列化会失败）
        let team_id = path_param(parts, state, "team_id").await;
        let access = state
            .authz
            .team_access(auth.0.user_id, team_id)
            .await
            .map_err(|e| crate::error_map::error_response(e, &crate::error_map::new_trace_id()))?
            .ok_or_else(|| {
                // 团队不存在 / 已归档 / 用户不在其中：同 404
                crate::error_map::error_response(
                    util::AppError::NotFound,
                    &crate::error_map::new_trace_id(),
                )
            })?;
        if let Some(cell) = parts
            .extensions
            .get::<crate::middleware::audit_mw::AuditScopeCell>()
        {
            // 团队上下文随租户一并登记（E 件归属标注 ②：审计行 teamId 源头——
            // 团队域路由写行携带归属；租户级路由 set_tenant 单参形态 team=None）
            cell.set_scope(access.tenant_id, Some(team_id));
        }
        Ok(Self {
            principal: auth.0,
            team_id,
            tenant_id: access.tenant_id,
            perms: access.perms,
        })
    }
}

/// 观察者相对会话的关系（§4 矩阵判定面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionRelation {
    Owner,
    Admin,
    Editor,
    Viewer,
    None,
}

/// 会话上下文：一次读会话行 → 团队权限集 → 属主 / 授权关系（spec §5.1）。
pub struct SessionCtx {
    pub row: db_entities::sessions::Model,
    pub principal: auth::authn::AuthPrincipal,
    pub tenant_id: Uuid,
    pub perms: Arc<HashSet<String>>,
    pub relation: SessionRelation,
}

impl SessionCtx {
    /// 读 = 属主 / 租户管理员（admin）/ 持 `session:manage_any` / editor / viewer。
    pub fn can_read(&self) -> bool {
        matches!(
            self.relation,
            SessionRelation::Owner
                | SessionRelation::Admin
                | SessionRelation::Editor
                | SessionRelation::Viewer
        ) || self.perms.contains(auth::authz::perms::SESSION_MANAGE_ANY)
    }

    /// 写 = 属主 / 租户管理员（admin）/ editor；另持 `session:manage_any` 的
    /// 租户级管理员可写（§4 矩阵：manage_any 覆盖读写）。
    pub fn can_write(&self) -> bool {
        matches!(
            self.relation,
            SessionRelation::Owner | SessionRelation::Admin | SessionRelation::Editor
        ) || self.perms.contains(auth::authz::perms::SESSION_MANAGE_ANY)
    }

    /// 共享 / 改可见性（§4.2：属主 ∨ `session:manage_any`——editor/viewer 授权
    /// 不含；持 `session:manage_any` 的非属主经码集兜底放行，防授权行覆盖
    /// relation 后误拒）。
    pub fn can_share(&self) -> bool {
        matches!(
            self.relation,
            SessionRelation::Owner | SessionRelation::Admin
        ) || self.perms.contains(auth::authz::perms::SESSION_MANAGE_ANY)
    }

    /// 删除（§4.2 删除/共享/改可见性同一放行集 = 属主 ∨ `session:manage_any`）。
    pub fn can_delete(&self) -> bool {
        self.can_share()
    }

    /// 删除守卫（不足 403）。
    pub fn require_delete(&self) -> Result<(), Response> {
        if self.can_delete() {
            Ok(())
        } else {
            Err(crate::error_map::error_response(
                util::AppError::Forbidden,
                &crate::error_map::new_trace_id(),
            ))
        }
    }

    /// 关系守卫（不足 403 / 404 按调用方语义——这里统一 403，不存在走 404 前置）。
    pub fn require_write(&self) -> Result<(), Response> {
        if self.can_write() {
            Ok(())
        } else {
            Err(crate::error_map::error_response(
                util::AppError::Forbidden,
                &crate::error_map::new_trace_id(),
            ))
        }
    }

    pub fn require_read(&self) -> Result<(), Response> {
        if self.can_read() {
            Ok(())
        } else {
            Err(crate::error_map::error_response(
                util::AppError::Forbidden,
                &crate::error_map::new_trace_id(),
            ))
        }
    }
}

/// 一次读会话行 → 团队权限集 → 属主 / 授权关系（spec §5.1 会话路由统一入口）。
/// 会话不存在 → 404（防探测合并——不区分归属；删除即行级消失，硬删裁定后无归档态）。
pub async fn load_session_ctx(
    state: &AppState,
    principal: &auth::authn::AuthPrincipal,
    session_id: Uuid,
) -> util::AppResult<SessionCtx> {
    let row = db_entities::sessions::Entity::find_by_id(session_id)
        .one(state.db.conn())
        .await
        .map_err(crate::routes::db_err)?
        .ok_or(util::AppError::NotFound)?;
    // 终态门（批③ QA 格②③ P1-A/P2-B）：所属租户停用 → 会话整体不可达
    // （owner 与授权 viewer/editor 一律不再放行；授权簿 tenant_alive 单一事实源，
    // 不存在/终态同 404 防探测——与归档团队同口径。已删租户行级消失，不经本分支）。
    // 本漏斗覆盖 sessions/run/goals/sharing/subagents 全部会话域端点。
    if !state.authz.tenant_alive(row.tenant_id).await? {
        return Err(util::AppError::NotFound);
    }
    let tenant_id = row.tenant_id;
    let team_id = row.team_id;
    // 审计作用域直写（返工对照 audit_mw 发现 #9）：run/steer/cancel/approve 族
    // 与 sessions/goals/sharing/subagents 全部会话域端点经本漏斗解析上下文（不走
    // FromRequestParts 提取器）——漏斗级写入使 run/approve 面审计行不再因单元格
    // 无人写入落 Validation 1001 缺行；请求作用域外（测试直调）no-op。
    crate::middleware::audit_mw::set_audit_scope(tenant_id, Some(team_id));
    let perms = state
        .authz
        .team_access(principal.user_id, team_id)
        .await?
        .map(|a| a.perms)
        .unwrap_or_else(|| Arc::new(HashSet::new()));
    let relation = if row.owner_user_id == principal.user_id {
        SessionRelation::Owner
    } else {
        // 授权关系：editor 优先（user_relation 已实现 editor > viewer）
        match state
            .authz
            .user_relation(tenant_id, principal.user_id, "session", session_id)
            .await?
            .as_deref()
        {
            Some("editor") => SessionRelation::Editor,
            Some("viewer") => SessionRelation::Viewer,
            _ => {
                if perms.contains(auth::authz::perms::SESSION_MANAGE_ANY) {
                    SessionRelation::Admin
                } else {
                    SessionRelation::None
                }
            }
        }
    };
    Ok(SessionCtx {
        row,
        principal: principal.clone(),
        tenant_id,
        perms,
        relation,
    })
}

/// 团队域资源门（§4.1 矩阵）：查资源行拿属主与可见性后判定——
/// - Read/Use：公开（团队可见）资源持对应码即可；私有（visibility=2）资源
///   仅属主 / editor / 持 `*:manage`；
/// - Update/Delete/Share：属主 / editor / 持 `*:manage`。
///
/// 资源不存在 → 404；无权 → 403（由调用方 error_response 包装——本函数返回
/// AppError，路由层统一映射）。
pub async fn can_use_resource(
    state: &AppState,
    ctx: &TeamCtx,
    r#type: ResourceType,
    action: ResourceAction,
    id: Uuid,
) -> util::AppResult<()> {
    let (read_code, use_code, manage_code) = r#type.codes();
    let (owner, visibility, team_id) = load_resource_owner_visibility(state, r#type, id).await?;
    // 资源必须属于路径团队（§4.1「在团队 T 内」）：跨团队寻址按不存在处理（防探测）
    if team_id != ctx.team_id {
        return Err(util::AppError::NotFound);
    }
    let is_owner = owner == Some(ctx.principal.user_id);
    let relation = state
        .authz
        .user_relation(ctx.tenant_id, ctx.principal.user_id, type_tag(r#type), id)
        .await?;
    let editor_held = relation.as_deref() == Some("editor");
    let manage_held = ctx.perms.contains(manage_code);
    match action {
        ResourceAction::Read | ResourceAction::Use => {
            let code = if action == ResourceAction::Use {
                use_code
            } else {
                read_code
            };
            // 私有资源：属主 / editor / manage 例外在码判定之前
            if visibility == 2 && !(is_owner || editor_held || manage_held) {
                return Err(util::AppError::NotFound); // 私有资源对无权者按不存在处理（防探测）
            }
            if ctx.perms.contains(code) || manage_held || editor_held || is_owner {
                return Ok(());
            }
            Err(util::AppError::Forbidden)
        }
        // 修改（§4.1）= `*:manage` ∨ 属主 ∨ editor 授权
        ResourceAction::Update => {
            if manage_held || editor_held || is_owner {
                return Ok(());
            }
            Err(util::AppError::Forbidden)
        }
        // 删除 / 共享 / 改可见性（§4.1）= `*:manage` ∨ 属主——editor 授权不含
        ResourceAction::Delete | ResourceAction::Share => {
            if manage_held || is_owner {
                return Ok(());
            }
            Err(util::AppError::Forbidden)
        }
    }
}

/// 列表行可见性过滤（§4.1「查看」行级面）：调用方已门控 `*:read`，本函数只判
/// 行可见性——团队可见行放行；私有行属主 / 有授权 / `*:manage` 放行。授权关系
/// 仅在私有且非属主非 manage 时才查（省一次 grants 读）。
pub async fn can_list_resource_row(
    state: &AppState,
    ctx: &TeamCtx,
    r#type: ResourceType,
    id: Uuid,
    owner_user_id: Uuid,
    visibility: i16,
) -> util::AppResult<bool> {
    if visibility == db_entities::sessions::VISIBILITY_TEAM
        || owner_user_id == ctx.principal.user_id
        || ctx.perms.contains(r#type.codes().2)
    {
        return Ok(true);
    }
    let granted = state
        .authz
        .user_relation(ctx.tenant_id, ctx.principal.user_id, type_tag(r#type), id)
        .await?;
    Ok(granted.is_some())
}

/// 资源行属主、可见性与归属团队（三资源表同构投影）。
async fn load_resource_owner_visibility(
    state: &AppState,
    r#type: ResourceType,
    id: Uuid,
) -> util::AppResult<(Option<Uuid>, i16, Uuid)> {
    let row = match r#type {
        ResourceType::Provider => db_entities::llm_providers::Entity::find_by_id(id)
            .one(state.db.conn())
            .await
            .map_err(crate::routes::db_err)?
            .map(|m| (Some(m.owner_user_id), m.visibility, m.team_id)),
        ResourceType::Skill => db_entities::skills::Entity::find_by_id(id)
            .one(state.db.conn())
            .await
            .map_err(crate::routes::db_err)?
            .map(|m| (Some(m.owner_user_id), m.visibility, m.team_id)),
        ResourceType::McpServer => db_entities::mcp_servers::Entity::find_by_id(id)
            .one(state.db.conn())
            .await
            .map_err(crate::routes::db_err)?
            .map(|m| (Some(m.owner_user_id), m.visibility, m.team_id)),
    };
    row.ok_or(util::AppError::NotFound)
}

/// 团队域资源类别（§4.1 矩阵的码三元组：(read, use, manage)）。
#[derive(Debug, Clone, Copy)]
pub enum ResourceType {
    Provider,
    Skill,
    McpServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceAction {
    Read,
    Use,
    Update,
    Delete,
    Share,
}

impl ResourceType {
    fn codes(self) -> (&'static str, &'static str, &'static str) {
        match self {
            ResourceType::Provider => (
                auth::authz::perms::PROVIDER_READ,
                auth::authz::perms::PROVIDER_USE,
                auth::authz::perms::PROVIDER_MANAGE,
            ),
            ResourceType::Skill => (
                auth::authz::perms::SKILL_READ,
                auth::authz::perms::SKILL_USE,
                auth::authz::perms::SKILL_MANAGE,
            ),
            ResourceType::McpServer => (
                auth::authz::perms::MCP_READ,
                auth::authz::perms::MCP_USE,
                auth::authz::perms::MCP_MANAGE,
            ),
        }
    }
}

pub fn type_tag(t: ResourceType) -> &'static str {
    match t {
        ResourceType::Provider => "provider",
        ResourceType::Skill => "skill",
        ResourceType::McpServer => "mcp_server",
    }
}

/// QA-DEF-P3-GLOBALVIEW：用户团队集解析（聚合列表端点共享）——
/// 返回 (成员团队集, 持 `manage_code` 的团队集)。团队数个位数级，逐团队
/// team_access 判定成本可接受（与单团队路由同源解析）。成员团队集经终态门
/// （[`alive_member_teams`]，QA 补漏 D-1）——死租户团队不产生聚合可见臂。
pub async fn member_and_manage_teams(
    state: &AppState,
    user: Uuid,
    manage_code: &str,
) -> util::AppResult<(Vec<Uuid>, Vec<Uuid>)> {
    let member_teams = alive_member_teams(state, user).await?;
    let mut manage_teams = Vec::new();
    for team in &member_teams {
        if let Ok(Some(access)) = state.authz.team_access(user, *team).await
            && access.perms.contains(manage_code)
        {
            manage_teams.push(*team);
        }
    }
    Ok((member_teams, manage_teams))
}

/// 终态门（QA 补漏 D-1）：用户团队成员行 → 仅父租户存活（[`auth::authz::tenant_is_alive`]
/// 单一事实源）的团队集。GLOBALVIEW 聚合列表（projects/providers/
/// mcp_servers/skills/sessions）共用本门——死租户（status=0 停用；已删租户行级
/// 消失，团队随清）团队不产生聚合可见臂（行消失 = 列表面防探测口径，无新码）。
/// 团队→租户两跳查询，团队数个位数级成本可忽略。
pub async fn alive_member_teams(state: &AppState, user: Uuid) -> util::AppResult<Vec<Uuid>> {
    let memberships = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(user))
        .all(state.db.conn())
        .await
        .map_err(|e| util::AppError::Database(e.to_string()))?;
    let team_ids: Vec<Uuid> = memberships.iter().map(|m| m.team_id).collect();
    if team_ids.is_empty() {
        return Ok(Vec::new());
    }
    let teams = db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::Id.is_in(team_ids))
        .all(state.db.conn())
        .await
        .map_err(|e| util::AppError::Database(e.to_string()))?;
    let tenant_ids: Vec<Uuid> = teams.iter().map(|t| t.tenant_id).collect();
    let tenants = db_entities::tenants::Entity::find()
        .filter(db_entities::tenants::Column::Id.is_in(tenant_ids))
        .all(state.db.conn())
        .await
        .map_err(|e| util::AppError::Database(e.to_string()))?;
    let alive: Vec<Uuid> = tenants
        .into_iter()
        .filter(auth::authz::tenant_is_alive)
        .map(|t| t.id)
        .collect();
    Ok(teams
        .into_iter()
        .filter(|t| alive.contains(&t.tenant_id))
        .map(|t| t.id)
        .collect())
}
