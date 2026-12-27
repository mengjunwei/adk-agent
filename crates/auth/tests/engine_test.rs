//! 判定引擎行为测试（组织与权限基座 spec §3.3 判定链、§4 实例级共享）：平台码只认
//! 平台管理员、平台管理员对租户/团队无隐式旁路、租户/团队作用域的权限集来源、默认拒绝、
//! 缓存即时失效、viewer/editor 授权。全程离线（内存 SQLite + 进程内 MemoryCache）；
//! 夹具用最小 SQL 直插成员/角色行（不经 TenantTeamService）。测试体内不用 unwrap()/expect()。
use auth::authz::perms::{self, PermScope, RoleScope};
use auth::authz::{GrantsBook, Scope};
use kv_core::memory::MemoryCache;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

fn or_panic<T, E: std::fmt::Display>(r: Result<T, E>, what: &str) -> T {
    r.unwrap_or_else(|e| panic!("{what}: {e}"))
}

fn sorted(codes: &HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = codes.iter().cloned().collect();
    v.sort();
    v
}

fn owned(codes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = codes.iter().map(|c| c.to_string()).collect();
    v.sort();
    v
}

fn catalog_codes(scope: PermScope) -> Vec<String> {
    owned(
        &perms::CATALOG
            .iter()
            .filter(|d| d.scope == scope)
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    )
}

struct World {
    book: GrantsBook,
    tenant: Uuid,
    other: Uuid,
    team: Uuid,
    team2: Uuid,
    owner: Uuid,
    admin_role: Uuid,
    team_admin_role: Uuid,
    team_member_role: Uuid,
}

impl World {
    async fn new() -> Self {
        let db = or_panic(
            db_core::Database::connect(&config::DatabaseSection {
                backend: "sqlite".into(),
                dsn: "sqlite::memory:".into(),
            })
            .await,
            "连接失败",
        );
        or_panic(db_migration::migrate(&db).await, "迁移失败");
        let book = GrantsBook::new(db, Arc::new(MemoryCache::<String, String>::new(1024)));
        let (tenant, owner) = insert_tenant(book.conn()).await;
        let (other, _) = insert_tenant(book.conn()).await;
        // 三个内置角色（与 auth::authz::perms::BUILTIN_ROLES 同权限集；夹具直插）
        let mut roles = [Uuid::nil(); 3];
        for (slot, def) in roles.iter_mut().zip(perms::BUILTIN_ROLES) {
            *slot = insert_role(book.conn(), tenant, def.code, def.scope, def.perms).await;
        }
        let [admin_role, team_admin_role, team_member_role] = roles;
        let team = insert_team(book.conn(), tenant, owner, "一组", false).await;
        let team2 = insert_team(book.conn(), tenant, owner, "二组", false).await;
        Self {
            book,
            tenant,
            other,
            team,
            team2,
            owner,
            admin_role,
            team_admin_role,
            team_member_role,
        }
    }

    async fn user(&self, tenant: Uuid, is_platform_admin: bool) -> Uuid {
        insert_user(self.book.conn(), tenant, is_platform_admin).await
    }

    async fn custom_role(
        &self,
        tenant: Uuid,
        code: &str,
        scope: RoleScope,
        perms: &[&str],
    ) -> Uuid {
        insert_role(self.book.conn(), tenant, code, scope, perms).await
    }

    /// QA-DEF-P3-RBAC 派生模型：加入本租户任一团队（租户身份从团队归属派生；
    /// 角色语义由用例自定——越权用例靠它造脏数据）。
    async fn in_tenant(&self, user: Uuid, role: Uuid) {
        let team = self.first_team_of_tenant(self.tenant).await;
        insert_team_member(self.book.conn(), team, user, role, self.owner).await;
    }

