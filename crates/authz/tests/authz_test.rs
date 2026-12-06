//! 授权域行为测试：grants 判定 / 组织祖孙闭包继承 / TTL 缓存效果 / 角色权限链 / 权限码清单。
//! 测试全程离线（内存 SQLite + 进程内 MemoryCache）；夹具补插 FK 父行（tenants/users，
//! foreign_keys=ON 下 grants.created_by、org_unit_members、user_roles 均引用父表）。
//! 风格约束：测试体内禁 unwrap()/expect()——夹具与查询错误一律
//! `unwrap_or_else(|e| panic!("...: {e}"))` 透出，防静默吞错造成假红/假绿。
use authz::GrantsBook;
use kv_memory::MemoryCache;
use sea_orm::ActiveModelTrait;
use std::sync::Arc;
use uuid::Uuid;

async fn setup() -> (GrantsBook, Uuid, Uuid) {
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: "sqlite::memory:".into(),
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let tenant = Uuid::now_v7();
    let user = Uuid::now_v7();
    // FK 父行：tenants + users（夹具失败立即 panic，防静默吞错假红/假绿）
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant),
        name: sea_orm::Set("t0".into()),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 tenants 失败: {e}"));
    db_entities::users::ActiveModel {
        id: sea_orm::Set(user),
        tenant_id: sea_orm::Set(tenant),
        username: sea_orm::Set(Some("alice".into())),
        deleted_username: sea_orm::Set(None),
        password_hash: sea_orm::Set("x".into()),
        display_name: sea_orm::Set("Alice".into()),
        is_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(chrono::Utc::now()),
        deleted_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 users 失败: {e}"));
    let book = GrantsBook::new(db, Arc::new(MemoryCache::<String, String>::new(1024)));
    // 组织树：根 org1 -> 子 org2；user 挂 org2
    let org1 = Uuid::now_v7();
    let org2 = Uuid::now_v7();
    insert_org(&book, tenant, org1, None).await;
    insert_org(&book, tenant, org2, Some(org1)).await;
    insert_member(&book, org2, user).await;
    (book, tenant, user)
}

async fn insert_org(book: &GrantsBook, tenant: Uuid, id: Uuid, parent: Option<Uuid>) {
    db_entities::org_units::ActiveModel {
        id: sea_orm::Set(id),
        tenant_id: sea_orm::Set(tenant),
        parent_id: sea_orm::Set(parent),
        name: sea_orm::Set("u".into()),
        is_leaf: sea_orm::Set(parent.is_some()),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 org_units 失败: {e}"));
}

async fn insert_member(book: &GrantsBook, unit: Uuid, user: Uuid) {
    db_entities::org_unit_members::ActiveModel {
        unit_id: sea_orm::Set(unit),
        user_id: sea_orm::Set(user),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 org_unit_members 失败: {e}"));
}

#[tokio::test]
async fn default_deny_baseline() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    let allowed = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(!allowed, "无任何 grant 时必须默认拒绝");
    // 换 resource_type / relation 同样拒绝（基线不受查询形态影响）
    let other = book
        .check(tenant, user, "doc", res, "reader")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(!other, "无任何 grant 时任意资源/关系均默认拒绝");
}

#[tokio::test]
async fn direct_user_grant_passes() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    book.grant(tenant, "user", user, "session", res, "owner", user)
        .await
        .unwrap_or_else(|e| panic!("夹具 grant 失败: {e}"));
    let allowed = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(allowed, "user 直属 grant 必须放行");
}

#[tokio::test]
async fn org_closure_inherits_from_ancestor() {
    let (book, tenant, user) = setup().await;
    // 直接取闭包验证：org2（直属）与 org1（祖先）都在闭包内
    let closure = book
        .user_org_closure(tenant, user)
        .await
        .unwrap_or_else(|e| panic!("闭包查询失败: {e}"));
    assert_eq!(closure.len(), 2, "直属 + 祖先共两个单元");
    let ancestor = closure
        .iter()
        .next()
        .copied()
        .unwrap_or_else(|| panic!("闭包为空"));
    let res = Uuid::now_v7();
    book.grant(tenant, "org_unit", ancestor, "session", res, "reader", user)
        .await
        .unwrap_or_else(|e| panic!("夹具 grant 失败: {e}"));
    let allowed = book
        .check(tenant, user, "session", res, "reader")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(allowed, "祖辈授权必须经闭包继承生效");
}

