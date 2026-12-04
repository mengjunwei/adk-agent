//! 授权簿（设计 §2.2）：祖孙闭包继承的判定底表；六列 UNIQUE 在迁移建
//! （规范 13：以 tenant_id 前导）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "grants")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// 1 user / 2 role / 3 org_unit（SMALLINT+CHECK 迁移建）
    pub subject_type: i16,
    pub subject_id: Uuid,
    /// 资源类型（命名资源也发号，统一 uuid）
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub resource_type: String,
    pub resource_id: Uuid,
    /// 关系（view/edit/manage 等授权动词）
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub relation: String,
    pub created_by: Uuid, // FK→users（迁移建）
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
