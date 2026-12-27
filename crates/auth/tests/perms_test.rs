//! 权限目录（组织与权限基座 spec §3）：码唯一且命名规范、内置角色的码合法且按 scope
//! 可持有、team_member 预设精确、tenant_admin 覆盖全部非平台码、播种幂等，以及——
//! **迁移种子与 Rust 目录全等**（db-migration 是 L1 不依赖 authz，两边各有一份字面量，
//! 本测试是防漂移的那根线）。
use auth::authz::perms;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, PaginatorTrait, QueryFilter,
};

async fn migrated_db() -> db_core::Database {
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: "sqlite::memory:".into(),
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    db
}

fn builtin(code: &str) -> perms::BuiltinRole {
    *perms::builtin_role(code).unwrap_or_else(|| panic!("内置角色 {code} 必须存在"))
}

fn sorted(mut codes: Vec<&str>) -> Vec<&str> {
    codes.sort_unstable();
    codes
}

#[test]
fn catalog_has_no_duplicates_and_well_formed() {
    let mut codes: Vec<&str> = perms::CATALOG.iter().map(|d| d.code).collect();
    let total = codes.len();
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), total, "目录内码必须唯一");
    assert_eq!(total, 33, "平台 5 + 租户 10 + 团队 18（P2 项目域 +3）");
    for d in perms::CATALOG {
        let mut parts = d.code.split(':');
        let (domain, action) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        assert!(
            !domain.is_empty() && !action.is_empty() && parts.next().is_none(),
            "码必须是「域:动作」二段式：{}",
            d.code
        );
        assert!(d.code == d.code.to_lowercase(), "码必须小写：{}", d.code);
        assert_eq!(
            perms::def(d.code).map(|x| (x.kind, x.scope)),
            Some((d.kind, d.scope)),
            "def() 必须按码查回同一定义"
        );
        assert!(
            perms::def("no-such-code").is_none() && perms::def("").is_none(),
            "目录外的码必须查不到"
        );
    }
}

#[test]
fn builtin_role_codes_valid() {
    let mut codes: Vec<&str> = perms::BUILTIN_ROLES.iter().map(|r| r.code).collect();
    let total = codes.len();
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), total, "内置角色 code 必须唯一");
    assert_eq!(
        total, 3,
        "tenant_admin + team_admin + team_member（tenant_member 已随派生模型退役）"
    );
    for role in perms::BUILTIN_ROLES {
        assert!(!role.name.is_empty(), "{} 必须有显示名", role.code);
        for code in role.perms {
            assert!(
                perms::def(code).is_some(),
                "内置角色 {} 的码 {code} 不在目录里",
                role.code
            );
            assert!(
                perms::role_may_hold(role.scope, code),
                "内置角色 {}（scope {:?}）不可持有 {code}",
                role.code,
                role.scope
            );
        }
    }
}

#[test]
fn role_may_hold_follows_scope() {
    use perms::RoleScope;
    // 平台码任何角色都不可持有
    assert!(!perms::role_may_hold(
        RoleScope::Tenant,
        perms::TENANT_MANAGE
    ));
    assert!(!perms::role_may_hold(RoleScope::Team, perms::USER_MANAGE));
    assert!(!perms::role_may_hold(RoleScope::Team, perms::MENU_PLATFORM));
    // 租户级角色：租户码 + 团队码
    assert!(perms::role_may_hold(RoleScope::Tenant, perms::TEAM_MANAGE));
    assert!(perms::role_may_hold(
        RoleScope::Tenant,
        perms::PROVIDER_MANAGE
    ));
    // 团队级角色：只能持团队码
    assert!(perms::role_may_hold(
        RoleScope::Team,
        perms::PROVIDER_MANAGE
    ));
    assert!(!perms::role_may_hold(RoleScope::Team, perms::MEMBER_MANAGE));
    assert!(!perms::role_may_hold(RoleScope::Team, perms::MENU_TEAMS));
    // 目录外的码一律不可持有
    assert!(!perms::role_may_hold(RoleScope::Tenant, "org:manage"));
    assert!(!perms::role_may_hold(RoleScope::Team, ""));
}

