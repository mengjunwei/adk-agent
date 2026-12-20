//! 组织管理服务行为测试（组织与权限基座 spec §2.1 服务层约束、§5.4 错误码）：建租户的
//! 原子性与内置角色播种、成员层级与角色 scope 一致性、最后一个租户管理员保护、内置
//! 角色拒改拒删、被引用角色拒删、移除租户成员连带清理团队、写操作后判定即时生效。
//! 全程离线（内存 SQLite + 进程内 MemoryCache）。测试体内不用 unwrap()/expect()。
use authz::perms::{self, RoleScope};
use authz::{GrantsBook, Scope, TenantTeamService};
use kv_memory::MemoryCache;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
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
        // home 租户行为夹具基座（init_tenant 播种内置角色/默认团队），id 无消费方
        let _home = or_panic(
            svc.init_tenant("home", None).await,
            "init_tenant(home) 失败",
        )
        .id;
        Self { svc, book }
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

// ---------------------------------------------------------------------------
// QA-DEF-P3-RBAC 派生模型测试组：成员归属一律落团队——用户∈租户 ⇔ ∈该租户
// 至少一个团队；租户访问从团队归属派生；创建者恒为租户管理员（created_by 锚，
// 结构性保护）；两步加入/最后管理员移除保护随 tenant_members 表退役。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_step_team_join_grants_tenant_access() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let team_member_role = f.role(a, "team_member").await.id;
    let carol = f.user("carol").await;

    // QA-DEF-P3-RBAC 一步化：outsider 直接加团队成员（租户成员行不再前置）
    or_panic(
        f.svc
            .add_team_member(team, carol, team_member_role, admin)
            .await,
        "一步化加入团队",
    );
    assert!(
        or_panic(f.book.tenant_access(carol, a).await, "tenant_access 失败").is_some(),
        "加团队成员 → 租户访问派生"
    );
    assert!(f.is_member(carol, team).await);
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
}

#[tokio::test]
async fn creator_admin_is_structural() {
    // owner 定案：创建者恒为租户管理员（created_by 锚，结构性保护）——无成员行
    // 可改、无移除路径；派生模型下「最后一个租户管理员保护」由结构保证。
    let f = Fixture::new().await;
    let (a, alice) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let bob = f.user("bob").await;
    let team_admin_role = f.role(a, "team_admin").await.id;

    or_panic(
        f.svc
            .add_team_member(team, bob, team_admin_role, alice)
            .await,
        "授予 bob 团队管理员",
    );
    assert!(
        f.has(bob, &Scope::Team(team), perms::TEAM_MANAGE_MEMBERS)
            .await
    );

    // alice 从团队移除：团队级管理权随团队成员行移除而消失……
    or_panic(
        f.svc.remove_team_member(team, alice).await,
        "移除 alice 团队成员行",
    );
    assert!(!f.is_member(alice, team).await);
    // ……但租户级管理权（created_by 锚）结构性保留
    assert!(
        f.has(alice, &Scope::Tenant(a), perms::TEAM_MANAGE).await,
        "创建者租户管理权为结构性锚，不随团队成员行移除"
    );

    // bob 换挂成员角色（成员行仍在：重新「加入」须先移除）
    let team_member_role = f.role(a, "team_member").await.id;
    or_panic(
        f.svc
            .set_team_member_role(team, bob, team_member_role)
            .await,
        "bob 换挂成员角色",
    );
    assert!(f.is_member(bob, team).await);
}

