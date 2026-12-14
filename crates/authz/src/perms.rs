//! 权限目录（组织与权限基座 spec §3）：Rust 侧唯一字面源。
//!
//! - 权限码命名 `域:动作`；分**菜单类**（控制入口显隐）与**资源类**（控制接口操作），
//!   归属三个作用域：平台（仅 `is_platform_admin`）/ 租户 / 团队。
//! - 内置角色的权限集是这里的常量，每个租户创建时播种一份（db-migration 的种子
//!   字面量与 CATALOG 的一致性由 tests/perms_test.rs 全等比对）。
//! - 团队级码也可以分配给租户级角色，此时对该租户下全部团队生效。
use db_entities::perm_items;
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, IntoActiveModel, Set};
use util::AppResult;

/// 权限码类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermKind {
    /// 菜单类：控制前端入口显隐。
    Menu,
    /// 资源类：控制接口操作。
    Resource,
}

impl PermKind {
    /// `perm_items.kind` 列取值（1 菜单 / 2 资源）。
    pub fn code(self) -> i16 {
        match self {
            Self::Menu => db_entities::perm_items::PERM_KIND_MENU,
            Self::Resource => db_entities::perm_items::PERM_KIND_RESOURCE,
        }
    }
}

/// 权限码的作用域：码在哪个层级被判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermScope {
    /// 平台：仅平台管理员，不可分配给角色。
    Platform,
    /// 租户：挂租户级角色。
    Tenant,
    /// 团队：挂团队级角色，或挂租户级角色以覆盖全租户团队。
    Team,
}

impl PermScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Tenant => "tenant",
            Self::Team => "team",
        }
    }
}

/// 一条权限码定义。
#[derive(Debug, Clone, Copy)]
pub struct PermDef {
    pub code: &'static str,
    pub kind: PermKind,
    pub scope: PermScope,
}

// ---- 平台（仅平台管理员）----
pub const TENANT_MANAGE: &str = "tenant:manage";
pub const USER_MANAGE: &str = "user:manage";
pub const MENU_PLATFORM: &str = "menu:platform";
pub const MENU_TENANTS: &str = "menu:tenants";
pub const MENU_ACCOUNTS: &str = "menu:accounts";

// ---- 租户 ----
pub const TEAM_MANAGE: &str = "team:manage";
pub const MEMBER_MANAGE: &str = "member:manage";
pub const ROLE_MANAGE: &str = "role:manage";
pub const AUDIT_READ: &str = "audit:read";
pub const RULES_MANAGE: &str = "rules:manage";
pub const SCHEDULER_MANAGE: &str = "scheduler:manage";
pub const MENU_TENANT: &str = "menu:tenant";
pub const MENU_TEAMS: &str = "menu:teams";
pub const MENU_TENANT_MEMBERS: &str = "menu:tenant_members";
pub const MENU_ROLES: &str = "menu:roles";

// ---- 团队 ----
pub const TEAM_MANAGE_MEMBERS: &str = "team:manage_members";
pub const PROVIDER_READ: &str = "provider:read";
pub const PROVIDER_USE: &str = "provider:use";
pub const PROVIDER_MANAGE: &str = "provider:manage";
pub const SKILL_READ: &str = "skill:read";
pub const SKILL_USE: &str = "skill:use";
pub const SKILL_MANAGE: &str = "skill:manage";
pub const MCP_READ: &str = "mcp:read";
pub const MCP_USE: &str = "mcp:use";
pub const MCP_MANAGE: &str = "mcp:manage";
pub const SESSION_CREATE: &str = "session:create";
pub const SESSION_MANAGE_ANY: &str = "session:manage_any";
pub const MENU_SESSIONS: &str = "menu:sessions";
pub const MENU_TEAM: &str = "menu:team";
pub const MENU_TEAM_MEMBERS: &str = "menu:team_members";

// ---- 团队 · 项目域（P2 项目域批 1）----
pub const PROJECT_READ: &str = "project:read";
pub const PROJECT_MANAGE: &str = "project:manage";
pub const MENU_PROJECTS: &str = "menu:projects";

const fn res(code: &'static str, scope: PermScope) -> PermDef {
    PermDef {
        code,
        kind: PermKind::Resource,
        scope,
    }
}

const fn menu(code: &'static str, scope: PermScope) -> PermDef {
    PermDef {
        code,
        kind: PermKind::Menu,
        scope,
    }
}

