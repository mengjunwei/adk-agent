//! 用户-角色纯关联表：复合主键 (user_id, role_id)；无 tenant_id，经 users join 过滤。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "user_roles")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    #[sea_orm(primary_key, auto_increment = false)]
    pub role_id: Uuid, // FK→roles CASCADE（迁移建）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