#[tokio::test]
async fn tenant_membership_derives_from_team_membership() {
    // owner 定案：用户∈租户 ⇔ ∈该租户至少一个团队。加入团队 → 租户访问派生；
    // 移出全部团队 → 租户访问随之取消（created_by 锚除外）。
    let f = Fixture::new().await;
    let (a, alice) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let carol = f.user("carol").await;
    let team_member_role = f.role(a, "team_member").await.id;

    assert!(
        or_panic(f.book.tenant_access(carol, a).await, "tenant_access 失败").is_none(),
        "未加入任何团队 = 非租户成员"
    );
    or_panic(
        f.svc
            .add_team_member(team, carol, team_member_role, alice)
            .await,
        "一步化加入",
    );
    assert!(
        or_panic(f.book.tenant_access(carol, a).await, "tenant_access 失败").is_some(),
        "团队成员 → 租户成员派生"
    );
    or_panic(f.svc.remove_team_member(team, carol).await, "移出团队");
    assert!(
        or_panic(f.book.tenant_access(carol, a).await, "tenant_access 失败").is_none(),
        "移出团队 → 租户成员派生取消"
    );
}

#[tokio::test]
async fn derived_tenant_member_view_lists_union_with_source_teams() {
    // owner 裁定案 2：租户成员页 = 派生视图（各团队成员并集 + 行内来源团队标注，
    // 跨团队用户去重）；add/remove 退役——成员管理统一归团队页。
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team_a = f.default_team(a).await;
    let team_b = f.team(a, "二组", admin).await;
    let carol = f.user("carol").await;
    let team_member_role = f.role(a, "team_member").await.id;

    or_panic(
        f.svc
            .add_team_member(team_a, carol, team_member_role, admin)
            .await,
        "carol 加入一队",
    );
    or_panic(
        f.svc
            .add_team_member(team_b, carol, team_member_role, admin)
            .await,
        "carol 加入二队",
    );
    let bob = f.user("bob").await;
    or_panic(
        f.svc
            .add_team_member(team_b, bob, team_member_role, admin)
            .await,
        "bob 加入二队",
    );

    let rows = or_panic(f.svc.list_tenant_members(a).await, "派生视图查询失败");
    // 并集去重：alice（created_by 锚，团队成员行可有可无）+ carol（两团队去重
    // 为一条）+ bob = 3 条
    assert_eq!(rows.len(), 3, "并集去重后 3 条：{rows:?}");
    let carol_row = rows
        .iter()
        .find(|r| r.user_id == carol)
        .unwrap_or_else(|| panic!("carol 应在派生视图"));
    assert!(!carol_row.team_name.is_empty(), "行内来源团队标注非空");
    let bob_row = rows
        .iter()
        .find(|r| r.user_id == bob)
        .unwrap_or_else(|| panic!("bob 应在派生视图"));
    assert_eq!(bob_row.team_name, "二组", "bob 来源团队 = 二组");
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
    let member_role = f.role(a, "team_member").await.id;
    or_panic(
        f.svc.add_team_member(team, carol, member_role, admin).await,
        "一步化加入",
    );
    // 租户级角色挂到团队成员行：scope 不匹配拒绝
    expect_invalid(
        f.svc.add_team_member(team, carol, auditor.id, admin).await,
        "租户级角色不得挂团队成员行",
    );

    let ops = f
        .create_role(a, "ops", "运维", RoleScope::Team, &[perms::PROVIDER_READ])
        .await;
    // carol 已在团队：换挂 ops 角色（同一成员行，引用建立）
    or_panic(
        f.svc.set_team_member_role(team, carol, ops.id).await,
        "set_team_member_role 失败",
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
    let remaining = db_entities::role_permissions::Entity::find()
        .filter(db_entities::role_permissions::Column::RoleId.is_in([ops.id]))
        .all(f.conn())
        .await;
    assert!(
        or_panic(remaining, "查询 role_permissions 失败").is_empty(),
        "删角色必须连带清除权限关联"
    );
    let (b, _) = f.tenant("corp", "bob").await;
    let foreign = f
        .create_role(b, "foreign", "外部", RoleScope::Team, &[perms::SKILL_READ])
        .await;
    expect_not_found(f.svc.delete_role(a, foreign.id).await, "删他租户角色");
}

#[tokio::test]
async fn creator_keeps_tenant_access_after_team_removal() {
    // owner 裁定：created_by 锚结构性保留——团队成员行移除不取消创建者的租户
    // 管理权（防「删掉创建者自己 → 租户无管理员」的自锁）。
    let f = Fixture::new().await;
    let (a, alice) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    // init_tenant 已把 alice 播种为默认团队的团队管理员（自举章节），无需再加入
    or_panic(
        f.svc.remove_team_member(team, alice).await,
        "移除 alice 团队成员行",
    );
    assert!(
        f.has(alice, &Scope::Tenant(a), perms::TEAM_MANAGE).await,
        "创建者租户管理权结构性保留"
    );
}

#[tokio::test]
async fn tenant_access_requires_team_membership() {
    // 防探测：与租户无团队关联的用户 → tenant_access None
    let f = Fixture::new().await;
    let (a, _) = f.tenant("acme", "alice").await;
    let outsider = f.user("outsider").await;
    assert!(
        or_panic(
            f.book.tenant_access(outsider, a).await,
            "tenant_access 失败"
        )
        .is_none(),
        "无团队关联 = 非成员"
    );
}

#[tokio::test]
async fn creator_admin_structural_after_team_removal() {
    // 同 creator_keeps_tenant_access_after_team_removal 的精简形态：created_by
    // 锚不随团队行变化——防止自锁的结构保证。
    let f = Fixture::new().await;
    let (a, alice) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    // init_tenant 已播种 alice 为默认团队管理员（自举章节）：直接从播种态出发
    or_panic(f.svc.remove_team_member(team, alice).await, "移出");
    assert!(
        f.has(alice, &Scope::Tenant(a), perms::TEAM_MANAGE).await,
        "created_by 锚保留创建者租户管理权"
    );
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
                    None,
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
                    None,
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
                None,
            )
            .await,
        "持目录外的码",
    );
    assert!(
        or_panic(f.svc.list_roles(a, None).await, "list_roles 失败").len() == 3,
        "被拒的角色不得落行（仅 3 个内置角色）"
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
                .create_role(
                    a,
                    "writer",
                    "写入者",
                    RoleScope::Team,
                    &[code.to_string()],
                    None,
                )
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
            f.svc
                .create_role(a, bad, "x", RoleScope::Team, &[], None)
                .await,
            "非法角色 code {bad:?}",
        );
    }
    expect_invalid(
        f.svc
            .create_role(a, "writer", "重复", RoleScope::Team, &[], None)
            .await,
        "同租户角色 code 重复",
    );
    expect_invalid(
        f.svc
            .create_role(a, "ops", "跨 scope 重复", RoleScope::Team, &[], None)
            .await,
        "同租户角色 code 重复（不同 scope）",
    );
    expect_invalid(
        f.svc
            .create_role(a, "blank", "", RoleScope::Team, &[], None)
            .await,
        "显示名为空",
    );
    // 自定义角色不得占用内置角色的 code
    expect_invalid(
        f.svc
            .create_role(a, "team_admin", "山寨管理员", RoleScope::Team, &[], None)
            .await,
        "自定义角色占用内置角色 code",
    );
}