    /// 该租户第一个团队（fixture 顺序播种，恒存在）。
    async fn first_team_of_tenant(&self, tenant: Uuid) -> Uuid {
        db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant))
            .one(self.book.conn())
            .await
            .unwrap_or_else(|e| panic!("查团队失败: {e}"))
            .unwrap_or_else(|| panic!("租户 {tenant} 应有团队"))
            .id
    }

    async fn in_team(&self, team: Uuid, user: Uuid, role: Uuid) {
        insert_team_member(self.book.conn(), team, user, role, self.owner).await;
    }

    /// 派生模型创建者锚：把用户写为租户创建者（tenants.created_by → 恒租户管理员）。
    async fn set_creator(&self, tenant: Uuid, user: Uuid) {
        let t = db_entities::tenants::Entity::find_by_id(tenant)
            .one(self.book.conn())
            .await
            .unwrap_or_else(|e| panic!("查租户失败: {e}"))
            .unwrap_or_else(|| panic!("租户 {tenant} 应存在"));
        let mut am: db_entities::tenants::ActiveModel = t.into();
        am.created_by = Set(Some(user));
        or_panic(
            am.update(self.book.conn()).await,
            "更新 tenants.created_by 失败",
        );
    }

    async fn team(&self, tenant: Uuid, name: &str, archived: bool) -> Uuid {
        insert_team(self.book.conn(), tenant, self.owner, name, archived).await
    }

    async fn has(&self, user: Uuid, is_platform_admin: bool, scope: &Scope, code: &str) -> bool {
        or_panic(
            self.book
                .has_perm(user, is_platform_admin, scope, code)
                .await,
            "has_perm 失败",
        )
    }

    async fn perms_of(
        &self,
        user: Uuid,
        is_platform_admin: bool,
        scope: &Scope,
    ) -> HashSet<String> {
        or_panic(
            self.book
                .effective_perms(user, is_platform_admin, scope)
                .await,
            "effective_perms 失败",
        )
        .as_ref()
        .clone()
    }

    async fn in_tenant_has(&self, user: Uuid, tenant: Uuid, code: &str) -> bool {
        or_panic(
            self.book.has_perm_in_tenant(tenant, user, code).await,
            "has_perm_in_tenant 失败",
        )
    }

    async fn check(
        &self,
        user: Uuid,
        resource_type: &str,
        resource_id: Uuid,
        relation: &str,
    ) -> bool {
        or_panic(
            self.book
                .check(self.tenant, user, resource_type, resource_id, relation)
                .await,
            "check 失败",
        )
    }

    async fn session_relation(&self, user: Uuid, resource_id: Uuid) -> Option<String> {
        or_panic(
            self.book
                .user_relation(self.tenant, user, "session", resource_id)
                .await,
            "user_relation 失败",
        )
    }

    async fn tenant_perms(&self, user: Uuid, tenant: Uuid) -> Option<HashSet<String>> {
        or_panic(
            self.book.tenant_access(user, tenant).await,
            "tenant_access 失败",
        )
        .map(|p| p.as_ref().clone())
    }
}

async fn insert_tenant(conn: &DatabaseConnection) -> (Uuid, Uuid) {
    let id = Uuid::now_v7();
    or_panic(
        db_entities::tenants::ActiveModel {
            id: Set(id),
            created_by: Set(None),
            name: Set(format!("t-{id}")),
            brand_ref: Set(None),
            status: Set(1),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(conn)
        .await,
        "插入 tenants 失败",
    );
    let owner = insert_user(conn, id, false).await;
    (id, owner)
}

// A1 用户全局化：users 不再挂租户列，tenant 形参仅为调用点签名稳定保留
async fn insert_user(conn: &DatabaseConnection, _tenant: Uuid, is_platform_admin: bool) -> Uuid {
    let id = Uuid::now_v7();
    or_panic(
        db_entities::users::ActiveModel {
            id: Set(id),
            username: Set(Some(format!("u-{id}"))),
            password_hash: Set("x".into()),
            display_name: Set(format!("User {id}")),
            is_platform_admin: Set(is_platform_admin),
            created_at: Set(chrono::Utc::now()),
            disabled_at: Set(None),
        }
        .insert(conn)
        .await,
        "插入 users 失败",
    );
    id
}

async fn insert_team(
    conn: &DatabaseConnection,
    tenant: Uuid,
    owner: Uuid,
    name: &str,
    archived: bool,
) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now();
    or_panic(
        db_entities::teams::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant),
            name: Set(name.into()),
            created_by: Set(owner),
            created_at: Set(now),
            archived_at: Set(archived.then_some(now)),
        }
        .insert(conn)
        .await,
        "插入 teams 失败",
    );
    id
}

async fn insert_role(
    conn: &DatabaseConnection,
    tenant: Uuid,
    code: &str,
    scope: RoleScope,
    perms: &[&str],
) -> Uuid {
    let id = Uuid::now_v7();
    or_panic(
        db_entities::roles::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant),
            code: Set(code.into()),
            name: Set(code.into()),
            scope: Set(scope.code()),
            team_id: Set(None),
            builtin: Set(false),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(conn)
        .await,
        "插入 roles 失败",
    );
    for code in perms {
        or_panic(
            db_entities::role_permissions::ActiveModel {
                role_id: Set(id),
                perm_code: Set((*code).into()),
            }
            .insert(conn)
            .await,
            "插入 role_permissions 失败",
        );
    }
    id
}

