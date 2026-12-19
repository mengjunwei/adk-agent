//! 插件元数据存储：plugins 表 CRUD（sea_orm；对齐 cortex 形状——能力不物化仅存元数据）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "plugins")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub team_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    #[sea_orm(column_type = "String(StringLen::N(64))", default_value = "")]
    pub version: String,
    #[sea_orm(column_type = "String(StringLen::N(128))", default_value = "")]
    pub display_name: String,
    #[sea_orm(column_type = "Text", default_value = "")]
    pub description: String,
    #[sea_orm(column_type = "String(StringLen::N(32))", default_value = "")]
    pub source_format: String,
    pub status: i16,
    pub owner_user_id: Uuid,
    pub has_mcp: bool,
    #[sea_orm(column_type = "String(StringLen::N(64))", default_value = "")]
    pub manifest_digest: String,
    #[sea_orm(column_type = "JsonBinary", default_value = "{}")]
    pub manifest_json: Json,
    pub installed_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
