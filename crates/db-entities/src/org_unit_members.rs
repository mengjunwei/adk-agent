//! 组织成员纯关联表：复合主键 (unit_id, user_id)；无 tenant_id——经上级表 join 实现
//! 租户过滤（规范 4 注释路径，由 authz 域封装）。故不实现 TenantScoped。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "org_unit_members")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub unit_id: Uuid, // FK→org_units CASCADE（迁移建）
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