async fn insert_team_member(
    conn: &DatabaseConnection,
    team: Uuid,
    user: Uuid,
    role: Uuid,
    actor: Uuid,
) {
    or_panic(
        db_entities::team_members::ActiveModel {
            team_id: Set(team),
            user_id: Set(user),
            role_id: Set(role),
            created_by: Set(actor),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(conn)
        .await,
        "插入 team_members 失败",
    );
}

#[tokio::test]
async fn platform_code_requires_platform_admin() {
    let w = World::new().await;
    let stranger = w.user(w.tenant, false).await;
    for scope in [
        Scope::Platform,
        Scope::Tenant(w.tenant),
        Scope::Team(w.team),
    ] {
        assert!(
            w.has(stranger, true, &scope, perms::TENANT_MANAGE).await,
            "平台管理员在任何作用域都持平台码：{scope:?}"
        );
        assert!(
            !w.has(stranger, false, &scope, perms::TENANT_MANAGE).await,
            "非平台管理员恒拒：{scope:?}"
        );
    }
    // 租户管理员（创建者锚派生）不是平台管理员：不持平台码
    let tenant_admin = w.user(w.tenant, false).await;
    w.set_creator(w.tenant, tenant_admin).await;
    let tenant = Scope::Tenant(w.tenant);
    assert!(
        w.has(tenant_admin, false, &tenant, perms::TEAM_MANAGE)
            .await,
        "对照：派生管理员在租户作用域持租户码"
    );
    assert!(
        !w.has(tenant_admin, false, &tenant, perms::USER_MANAGE)
            .await
    );
    assert!(
        !w.has(tenant_admin, false, &tenant, perms::MENU_PLATFORM)
            .await
    );

    // 平台作用域的权限集恰为平台码全集；非平台码不进平台权限集
    assert_eq!(
        sorted(&w.perms_of(stranger, true, &Scope::Platform).await),
        catalog_codes(PermScope::Platform)
    );
    assert!(
        w.perms_of(stranger, false, &Scope::Platform)
            .await
            .is_empty()
    );
    assert!(
        !w.has(stranger, true, &Scope::Platform, perms::TEAM_MANAGE)
            .await,
        "非平台码不在平台作用域判定"
    );
}

#[tokio::test]
async fn platform_admin_has_no_implicit_tenant_or_team_access() {
    let w = World::new().await;
    // 平台管理员，未加入任何租户/团队
    let pa = w.user(w.tenant, true).await;
    assert!(
        w.tenant_perms(pa, w.tenant).await.is_none(),
        "不是租户成员 → None"
    );
    let team_access = or_panic(w.book.team_access(pa, w.team).await, "team_access 失败");
    assert!(team_access.is_none(), "不是团队成员 → None");
    for scope in [Scope::Tenant(w.tenant), Scope::Team(w.team)] {
        assert!(
            !w.has(pa, true, &scope, perms::SESSION_CREATE).await,
            "{scope:?}"
        );
        assert!(
            !w.has(pa, true, &scope, perms::PROVIDER_MANAGE).await,
            "{scope:?}"
        );
        assert!(w.perms_of(pa, true, &scope).await.is_empty(), "{scope:?}");
    }
}

#[tokio::test]
async fn tenant_scope_is_creator_admin_or_empty_for_members() {
    let w = World::new().await;
    let tenant = Scope::Tenant(w.tenant);

    // 创建者锚：恒租户管理员，租户作用域 = 内置管理员全量码（租户级+团队级资源码）
    let creator = w.user(w.tenant, false).await;
    w.set_creator(w.tenant, creator).await;
    let tenant_admin_codes = owned(
        perms::builtin_role("tenant_admin")
            .unwrap_or_else(|| panic!("内置角色 tenant_admin 必须存在"))
            .perms,
    );
    assert_eq!(
        sorted(&w.tenant_perms(creator, w.tenant).await.unwrap_or_default()),
        tenant_admin_codes
    );
    assert_eq!(
        sorted(&w.perms_of(creator, false, &tenant).await),
        tenant_admin_codes
    );
    assert!(w.has(creator, false, &tenant, perms::AUDIT_READ).await);
    assert!(w.has(creator, false, &tenant, perms::TEAM_MANAGE).await);
    assert!(w.has(creator, false, &tenant, perms::PROVIDER_MANAGE).await);
    assert!(
        !w.has(creator, false, &tenant, perms::USER_MANAGE).await,
        "平台码不经租户作用域放行"
    );

    // 派通成员（加入团队）：租户作用域为空集，但成员身份成立
    let u = w.user(w.tenant, false).await;
    assert!(
        w.tenant_perms(u, w.tenant).await.is_none(),
        "未加入任何团队"
    );
    assert!(w.perms_of(u, false, &tenant).await.is_empty());

    w.in_team(w.team, u, w.team_member_role).await;
    // 夹具直插成员行绕过了服务层的失效：TTL 内仍命中旧的「非成员」，需显式失效
    assert!(
        w.tenant_perms(u, w.tenant).await.is_none(),
        "TTL 缓存命中，非成员状态不变"
    );
    or_panic(w.book.invalidate_user(u).await, "invalidate_user 失败");
    assert_eq!(
        w.tenant_perms(u, w.tenant).await,
        Some(HashSet::new()),
        "派通成员：Some(空集)"
    );
    assert!(w.perms_of(u, false, &tenant).await.is_empty());
    assert!(!w.has(u, false, &tenant, perms::AUDIT_READ).await);

    // 团队角色的码不改变租户作用域的权限集（团队级码不进租户作用域）
    w.in_team(w.team2, u, w.team_admin_role).await;
    or_panic(w.book.invalidate_user(u).await, "invalidate_user 失败");
    assert!(w.perms_of(u, false, &tenant).await.is_empty());

    // 他租户：不是成员（无团队归属、非创建者）
    assert!(w.tenant_perms(u, w.other).await.is_none());
    assert!(
        w.perms_of(u, false, &Scope::Tenant(w.other))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn team_scope_unions_creator_codes_and_team_role() {
    let w = World::new().await;
    // 创建者锚并入：租户管理员（创建者派生）的团队级码 ∪ 团队角色码
    let creator = w.user(w.tenant, false).await;
    w.set_creator(w.tenant, creator).await;
    w.in_team(w.team, creator, w.team_member_role).await;

    let access = or_panic(
        w.book.team_access(creator, w.team).await,
        "team_access 失败",
    )
    .unwrap_or_else(|| panic!("团队成员必须有团队准入"));
    assert!(access.is_member);
    assert_eq!(access.tenant_id, w.tenant);
    let expected = catalog_codes(PermScope::Team);
    assert_eq!(
        sorted(&access.perms),
        expected,
        "团队角色码 ∪ 创建者并入的租户管理员团队级码（后者已含团队级全集）"
    );

    let team = Scope::Team(w.team);
    assert_eq!(sorted(&w.perms_of(creator, false, &team).await), expected);
    assert!(w.has(creator, false, &team, perms::SKILL_USE).await);
    assert!(
        w.has(creator, false, &team, perms::SESSION_MANAGE_ANY)
            .await
    );
    assert!(
        !w.has(creator, false, &team, perms::AUDIT_READ).await,
        "租户级码不在团队作用域判定"
    );
    assert!(
        !w.has(creator, false, &team, perms::MEMBER_MANAGE).await,
        "租户级码不在团队作用域判定"
    );

    // 创建者的团队级码对该租户下每个团队生效（非成员团队：可进入，is_member=false）
    let access2 = or_panic(
        w.book.team_access(creator, w.team2).await,
        "team_access 失败",
    )
    .unwrap_or_else(|| panic!("创建者的团队级码必须打开其他团队的准入"));
    assert!(!access2.is_member);
    assert_eq!(sorted(&access2.perms), expected);
}

#[tokio::test]
async fn tenant_creator_admin_applies_in_every_team_of_that_tenant() {
    let w = World::new().await;
    let admin = w.user(w.tenant, false).await;
    w.set_creator(w.tenant, admin).await;
    let team_codes = catalog_codes(PermScope::Team);
    for team in [w.team, w.team2] {
        let access = or_panic(w.book.team_access(admin, team).await, "team_access 失败")
            .unwrap_or_else(|| panic!("租户管理员必须能进入本租户的团队 {team}"));
        assert!(!access.is_member, "未经团队成员行，is_member 仍为 false");
        assert_eq!(sorted(&access.perms), team_codes);
        assert!(
            w.has(admin, false, &Scope::Team(team), perms::SESSION_CREATE)
                .await
        );
        assert!(
            w.has(admin, false, &Scope::Team(team), perms::MENU_TEAM_MEMBERS)
                .await
        );
        assert!(
            !w.has(admin, false, &Scope::Team(team), perms::MEMBER_MANAGE)
                .await,
            "租户级码不在团队作用域判定"
        );
    }
    // 他租户的团队：不开放（非他租户创建者）
    let foreign_team = w.team(w.other, "乙组", false).await;
    assert!(
        or_panic(
            w.book.team_access(admin, foreign_team).await,
            "team_access 失败"
        )
        .is_none()
    );
    assert!(
        !w.has(
            admin,
            false,
            &Scope::Team(foreign_team),
            perms::SESSION_CREATE
        )
        .await
    );
}

#[tokio::test]
async fn default_deny_for_outsiders_and_unknown_codes() {
    let w = World::new().await;
    let outsider = w.user(w.tenant, false).await;
    let scopes = [
        Scope::Platform,
        Scope::Tenant(w.tenant),
        Scope::Team(w.team),
    ];
    for scope in &scopes {
        assert!(
            w.perms_of(outsider, false, scope).await.is_empty(),
            "{scope:?}"
        );
        for d in perms::CATALOG {
            assert!(
                !w.has(outsider, false, scope, d.code).await,
                "默认拒绝 {} / {scope:?}",
                d.code
            );
        }
    }
    // 目录外的码：任何人都不得通过（含平台管理员）
    let admin = w.user(w.tenant, true).await;
    w.in_tenant(admin, w.admin_role).await;
    for scope in &scopes {
        assert!(
            !w.has(admin, true, scope, "org:manage").await,
            "已废弃的码 {scope:?}"
        );
        assert!(!w.has(admin, true, scope, "").await, "空码 {scope:?}");
        assert!(
            !w.has(admin, true, scope, "tenant").await,
            "非二段式 {scope:?}"
        );
    }
}

#[tokio::test]
async fn team_access_none_for_outsider_archived_or_missing_team() {
    let w = World::new().await;
    // 未加入任何团队的用户：无团队准入（派生模型：无独立租户成员行概念）
    let plain = w.user(w.tenant, false).await;
    assert!(or_panic(w.book.team_access(plain, w.team).await, "team_access 失败").is_none());
    assert!(
        w.perms_of(plain, false, &Scope::Team(w.team))
            .await
            .is_empty()
    );

    // 团队成员：本团队可进入，已归档团队与不存在的团队不可
    let member = w.user(w.tenant, false).await;
    w.in_team(w.team, member, w.team_member_role).await;
    assert!(or_panic(w.book.team_access(member, w.team).await, "team_access 失败").is_some());
    let archived = w.team(w.tenant, "旧组", true).await;
    assert!(
        or_panic(
            w.book.team_access(member, archived).await,
            "team_access 失败"
        )
        .is_none(),
        "已归档团队不可进入"
    );
    assert!(
        !w.has(member, false, &Scope::Team(archived), perms::SESSION_CREATE)
            .await
    );
    assert!(
        or_panic(
            w.book.team_access(member, Uuid::now_v7()).await,
            "team_access 失败"
        )
        .is_none()
    );
}

#[tokio::test]
async fn team_access_some_for_tenant_creator_without_membership() {
    let w = World::new().await;
    let admin = w.user(w.tenant, false).await;
    w.set_creator(w.tenant, admin).await;
    let access = or_panic(w.book.team_access(admin, w.team).await, "team_access 失败")
        .unwrap_or_else(|| panic!("租户创建者经派生管理员码进入团队"));
    assert!(!access.is_member, "不是团队成员");
    assert_eq!(access.tenant_id, w.tenant);
    assert_eq!(sorted(&access.perms), catalog_codes(PermScope::Team));
}

#[tokio::test]
async fn role_is_narrowed_by_tenant_and_assignment_level() {
    let w = World::new().await;
    // 他租户的角色挂到团队成员行（脏数据面）：角色按租户收窄——成员身份仍在，码为空
    let intruder = w
        .custom_role(
            w.other,
            "intruder",
            RoleScope::Team,
            &[perms::PROVIDER_MANAGE],
        )
        .await;
    let u = w.user(w.tenant, false).await;
    w.in_team(w.team, u, intruder).await;
    let access = or_panic(w.book.team_access(u, w.team).await, "team_access 失败")
        .unwrap_or_else(|| panic!("团队成员行存在即有准入"));
    assert!(access.is_member);
    assert!(access.perms.is_empty(), "他租户的角色不得放行");

    // 租户级角色挂到团队行（层级不符）：不计权限；也不打开租户作用域码
    let misplaced = w
        .custom_role(
            w.tenant,
            "misplaced",
            RoleScope::Tenant,
            &[perms::AUDIT_READ],
        )
        .await;
    let v = w.user(w.tenant, false).await;
    w.in_team(w.team, v, misplaced).await;
    let access = or_panic(w.book.team_access(v, w.team).await, "team_access 失败")
        .unwrap_or_else(|| panic!("团队成员行存在即有准入"));
    assert!(access.is_member);
    assert!(access.perms.is_empty(), "层级不符的角色不计码");
    assert!(
        w.tenant_perms(v, w.tenant)
            .await
            .unwrap_or_default()
            .is_empty(),
        "团队行不打开租户作用域码"
    );

    // 创建者锚只并入内置 tenant_admin 的码：自定义租户角色不经创建者额外生效，
    // 创建者租户作用域码恒为内置管理员全集（此处对照 AUDIT_READ 命中即证）
    w.custom_role(
        w.tenant,
        "creator-only",
        RoleScope::Tenant,
        &[perms::AUDIT_READ],
    )
    .await;
    let c = w.user(w.tenant, false).await;
    w.set_creator(w.tenant, c).await;
    assert!(
        w.has(c, false, &Scope::Tenant(w.tenant), perms::AUDIT_READ)
            .await,
        "创建者持内置管理员全量码（含 AUDIT_READ）"
    );
}

#[tokio::test]
async fn invalidate_user_takes_effect_immediately() {
    let w = World::new().await;
    let ops = w
        .custom_role(w.tenant, "ops", RoleScope::Team, &[perms::PROVIDER_MANAGE])
        .await;
    let u = w.user(w.tenant, false).await;
    w.in_team(w.team, u, ops).await;
    let team = Scope::Team(w.team);
    assert_eq!(
        sorted(&w.perms_of(u, false, &team).await),
        owned(&[perms::PROVIDER_MANAGE])
    );
    // 绕过服务层直改库（模拟外部变更）：TTL 内仍命中旧缓存
    or_panic(
        db_entities::role_permissions::ActiveModel {
            role_id: Set(ops),
            perm_code: Set(perms::SKILL_MANAGE.into()),
        }
        .insert(w.book.conn())
        .await,
        "插入 role_permissions 失败",
    );
    assert_eq!(
        sorted(&w.perms_of(u, false, &team).await),
        owned(&[perms::PROVIDER_MANAGE]),
        "TTL 缓存命中，旧权限集不变"
    );
    // 显式失效：回源重算
    or_panic(w.book.invalidate_user(u).await, "invalidate_user 失败");
    assert_eq!(
        sorted(&w.perms_of(u, false, &team).await),
        owned(&[perms::PROVIDER_MANAGE, perms::SKILL_MANAGE]),
        "失效后读到新权限集"
    );
}

/// 过渡适配：路由切换到团队上下文（Task 4.x）之前，旧端点仍以租户上下文判定。
#[tokio::test]
async fn has_perm_in_tenant_interim_adapter() {
    let w = World::new().await;
    // users.is_platform_admin 充当平台管理员标记：平台码经它通过，租户码来自创建者锚
    let admin = w.user(w.tenant, true).await;
    w.set_creator(w.tenant, admin).await;
    assert!(w.in_tenant_has(admin, w.tenant, perms::TENANT_MANAGE).await);
    assert!(
        w.in_tenant_has(admin, w.tenant, perms::PROVIDER_MANAGE)
            .await
    );
    // 他租户上下文不生效（非他租户创建者）
    assert!(
        !w.in_tenant_has(admin, w.other, perms::PROVIDER_MANAGE)
            .await
    );

    // 派通成员：租户作用域为空集——团队角色的码不进租户上下文
    let plain = w.user(w.tenant, false).await;
    w.in_team(w.team, plain, w.team_admin_role).await;
    assert!(
        !w.in_tenant_has(plain, w.tenant, perms::TENANT_MANAGE).await,
        "非平台管理员不持平台码"
    );
    assert!(
        !w.in_tenant_has(plain, w.tenant, perms::PROVIDER_MANAGE)
            .await
    );
    assert!(
        !w.in_tenant_has(plain, w.tenant, perms::SESSION_CREATE)
            .await
    );
}

#[tokio::test]
async fn grant_check_and_relation() {
    let w = World::new().await;
    let (alice, bob) = (w.user(w.tenant, false).await, w.user(w.tenant, false).await);
    let res = Uuid::now_v7();
    let (t, owner) = (w.tenant, w.owner);

    // 无授权：默认拒绝
    assert!(!w.check(alice, "session", res, "viewer").await);
    assert!(w.session_relation(alice, res).await.is_none());
    assert!(
        or_panic(
            w.book.grants_for(t, "session", res).await,
            "grants_for 失败"
        )
        .is_empty()
    );

    let grant_id = or_panic(
        w.book
            .grant(t, alice, "session", res, "viewer", owner)
            .await,
        "grant 失败",
    );
    assert!(
        w.check(alice, "session", res, "viewer").await,
        "被授权人可查看"
    );
    assert!(
        !w.check(alice, "session", res, "editor").await,
        "viewer 不满足写要求"
    );
    assert_eq!(
        w.session_relation(alice, res).await.as_deref(),
        Some("viewer")
    );
    // 只对被授权人、该资源类型、该资源生效
    assert!(
        !w.check(bob, "session", res, "viewer").await,
        "授权不对第三方生效"
    );
    assert!(!w.check(alice, "session", Uuid::now_v7(), "viewer").await);
    assert!(!w.check(alice, "skill", res, "viewer").await);
    let listed = or_panic(
        w.book.grants_for(t, "session", res).await,
        "grants_for 失败",
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (
            listed[0].subject_type,
            listed[0].subject_id,
            listed[0].relation.as_str()
        ),
        (1, alice, "viewer")
    );
    assert!(
        or_panic(
            w.book.grants_for(w.other, "session", res).await,
            "grants_for 失败"
        )
        .is_empty(),
        "grants_for 按租户收窄"
    );

    // 撤销即时生效（实例级判定不走缓存）
    or_panic(w.book.revoke(t, grant_id).await, "revoke 失败");
    assert!(!w.check(alice, "session", res, "viewer").await);
    assert!(
        or_panic(
            w.book.grants_for(t, "session", res).await,
            "grants_for 失败"
        )
        .is_empty()
    );

    // 关系取值受控：只有 viewer / editor
    match w.book.grant(t, alice, "session", res, "owner", owner).await {
        Err(util::AppError::Invalid(msg)) => {
            assert!(msg.contains("relation"), "错误须指明 relation：{msg}")
        }
        Err(e) => panic!("期望 Invalid，实际其他错误：{e:?}"),
        Ok(id) => panic!("非法 relation 不得写入成功：{id}"),
    }
    match w.book.check(t, alice, "session", res, "reader").await {
        Err(util::AppError::Invalid(msg)) => {
            assert!(msg.contains("relation"), "错误须指明 relation：{msg}")
        }
        Err(e) => panic!("期望 Invalid，实际其他错误：{e:?}"),
        Ok(v) => panic!("非法 relation 不得参与判定：{v}"),
    }
}

#[tokio::test]
async fn viewer_editor_relation_preference() {
    let w = World::new().await;
    let (alice, bob) = (w.user(w.tenant, false).await, w.user(w.tenant, false).await);
    let res = Uuid::now_v7();
    let (t, owner) = (w.tenant, w.owner);

    let viewer_id = or_panic(
        w.book
            .grant(t, alice, "session", res, "viewer", owner)
            .await,
        "grant 失败",
    );
    let editor_id = or_panic(
        w.book.grant(t, bob, "session", res, "editor", owner).await,
        "grant 失败",
    );
    assert_eq!(
        w.session_relation(alice, res).await.as_deref(),
        Some("viewer")
    );
    assert_eq!(
        w.session_relation(bob, res).await.as_deref(),
        Some("editor")
    );
    // editor 满足查看要求；viewer 不满足写要求
    assert!(w.check(bob, "session", res, "viewer").await);
    assert!(w.check(bob, "session", res, "editor").await);
    assert!(!w.check(alice, "session", res, "editor").await);

    // 同一人同时持 viewer 与 editor 两行：取较强者；撤销 editor 后回落到 viewer
    or_panic(
        w.book
            .grant(t, alice, "session", res, "editor", owner)
            .await,
        "grant 失败",
    );
    assert_eq!(
        w.session_relation(alice, res).await.as_deref(),
        Some("editor")
    );
    or_panic(w.book.revoke(t, viewer_id).await, "revoke 失败");
    assert_eq!(
        w.session_relation(alice, res).await.as_deref(),
        Some("editor")
    );
    let alice_editor = or_panic(
        w.book.grants_for(t, "session", res).await,
        "grants_for 失败",
    )
    .into_iter()
    .find(|g| g.subject_id == alice)
    .unwrap_or_else(|| panic!("alice 的 editor 授权行必须存在"))
    .id;
    or_panic(w.book.revoke(t, alice_editor).await, "revoke 失败");
    assert!(
        w.session_relation(alice, res).await.is_none(),
        "授权行全部撤销后回落为无授权"
    );
    assert!(!or_panic(
        w.book.check(t, alice, "session", res, "viewer").await,
        "check 失败"
    ));
    or_panic(w.book.revoke(t, editor_id).await, "revoke 失败");
    assert!(w.session_relation(bob, res).await.is_none());
}

// ---------------------------------------------------------------------------
// 批③验收缺陷回归（QA 格②③ D1/D2 判定层面）：租户终态在授权簿整体出界——
// tenant_access / team_access / tenant_alive 三面同源 tenant_is_alive（硬删裁定
// 修订：存活 = status 1 启用 / 0 停用；已删租户行级消失，D2 用例改走物理删行）。
// ---------------------------------------------------------------------------

impl World {
    /// 停用/恢复翻转夹具（ActiveModel 直写，与路由面落库形态一致）。
    /// `users` = 受影响用户（与路由面 invalidate_tenant_users 的全员失效同语义——
    /// 判定集缓存 30s TTL，不失效则旧放行/拒绝滞后半个窗口；本用例锁「翻转后
    /// 判定即时」）。
    async fn set_tenant_disabled(&self, tenant: Uuid, disabled: bool, users: &[Uuid]) {
        let t = db_entities::tenants::Entity::find_by_id(tenant)
            .one(self.book.conn())
            .await
            .unwrap_or_else(|e| panic!("查租户失败: {e}"))
            .unwrap_or_else(|| panic!("租户 {tenant} 应存在"));
        let mut am: db_entities::tenants::ActiveModel = t.into();
        am.status = Set(if disabled { 0 } else { 1 });
        or_panic(am.update(self.book.conn()).await, "翻转租户终态失败");
        for u in users {
            or_panic(self.book.invalidate_user(*u).await, "缓存失效失败");
        }
    }

    /// 硬删夹具（硬删裁定后「已删」= 行级消失；按 TenantTeamService::delete_tenant
    /// 的子表先行拓扑模拟——成员行/团队随租户行级消失，判定天然出界）。
    /// `users` 语义同上。
    async fn hard_delete_tenant(&self, tenant: Uuid, users: &[Uuid]) {
        db_entities::team_members::Entity::delete_many()
            .filter(
                db_entities::team_members::Column::TeamId.is_in(
                    db_entities::teams::Entity::find()
                        .filter(db_entities::teams::Column::TenantId.eq(tenant))
                        .all(self.book.conn())
                        .await
                        .unwrap_or_else(|e| panic!("查团队失败: {e}"))
                        .into_iter()
                        .map(|t| t.id)
                        .collect::<Vec<_>>(),
                ),
            )
            .exec(self.book.conn())
            .await
            .unwrap_or_else(|e| panic!("删成员行失败: {e}"));
        db_entities::teams::Entity::delete_many()
            .filter(db_entities::teams::Column::TenantId.eq(tenant))
            .exec(self.book.conn())
            .await
            .unwrap_or_else(|e| panic!("删团队失败: {e}"));
        db_entities::tenants::Entity::delete_by_id(tenant)
            .exec(self.book.conn())
            .await
            .unwrap_or_else(|e| panic!("删租户失败: {e}"));
        for u in users {
            or_panic(self.book.invalidate_user(*u).await, "缓存失效失败");
        }
    }
}

/// QA D1/D2 判定层面：停用（status=0）租户与已删租户（硬删裁定后 = 行级消失）
/// 对成员整体出界——停用行在、判定 None；已删行无、租户作用域与团队作用域同时
/// None（团队视图不成为租户终态的旁路），创建者锚与普通成员同判；恢复后回到
/// 界内；tenant_alive 直查面与两作用域判定同源。
#[tokio::test]
async fn tenant_terminal_state_denies_tenant_and_team_scope() {
    let w = World::new().await;
    let member = w.user(w.tenant, false).await;
    w.in_team(w.team, member, w.team_member_role).await;
    let creator = w.user(w.tenant, false).await;
    w.set_creator(w.tenant, creator).await;
    // 存活基线：两臂（成员行 / 创建者锚）均在界
    assert!(
        or_panic(
            w.book.tenant_access(member, w.tenant).await,
            "tenant_access 失败"
        )
        .is_some(),
        "存活租户成员在界"
    );
    assert!(
        or_panic(w.book.team_access(member, w.team).await, "team_access 失败").is_some(),
        "存活租户团队成员在界"
    );
    assert!(
        or_panic(
            w.book.tenant_access(creator, w.tenant).await,
            "tenant_access 失败"
        )
        .is_some(),
        "存活租户创建者锚在界"
    );
    assert!(
        or_panic(w.book.tenant_alive(w.tenant).await, "tenant_alive 失败"),
        "存活租户 tenant_alive=true"
    );

    // D1：停用 → 租户/团队两作用域出界（成员与创建者同判；失效面=两臂全体——
    // 与路由面 invalidate_tenant_users 同语义）
    w.set_tenant_disabled(w.tenant, true, &[member, creator])
        .await;
    assert!(
        or_panic(
            w.book.tenant_access(member, w.tenant).await,
            "tenant_access 失败"
        )
        .is_none(),
        "停用租户成员出界（租户作用域）"
    );
    assert!(
        or_panic(w.book.team_access(member, w.team).await, "team_access 失败").is_none(),
        "停用租户团队作用域一并出界（旁路面封死）"
    );
    assert!(
        or_panic(
            w.book.tenant_access(creator, w.tenant).await,
            "tenant_access 失败"
        )
        .is_none(),
        "停用租户创建者锚同出界"
    );
    assert!(
        !or_panic(w.book.tenant_alive(w.tenant).await, "tenant_alive 失败"),
        "停用租户 tenant_alive=false"
    );

    // 恢复 → 回界（停用/恢复数据通路双向）
    w.set_tenant_disabled(w.tenant, false, &[member, creator])
        .await;
    assert!(
        or_panic(
            w.book.tenant_access(member, w.tenant).await,
            "tenant_access 失败"
        )
        .is_some(),
        "恢复后成员回界"
    );

    // D2：硬删 → 两作用域出界（行级消失：租户行/成员行随删，判定与不存在同语义）
    w.hard_delete_tenant(w.tenant, &[member, creator]).await;
    assert!(
        or_panic(
            w.book.tenant_access(member, w.tenant).await,
            "tenant_access 失败"
        )
        .is_none(),
        "已删租户成员出界（租户作用域）"
    );
    assert!(
        or_panic(w.book.team_access(member, w.team).await, "team_access 失败").is_none(),
        "已删租户团队作用域一并出界"
    );
    assert!(
        !or_panic(w.book.tenant_alive(w.tenant).await, "tenant_alive 失败"),
        "已删租户 tenant_alive=false"
    );
}
