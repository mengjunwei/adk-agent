//! 分布式租约表：全系统互斥的唯一出口（设计 §3.1 fencing 层）。
//! key 主键 + owner + generation 单调（fencing token）+ expires_at；
//! CAS 语义由 lease crate 的条件 UPDATE 实现（本表只承载状态）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "leases")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub key: String,
    pub owner_node_id: String,
    /// 单调递增 fencing token：旧持有者易主后的写入被消费方按 generation 挡住
    pub generation: i64,
    pub expires_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
