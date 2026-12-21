//! board_channels：板内频道（PK (board_id,name)；name_search 小写列应用层维护）。
//! created_by = 发帖者 session_id（参照实现的 {thread_id}::{agent_path} 剥离为单段）。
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
    /// 创建者 session_id（单段身份，D9 剥离）。迁移 DDL 为 uuid 键三方言
    /// （PG uuid/MySQL binary(16)/SQLite text，m20251206_000002_board
    /// uuid_column_type）——实体必须 Uuid 同构绑定；String 形态在 PG/MySQL
    /// 写入必败（text ≠ uuid/binary(16)，NEW-2 批 PG 真跑发现同族方言泄漏）
    pub created_by: Uuid,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
