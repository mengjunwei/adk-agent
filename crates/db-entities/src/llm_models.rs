//! 模型表。default_chat_model_id 自引用 FK + nullable-unique（规范 12 三库通吃）：
//! 值 = 本行 id 或 NULL（注意存的是 id，非 model_key 字符串，设计 §2.2 注释）；
//! UNIQUE(tenant_id, provider_id, model_key) 与 UNIQUE(tenant_id, default_chat_model_id)
//! 均在迁移建（规范 13：tenant_id 前导）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "llm_models")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub provider_id: Uuid, // FK→llm_providers（迁移建）
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub model_key: String,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub display_name: String,
    /// 上下文窗口/思考/视觉等能力（规范 7：真正的无结构字段）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub capabilities: Option<Json>,
    /// 自引用：= 本行 id 或 NULL（nullable unique + FK，迁移建）
    pub default_chat_model_id: Option<Uuid>,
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