#[tokio::test]
async fn org_cycle_terminates_and_inherits() {
    let (book, tenant, user) = setup().await;
    // 环形组织：cycA <-> cycB（parent 回指）；user 挂 cycA（setup 另有 org1/org2 链）
    let cyc_a = Uuid::now_v7();
    let cyc_b = Uuid::now_v7();
    insert_org(&book, tenant, cyc_a, None).await;
    insert_org(&book, tenant, cyc_b, Some(cyc_a)).await;
    insert_member(&book, cyc_a, user).await;
    // 回填 cyc_a.parent = cyc_b 形成环（update 仅写 parent_id 列，引用行均已存在）
    db_entities::org_units::ActiveModel {
        id: sea_orm::Set(cyc_a),
        parent_id: sea_orm::Set(Some(cyc_b)),
        ..Default::default()
    }
    .update(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具回填环 parent 失败: {e}"));
    let closure = book
        .user_org_closure(tenant, user)
        .await
        .unwrap_or_else(|e| panic!("闭包查询失败: {e}"));
    // 闭包 = 链上 {org1, org2} + 环上 {cycA, cycB}；回指已访问节点即终止，不无限膨胀
    assert_eq!(closure.len(), 4, "环上迭代必须终止且节点不重复计数");
    assert!(
        closure.contains(&cyc_a) && closure.contains(&cyc_b),
        "环上两单元都须在闭包内"
    );
    let res = Uuid::now_v7();
    book.grant(tenant, "org_unit", cyc_b, "session", res, "reader", user)
        .await
        .unwrap_or_else(|e| panic!("夹具 grant 失败: {e}"));
    let allowed = book
        .check(tenant, user, "session", res, "reader")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(allowed, "环内单元授权必须经闭包继承生效");
}

#[tokio::test]
async fn denied_when_no_grant_and_cache_effect() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    book.grant(tenant, "user", user, "session", res, "owner", user)
        .await
        .unwrap_or_else(|e| panic!("夹具 grant 失败: {e}"));
    let allowed = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(allowed);
    // 删除 DB 行后缓存仍应命中（30s TTL 内），显式失效后回到 miss
    book.delete_grant_rows_for_test(tenant, res)
        .await
        .unwrap_or_else(|e| panic!("直删授权行失败: {e}"));
    let cached = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(cached, "TTL 缓存命中");
    book.invalidate(tenant, user)
        .await
        .unwrap_or_else(|e| panic!("invalidate 失败: {e}"));
    let denied = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(!denied, "失效后直查 DB");
}

#[tokio::test]
async fn revoke_invalidate_deny_chain() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    let grant_id = book
        .grant(tenant, "user", user, "session", res, "owner", user)
        .await
        .unwrap_or_else(|e| panic!("夹具 grant 失败: {e}"));
    let before = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(before, "授权在册时放行");
    book.revoke(tenant, grant_id)
        .await
        .unwrap_or_else(|e| panic!("revoke 失败: {e}"));
    book.invalidate(tenant, user)
        .await
        .unwrap_or_else(|e| panic!("invalidate 失败: {e}"));
    let after = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(!after, "revoke + invalidate 全链后必须拒绝");
}

#[tokio::test]
async fn role_subject_grant_not_applied_to_user() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    let role = Uuid::now_v7();
    // subject_type=role(2) 的授权行对 user 判定不生效（check 收紧 subject_type ∈ {user, org_unit}）
    book.grant(tenant, "role", role, "session", res, "owner", user)
        .await
        .unwrap_or_else(|e| panic!("夹具 grant 失败: {e}"));
    let allowed = book
        .check(tenant, user, "session", res, "owner")
        .await
        .unwrap_or_else(|e| panic!("check 失败: {e}"));
    assert!(!allowed, "role 侧 grant 行不得作为 user 判定的 allow 依据");
}

