//! board_subscriptions：订阅关系（PK 四列；target_kind SMALLINT+CHECK 迁移建；
//! 无 FK——高频写清路径不做引用完整性，cortex 同款）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "board_subscriptions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub board_id: Uuid,
    /// 0 channel / 1 thread（SMALLINT+CHECK 迁移建）
    pub target_kind: i16,
    /// 频道名或线程 root 帖 id
    pub target: String,
    /// 订阅者 session_id（单段身份，D9 剥离）
    pub agent: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