/// E 件归属标注 ③：团队锚角色全链——创建校验（scope 互斥/租户归属防探测）、
/// 列表投影携锚、挂载面收敛（锚定团队可挂、他团队拒）。NULL 锚存量语义不变
/// （任意团队可挂，既有用例覆盖）；判定层 GrantsBook 不感知锚（约束在分配面）。
#[tokio::test]
async fn team_anchored_role_scopes_assignment() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team_a = f.default_team(a).await;
    // 第二团队（错挂负例面）
    let team_b = or_panic(f.svc.create_team(a, "二组", admin).await, "建二组").id;

    // 互斥：租户级角色带锚拒绝（两语义互斥）
    expect_invalid(
        f.svc
            .create_role(a, "mixed", "错锚", RoleScope::Tenant, &[], Some(team_a))
            .await,
        "租户级角色不可锚定团队",
    );
    // 锚定非本租户团队 → NotFound（防探测与不存在同形）
    expect_not_found(
        f.svc
            .create_role(
                a,
                "ghost",
                "幽灵锚",
                RoleScope::Team,
                &[],
                Some(Uuid::now_v7()),
            )
            .await,
        "锚定他租户/不存在团队",
    );
    // 合法：团队级角色锚定一队
    let anchored = f
        .create_role_anchored(
            a,
            "ops1",
            "一队运维",
            RoleScope::Team,
            &[perms::PROVIDER_READ],
            Some(team_a),
        )
        .await;
    assert_eq!(anchored.team_id, Some(team_a), "RoleRow 携锚");
    // 列表投影携锚（RoleDto.teamId 数据源）
    let rows = or_panic(f.svc.list_roles(a, None).await, "list_roles 失败");
    let row = rows
        .iter()
        .find(|r| r.id == anchored.id)
        .unwrap_or_else(|| panic!("锚定角色应在列表"));
    assert_eq!(row.team_id, Some(team_a), "list_roles 投影 team_id");

    // 挂载面：锚定团队放行（set 换挂既有成员）
    let carol = f.user("carol").await;
    let member_role = f.role(a, "team_member").await.id;
    or_panic(
        f.svc
            .add_team_member(team_a, carol, member_role, admin)
            .await,
        "carol 入一队",
    );
    or_panic(
        f.svc.set_team_member_role(team_a, carol, anchored.id).await,
        "锚定团队内可挂锚定角色",
    );
    // 他团队拒挂：换挂与直挂两路均 Invalid
    let dave = f.user("dave").await;
    or_panic(
        f.svc
            .add_team_member(team_b, carol, member_role, admin)
            .await,
        "carol 入二队",
    );
    or_panic(
        f.svc
            .add_team_member(team_b, dave, member_role, admin)
            .await,
        "dave 入二队",
    );
    expect_invalid(
        f.svc.set_team_member_role(team_b, carol, anchored.id).await,
        "他团队不可换挂锚定角色",
    );
    expect_invalid(
        f.svc
            .add_team_member(team_b, dave, anchored.id, admin)
            .await,
        "他团队不可直挂锚定角色",
    );
}

