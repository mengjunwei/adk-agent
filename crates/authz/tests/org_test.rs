//! 组织管理服务行为测试（组织与权限基座 spec §2.1 服务层约束、§5.4 错误码）：建租户的
//! 原子性与内置角色播种、成员层级与角色 scope 一致性、最后一个租户管理员保护、内置
//! 角色拒改拒删、被引用角色拒删、移除租户成员连带清理团队、写操作后判定即时生效。
//! 全程离线（内存 SQLite + 进程内 MemoryCache）。测试体内不用 unwrap()/expect()。
use authz::perms::{self, PermKind, RoleScope};
use authz::{GrantsBook, TenantTeamService, Scope};
use kv_memory::MemoryCache;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
use std::sync::Arc;
use util::ErrorCode;
use uuid::Uuid;

fn or_panic<T, E: std::fmt::Display>(r: Result<T, E>, what: &str) -> T {
    r.unwrap_or_else(|e| panic!("{what}: {e}"))
}

fn owned(codes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = codes.iter().map(|c| c.to_string()).collect();
    v.sort();
    v
}

/// 期望组织域错误（4700 段）且码精确。
fn expect_org<T>(r: Result<T, util::AppError>, code: i32, what: &str) {
    match r {
        Err(util::AppError::Org(actual, message)) => {
            assert_eq!(actual, code, "{what}：{message}");
            assert!(!message.is_empty(), "{what}：错误消息不得为空");
        }
        Err(e) => panic!("{what}：期望 Org({code})，实际 {e:?}"),
        Ok(_) => panic!("{what}：期望失败（Org {code}），实际成功"),
    }
}

/// 期望参数错误（1001）。
fn expect_invalid<T>(r: Result<T, util::AppError>, what: &str) {
    match r {
        Err(util::AppError::Invalid(m)) => assert!(!m.is_empty(), "{what}：错误消息不得为空"),
        Err(e) => panic!("{what}：期望 Invalid，实际 {e:?}"),
        Ok(_) => panic!("{what}：期望参数错误，实际成功"),
    }
}

/// 期望资源不存在（3002）。
fn expect_not_found<T>(r: Result<T, util::AppError>, what: &str) {
    match r {
        Err(util::AppError::NotFound) => {}
        Err(e) => panic!("{what}：期望 NotFound，实际 {e:?}"),
        Ok(_) => panic!("{what}：期望 NotFound，实际成功"),
    }
}

struct Fixture {
    svc: TenantTeamService,
    book: Arc<GrantsBook>,
    /// 夹具用户的 `users.tenant_id` 落点（用户全局化之前该列仍必填）。
    home: Uuid,
}

impl Fixture {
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
        let book = Arc::new(GrantsBook::new(
            db.clone(),
            Arc::new(MemoryCache::<String, String>::new(1024)),
        ));
        let svc = TenantTeamService::new(db.clone(), book.clone());
        let home = or_panic(
            svc.init_tenant("home", None).await,
            "init_tenant(home) 失败",
        )
        .id;
        Self { svc, book, home }
    }

    async fn user(&self, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        or_panic(
            db_entities::users::ActiveModel {
                id: Set(id),
                username: Set(Some(name.into())),
                deleted_username: Set(None),
                password_hash: Set("x".into()),
                display_name: Set(name.into()),
                is_platform_admin: Set(false),
                created_at: Set(chrono::Utc::now()),
                deleted_at: Set(None),
                disabled_at: Set(None),
            }
            .insert(self.book.conn())
            .await,
            "插入 users 失败",
        );
        id
    }

    /// 带首个管理员的租户：返回 (tenant_id, admin_user_id)。
    async fn tenant(&self, name: &str, admin_name: &str) -> (Uuid, Uuid) {
        let admin = self.user(admin_name).await;
        let tenant = or_panic(
            self.svc.init_tenant(name, Some((admin, admin))).await,
            "init_tenant 失败",
        );
        (tenant.id, admin)
    }

    async fn role(&self, tenant: Uuid, code: &str) -> authz::tenant_team::RoleRow {
        let roles = or_panic(self.svc.list_roles(tenant, None).await, "list_roles 失败");
        roles
            .into_iter()
            .find(|r| r.code == code)
            .unwrap_or_else(|| panic!("租户 {tenant} 缺少角色 {code}"))
    }

    async fn team(&self, tenant: Uuid, name: &str, actor: Uuid) -> Uuid {
        or_panic(
            self.svc.create_team(tenant, name, actor).await,
            "create_team 失败",
        )
        .id
    }

    async fn has(&self, user: Uuid, scope: &Scope, code: &str) -> bool {
        or_panic(
            self.book.has_perm(user, false, scope, code).await,
            "has_perm 失败",
        )
    }

    async fn is_member(&self, user: Uuid, team: Uuid) -> bool {
        or_panic(self.book.team_access(user, team).await, "team_access 失败")
            .is_some_and(|a| a.is_member)
    }

    fn conn(&self) -> &sea_orm::DatabaseConnection {
        self.book.conn()
    }
}