/// 全量目录（33 码：平台 5 / 租户 10 / 团队 18）。feature 关闭时该码无对应端点。
pub const CATALOG: &[PermDef] = &[
    res(TENANT_MANAGE, PermScope::Platform),
    res(USER_MANAGE, PermScope::Platform),
    menu(MENU_PLATFORM, PermScope::Platform),
    menu(MENU_TENANTS, PermScope::Platform),
    menu(MENU_ACCOUNTS, PermScope::Platform),
    res(TEAM_MANAGE, PermScope::Tenant),
    res(MEMBER_MANAGE, PermScope::Tenant),
    res(ROLE_MANAGE, PermScope::Tenant),
    res(AUDIT_READ, PermScope::Tenant),
    res(RULES_MANAGE, PermScope::Tenant),
    res(SCHEDULER_MANAGE, PermScope::Tenant),
    menu(MENU_TENANT, PermScope::Tenant),
    menu(MENU_TEAMS, PermScope::Tenant),
    menu(MENU_TENANT_MEMBERS, PermScope::Tenant),
    menu(MENU_ROLES, PermScope::Tenant),
    res(TEAM_MANAGE_MEMBERS, PermScope::Team),
    res(PROVIDER_READ, PermScope::Team),
    res(PROVIDER_USE, PermScope::Team),
    res(PROVIDER_MANAGE, PermScope::Team),
    res(SKILL_READ, PermScope::Team),
    res(SKILL_USE, PermScope::Team),
    res(SKILL_MANAGE, PermScope::Team),
    res(MCP_READ, PermScope::Team),
    res(MCP_USE, PermScope::Team),
    res(MCP_MANAGE, PermScope::Team),
    res(SESSION_CREATE, PermScope::Team),
    res(SESSION_MANAGE_ANY, PermScope::Team),
    menu(MENU_SESSIONS, PermScope::Team),
    menu(MENU_TEAM, PermScope::Team),
    menu(MENU_TEAM_MEMBERS, PermScope::Team),
    // 项目域（P2 批 1）：组织容器无 use 语义——read（列表/详情/挂载校验）+ manage
    // （建/改/归档）+ 菜单码，全部团队作用域
    res(PROJECT_READ, PermScope::Team),
    res(PROJECT_MANAGE, PermScope::Team),
    menu(MENU_PROJECTS, PermScope::Team),
];

/// 按码查定义；目录外的码返回 None。
pub fn def(code: &str) -> Option<PermDef> {
    CATALOG.iter().copied().find(|d| d.code == code)
}

/// 目录内全部码。
pub fn all_codes() -> impl Iterator<Item = &'static str> {
    CATALOG.iter().map(|d| d.code)
}

/// 某作用域是否持有至少一个码（「租户级角色是否可进入团队」的判定依据）。
pub fn scope_has_codes(scope: PermScope) -> bool {
    CATALOG.iter().any(|d| d.scope == scope)
}

// ---- 角色 ----

/// 角色能被分配在哪一级（`roles.scope` 列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleScope {
    /// 租户级：挂 `tenant_members`；可持租户码与团队码。
    Tenant,
    /// 团队级：挂 `team_members`；只能持团队码。
    Team,
}

impl RoleScope {
    /// `roles.scope` 列取值（1 租户级 / 2 团队级）。
    pub fn code(self) -> i16 {
        match self {
            Self::Tenant => db_entities::roles::ROLE_SCOPE_TENANT,
            Self::Team => db_entities::roles::ROLE_SCOPE_TEAM,
        }
    }

    /// 从 `roles.scope` 列取值解析；未知值返回 None。
    pub fn from_code(code: i16) -> Option<Self> {
        match code {
            c if c == db_entities::roles::ROLE_SCOPE_TENANT => Some(Self::Tenant),
            c if c == db_entities::roles::ROLE_SCOPE_TEAM => Some(Self::Team),
            _ => None,
        }
    }
}

/// 角色可持有的码：非平台码；租户级角色可持租户码 + 团队码；团队级角色只能持团队码。
pub fn role_may_hold(scope: RoleScope, code: &str) -> bool {
    match def(code) {
        None => false,
        Some(d) => match (scope, d.scope) {
            (_, PermScope::Platform) => false,
            (RoleScope::Tenant, _) => true,
            (RoleScope::Team, PermScope::Team) => true,
            (RoleScope::Team, PermScope::Tenant) => false,
        },
    }
}

/// 内置角色定义（spec §3.2）。每个租户创建时播种一份；builtin=true 拒改拒删。
#[derive(Debug, Clone, Copy)]
pub struct BuiltinRole {
    pub code: &'static str,
    pub name: &'static str,
    pub scope: RoleScope,
    pub perms: &'static [&'static str],
}

