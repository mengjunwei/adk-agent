//! 平台管理域端点（spec §5.2 平台段）：`/api/platform/tenants`、
//! `/api/platform/users`——全部 `PlatformAdmin` 门控。建租户原子带首个租户管理员
//! （adminUsername 已存在则直接加入，否则建号）；PATCH/DELETE 用户走
//! `AccountPatch` 语义（最后平台管理员保护 4704；DELETE 为软删 + 清全部成员关系）。
use axum::extract::{Path, State};
use axum::response::Response;
use uuid::Uuid;

use crate::context::PlatformAdmin;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::AppState;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

fn org_err(e: util::AppError) -> Response {
    error_response(e, &new_trace_id())
}

fn account_json(
    m: &db_entities::users::Model,
    tenants: &[wire::dto::AccountTenantRef],
) -> serde_json::Value {
    serde_json::json!({
        "id": m.id.to_string(),
        "username": m.username,
        "displayName": m.display_name,
        "isPlatformAdmin": m.is_platform_admin,
        "disabled": m.disabled_at.is_some(),
        "createdAt": m.created_at.to_rfc3339(),
        "tenants": tenants,
    })
}

/// 账号行内租户归属摘要（E 件归属标注 ⑤）：团队成员行并集派生租户 ∪ 创建者锚
/// 租户（QA-DEF-P3-RBAC 派生模型两条入臂），distinct 按 id（双臂命中同租户取
/// 首次）。批量四查（成员行/团队/租户/锚定租户），账号数个位到十位级成本可
/// 忽略。展示面字段：不过滤租户终态（软删/停用租户的归属仍是事实——平台管理
/// 员处置账号时的归属全貌）。
async fn account_tenant_index(
    state: &AppState,
    users: &[db_entities::users::Model],
) -> std::collections::HashMap<Uuid, Vec<wire::dto::AccountTenantRef>> {
    let mut index: std::collections::HashMap<Uuid, Vec<wire::dto::AccountTenantRef>> =
        std::collections::HashMap::new();
    if users.is_empty() {
        return index;
    }
    let ids: Vec<Uuid> = users.iter().map(|u| u.id).collect();
    let conn = state.db.conn();
    let mut push_unique = |user: Uuid, id: Uuid, name: &str| {
        let entry = index.entry(user).or_default();
        if !entry.iter().any(|t| t.id == id.to_string()) {
            entry.push(wire::dto::AccountTenantRef {
                id: id.to_string(),
                name: name.to_string(),
            });
        }
    };
    // 臂①：团队成员行 → 团队 → 租户
    let memberships = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.is_in(ids.clone()))
        .all(conn)
        .await
        .unwrap_or_default();
    let team_ids: Vec<Uuid> = memberships.iter().map(|m| m.team_id).collect();
    if !team_ids.is_empty() {
        let teams = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::Id.is_in(team_ids))
            .all(conn)
            .await
            .unwrap_or_default();
        let tenant_ids: Vec<Uuid> = teams.iter().map(|t| t.tenant_id).collect();
        let tenants: std::collections::HashMap<Uuid, String> = db_entities::tenants::Entity::find()
            .filter(db_entities::tenants::Column::Id.is_in(tenant_ids))
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|t| (t.id, t.name))
            .collect();
        for m in memberships {
            if let Some(team) = teams.iter().find(|t| t.id == m.team_id)
                && let Some(name) = tenants.get(&team.tenant_id)
            {
                push_unique(m.user_id, team.tenant_id, name);
            }
        }
    }
    // 臂②：创建者锚（created_by 恒租户管理员——派生模型自举特例）
    for t in db_entities::tenants::Entity::find()
        .filter(db_entities::tenants::Column::CreatedBy.is_in(ids))
        .all(conn)
        .await
        .unwrap_or_default()
    {
        let Some(creator) = t.created_by else {
            continue;
        };
        push_unique(creator, t.id, &t.name);
    }
    index
}

