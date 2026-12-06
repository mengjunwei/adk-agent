//! boards：每用户一块共享板（user_id UNIQUE——用户隔离即租户隔离，tenant_id
//! 冗余列随写带入供 TenantScope 网关过滤，规范 4）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "boards")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub board_id: Uuid,
    pub tenant_id: Uuid,
    /// UNIQUE：每用户一块板（迁移建）
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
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