#[tokio::test]
async fn init_tenant_seeds_builtin_roles_and_default_team() {
    let f = Fixture::new().await;
    let admin = f.user("admin").await;
    let tenant = or_panic(
        f.svc.init_tenant("acme", Some((admin, admin))).await,
        "init_tenant 失败",
    );

    // 四个内置角色：显示名 / scope / 权限集与常量一致，菜单码与资源码分列
    let roles = or_panic(f.svc.list_roles(tenant.id, None).await, "list_roles 失败");
    assert_eq!(roles.len(), 4, "恰好四个内置角色");
    for def in perms::BUILTIN_ROLES {
        let row = roles
            .iter()
            .find(|r| r.code == def.code)
            .unwrap_or_else(|| panic!("缺少内置角色 {}", def.code));
        assert!(row.builtin, "{} 必须标记为内置", def.code);
        assert_eq!(row.name, def.name);
        assert_eq!(row.scope, def.scope);
        let mut all = row.menu_perms.clone();
        all.extend(row.resource_perms.iter().cloned());
        all.sort();
        assert_eq!(all, owned(def.perms), "{} 的权限集", def.code);
        for code in &row.menu_perms {
            assert_eq!(
                perms::def(code).map(|d| d.kind),
                Some(PermKind::Menu),
                "{code}"
            );
        }
        for code in &row.resource_perms {
            assert_eq!(
                perms::def(code).map(|d| d.kind),
                Some(PermKind::Resource),
                "{code}"
            );
        }
    }
    assert!(
        f.role(tenant.id, "tenant_member")
            .await
            .resource_perms
            .is_empty(),
        "租户成员是无权限的基础角色"
    );

    // 默认团队：每个租户一个，创建人为首个管理员
    let team = or_panic(
        f.svc.default_team_of(tenant.id).await,
        "default_team_of 失败",
    );
    let teams = or_panic(f.svc.list_teams(tenant.id).await, "list_teams 失败");
    assert_eq!(teams.len(), 1);
    assert_eq!(
        (
            teams[0].id,
            teams[0].name.as_str(),
            teams[0].tenant_id,
            teams[0].created_by
        ),
        (team, "默认团队", tenant.id, admin)
    );

    // 首个管理员 = 租户管理员 + 默认团队的团队管理员；不是平台管理员
    assert!(
        f.has(admin, &Scope::Tenant(tenant.id), perms::TEAM_MANAGE)
            .await
    );
    assert!(
        !f.has(admin, &Scope::Tenant(tenant.id), perms::TENANT_MANAGE)
            .await
    );
    assert!(
        f.has(admin, &Scope::Team(team), perms::PROVIDER_MANAGE)
            .await
    );
    assert!(f.is_member(admin, team).await);

    let tenant_members = or_panic(
        f.svc.list_tenant_members(tenant.id).await,
        "list_tenant_members 失败",
    );
    assert_eq!(tenant_members.len(), 1);
    assert_eq!(
        (
            tenant_members[0].user_id,
            tenant_members[0].role_code.as_str()
        ),
        (admin, "tenant_admin")
    );
    assert_eq!(tenant_members[0].username.as_deref(), Some("admin"));
    assert_eq!(tenant_members[0].display_name, "admin");
    assert_eq!(tenant_members[0].role_name, "租户管理员");
    let team_members = or_panic(
        f.svc.list_team_members(team).await,
        "list_team_members 失败",
    );
    assert_eq!(team_members.len(), 1);
    assert_eq!(
        (team_members[0].user_id, team_members[0].role_code.as_str()),
        (admin, "team_admin")
    );

    // list_roles 按 scope 过滤
    assert_eq!(
        or_panic(
            f.svc.list_roles(tenant.id, Some(RoleScope::Team)).await,
            "list_roles 失败"
        )
        .len(),
        2
    );
    assert_eq!(
        or_panic(
            f.svc.list_roles(tenant.id, Some(RoleScope::Tenant)).await,
            "list_roles 失败"
        )
        .len(),
        2
    );
}

#[tokio::test]
async fn init_tenant_twice_is_distinct_tenants() {
    let f = Fixture::new().await;
    let (a, admin_a) = f.tenant("acme", "alice").await;
    let (b, admin_b) = f.tenant("acme", "bob").await;
    assert_ne!(a, b, "同名租户是两个租户");
    assert_ne!(
        or_panic(f.svc.default_team_of(a).await, "default_team_of 失败"),
        or_panic(f.svc.default_team_of(b).await, "default_team_of 失败")
    );
    let listed = or_panic(f.svc.list_tenants().await, "list_tenants 失败");
    assert_eq!(listed.iter().filter(|t| t.name == "acme").count(), 2);

    // 角色按租户隔离：同名内置角色是不同的行
    let (ra, rb) = (f.role(a, "team_admin").await, f.role(b, "team_admin").await);
    assert_ne!(ra.id, rb.id);

    // A、B 的管理员互相对对方租户没有任何权限；B 的角色挂不到 A 的团队
    assert!(!f.has(admin_a, &Scope::Tenant(b), perms::TEAM_MANAGE).await);
    assert!(!f.has(admin_b, &Scope::Tenant(a), perms::TEAM_MANAGE).await);
    assert!(
        or_panic(
            f.book.team_access(admin_a, f.default_team(b).await).await,
            "team_access 失败"
        )
        .is_none()
    );
    let stranger = f.user("carol").await;
    or_panic(
        f.svc
            .add_tenant_member(a, stranger, "tenant_member", admin_a)
            .await,
        "add_tenant_member 失败",
    );
    expect_not_found(
        f.svc
            .add_team_member(f.default_team(a).await, stranger, rb.id, admin_a)
            .await,
        "他租户角色挂到本租户团队",
    );
}

