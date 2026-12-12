//! 实体元数据防漂移测试：表名与租户元数据契约锚定（结构约束由 Task 6 迁移测试与
//! SQLite roundtrip 兜底）。
use db_core::TenantScoped;
use db_entities::{grants, perm_items, role_permissions, session_events, sessions, tenants, users};
use sea_orm::{EntityName, Iden, Iterable};

#[test]
fn session_identity_table_names_are_stable() {
    // 表名是迁移/实体/域层三方契约，禁止悄悄改名
    // （sea-orm 2.0.4：EntityName::table_name(&self)，Entity 为单元结构体可直接调用）
    assert_eq!(sessions::Entity.table_name(), "sessions");
    assert_eq!(session_events::Entity.table_name(), "session_events");
    assert_eq!(users::Entity.table_name(), "users");
    assert_eq!(perm_items::Entity.table_name(), "perm_items");
    assert_eq!(grants::Entity.table_name(), "grants");
    // users 全局化（组织基座 Task 4.1）：不再实现 TenantScoped（去 tenant_id 列）
}

#[test]
fn tenant_scoped_metadata_covers_key_entities() {
    // sessions：软删语义是 archived_at（users 全局化后不再实现 TenantScoped）
    assert!(<sessions::Entity as TenantScoped>::soft_delete_column().is_some());
    // session_events：append-only 事实表无软删
    assert!(<session_events::Entity as TenantScoped>::soft_delete_column().is_none());
    // 纯关联表不实现 TenantScoped——编译期即不可用，这里用类型层面无法表达，
    // 以 org_unit_members 不出现在实现清单为准（人工评审 + CI 脚本任务在计划 6 落实）
}

#[test]
fn tenant_columns_point_to_real_columns() {
    // tenant_column 必须指向真实 tenant_id 列（防漂移：改名/错列在此现形）
    assert_eq!(
        <sessions::Entity as TenantScoped>::tenant_column().to_string(),
        "tenant_id"
    );
    assert_eq!(
        <session_events::Entity as TenantScoped>::tenant_column().to_string(),
        "tenant_id"
    );
    // users 全局化（Task 4.1）不再实现 TenantScoped，无 tenant_column 断言
    assert_eq!(
        <grants::Entity as TenantScoped>::tenant_column().to_string(),
        "tenant_id"
    );
    // tenants 特殊映射：自身主键 id 即作用域键
    assert_eq!(
        <tenants::Entity as TenantScoped>::tenant_column().to_string(),
        "id"
    );
}

#[test]
fn soft_delete_columns_point_to_real_columns() {
    // 软删列锚定具体列：sessions→archived_at（users 全局化后不再实现 TenantScoped）
    assert_eq!(
        <sessions::Entity as TenantScoped>::soft_delete_column()
            .map(|c| c.to_string())
            .as_deref(),
        Some("archived_at")
    );
}

#[test]
fn composite_primary_keys_are_stable() {
    // role_permissions：角色-权限一对多，复合主键 (role_id, perm_code)；
    // 单列主键会令一个角色只能挂一条权限码（语义破坏，且与迁移建表错位）
    let cols: Vec<String> = role_permissions::PrimaryKey::iter()
        .map(|k| k.to_string())
        .collect();
    assert_eq!(cols, ["role_id", "perm_code"]);
    // session_events：复合主键 (session_id, ordinal)（规范 1 例外条款）
    let cols: Vec<String> = session_events::PrimaryKey::iter()
        .map(|k| k.to_string())
        .collect();
    assert_eq!(cols, ["session_id", "ordinal"]);
}
