//! teams 表实体（组织与权限基座 spec §2.1）：租户下的扁平团队，是资源（供应商 / MCP /
//! skill / 会话）的归属域。UNIQUE(tenant_id, name) 在迁移建。archived_at 是团队
//! **归档/恢复**特性（类停用语义，W-NEW-08 include_archived 可查、恢复入口在列）——
//! 非删除语义；2026-12-20 硬删裁定下团队无 DELETE 端点，归档机制保留。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "teams")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    pub created_by: Uuid, // 创建者溯源列（2026-12-20 起 FK 退役，不再约束删除）
    pub created_at: DateTimeUtc,
    pub archived_at: Option<DateTimeUtc>, // 归档/恢复特性（非软删）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
}
