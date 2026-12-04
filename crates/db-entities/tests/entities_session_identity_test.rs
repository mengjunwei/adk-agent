//! 实体元数据防漂移测试：表名与租户元数据契约锚定（结构约束由 Task 6 迁移测试与
//! SQLite roundtrip 兜底）。
use db_core::TenantScoped;
use db_entities::{grants, org_unit_members, perm_items, session_events, sessions, users};
use sea_orm::EntityName;

#[test]
fn session_identity_table_names_are_stable() {
    // 表名是迁移/实体/域层三方契约，禁止悄悄改名
    // （sea-orm 2.0.4：EntityName::table_name(&self)，Entity 为单元结构体可直接调用）
    assert_eq!(sessions::Entity.table_name(), "sessions");
    assert_eq!(session_events::Entity.table_name(), "session_events");
    assert_eq!(users::Entity.table_name(), "users");
    assert_eq!(perm_items::Entity.table_name(), "perm_items");
    assert_eq!(grants::Entity.table_name(), "grants");
    assert_eq!(org_unit_members::Entity.table_name(), "org_unit_members");
}

#[test]
fn tenant_scoped_metadata_covers_key_entities() {
    // users：软删列 deleted_at（规范 12：username 软删置 NULL、原值迁 deleted_username）
    assert!(<users::Entity as TenantScoped>::soft_delete_column().is_some());
    // sessions：软删语义是 archived_at
    assert!(<sessions::Entity as TenantScoped>::soft_delete_column().is_some());
    // session_events：append-only 事实表无软删
    assert!(<session_events::Entity as TenantScoped>::soft_delete_column().is_none());
    // 纯关联表不实现 TenantScoped——编译期即不可用，这里用类型层面无法表达，
    // 以 org_unit_members 不出现在实现清单为准（人工评审 + CI 脚本任务在计划 6 落实）
}