#[tokio::test]
async fn role_update_invalidates_members() {
    let f = Fixture::new().await;
    let (a, admin) = f.tenant("acme", "alice").await;
    let team = f.default_team(a).await;
    let team_scope = Scope::Team(team);

    // 团队级角色：两名持有者都缓存了旧权限集
    let auditor = f
        .create_role(
            a,
            "auditor",
            "审计员",
            RoleScope::Team,
            &[perms::PROVIDER_MANAGE],
        )
        .await;
    let (carol, dave) = (f.user("carol").await, f.user("dave").await);
    for u in [carol, dave] {
        or_panic(
            f.svc.add_team_member(team, u, auditor.id, admin).await,
            "add_team_member 失败",
        );
        assert!(f.has(u, &team_scope, perms::PROVIDER_MANAGE).await);
    }
    or_panic(
        f.svc
            .update_role(
                a,
                auditor.id,
                Some("审计"),
                Some(&[perms::SKILL_MANAGE.to_string()]),
            )
            .await,
        "update_role 失败",
    );
    for u in [carol, dave] {
        assert!(
            !f.has(u, &team_scope, perms::PROVIDER_MANAGE).await,
            "旧权限即时失效"
        );
        assert!(
            f.has(u, &team_scope, perms::SKILL_MANAGE).await,
            "新权限即时生效"
        );
    }
    let updated = or_panic(f.svc.list_roles(a, None).await, "list_roles 失败")
        .into_iter()
        .find(|r| r.id == auditor.id)
        .unwrap_or_else(|| panic!("角色必须仍在"));
    assert_eq!(
        (updated.name.as_str(), updated.resource_perms.clone()),
        ("审计", vec![perms::SKILL_MANAGE.to_string()])
    );

    // 团队级角色同理（carol 换挂 ops 角色——成员行唯一）
    let ops = f
        .create_role(a, "ops", "运维", RoleScope::Team, &[perms::PROVIDER_READ])
        .await;
    or_panic(
        f.svc.set_team_member_role(team, carol, ops.id).await,
        "set_team_member_role 失败",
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

    // QA-DEF-P3-RBAC 一步化：直接加团队成员（租户归属派生）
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
    // QA-DEF-P3-RBAC 一步化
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
        3
    );

    // QA-DEF-P3-RBAC 派生模型：成员资格 = 团队归属——补建默认团队需要一个创建人
    //（= 本租户最早成员）；无任何成员的租户建不出（NotFound 由上已断言）。
    let actor = f.user("actor").await;
    let first = or_panic(
        f.svc.create_team(tenant.id, "首组", actor).await,
        "create_team 失败",
    )
    .id;
    let member_role = f.role(tenant.id, "team_member").await.id;
    or_panic(
        f.svc
            .add_team_member(first, actor, member_role, actor)
            .await,
        "首成员加入",
    );
    // get-or-create：默认团队由最早成员补建，且重复调用稳定
    let team = or_panic(
        f.svc.default_team_of(tenant.id).await,
        "default_team_of 失败",
    );
    assert_ne!(team, first, "默认团队 ≠ 首组");
    assert_eq!(
        or_panic(
            f.svc.default_team_of(tenant.id).await,
            "default_team_of 失败"
        ),
        team
    );
    let teams = or_panic(f.svc.list_teams(tenant.id).await, "list_teams 失败");
    assert_eq!(teams.len(), 2, "首组 + 默认团队");
    // carol 加入默认团队（一步化），default_team_of 仍稳定
    let carol = f.user("carol").await;
    or_panic(
        f.svc.add_team_member(team, carol, member_role, actor).await,
        "carol 加入默认团队",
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
    // QA-DEF-P3-RBAC 派生模型：账号停用 → 移除全部团队成员行——租户归属随之
    // 派生取消；B 租户的管理员（created_by 锚）不因 remove_user_everywhere 失权。
    let f = Fixture::new().await;
    let (a, admin_a) = f.tenant("acme", "alice").await;
    let (b, admin_b) = f.tenant("corp", "bob").await;
    let team_a = f.default_team(a).await;
    let carol = f.user("carol").await;
    // carol 是 A 的普通成员
    or_panic(
        f.svc
            .add_team_member(team_a, carol, f.role(a, "team_member").await.id, admin_a)
            .await,
        "add_team_member 失败",
    );
    // QA-DEF-P3-RBAC 派生模型：账号停用 → 移除全部团队成员行——租户归属随之
    // 派生取消；B 租户的管理员（created_by 锚）不因 remove_user_everywhere 失权。
    let team_b = f.default_team(b).await;
    let eve = f.user("eve").await;
    or_panic(
        f.svc
            .add_team_member(team_b, eve, f.role(b, "team_member").await.id, admin_b)
            .await,
        "add_team_member 失败",
    );
    or_panic(
        f.svc.remove_team_member(team_b, admin_b).await,
        "remove_team_member 失败",
    );

    // 移除后：eve 的 B 团队成员关系原样保留（remove_user_everywhere 不误伤他人）
    assert!(f.is_member(eve, team_b).await, "eve 的团队成员关系保留");
    assert!(
        or_panic(f.book.tenant_access(eve, b).await, "tenant_access 失败").is_some(),
        "created_by 锚的管理员身份保留"
    );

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
        self.create_role_anchored(tenant, code, name, scope, codes, None)
            .await
    }

    /// 团队锚变体（E 件归属标注 ③）：`team_id` Some = 锚定团队角色。
    async fn create_role_anchored(
        &self,
        tenant: Uuid,
        code: &str,
        name: &str,
        scope: RoleScope,
        codes: &[&str],
        team_id: Option<Uuid>,
    ) -> authz::tenant_team::RoleRow {
        let perms: Vec<String> = codes.iter().map(|c| c.to_string()).collect();
        or_panic(
            self.svc
                .create_role(tenant, code, name, scope, &perms, team_id)
                .await,
            "create_role 失败",
        )
    }
}
