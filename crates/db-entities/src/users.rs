//! 用户表。软删写法（规范 12 三库通吃）：软删时 username 原值迁 deleted_username、
//! username 置 NULL；UNIQUE(tenant_id, username) 的 NULL 免检三库行为一致。
//! 禁止把时间戳 NULL 塞进唯一键（多行 NULL 会令约束失效）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub username: Option<String>, // 软删置 NULL（规范 12）
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub deleted_username: Option<String>, // 软删迁入原值
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub password_hash: String,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub display_name: String,
    pub is_admin: bool,
    pub created_at: DateTimeUtc,
    pub deleted_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        Some(Column::DeletedAt)
    }
}
