//! 测试夹具（feature "test-support"）：组织父行的最小插入。各 crate 的集成测试用它们造
//! 「租户 + 属主用户 + 团队」——资源表（会话 / 供应商 / MCP / skill）的 `team_id` /
//! `owner_user_id` 外键需要真实父行。只做行插入，不承载业务规则（内置角色播种、成员
//! 关系、保护规则都在 `authz::TenantTeamService`，需要判定权限的测试走那里）。
use sea_orm::{ActiveModelTrait, ConnectionTrait, Set};
use uuid::Uuid;

/// 夹具组织三元组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Org {
    pub tenant: Uuid,
    pub owner: Uuid,
    /// 该租户的默认团队。
    pub team: Uuid,
}

/// 新建一套夹具组织：租户 + 属主用户 + 默认团队，id 全部现生成。
pub async fn seed_org_new<C: ConnectionTrait>(conn: &C, is_admin: bool) -> Org {
    let (tenant, owner) = (Uuid::now_v7(), Uuid::now_v7());
    seed_org(conn, tenant, owner, is_admin).await
}

/// 按给定的租户 / 属主 id 建一套夹具组织（三行都插入；id 不得已存在）。
pub async fn seed_org<C: ConnectionTrait>(
    conn: &C,
    tenant: Uuid,
    owner: Uuid,
    is_admin: bool,
) -> Org {
    crate::tenants::ActiveModel {
        created_by: Set(None),
        id: Set(tenant),
        name: Set(format!("t-{tenant}")),
        brand_ref: Set(None),
        status: Set(1),
        archived_at: Set(None),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("夹具插入 tenants 失败：{e}"));
    crate::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("u-{owner}"))),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("owner".into()),
        is_platform_admin: Set(is_admin),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("夹具插入 users 失败：{e}"));
    let team = seed_team(conn, tenant, owner).await;
    Org {
        tenant,
        owner,
        team,
    }
}

/// 租户与属主用户已存在时，只补一个团队行（返回团队 id）。查或建：teams 有
/// UNIQUE(tenant_id, name)——同租户重复 seed（同库多会话夹具）时返回既有行。
pub async fn seed_team<C: ConnectionTrait>(conn: &C, tenant: Uuid, owner: Uuid) -> Uuid {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    if let Some(existing) = crate::teams::Entity::find()
        .filter(crate::teams::Column::TenantId.eq(tenant))
        .filter(crate::teams::Column::Name.eq("默认团队"))
        .one(conn)
        .await
        .unwrap_or_else(|e| panic!("夹具查询 teams 失败：{e}"))
    {
        return existing.id;
    }
    let team = Uuid::now_v7();
    crate::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("夹具插入 teams 失败：{e}"));
    team
}

/// 团队的默认项目行（必选语义 FK 父行；查或建——同用例多次造会话共用）。
pub async fn seed_project<C: ConnectionTrait>(
    conn: &C,
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
) -> Uuid {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    if let Some(existing) = crate::projects::Entity::find()
        .filter(crate::projects::Column::TeamId.eq(team))
        .filter(crate::projects::Column::Name.eq("默认项目"))
        .one(conn)
        .await
        .unwrap_or_else(|e| panic!("夹具查询 projects 失败：{e}"))
    {
        return existing.id;
    }
    let project = Uuid::now_v7();
    crate::projects::ActiveModel {
        id: Set(project),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("默认项目".into()),
        description: Set(None),
        created_by: Set(owner),
        archived_at: Set(None),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("夹具插入 projects 失败：{e}"));
    project
}

/// 团队的供应商行（sessions.provider_id 必选语义 FK 父行；查或建——api_key_enc 空，
/// 仅作 FK 锚，真实供应商经 ProvidersPage 配置）。
pub async fn seed_provider<C: ConnectionTrait>(
    conn: &C,
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
) -> Uuid {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    if let Some(existing) = crate::llm_providers::Entity::find()
        .filter(crate::llm_providers::Column::TeamId.eq(team))
        .filter(crate::llm_providers::Column::Name.eq("默认供应商"))
        .one(conn)
        .await
        .unwrap_or_else(|e| panic!("夹具查询 providers 失败：{e}"))
    {
        return existing.id;
    }
    let provider = Uuid::now_v7();
    crate::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("默认供应商".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(crate::sessions::VISIBILITY_TEAM),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("夹具插入 providers 失败：{e}"));
    provider
}