// ---- 租户 ----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTenantBody {
    pub name: String,
    #[serde(default)]
    pub admin_username: Option<String>,
    #[serde(default)]
    pub admin_password: Option<String>,
    #[serde(default)]
    pub admin_display_name: Option<String>,
}

pub async fn list_tenants(
    State(state): State<AppState>,
    PlatformAdmin(_p): PlatformAdmin,
) -> Response {
    match state.tenant_team.list_tenants().await {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id.to_string(),
                        "name": m.name,
                        "createdAt": m.created_at.to_rfc3339(),
                        "status": m.status,
                        "archivedAt": m.archived_at.map(|t| t.to_rfc3339()),
                    })
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => org_err(e),
    }
}

/// 建租户（spec §5.2）：同一事务内建租户、默认团队、内置角色、首个租户管理员。
/// `adminUsername` 已存在则直接加入（无需口令），否则创建账号（`adminPassword`
/// 必填）。省略 admin 时建"裸"租户（管理员后续经成员端点指派）。
pub async fn create_tenant(
    State(state): State<AppState>,
    PlatformAdmin(p): PlatformAdmin,
    axum::Json(body): axum::Json<CreateTenantBody>,
) -> Response {
    let org = &state.tenant_team;
    // 租户名全局唯一（QA 补漏 D-2：同名两次创建均成功实锤；4708 组织域段，与
    // 改名 dup 校验同码同文案）。判重在管理员建号**之前**——拒绝路径零副作用。
    // trim 对齐 validate_name 存储口径（init_tenant 内 trim 后落库）。唯一化同时
    // 封死「新建第二台 default 抢 BUILTIN_TENANT_NAME 保护锚」绕过面。
    let candidate = body.name.trim();
    let dup = state
        .tenant_team
        .list_tenants()
        .await
        .unwrap_or_default()
        .into_iter()
        .any(|t| t.name == candidate);
    if dup {
        return org_err(util::AppError::Org(
            util::error::ErrorCode::TENANT_NAME_TAKEN,
            format!("租户名 \"{candidate}\" 已被其他租户占用"),
        ));
    }
    // 带首个管理员：账号已存在 → 直接加入；不存在 → 建号（口令必填）
    let admin = match &body.admin_username {
        Some(username) => {
            let existing = state.auth.find_active_by_username(username).await;
            match existing {
                Ok(Some(user_id)) => Some((user_id, p.user_id)),
                Ok(None) => {
                    let Some(password) = body.admin_password.as_deref() else {
                        return org_err(util::AppError::Invalid(
                            "新管理员账号必须携带 adminPassword".into(),
                        ));
                    };
                    if password.len() < 8 {
                        return org_err(util::AppError::Invalid("口令至少 8 位".into()));
                    }
                    match state
                        .auth
                        .create_account_on(
                            state.db.conn(),
                            username,
                            password,
                            body.admin_display_name.as_deref(),
                            false,
                        )
                        .await
                    {
                        Ok(user_id) => Some((user_id, p.user_id)),
                        Err(e) => return org_err(e),
                    }
                }
                Err(e) => return org_err(e),
            }
        }
        // W-NEW-10（QA 多租户矩阵实锤）：未指定 adminUsername 时**操作人自举为
        // 创建者**（None=空租户占位曾致 UI 创建的租户无人有权——创建者自己
        // 3002、默认团队缺失，多租户链路全断）。owner 定案「创建者恒管理员」。
        None => Some((p.user_id, p.user_id)),
    };
    // init_tenant_on 在调用方事务内执行（建租户 + 建号已各自落库——同事务语义由
    // TenantTeamService 内部保存点保证，见其 doc）
    match org.init_tenant(&body.name, admin).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string(), "name": m.name })),
        Err(e) => org_err(e),
    }
}