/// 内置角色 code：租户管理员。
pub const TENANT_ADMIN: &str = "tenant_admin";
/// 内置角色 code：租户成员。
pub const TENANT_MEMBER: &str = "tenant_member";
/// 内置角色 code：团队管理员。
pub const TEAM_ADMIN: &str = "team_admin";
/// 内置角色 code：团队成员。
pub const TEAM_MEMBER: &str = "team_member";

pub const BUILTIN_ROLES: &[BuiltinRole] = &[
    // 全部租户级码 + 全部团队级码（资源与菜单）
    BuiltinRole {
        code: TENANT_ADMIN,
        name: "租户管理员",
        scope: RoleScope::Tenant,
        perms: &[
            TEAM_MANAGE,
            MEMBER_MANAGE,
            ROLE_MANAGE,
            AUDIT_READ,
            RULES_MANAGE,
            SCHEDULER_MANAGE,
            TEAM_MANAGE_MEMBERS,
            PROVIDER_READ,
            PROVIDER_USE,
            PROVIDER_MANAGE,
            SKILL_READ,
            SKILL_USE,
            SKILL_MANAGE,
            MCP_READ,
            MCP_USE,
            MCP_MANAGE,
            SESSION_CREATE,
            SESSION_MANAGE_ANY,
            MENU_TENANT,
            MENU_TEAMS,
            MENU_TENANT_MEMBERS,
            MENU_ROLES,
            MENU_SESSIONS,
            MENU_TEAM,
            MENU_TEAM_MEMBERS,
            PROJECT_READ,
            PROJECT_MANAGE,
            MENU_PROJECTS,
        ],
    },
    // 进团队的前提，无权限
    BuiltinRole {
        code: TENANT_MEMBER,
        name: "租户成员",
        scope: RoleScope::Tenant,
        perms: &[],
    },
    // 全部团队级码（资源与菜单）
    BuiltinRole {
        code: TEAM_ADMIN,
        name: "团队管理员",
        scope: RoleScope::Team,
        perms: &[
            TEAM_MANAGE_MEMBERS,
            PROVIDER_READ,
            PROVIDER_USE,
            PROVIDER_MANAGE,
            SKILL_READ,
            SKILL_USE,
            SKILL_MANAGE,
            MCP_READ,
            MCP_USE,
            MCP_MANAGE,
            SESSION_CREATE,
            SESSION_MANAGE_ANY,
            MENU_SESSIONS,
            MENU_TEAM,
            MENU_TEAM_MEMBERS,
            PROJECT_READ,
            PROJECT_MANAGE,
            MENU_PROJECTS,
        ],
    },
    BuiltinRole {
        code: TEAM_MEMBER,
        name: "团队成员",
        scope: RoleScope::Team,
        perms: &[
            SESSION_CREATE,
            PROVIDER_READ,
            PROVIDER_USE,
            SKILL_READ,
            SKILL_USE,
            MCP_READ,
            MCP_USE,
            MENU_SESSIONS,
            // 项目可读可挂载（会话挂项目只要求本团队项目存在 + 会话写权）
            PROJECT_READ,
            MENU_PROJECTS,
        ],
    },
];

/// 按 code 查内置角色。
pub fn builtin_role(code: &str) -> Option<&'static BuiltinRole> {
    BUILTIN_ROLES.iter().find(|r| r.code == code)
}

/// 播种权限目录（幂等）：补缺失的码、纠正 kind 不符的既有行。
pub async fn seed_perm_items<C: ConnectionTrait>(conn: &C) -> AppResult<()> {
    let rows = perm_items::Entity::find().all(conn).await.map_err(db_err)?;
    for d in CATALOG {
        match rows.iter().find(|m| m.code == d.code) {
            None => {
                perm_items::ActiveModel {
                    id: Set(uuid::Uuid::now_v7()),
                    code: Set(d.code.to_string()),
                    parent_id: Set(None),
                    kind: Set(d.kind.code()),
                }
                .insert(conn)
                .await
                .map_err(db_err)?;
            }
            Some(m) if m.kind != d.kind.code() => {
                let mut am = m.clone().into_active_model();
                am.kind = Set(d.kind.code());
                am.update(conn).await.map_err(db_err)?;
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// DbErr → AppError 统一映射（域 crate 同款惯例；db-core 不提供 map_db_err）。
fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}
