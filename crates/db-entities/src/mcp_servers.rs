//! MCP server 配置表。UNIQUE(tenant_id, slug) 租户内唯一（规范 13——L3 分片后
//! 跨租户撞名无法路由）。env_enc/headers_enc 为 AES-GCM 密文，mask 列存脱敏后的
//! 展示元数据（util-redact 产物）；初始配置经 admin-cli import 直写（设计 §4.1）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "mcp_servers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub slug: String,
    /// 1 stdio / 2 http（SMALLINT+CHECK 迁移建）
    pub transport: i16,
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub command: Option<String>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub args: Option<Json>,
    #[sea_orm(column_type = "VarBinary(StringLen::None)", nullable)]
    pub env_enc: Option<Vec<u8>>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub env_mask: Option<Json>,
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub base_url: Option<String>,
    #[sea_orm(column_type = "VarBinary(StringLen::None)", nullable)]
    pub headers_enc: Option<Vec<u8>>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub headers_mask: Option<Json>,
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
        None // 启用态由 enabled 布尔管理，无软删
    }
}
