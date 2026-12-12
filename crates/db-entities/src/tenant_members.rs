//! 租户成员表：复合主键 (tenant_id, user_id)，每行挂一个租户级角色（role_id → roles）。
//! 用户是全局身份，进团队的前提是先成为该租户的成员（spec §2.1 服务层约束）。
//! 带 tenant_id，实现 TenantScoped。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "tenant_members")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub tenant_id: Uuid, // FK→tenants CASCADE（迁移建）
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    pub role_id: Uuid, // FK→roles（迁移建）
    pub created_by: Uuid,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