#[tokio::test]
async fn grant_tenant_admin_joins_tenant_and_default_team() {
    let f = Fixture::new().await;
    // 不带管理员的租户（bootstrap / 配对的形态：先有租户，后指派管理员）
    let tenant = or_panic(f.svc.init_tenant("acme", None).await, "init_tenant 失败");
    let admin = f.user("admin").await;
    or_panic(
        f.svc.grant_tenant_admin(tenant.id, admin, admin).await,
        "grant_tenant_admin 失败",
    );
    assert!(
        f.has(admin, &Scope::Tenant(tenant.id), perms::TEAM_MANAGE)
            .await
    );
    let team = f.default_team(tenant.id).await;
    assert!(
        f.is_member(admin, team).await,
        "同时成为默认团队的团队管理员"
    );
    assert!(
        f.has(admin, &Scope::Team(team), perms::PROVIDER_MANAGE)
            .await
    );

    // 已是租户成员（任何角色）不能再「授予」——调整角色走 set_tenant_member_role
    expect_invalid(
        f.svc.grant_tenant_admin(tenant.id, admin, admin).await,
        "重复授予租户管理员",
    );
    let bob = f.user("bob").await;
    or_panic(
        f.svc
            .add_tenant_member(tenant.id, bob, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );
    expect_invalid(
        f.svc.grant_tenant_admin(tenant.id, bob, admin).await,
        "已是普通成员",
    );
    assert!(
        !f.has(bob, &Scope::Tenant(tenant.id), perms::TEAM_MANAGE)
            .await
    );

    // 授予后「最后一个租户管理员」保护随之生效
    expect_org(
        f.svc.remove_tenant_member(tenant.id, admin).await,
        ErrorCode::LAST_TENANT_ADMIN,
        "移除刚授予的唯一租户管理员",
    );
    // 不存在的用户 / 租户 → NotFound
    expect_not_found(
        f.svc
            .grant_tenant_admin(tenant.id, Uuid::now_v7(), admin)
            .await,
        "授予不存在的用户",
    );
    expect_not_found(
        f.svc
            .grant_tenant_admin(Uuid::now_v7(), f.user("carol").await, admin)
            .await,
        "授予不存在的租户",
    );
}

#[tokio::test]
async fn ensure_tenant_roles_is_idempotent() {
    let f = Fixture::new().await;
    // 旁路建的租户（没有内置角色）：直接插 tenants 行
    let raw = Uuid::now_v7();
    or_panic(
        db_entities::tenants::ActiveModel {
            id: Set(raw),
            name: Set("legacy".into()),
            brand_ref: Set(None),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(f.conn())
        .await,
        "插入 tenants 失败",
    );
    assert!(or_panic(f.svc.list_roles(raw, None).await, "list_roles 失败").is_empty());
    or_panic(
        f.svc.ensure_tenant_roles(raw).await,
        "ensure_tenant_roles 失败",
    );
    let after = or_panic(f.svc.list_roles(raw, None).await, "list_roles 失败");
    assert_eq!(after.len(), 4, "补齐四个内置角色");
    assert!(after.iter().all(|r| r.builtin));
    let before = f.snapshot().await;
    or_panic(
        f.svc.ensure_tenant_roles(raw).await,
        "ensure_tenant_roles 重入失败",
    );
    assert_eq!(f.snapshot().await, before, "重入不新增任何行");
    // 不存在的租户 → NotFound，且不落角色行
    expect_not_found(
        f.svc.ensure_tenant_roles(Uuid::now_v7()).await,
        "补齐不存在的租户",
    );
    assert_eq!(f.snapshot().await, before);
}

#[tokio::test]
async fn init_tenant_is_atomic() {
    let f = Fixture::new().await;
    let before = f.snapshot().await;
    // 管理员用户不存在：成员行外键失败，建租户必须整体回滚
    let missing = Uuid::now_v7();
    let ghost = f.svc.init_tenant("ghost", Some((missing, missing))).await;
    assert!(ghost.is_err(), "管理员不存在时建租户必须失败");
    assert_eq!(
        f.snapshot().await,
        before,
        "租户 / 角色 / 角色权限 / 团队行全部回滚"
    );
}

#[tokio::test]
async fn team_requires_tenant_member() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let team_member_role = f.role(a, "team_member").await.id;
    let carol = f.user("carol").await;

    // 顺序必须是：先进租户，再进团队
    expect_org(
        f.svc
            .add_team_member(team, carol, team_member_role, admin)
            .await,
        ErrorCode::NOT_TENANT_MEMBER,
        "非租户成员进团队",
    );
    assert!(!f.is_member(carol, team).await);

    or_panic(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );
    assert!(
        or_panic(f.book.tenant_access(carol, a).await, "tenant_access 失败").is_some(),
        "加租户成员即时生效"
    );
    assert!(
        !f.is_member(carol, team).await,
        "加租户成员不自动进默认团队"
    );

    or_panic(
        f.svc
            .add_team_member(team, carol, team_member_role, admin)
            .await,
        "add_team_member 失败",
    );
    assert!(f.is_member(carol, team).await, "加团队成员即时生效");
    assert!(
        f.has(carol, &Scope::Team(team), perms::SESSION_CREATE)
            .await
    );
    let rows = or_panic(
        f.svc.list_team_members(team).await,
        "list_team_members 失败",
    );
    assert_eq!(rows.len(), 2);
    let row = rows
        .iter()
        .find(|r| r.user_id == carol)
        .unwrap_or_else(|| panic!("carol 必须在团队成员列表里"));
    assert_eq!(
        (row.role_id, row.role_code.as_str(), row.username.as_deref()),
        (team_member_role, "team_member", Some("carol"))
    );

    // 重复添加是参数错误
    expect_invalid(
        f.svc
            .add_team_member(team, carol, team_member_role, admin)
            .await,
        "重复加团队成员",
    );

    // 重复加租户成员同理
    expect_invalid(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin)
            .await,
        "重复加租户成员",
    );
}

