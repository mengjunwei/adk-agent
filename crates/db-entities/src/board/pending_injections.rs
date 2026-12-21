//! pending_injections：待注入通知队列（at-most-once 投递核心；无 FK——高频写清
//! 路径不做引用完整性，参照实现同款）。kind 收敛单值 1（board_post；CHECK 留扩展位，
//! 二期子代理树区分 kind 时改 CHECK 零迁移）。consumed_at NULL=未消费。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "pending_injections")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub seq: i64,
    /// 路由键 = 会话 id（uuid 键——PG/MySQL/SQLite 三方言实体同构，迁移返工对照
    /// 注释见 m20251206_000002_board::create_pending_injections）
    pub session_id: Uuid,
    /// 1 = board_post（单值；CHECK 留扩展位）
    pub kind: i16,
    /// 渲染好的通知信封文本
    #[sea_orm(column_type = "Text")]
    pub envelope: String,
    pub created_at: DateTimeUtc,
    /// NULL=未消费；drain 单事务标记（at-most-once）
    pub consumed_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
