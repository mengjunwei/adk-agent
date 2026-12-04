//! 会话粘性指派表（sticky by session，设计 §3.1）。
//! 协调库表组：session_assignments.session_id → sessions 的引用走 FK 豁免①（跨库）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "session_assignments")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub session_id: Uuid, // FK 豁免①：与业务库 sessions 的引用由应用层校验
    pub node_id: Uuid,
    /// 指派租约到期（与 leases 表配合的执行权心跳）
    pub lease_expires_at: DateTimeUtc,
    pub generation: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
