//! 模型供应商表（设计 §2.2 模型域）。api_key_enc 为 AES-GCM 密文（util-crypto envelope，
//! AAD=表名），key_suffix 供 UI 显示尾 8 位；UNIQUE 约束见迁移。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "llm_providers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    /// 1 openai-compatible / 2 anthropic（SMALLINT+CHECK 迁移建）
    pub protocol: i16,
    #[sea_orm(column_type = "String(StringLen::N(512))")]
    pub base_url: String,
    #[sea_orm(column_type = "VarBinary(StringLen::None)", nullable)]
    pub api_key_enc: Option<Vec<u8>>, // AES-256-GCM 密文 blob
    #[sea_orm(column_type = "String(StringLen::N(8))", nullable)]
    pub key_suffix: Option<String>,
    pub enabled: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
