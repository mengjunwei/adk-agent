//! MCP server 配置表。UNIQUE(team_id, slug) 团队内唯一（组织与权限基座 spec §2.2）。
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
    /// 显示名（中文名称批：列表主列展示，slug 小字辅助；创建必填，存量回填=slug）
    #[sea_orm(column_type = "String(StringLen::N(256))", default_value = "")]
    pub display_name: String,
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
    /// 来源插件 id（可空：非插件携带的技能/MCP 为 None；插件启停/卸载联动按此列定位，不设 FK 由域服务级联硬清）
    pub plugin_id: Option<Uuid>,
    /// 所属团队（FK→teams，迁移建）——资源归属域，组织与权限基座 spec §2.2
    pub team_id: Uuid,
    /// 1 团队 / 2 私有（取值见 `crate::sessions::VISIBILITY_*`；资源默认团队可见）
    pub visibility: i16,
    /// 属主（FK→users，迁移建）：对本行有全部权利（修改 / 删除 / 共享）
    pub owner_user_id: Uuid,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
}