#[tokio::test]
async fn unknown_subject_type_rejected() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    match book
        .grant(tenant, "group", user, "session", res, "owner", user)
        .await
    {
        Ok(id) => panic!("未知 subject_type 不得写入成功：{id}"),
        Err(util::AppError::Invalid(msg)) => {
            assert!(
                msg.contains("subject_type"),
                "错误须指明 subject_type：{msg}"
            );
        }
        Err(e) => panic!("期望 Invalid，实际其他错误：{e:?}"),
    }
}

#[tokio::test]
async fn has_perm_ignores_foreign_tenant_role() {
    let (book, tenant, user) = setup().await;
    // 脏数据面：user_roles 指向他租户角色（user_roles 无租户语义），roles 侧必须按租户剔除
    let foreign_tenant = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(foreign_tenant),
        name: sea_orm::Set("foreign".into()),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 foreign tenants 失败: {e}"));
    let foreign_role = db_entities::roles::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()),
        tenant_id: sea_orm::Set(foreign_tenant),
        code: sea_orm::Set("intruder".into()),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 foreign roles 失败: {e}"))
    .id;
    db_entities::role_permissions::ActiveModel {
        role_id: sea_orm::Set(foreign_role),
        perm_code: sea_orm::Set(authz::perms::AUDIT_READ.into()),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 foreign role_permissions 失败: {e}"));
    db_entities::user_roles::ActiveModel {
        user_id: sea_orm::Set(user),
        role_id: sea_orm::Set(foreign_role),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 user_roles 失败: {e}"));
    let allowed = book
        .has_perm(tenant, user, authz::perms::AUDIT_READ)
        .await
        .unwrap_or_else(|e| panic!("has_perm 失败: {e}"));
    assert!(!allowed, "他租户角色的权限不得放行本租户用户");
}

#[tokio::test]
async fn has_perm_via_role_chain() {
    let (book, tenant, user) = setup().await;
    let role = db_entities::roles::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()),
        tenant_id: sea_orm::Set(tenant),
        code: sea_orm::Set("auditor".into()),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 roles 失败: {e}"))
    .id;
    db_entities::role_permissions::ActiveModel {
        role_id: sea_orm::Set(role),
        perm_code: sea_orm::Set(authz::perms::AUDIT_READ.into()),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 role_permissions 失败: {e}"));
    db_entities::user_roles::ActiveModel {
        user_id: sea_orm::Set(user),
        role_id: sea_orm::Set(role),
    }
    .insert(book.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 user_roles 失败: {e}"));
    let allow = book
        .has_perm(tenant, user, authz::perms::AUDIT_READ)
        .await
        .unwrap_or_else(|e| panic!("has_perm 失败: {e}"));
    assert!(allow, "本租户角色链须放行");
    let deny = book
        .has_perm(tenant, user, authz::perms::ORG_MANAGE)
        .await
        .unwrap_or_else(|e| panic!("has_perm 失败: {e}"));
    assert!(!deny, "角色未持有的权限码须拒绝");
}

#[test]
fn perms_catalog_complete_and_wellformed() {
    // 计数 9（skill P2 Task 4 追加 SKILL_MANAGE；前次 8——e526836 scheduler 管理面
    // 追加 SCHEDULER_MANAGE 时漏改本断言，goal P2 Task 2 全量三绿验收发现的既有
    // 红测试连带修复，登记偏差）
    assert_eq!(authz::perms::ALL.len(), 9);
    for code in authz::perms::ALL {
        assert!(code.contains(':'), "权限码必须 域:动作 二段式：{code}");
        assert!(
            code.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == ':'),
            "小写下划线：{code}"
        );
    }
}