#[test]
fn team_member_preset_is_exact() {
    let role = builtin("team_member");
    assert_eq!(role.scope, perms::RoleScope::Team);
    assert_eq!(
        sorted(role.perms.to_vec()),
        sorted(vec![
            "session:create",
            "provider:read",
            "provider:use",
            "skill:read",
            "skill:use",
            "mcp:read",
            "mcp:use",
            "menu:sessions",
            // 项目域（P2 批 1）：可读可挂载，不给 manage
            "project:read",
            "menu:projects",
        ])
    );
    assert!(
        perms::builtin_role("tenant_member").is_none(),
        "tenant_member 已随派生模型退役（成员归属一律落团队）"
    );
}

#[test]
fn tenant_admin_covers_every_non_platform_code_and_team_admin_every_team_code() {
    let tenant_admin = sorted(builtin("tenant_admin").perms.to_vec());
    let non_platform = sorted(
        perms::CATALOG
            .iter()
            .filter(|d| d.scope != perms::PermScope::Platform)
            .map(|d| d.code)
            .collect(),
    );
    assert_eq!(
        tenant_admin, non_platform,
        "租户管理员 = 全部租户级码 + 全部团队级码"
    );

    let team_admin = sorted(builtin("team_admin").perms.to_vec());
    let team_codes = sorted(
        perms::CATALOG
            .iter()
            .filter(|d| d.scope == perms::PermScope::Team)
            .map(|d| d.code)
            .collect(),
    );
    assert_eq!(team_admin, team_codes, "团队管理员 = 全部团队级码");
    assert_eq!(builtin("tenant_admin").scope, perms::RoleScope::Tenant);
    assert_eq!(builtin("team_admin").scope, perms::RoleScope::Team);
}

#[tokio::test]
async fn migration_seed_equals_catalog_and_rust_seed_is_idempotent() {
    let db = migrated_db().await;
    let rows = db_entities::perm_items::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 perm_items 失败: {e}"));
    let mut from_db: Vec<(String, i16)> = rows.iter().map(|m| (m.code.clone(), m.kind)).collect();
    from_db.sort();
    let mut from_catalog: Vec<(String, i16)> = perms::CATALOG
        .iter()
        .map(|d| (d.code.to_string(), d.kind.code()))
        .collect();
    from_catalog.sort();
    assert_eq!(
        from_db, from_catalog,
        "迁移播种的权限码与 kind 必须与 auth::authz::perms::CATALOG 全等"
    );

    // Rust 侧播种：迁移已播全 → 无新增；幂等
    perms::seed_perm_items(db.conn())
        .await
        .unwrap_or_else(|e| panic!("播种失败: {e}"));
    perms::seed_perm_items(db.conn())
        .await
        .unwrap_or_else(|e| panic!("重复播种失败: {e}"));
    let count = db_entities::perm_items::Entity::find()
        .count(db.conn())
        .await
        .unwrap_or_else(|e| panic!("计数失败: {e}"));
    assert_eq!(count as usize, perms::CATALOG.len());
}

#[tokio::test]
async fn rust_seed_repairs_kind_and_adds_missing() {
    let db = migrated_db().await;
    // 模拟旧库：删掉一个码、把一个菜单码的 kind 写错
    let deleted = db_entities::perm_items::Entity::delete_many()
        .filter(db_entities::perm_items::Column::Code.eq(perms::MENU_TEAM_MEMBERS))
        .exec(db.conn())
        .await
        .unwrap_or_else(|e| panic!("删除失败: {e}"));
    assert_eq!(deleted.rows_affected, 1);
    let mut wrong = db_entities::perm_items::Entity::find()
        .filter(db_entities::perm_items::Column::Code.eq(perms::MENU_SESSIONS))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询失败: {e}"))
        .unwrap_or_else(|| panic!("行不存在"))
        .into_active_model();
    wrong.kind = sea_orm::Set(2);
    wrong
        .update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("更新失败: {e}"));

    perms::seed_perm_items(db.conn())
        .await
        .unwrap_or_else(|e| panic!("播种失败: {e}"));

    let rows = db_entities::perm_items::Entity::find()
        .filter(
            db_entities::perm_items::Column::Code
                .is_in([perms::MENU_TEAM_MEMBERS, perms::MENU_SESSIONS]),
        )
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询失败: {e}"));
    assert_eq!(rows.len(), 2, "缺失的码必须补种");
    for m in rows {
        assert_eq!(
            m.kind,
            perms::PermKind::Menu.code(),
            "{} 的 kind 必须被纠正",
            m.code
        );
    }
}