#[tokio::test]
async fn add_team_member_rejects_outsider() {
    let f = Fixture::new().await;
    let (a, admin_a) = f.tenant("acme", "alice").await;
    let (b, admin_b) = f.tenant("corp", "bob").await;
    let team_a = f.default_team(a).await;
    let team_member_role = f.role(a, "team_member").await.id;

    // 完全无成员关系的用户
    expect_org(
        f.svc
            .add_team_member(team_a, f.user("mallory").await, team_member_role, admin_a)
            .await,
        ErrorCode::NOT_TENANT_MEMBER,
        "无成员关系用户进团队",
    );
    // 前置：bob 确是 corp 的租户管理员；他租户的管理员也不是本租户成员
    assert!(f.has(admin_b, &Scope::Tenant(b), perms::TEAM_MANAGE).await);
    expect_org(
        f.svc
            .add_team_member(team_a, admin_b, team_member_role, admin_a)
            .await,
        ErrorCode::NOT_TENANT_MEMBER,
        "他租户成员进团队",
    );
    assert!(
        or_panic(
            f.book.team_access(admin_b, team_a).await,
            "team_access 失败"
        )
        .is_none()
    );
}

#[tokio::test]
async fn role_scope_must_match_assignment_level() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let (tenant_admin, tenant_member, team_admin, team_member) = (
        f.role(a, "tenant_admin").await.id,
        f.role(a, "tenant_member").await.id,
        f.role(a, "team_admin").await.id,
        f.role(a, "team_member").await.id,
    );
    let carol = f.user("carol").await;
    or_panic(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );

    // 团队级角色挂到租户成员行 / 租户级角色挂到团队成员行：一律拒绝，且不落行
    let dave = f.user("dave").await;
    expect_invalid(
        f.svc.add_tenant_member(a, dave, "team_admin", admin).await,
        "团队级角色挂到租户成员行",
    );
    assert!(
        or_panic(f.book.tenant_access(dave, a).await, "tenant_access 失败").is_none(),
        "被拒的分配不得落行"
    );
    expect_invalid(
        f.svc
            .add_team_member(team, carol, tenant_admin, admin)
            .await,
        "租户级角色挂到团队成员行",
    );
    assert!(!f.is_member(carol, team).await);

    // 改角色同样校验
    or_panic(
        f.svc.add_team_member(team, carol, team_member, admin).await,
        "add_team_member 失败",
    );
    expect_invalid(
        f.svc.set_team_member_role(team, carol, tenant_member).await,
        "把团队成员改成租户级角色",
    );
    expect_invalid(
        f.svc.set_tenant_member_role(a, carol, "team_member").await,
        "把租户成员改成团队级角色",
    );
    // 改成正确层级的角色成功
    or_panic(
        f.svc.set_team_member_role(team, carol, team_admin).await,
        "set_team_member_role 失败",
    );
    assert!(
        f.has(carol, &Scope::Team(team), perms::PROVIDER_MANAGE)
            .await,
        "改角色即时生效"
    );
}

#[tokio::test]
async fn last_tenant_admin_protected() {
    let f = Fixture::new().await;
    let (a, alice) = f.tenant("acme", "alice").await;
    expect_org(
        f.svc.remove_tenant_member(a, alice).await,
        ErrorCode::LAST_TENANT_ADMIN,
        "移除最后一个租户管理员",
    );
    expect_org(
        f.svc
            .set_tenant_member_role(a, alice, "tenant_member")
            .await,
        ErrorCode::LAST_TENANT_ADMIN,
        "降级最后一个租户管理员",
    );
    assert!(
        f.has(alice, &Scope::Tenant(a), perms::TEAM_MANAGE).await,
        "被拒的操作不改变现状"
    );

    // 团队管理员身份不算数：bob 是默认团队的 team_admin，仍不能让 alice 降级
    let bob = f.user("bob").await;
    or_panic(
        f.svc
            .add_tenant_member(a, bob, "tenant_member", alice)
            .await,
        "add_tenant_member 失败",
    );
    let team = f.default_team(a).await;
    let team_admin = f.role(a, "team_admin").await.id;
    or_panic(
        f.svc.add_team_member(team, bob, team_admin, alice).await,
        "add_team_member 失败",
    );
    expect_org(
        f.svc
            .set_tenant_member_role(a, alice, "tenant_member")
            .await,
        ErrorCode::LAST_TENANT_ADMIN,
        "只有团队管理员时不放行降级",
    );

    // 有第二个租户管理员后可以移除 / 降级
    or_panic(
        f.svc.set_tenant_member_role(a, bob, "tenant_admin").await,
        "set_tenant_member_role 失败",
    );
    or_panic(
        f.svc.remove_tenant_member(a, alice).await,
        "remove_tenant_member 失败",
    );
    let left = or_panic(
        f.svc.list_tenant_members(a).await,
        "list_tenant_members 失败",
    );
    assert_eq!(left.len(), 1);
    assert_eq!(
        (left[0].user_id, left[0].role_code.as_str()),
        (bob, "tenant_admin")
    );
    assert!(or_panic(f.book.tenant_access(alice, a).await, "tenant_access 失败").is_none());
    // 只剩 bob：再次保护
    expect_org(
        f.svc.set_tenant_member_role(a, bob, "tenant_member").await,
        ErrorCode::LAST_TENANT_ADMIN,
        "降级新的最后一个租户管理员",
    );
}

