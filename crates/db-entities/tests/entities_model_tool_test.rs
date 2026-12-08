//! 模型/工具安全/审计/集群域实体元数据锚定。
use db_core::TenantScoped;
use db_entities::{audit_logs, llm_models, mcp_servers, session_assignments};
use sea_orm::EntityName;

#[test]
fn model_tool_cluster_table_names_are_stable() {
    // 表名是迁移/实体/域层三方契约，禁止悄悄改名
    // （sea-orm 2.0.4：EntityName::table_name(&self)，Entity 为单元结构体可直接调用）
    assert_eq!(llm_models::Entity.table_name(), "llm_models");
    assert_eq!(mcp_servers::Entity.table_name(), "mcp_servers");
    assert_eq!(audit_logs::Entity.table_name(), "audit_logs");
    // leases 表实体已随会话租约直替框架 adk_leases（store.migrate 自建）删除——
    // 旧表仅存量库留存（migration 链保留），无实体面（SessionLease 直替裁决）
    assert_eq!(
        session_assignments::Entity.table_name(),
        "session_assignments"
    );
}

#[test]
fn cluster_coordinator_tables_skip_tenant_scope() {
    // 集群协调表组（adk_leases/nodes/session_assignments）是全局视角数据，无 tenant_id、
    // 不实现 TenantScoped——软删元数据断言不可达（编译期保证），此处锚定审计表元数据。
    assert!(<audit_logs::Entity as TenantScoped>::soft_delete_column().is_none());
    // mcp_servers 有软删语义吗：无（enabled 布尔管理启用态），锚定 None
    assert!(<mcp_servers::Entity as TenantScoped>::soft_delete_column().is_none());
}
