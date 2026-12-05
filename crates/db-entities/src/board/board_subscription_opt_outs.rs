//! board_subscription_opt_outs：退订记录（抵消 post 自动订阅；结构与订阅表同构；
//! 无 FK——cortex 同款）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "board_subscription_opt_outs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub board_id: Uuid,
    /// 0 channel / 1 thread（SMALLINT+CHECK 迁移建）
    pub target_kind: i16,
    pub target: String,
    pub agent: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