#[tokio::test]
async fn builtin_role_is_immutable() {
    let f = Fixture::new().await;
    let (a, _) = f.tenant("acme", "alice").await;
    for code in [
        perms::TENANT_ADMIN,
        perms::TENANT_MEMBER,
        perms::TEAM_ADMIN,
        perms::TEAM_MEMBER,
    ] {
        let role = f.role(a, code).await;
        expect_org(
            f.svc.update_role(a, role.id, Some("改名"), None).await,
            ErrorCode::BUILTIN_ROLE_IMMUTABLE,
            "改内置角色显示名",
        );
        expect_org(
            f.svc
                .update_role(a, role.id, None, Some(&[perms::AUDIT_READ.to_string()]))
                .await,
            ErrorCode::BUILTIN_ROLE_IMMUTABLE,
            "改内置角色权限集",
        );
        expect_org(
            f.svc.delete_role(a, role.id).await,
            ErrorCode::BUILTIN_ROLE_IMMUTABLE,
            "删内置角色",
        );
        let after = f.role(a, code).await;
        assert_eq!(
            (after.name, after.id),
            (role.name, role.id),
            "内置角色原样保留"
        );
    }
}

#[tokio::test]
async fn role_in_use_cannot_be_deleted() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let auditor = f
        .create_role(
            a,
            "auditor",
            "审计员",
            RoleScope::Tenant,
            &[perms::AUDIT_READ],
        )
        .await;
    let carol = f.user("carol").await;
    or_panic(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );
    or_panic(
        f.svc.set_tenant_member_role(a, carol, "auditor").await,
        "set_tenant_member_role 失败",
    );
    expect_org(
        f.svc.delete_role(a, auditor.id).await,
        ErrorCode::ROLE_IN_USE,
        "删除仍被租户成员引用的角色",
    );

    // 团队级角色同理
    let ops = f
        .create_role(a, "ops", "运维", RoleScope::Team, &[perms::PROVIDER_READ])
        .await;
    or_panic(
        f.svc.add_team_member(team, carol, ops.id, admin).await,
        "add_team_member 失败",
    );
    expect_org(
        f.svc.delete_role(a, ops.id).await,
        ErrorCode::ROLE_IN_USE,
        "删除仍被团队成员引用的角色",
    );

    // 解除引用后可删，权限关联一并清除
    or_panic(
        f.svc.remove_team_member(team, carol).await,
        "remove_team_member 失败",
    );
    or_panic(f.svc.delete_role(a, ops.id).await, "delete_role(ops) 失败");
    or_panic(
        f.svc.remove_tenant_member(a, carol).await,
        "remove_tenant_member 失败",
    );
    or_panic(
        f.svc.delete_role(a, auditor.id).await,
        "delete_role(auditor) 失败",
    );
    let remaining = db_entities::role_permissions::Entity::find()
        .filter(db_entities::role_permissions::Column::RoleId.is_in([ops.id, auditor.id]))
        .all(f.conn())
        .await;
    assert!(
        or_panic(remaining, "查询 role_permissions 失败").is_empty(),
        "删角色必须连带清除权限关联"
    );
    // 删不存在的角色 / 他租户的角色 → NotFound
    let (b, _) = f.tenant("corp", "bob").await;
    let foreign = f
        .create_role(b, "foreign", "外部", RoleScope::Team, &[perms::SKILL_READ])
        .await;
    expect_not_found(f.svc.delete_role(a, foreign.id).await, "删他租户角色");
}

#[tokio::test]
async fn custom_role_rejects_platform_code() {
    let f = Fixture::new().await;
    let (a, _) = f.tenant("acme", "alice").await;
    for scope in [RoleScope::Tenant, RoleScope::Team] {
        expect_invalid(
            f.svc
                .create_role(
                    a,
                    "boss",
                    "越权",
                    scope,
                    &[perms::TENANT_MANAGE.to_string()],
                )
                .await,
            "租户角色持平台资源码",
        );
        expect_invalid(
            f.svc
                .create_role(
                    a,
                    "boss",
                    "越权",
                    scope,
                    &[perms::MENU_PLATFORM.to_string()],
                )
                .await,
            "租户角色持平台菜单码",
        );
    }
    // 目录外的码也不行
    expect_invalid(
        f.svc
            .create_role(
                a,
                "legacy",
                "旧码",
                RoleScope::Tenant,
                &["org:manage".to_string()],
            )
            .await,
        "持目录外的码",
    );
    assert!(
        or_panic(f.svc.list_roles(a, None).await, "list_roles 失败").len() == 4,
        "被拒的角色不得落行"
    );
}

