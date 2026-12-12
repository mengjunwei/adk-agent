//! 用户表（组织基座 Task 4.1 全局化）：去 tenant_id（用户跨租户）、
//! is_admin 改名 is_platform_admin、disabled_at 停用列（停用即 401）。
//! 软删写法（规范 12 三库通吃）不变：软删时 username 原值迁 deleted_username、
//! username 置 NULL；全局 UNIQUE(username) 的 NULL 免检三库行为一致。
//! 禁止把时间戳 NULL 塞进唯一键（多行 NULL 会令约束失效）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub username: Option<String>, // 软删置 NULL（规范 12）
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub deleted_username: Option<String>, // 软删迁入原值
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub password_hash: String,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub display_name: String,
    pub is_platform_admin: bool,
    pub created_at: DateTimeUtc,
    pub deleted_at: Option<DateTimeUtc>,
    pub disabled_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