// ---- 账号（users 全局语义）----

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserBody {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

pub async fn list_users(
    State(state): State<AppState>,
    PlatformAdmin(_p): PlatformAdmin,
    axum::extract::Query(q): axum::extract::Query<UserQuery>,
) -> Response {
    match state
        .auth
        .list_accounts(q.q.as_deref(), q.limit.unwrap_or(100))
        .await
    {
        Ok(rows) => {
            let tenants = account_tenant_index(&state, &rows).await;
            ok_json(
                rows.iter()
                    .map(|m| {
                        let ts = tenants.get(&m.id).cloned().unwrap_or_default();
                        account_json(m, &ts)
                    })
                    .collect::<Vec<_>>(),
            )
        }
        Err(e) => org_err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

pub async fn create_user(
    State(state): State<AppState>,
    PlatformAdmin(_p): PlatformAdmin,
    axum::Json(body): axum::Json<CreateUserBody>,
) -> Response {
    if body.password.len() < 8 {
        return org_err(util::AppError::Invalid("口令至少 8 位".into()));
    }
    match state
        .auth
        .create_account_on(
            state.db.conn(),
            &body.username,
            &body.password,
            body.display_name.as_deref(),
            false,
        )
        .await
    {
        Ok(id) => {
            // W-NEW-12（PM 派单，CLI user_add 语义对齐）：账号页建号一步化入首
            // 租户默认团队——建号即归属，消灭「无归属→候选源搜不到→永久无归属」
            // 死锁链。首租户缺席（首启前）静默跳过；归属失败不回滚建号（账号
            // 主体已成立，补挂团队为幂等后续操作）。
            let tenants = state.tenant_team.list_tenants().await.unwrap_or_default();
            if let Some(first) = tenants.first()
                && let Ok(team) = state.tenant_team.default_team_of(first.id).await
                && let Some(role) = state
                    .tenant_team
                    .list_roles(first.id, None)
                    .await
                    .ok()
                    .and_then(|rs| rs.into_iter().find(|r| r.code == authz::perms::TEAM_MEMBER))
            {
                let _ = state
                    .tenant_team
                    .add_team_member(team, id, role.id, _p.user_id)
                    .await;
            }
            ok_json(serde_json::json!({ "id": id.to_string() }))
        }
        Err(e) => org_err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchUserBody {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub platform_admin: Option<bool>,
    #[serde(default)]
    pub disabled: Option<bool>,
}

impl PatchUserBody {
    fn into_patch(self) -> authn::AccountPatch {
        authn::AccountPatch {
            display_name: self.display_name,
            password: self.password,
            platform_admin: self.platform_admin,
            disabled: self.disabled,
        }
    }
}

/// PATCH 账号（spec §5.2）：display_name / password / platformAdmin / disabled。
/// 最后平台管理员保护（4704）：降级 / 停用后计数为 0 即拒。
pub async fn patch_user(
    State(state): State<AppState>,
    PlatformAdmin(_p): PlatformAdmin,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<PatchUserBody>,
) -> Response {
    // 最后平台管理员保护（spec §5.4 4704）：变更将使平台管理员计数归零即拒
    let removes_admin = (body.platform_admin == Some(false)) || (body.disabled == Some(true));
    if removes_admin {
        let is_admin_now = db_entities::users::Entity::find_by_id(id)
            .one(state.db.conn())
            .await
            .ok()
            .flatten()
            .is_some_and(|u| u.is_platform_admin && u.disabled_at.is_none());
        if is_admin_now {
            let count = state.auth.platform_admin_count().await.unwrap_or(0);
            if count <= 1 {
                return org_err(util::AppError::Org(
                    util::error::ErrorCode::LAST_PLATFORM_ADMIN,
                    "最后一个平台管理员不可降级或停用".into(),
                ));
            }
        }
    }
    match state.auth.update_account(id, body.into_patch()).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

/// DELETE 账号（软删：username 迁 deleted_username 置 NULL，规范 12）+ 清全部
/// 成员关系；最后平台管理员保护同 PATCH。
pub async fn delete_user(
    State(state): State<AppState>,
    PlatformAdmin(_p): PlatformAdmin,
    Path(id): Path<Uuid>,
) -> Response {
    let is_admin_now = db_entities::users::Entity::find_by_id(id)
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .is_some_and(|u| u.is_platform_admin && u.disabled_at.is_none());
    if is_admin_now {
        let count = state.auth.platform_admin_count().await.unwrap_or(0);
        if count <= 1 {
            return org_err(util::AppError::Org(
                util::error::ErrorCode::LAST_PLATFORM_ADMIN,
                "最后一个平台管理员不可删除".into(),
            ));
        }
    }
    if let Err(e) = state.tenant_team.remove_user_everywhere(id).await {
        return org_err(e);
    }
    match state.auth.soft_delete_account(id).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => org_err(e),
    }
}

// ---- 租户管理（PM 批 234 之③）：改名/停用/删除（PlatformAdmin 门控）----

/// PATCH /api/platform/tenants/{id} —— 改名/停用/恢复（name/status 可选字段）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchTenantBody {
    #[serde(default)]
    pub name: Option<String>,
    /// true=停用（status 0）/ false=恢复（status 1）
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn patch_tenant(
    State(state): State<AppState>,
    PlatformAdmin(_p): PlatformAdmin,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
    axum::Json(body): axum::Json<PatchTenantBody>,
) -> Response {
    use sea_orm::ActiveModelTrait;
    let row = match db_entities::tenants::Entity::find_by_id(id)
        .one(state.db.conn())
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return org_err(util::AppError::NotFound),
        Err(e) => return org_err(util::AppError::Database(e.to_string())),
    };
    // 终态锁（QA 格③ P3-D 连带）：软删行只读——改名/停用恢复均拒。前端软删行
    // 操作钮整体隐藏；恢复 V1 无端点，API 面同样不提供误导入口。
    if row.archived_at.is_some() {
        return org_err(util::AppError::Org(
            util::error::ErrorCode::TENANT_INACTIVE,
            "租户已删除，不可修改".into(),
        ));
    }
    // 内置租户边界（QA 格④ P1-E）：default 停用显式拒绝（4706）。恢复语义不受
    // 影响（enabled:true 不在本拒面）。识别锚 = 内置租户名（authz::
    // BUILTIN_TENANT_NAME，admin-cli bootstrap 播种名，改名校验维护全局唯一）。
    if body.enabled == Some(false) && row.name == authz::tenant_team::BUILTIN_TENANT_NAME {
        return org_err(util::AppError::Org(
            util::error::ErrorCode::BUILTIN_TENANT_PROTECTED,
            "内置 default 租户不可停用".into(),
        ));
    }
    // 内置租户边界（PM 裁定并入）：default 改名显式拒绝——名称即保护锚
    // （BUILTIN_TENANT_NAME），改名会移锚使停用/删除保护失效，故同列拒面。
    if body.name.is_some() && row.name == authz::tenant_team::BUILTIN_TENANT_NAME {
        return org_err(util::AppError::Org(
            util::error::ErrorCode::BUILTIN_TENANT_PROTECTED,
            "内置 default 租户不可改名".into(),
        ));
    }
    let mut am = db_entities::tenants::ActiveModel {
        id: sea_orm::Set(row.id),
        ..Default::default()
    };
    if let Some(name) = &body.name {
        let name = name.trim();
        if name.is_empty() {
            return org_err(util::AppError::Invalid("租户名不可为空".into()));
        }
        // 同名唯一校验（他租户占用即拒；QA 补漏 D-2 契约统一——create 同码 4708，
        // 原落 1001 参数段归位 4700 组织域段保护规则）
        let dup = state
            .tenant_team
            .list_tenants()
            .await
            .unwrap_or_default()
            .into_iter()
            .any(|t| t.id != id && t.name == name);
        if dup {
            return org_err(util::AppError::Org(
                util::error::ErrorCode::TENANT_NAME_TAKEN,
                format!("租户名 \"{name}\" 已被其他租户占用"),
            ));
        }
        am.name = sea_orm::Set(name.to_string());
    }
    if let Some(enabled) = body.enabled {
        am.status = sea_orm::Set(if enabled { 1 } else { 0 });
    }
    if am.name.is_not_set() && am.status.is_not_set() {
        return org_err(util::AppError::Invalid(
            "无可更新字段（name/enabled）".into(),
        ));
    }
    match am.update(state.db.conn()).await {
        Ok(updated) => {
            // 终态翻转即时化（QA 格②③ P1-A/P2-B）：判定集缓存 30s TTL——停用/
            // 恢复后失效本租户全员缓存，成员侧拒绝/恢复立即生效（best-effort：
            // 失败仅告警，TTL 兜底上限 30s）
            if body.enabled.is_some()
                && let Err(e) = state.tenant_team.invalidate_tenant_users(id).await
            {
                tracing::warn!(tenant = %id, error = %e, "租户终态翻转后判定缓存失效失败");
            }
            ok_json(serde_json::json!({
                "id": updated.id.to_string(),
                "name": updated.name,
                "status": updated.status,
            }))
        }
        Err(e) => org_err(util::AppError::Database(e.to_string())),
    }
}

/// DELETE /api/platform/tenants/{id} —— 软删（archived_at 置当前 + status 终态落 0，
/// 非物理删除；关联 teams/sessions 等保留可审计）。恢复=SQL 层 archived_at 置 NULL
/// （V1 无端点）。
pub async fn delete_tenant(
    State(state): State<AppState>,
    PlatformAdmin(_p): PlatformAdmin,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> Response {
    use sea_orm::ActiveModelTrait;
    let row = match db_entities::tenants::Entity::find_by_id(id)
        .one(state.db.conn())
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return org_err(util::AppError::NotFound),
        Err(e) => return org_err(util::AppError::Database(e.to_string())),
    };
    // 内置租户边界（QA 格④ P1-F）：default 删除显式拒绝（4706）——软删也不允许
    // （恢复 V1 无端点，误删不可逆）。
    if row.name == authz::tenant_team::BUILTIN_TENANT_NAME {
        return org_err(util::AppError::Org(
            util::error::ErrorCode::BUILTIN_TENANT_PROTECTED,
            "内置 default 租户不可删除".into(),
        ));
    }
    // 终态锁：已删行拒绝重复软删（终态不可逆，恢复 V1 无端点）。
    if row.archived_at.is_some() {
        return org_err(util::AppError::Org(
            util::error::ErrorCode::TENANT_INACTIVE,
            "租户已删除，不可重复删除".into(),
        ));
    }
    let mut am = db_entities::tenants::ActiveModel {
        id: sea_orm::Set(row.id),
        ..Default::default()
    };
    am.archived_at = sea_orm::Set(Some(chrono::Utc::now()));
    // 终态一致性（QA 格③ P3-D）：软删行 status 同步落 0——列表回体不再出现
    // 「已删除且启用」自相矛盾形态（前端三态列 archivedAt 优先，仅数据卫生收口）。
    am.status = sea_orm::Set(0);
    match am.update(state.db.conn()).await {
        Ok(_) => {
            // 成员侧隔离即时化（QA 格③ P2-B）：软删后立即失效本租户全员判定缓存
            // （best-effort，同 patch_tenant）。
            if let Err(e) = state.tenant_team.invalidate_tenant_users(id).await {
                tracing::warn!(tenant = %id, error = %e, "租户软删后判定缓存失效失败");
            }
            ok_json(serde_json::json!({}))
        }
        Err(e) => org_err(util::AppError::Database(e.to_string())),
    }
}