#[tokio::test]
async fn team_scope_role_rejects_tenant_code() {
    let f = Fixture::new().await;
    let (a, _) = f.tenant("acme", "alice").await;
    for code in [
        perms::TEAM_MANAGE,
        perms::MEMBER_MANAGE,
        perms::ROLE_MANAGE,
        perms::AUDIT_READ,
        perms::MENU_TEAMS,
    ] {
        expect_invalid(
            f.svc
                .create_role(a, "writer", "写入者", RoleScope::Team, &[code.to_string()])
                .await,
            "团队级角色持租户级码 {code}",
        );
    }
    // 合法：团队级角色持团队级码（资源码 + 菜单码）
    let row = f
        .create_role(
            a,
            "writer",
            "写入者",
            RoleScope::Team,
            &[perms::PROVIDER_MANAGE, perms::MENU_SESSIONS],
        )
        .await;
    assert_eq!(row.scope, RoleScope::Team);
    assert!(!row.builtin);
    assert_eq!(row.resource_perms, [perms::PROVIDER_MANAGE.to_string()]);
    assert_eq!(row.menu_perms, [perms::MENU_SESSIONS.to_string()]);
    // 合法：租户级角色可以同时持租户级码与团队级码
    let row = f
        .create_role(
            a,
            "ops",
            "运维",
            RoleScope::Tenant,
            &[perms::AUDIT_READ, perms::PROVIDER_READ],
        )
        .await;
    assert_eq!(row.scope, RoleScope::Tenant);
    assert_eq!(
        row.resource_perms,
        owned(&[perms::AUDIT_READ, perms::PROVIDER_READ])
    );

    // code 命名与唯一性
    for bad in ["", "Bad Code", "a:b", "角色"] {
        expect_invalid(
            f.svc.create_role(a, bad, "x", RoleScope::Team, &[]).await,
            "非法角色 code {bad:?}",
        );
    }
    expect_invalid(
        f.svc
            .create_role(a, "writer", "重复", RoleScope::Team, &[])
            .await,
        "同租户角色 code 重复",
    );
    expect_invalid(
        f.svc
            .create_role(a, "ops", "跨 scope 重复", RoleScope::Team, &[])
            .await,
        "同租户角色 code 重复（不同 scope）",
    );
    expect_invalid(
        f.svc
            .create_role(a, "blank", "", RoleScope::Team, &[])
            .await,
        "显示名为空",
    );
    // 自定义角色不得占用内置角色的 code
    expect_invalid(
        f.svc
            .create_role(a, "team_admin", "山寨管理员", RoleScope::Team, &[])
            .await,
        "自定义角色占用内置角色 code",
    );
}

#[tokio::test]
async fn remove_tenant_member_cleans_teams() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let (default_team, team_member_role) =
        (f.default_team(a).await, f.role(a, "team_member").await.id);
    let second = f.team(a, "二组", admin).await;
    let carol = f.user("carol").await;
    or_panic(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );
    or_panic(
        f.svc
            .add_team_member(default_team, carol, team_member_role, admin)
            .await,
        "add_team_member 失败",
    );
    or_panic(
        f.svc
            .add_team_member(second, carol, team_member_role, admin)
            .await,
        "add_team_member 失败",
    );
    assert!(f.is_member(carol, default_team).await && f.is_member(carol, second).await);

    or_panic(
        f.svc.remove_tenant_member(a, carol).await,
        "remove_tenant_member 失败",
    );
    assert!(or_panic(f.book.tenant_access(carol, a).await, "tenant_access 失败").is_none());
    assert!(
        !f.is_member(carol, default_team).await,
        "本租户全部团队的成员关系一并清除"
    );
    assert!(!f.is_member(carol, second).await);
    assert!(
        or_panic(
            f.svc.list_team_members(second).await,
            "list_team_members 失败"
        )
        .is_empty(),
        "二组只有 carol，移除后应为空"
    );
    expect_not_found(f.svc.remove_tenant_member(a, carol).await, "重复移除");

    // 团队成员可以单独移除，租户成员身份保留
    let dave = f.user("dave").await;
    or_panic(
        f.svc
            .add_tenant_member(a, dave, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );
    or_panic(
        f.svc
            .add_team_member(second, dave, team_member_role, admin)
            .await,
        "add_team_member 失败",
    );
    or_panic(
        f.svc.remove_team_member(second, dave).await,
        "remove_team_member 失败",
    );
    assert!(!f.is_member(dave, second).await);
    assert!(or_panic(f.book.tenant_access(dave, a).await, "tenant_access 失败").is_some());
    expect_not_found(
        f.svc.remove_team_member(second, dave).await,
        "重复移除团队成员",
    );
}

#[tokio::test]
async fn role_update_invalidates_members() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let tenant = Scope::Tenant(a);
    let team_scope = Scope::Team(team);

    // 租户级角色：两名持有者都缓存了旧权限集
    let auditor = f
        .create_role(
            a,
            "auditor",
            "审计员",
            RoleScope::Tenant,
            &[perms::AUDIT_READ],
        )
        .await;
    let (carol, dave) = (f.user("carol").await, f.user("dave").await);
    for u in [carol, dave] {
        or_panic(
            f.svc.add_tenant_member(a, u, "auditor", admin).await,
            "add_tenant_member 失败",
        );
        assert!(f.has(u, &tenant, perms::AUDIT_READ).await);
    }
    or_panic(
        f.svc
            .update_role(
                a,
                auditor.id,
                Some("审计"),
                Some(&[perms::RULES_MANAGE.to_string()]),
            )
            .await,
        "update_role 失败",
    );
    for u in [carol, dave] {
        assert!(
            !f.has(u, &tenant, perms::AUDIT_READ).await,
            "旧权限即时失效"
        );
        assert!(
            f.has(u, &tenant, perms::RULES_MANAGE).await,
            "新权限即时生效"
        );
    }
    let updated = or_panic(f.svc.list_roles(a, None).await, "list_roles 失败")
        .into_iter()
        .find(|r| r.id == auditor.id)
        .unwrap_or_else(|| panic!("角色必须仍在"));
    assert_eq!(
        (updated.name.as_str(), updated.resource_perms.clone()),
        ("审计", vec![perms::RULES_MANAGE.to_string()])
    );

    // 团队级角色同理
    let ops = f
        .create_role(a, "ops", "运维", RoleScope::Team, &[perms::PROVIDER_READ])
        .await;
    or_panic(
        f.svc.add_team_member(team, carol, ops.id, admin).await,
        "add_team_member 失败",
    );
    assert!(f.has(carol, &team_scope, perms::PROVIDER_READ).await);
    or_panic(
        f.svc
            .update_role(a, ops.id, None, Some(&[perms::PROVIDER_MANAGE.to_string()]))
            .await,
        "update_role 失败",
    );
    assert!(
        !f.has(carol, &team_scope, perms::PROVIDER_READ).await,
        "旧权限即时失效"
    );
    assert!(
        f.has(carol, &team_scope, perms::PROVIDER_MANAGE).await,
        "新权限即时生效"
    );

    // 只改显示名不动权限集
    or_panic(
        f.svc.update_role(a, ops.id, Some("运维组"), None).await,
        "update_role 失败",
    );
    assert!(f.has(carol, &team_scope, perms::PROVIDER_MANAGE).await);

    // 改权限集仍受 scope 约束
    expect_invalid(
        f.svc
            .update_role(a, ops.id, None, Some(&[perms::TEAM_MANAGE.to_string()]))
            .await,
        "团队级角色改出租户级码",
    );
    expect_not_found(
        f.svc.update_role(a, Uuid::now_v7(), Some("x"), None).await,
        "改不存在的角色",
    );
}

