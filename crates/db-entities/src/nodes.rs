//! 集群节点表（发现层视图持久化，权威在 Raft；设计 §2.2 集群域）。
//! 协调库表组（FK 豁免①）：cluster 下进独立协调库，solo 下同文件逻辑表组。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "nodes")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub node_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub addr: String,
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub version: String,
    /// 能力清单（health capabilities 同源，设计 §4.1）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub capabilities: Option<Json>,
    /// 节点状态（SMALLINT+CHECK 迁移建：1 joining/2 active/3 leaving/4 gone）
    pub state: i16,
    pub last_heartbeat_at: DateTimeUtc,
    pub joined_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
// 协调表：全局视角，不实现 TenantScoped
