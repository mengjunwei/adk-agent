//! board_channels：板内频道（PK (board_id,name)；name_search 小写列应用层维护）。
//! created_by = 发帖者 session_id（cortex 的 {thread_id}::{agent_path} 剥离为单段）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "board_channels")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub board_id: Uuid, // FK→boards CASCADE（迁移建）
    #[sea_orm(primary_key, auto_increment = false)]
    pub name: String,
    /// name 的小写副本（检索用，应用层 to_lowercase 维护）
    pub name_search: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub description: Option<String>,
    /// 创建者 session_id（单段身份，D9 剥离）
    pub created_by: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