#[tokio::test]
async fn membership_changes_take_effect_immediately() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let team_scope = Scope::Team(team);
    let (team_member, team_admin) = (
        f.role(a, "team_member").await.id,
        f.role(a, "team_admin").await.id,
    );
    let carol = f.user("carol").await;
    // 先读过一次（缓存「不在团队内」）
    assert!(!f.has(carol, &team_scope, perms::SESSION_CREATE).await);

    or_panic(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );
    or_panic(
        f.svc.add_team_member(team, carol, team_member, admin).await,
        "add_team_member 失败",
    );
    assert!(
        f.has(carol, &team_scope, perms::SESSION_CREATE).await,
        "加入后立即生效"
    );
    assert!(!f.has(carol, &team_scope, perms::PROVIDER_MANAGE).await);

    or_panic(
        f.svc.set_team_member_role(team, carol, team_admin).await,
        "set_team_member_role 失败",
    );
    assert!(
        f.has(carol, &team_scope, perms::PROVIDER_MANAGE).await,
        "升为团队管理员立即生效"
    );

    or_panic(
        f.svc.remove_team_member(team, carol).await,
        "remove_team_member 失败",
    );
    assert!(
        !f.has(carol, &team_scope, perms::SESSION_CREATE).await,
        "移除后立即失效"
    );
}

#[tokio::test]
async fn archived_team_is_closed() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.team(a, "二组", admin).await;
    let carol = f.user("carol").await;
    or_panic(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin)
            .await,
        "add_tenant_member 失败",
    );
    or_panic(
        f.svc
            .add_team_member(team, carol, f.role(a, "team_member").await.id, admin)
            .await,
        "add_team_member 失败",
    );
    assert!(f.is_member(carol, team).await);

    or_panic(
        f.svc.update_team(a, team, None, Some(true)).await,
        "归档失败",
    );
    assert!(
        or_panic(f.book.team_access(carol, team).await, "team_access 失败").is_none(),
        "归档后成员立即失去准入"
    );
    assert!(
        !f.has(carol, &Scope::Team(team), perms::SESSION_CREATE)
            .await
    );
    assert!(
        or_panic(f.svc.list_teams(a).await, "list_teams 失败")
            .iter()
            .all(|t| t.id != team),
        "归档团队不出现在团队列表"
    );
    expect_not_found(
        f.svc
            .add_team_member(team, admin, f.role(a, "team_admin").await.id, admin)
            .await,
        "向归档团队加成员",
    );

    // 恢复归档后准入回来
    or_panic(
        f.svc.update_team(a, team, None, Some(false)).await,
        "恢复失败",
    );
    assert!(f.is_member(carol, team).await);
    assert_eq!(
        or_panic(f.svc.list_teams(a).await, "list_teams 失败").len(),
        2,
        "默认团队 + 二组"
    );

    // 他租户改不到本租户的团队
    let (b, _) = f.tenant("corp", "bob").await;
    expect_not_found(
        f.svc.update_team(b, team, Some("篡改"), None).await,
        "跨租户改团队",
    );
}

#[tokio::test]
async fn team_name_unique_within_tenant() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let one = f.team(a, "一组", admin).await;
    expect_invalid(f.svc.create_team(a, "一组", admin).await, "同租户重名");
    expect_invalid(
        f.svc.create_team(a, "默认团队", admin).await,
        "与默认团队重名",
    );
    for bad in ["", "   "] {
        expect_invalid(f.svc.create_team(a, bad, admin).await, "非法团队名");
    }
    // 他租户可以同名
    let (b, admin_b) = f.tenant("corp", "bob").await;
    let one_b = f.team(b, "一组", admin_b).await;
    assert_ne!(one, one_b);

    // 改名：重名拒绝，原名保留
    let two = f.team(a, "二组", admin).await;
    expect_invalid(
        f.svc.update_team(a, two, Some("一组"), None).await,
        "改名成已有名字",
    );
    or_panic(
        f.svc.update_team(a, two, Some("叁组"), None).await,
        "update_team 失败",
    );
    assert_eq!(f.team_names(a).await, ["一组", "叁组", "默认团队"]);
    expect_not_found(
        f.svc.create_team(Uuid::now_v7(), "无主", admin).await,
        "给不存在的租户建团队",
    );
}

