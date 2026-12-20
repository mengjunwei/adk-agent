//! 用户表（组织基座 Task 4.1 全局化）：去 tenant_id（用户跨租户）、
//! is_admin 改名 is_platform_admin、disabled_at 停用列（停用即 401）。
//! 软删机制退役（2026-12-20 owner 裁定：全平台删除一律硬删）——deleted_at/
//! deleted_username 列已随迁移 18 删除，账号删除 = 行级硬删；username 列保留
//! nullable 形态（SQLite 改 NOT NULL 须整表重建，users 被 8 处 FK 引用不可重建；
//! 应用层恒写 Some，NULL 仅存于历史遗留形态）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub username: Option<String>, // 应用层恒 Some（列形态遗留，见模块注释）
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub password_hash: String,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub display_name: String,
    pub is_platform_admin: bool,
    pub created_at: DateTimeUtc,
    pub disabled_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
