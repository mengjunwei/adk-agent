//! 团队成员表：复合主键 (team_id, user_id)，每行挂一个团队级角色（role_id → roles）。
//! 纯关联表、无 tenant_id——租户维度经 teams join 取得（规范 4 注释路径），故不实现
//! TenantScoped。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "team_members")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub team_id: Uuid, // FK→teams CASCADE（迁移建）
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    pub role_id: Uuid, // FK→roles（迁移建）
    pub created_by: Uuid,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