#[tokio::test]
async fn default_team_of_is_get_or_create() {
    let f = Fixture::new().await;
    // 不带管理员建租户：没有默认团队（创建人需要是本租户成员）
    let tenant = or_panic(f.svc.init_tenant("acme", None).await, "init_tenant 失败");
    assert!(or_panic(f.svc.list_teams(tenant.id).await, "list_teams 失败").is_empty());
    expect_not_found(
        f.svc.default_team_of(tenant.id).await,
        "无成员的租户建不出默认团队",
    );
    // 重复播种内置角色不会重复（init 幂等性由角色层保证——再次 init 是新租户）
    assert_eq!(
        or_panic(f.svc.list_roles(tenant.id, None).await, "list_roles 失败").len(),
        4
    );

    // 有成员后按需补建，且稳定返回同一个
    let carol = f.user("carol").await;
    or_panic(
        f.svc
            .add_tenant_member(tenant.id, carol, "tenant_member", carol)
            .await,
        "add_tenant_member 失败",
    );
    let team = or_panic(
        f.svc.default_team_of(tenant.id).await,
        "default_team_of 失败",
    );
    assert_eq!(
        or_panic(
            f.svc.default_team_of(tenant.id).await,
            "default_team_of 失败"
        ),
        team
    );
    let teams = or_panic(f.svc.list_teams(tenant.id).await, "list_teams 失败");
    assert_eq!(
        (teams.len(), teams[0].name.as_str(), teams[0].created_by),
        (1, "默认团队", carol)
    );

    // 加第二个成员后再取，仍是同一个团队
    or_panic(
        f.svc
            .add_tenant_member(tenant.id, f.user("dave").await, "tenant_member", carol)
            .await,
        "add_tenant_member 失败",
    );
    assert_eq!(
        or_panic(
            f.svc.default_team_of(tenant.id).await,
            "default_team_of 失败"
        ),
        team
    );
}

#[tokio::test]
async fn remove_user_everywhere_respects_last_admin() {
    let f = Fixture::new().await;
    let (a, admin_a) = f.tenant("acme", "alice").await;
    let (b, admin_b) = f.tenant("corp", "bob").await;
    let team_a = f.default_team(a).await;
    let carol = f.user("carol").await;
    // carol 是 A 的普通成员、B 的唯一租户管理员
    or_panic(
        f.svc
            .add_tenant_member(a, carol, "tenant_member", admin_a)
            .await,
        "add_tenant_member 失败",
    );
    or_panic(
        f.svc
            .add_team_member(team_a, carol, f.role(a, "team_member").await.id, admin_a)
            .await,
        "add_team_member 失败",
    );
    let eve = f.user("eve").await;
    or_panic(
        f.svc
            .add_tenant_member(b, eve, "tenant_admin", admin_b)
            .await,
        "add_tenant_member 失败",
    );
    or_panic(
        f.svc.remove_tenant_member(b, admin_b).await,
        "remove_tenant_member 失败",
    );

    // eve 是 B 最后一个租户管理员：整体拒绝，且 A 的成员关系原样保留
    expect_org(
        f.svc.remove_user_everywhere(eve).await,
        ErrorCode::LAST_TENANT_ADMIN,
        "移除最后一个租户管理员的全部成员关系",
    );
    assert!(or_panic(f.book.tenant_access(eve, b).await, "tenant_access 失败").is_some());

    // carol 无管理员身份：全部成员关系一次清干净
    or_panic(
        f.svc.remove_user_everywhere(carol).await,
        "remove_user_everywhere 失败",
    );
    assert!(or_panic(f.book.tenant_access(carol, a).await, "tenant_access 失败").is_none());
    assert!(!f.is_member(carol, team_a).await);
    assert_eq!(
        or_panic(
            f.svc.list_team_members(team_a).await,
            "list_team_members 失败"
        )
        .len(),
        1,
        "只剩 alice"
    );
    // 再次调用无成员可清，幂等成功
    or_panic(
        f.svc.remove_user_everywhere(carol).await,
        "remove_user_everywhere 失败",
    );
}

impl Fixture {
    /// 四张组织表的行数快照（原子性用例的回滚对比）。
    async fn snapshot(&self) -> (u64, u64, u64, u64) {
        let conn = self.conn();
        (
            or_panic(
                db_entities::tenants::Entity::find().count(conn).await,
                "计数失败",
            ),
            or_panic(
                db_entities::roles::Entity::find().count(conn).await,
                "计数失败",
            ),
            or_panic(
                db_entities::role_permissions::Entity::find()
                    .count(conn)
                    .await,
                "计数失败",
            ),
            or_panic(
                db_entities::teams::Entity::find().count(conn).await,
                "计数失败",
            ),
        )
    }

    async fn team_names(&self, tenant: Uuid) -> Vec<String> {
        let mut names: Vec<String> = or_panic(self.svc.list_teams(tenant).await, "list_teams 失败")
            .into_iter()
            .map(|t| t.name)
            .collect();
        names.sort();
        names
    }

    async fn default_team(&self, tenant: Uuid) -> Uuid {
        or_panic(
            self.svc.default_team_of(tenant).await,
            "default_team_of 失败",
        )
    }

    async fn create_role(
        &self,
        tenant: Uuid,
        code: &str,
        name: &str,
        scope: RoleScope,
        codes: &[&str],
    ) -> authz::tenant_team::RoleRow {
        let perms: Vec<String> = codes.iter().map(|c| c.to_string()).collect();
        or_panic(
            self.svc
                .create_role(tenant, code, name, scope, &perms)
                .await,
            "create_role 失败",
        )
    }
}
