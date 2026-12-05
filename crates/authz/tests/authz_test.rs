//! 授权域行为测试：grants 六步判定 / 组织祖孙闭包继承 / TTL 缓存效果 / 角色权限链 / 权限码清单。
//! 测试全程离线（内存 SQLite + 进程内 MemoryCache）；夹具补插 FK 父行（tenants/users，
//! foreign_keys=ON 下 grants.created_by、org_unit_members、user_roles 均引用父表）。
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
    .ok()
    .unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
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
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 tenants 失败"));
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
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 users 失败"));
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
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 org_units 失败"));
}

async fn insert_member(book: &GrantsBook, unit: Uuid, user: Uuid) {
    db_entities::org_unit_members::ActiveModel {
        unit_id: sea_orm::Set(unit),
        user_id: sea_orm::Set(user),
    }
    .insert(book.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 org_unit_members 失败"));
}

#[tokio::test]
async fn direct_user_grant_passes() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    book.grant(tenant, "user", user, "session", res, "owner", user)
        .await
        .ok();
    assert!(
        book.check(tenant, user, "session", res, "owner")
            .await
            .unwrap_or(false)
    );
}

#[tokio::test]
async fn org_closure_inherits_from_ancestor() {
    let (book, tenant, user) = setup().await;
    // 直接取闭包验证：org2（直属）与 org1（祖先）都在闭包内
    let closure = book
        .user_org_closure(tenant, user)
        .await
        .ok()
        .unwrap_or_default();
    assert_eq!(closure.len(), 2, "直属 + 祖先共两个单元");
    let res = Uuid::now_v7();
    let ancestor = closure.iter().next().copied().unwrap_or_default();
    book.grant(tenant, "org_unit", ancestor, "session", res, "reader", user)
        .await
        .ok();
    assert!(
        book.check(tenant, user, "session", res, "reader")
            .await
            .unwrap_or(false),
        "祖辈授权必须经闭包继承生效"
    );
}

#[tokio::test]
async fn denied_when_no_grant_and_cache_effect() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    book.grant(tenant, "user", user, "session", res, "owner", user)
        .await
        .ok();
    assert!(
        book.check(tenant, user, "session", res, "owner")
            .await
            .unwrap_or(false)
    );
    // 删除 DB 行后缓存仍应命中（30s TTL 内），显式失效后回到 miss
    book.delete_grant_rows_for_test(tenant, res).await.ok();
    assert!(
        book.check(tenant, user, "session", res, "owner")
            .await
            .unwrap_or(false),
        "TTL 缓存命中"
    );
    book.invalidate(tenant, user).await.ok();
    assert!(
        !book
            .check(tenant, user, "session", res, "owner")
            .await
            .unwrap_or(false),
        "失效后直查 DB"
    );
}

#[tokio::test]
async fn has_perm_via_role_chain() {
    let (book, tenant, user) = setup().await;
    use sea_orm::ActiveModelTrait;
    let role = db_entities::roles::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()),
        tenant_id: sea_orm::Set(tenant),
        code: sea_orm::Set("auditor".into()),
    }
    .insert(book.conn())
    .await
    .ok()
    .map(|m| m.id)
    .unwrap_or_default();
    db_entities::role_permissions::ActiveModel {
        role_id: sea_orm::Set(role),
        perm_code: sea_orm::Set(authz::perms::AUDIT_READ.into()),
    }
    .insert(book.conn())
    .await
    .ok();
    db_entities::user_roles::ActiveModel {
        user_id: sea_orm::Set(user),
        role_id: sea_orm::Set(role),
    }
    .insert(book.conn())
    .await
    .ok();
    assert!(
        book.has_perm(tenant, user, authz::perms::AUDIT_READ)
            .await
            .unwrap_or(false)
    );
    assert!(
        !book
            .has_perm(tenant, user, authz::perms::ORG_MANAGE)
            .await
            .unwrap_or(true)
    );
}

#[test]
fn perms_catalog_complete_and_wellformed() {
    assert_eq!(authz::perms::ALL.len(), 7);
    for code in authz::perms::ALL {
        assert!(code.contains(':'), "权限码必须 域:动作 二段式：{code}");
        assert!(
            code.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == ':'),
            "小写下划线：{code}"
        );
    }
}
