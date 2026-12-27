//! 权限码种子表：协调库白名单（§2.4；cluster 下进独立协调库）。
//! 权限码经迁移幂等播种（组织与权限基座 spec §3.1），本表只承载注册结构；
//! Rust 侧唯一字面源是 `auth::authz::perms::CATALOG`。
use sea_orm::entity::prelude::*;

/// kind 列取值：菜单类（控制入口显隐）。
pub const PERM_KIND_MENU: i16 = 1;
/// kind 列取值：资源类（控制接口操作）。
pub const PERM_KIND_RESOURCE: i16 = 2;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "perm_items")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub code: String, // UNIQUE（迁移建）
    pub parent_id: Option<Uuid>,
    /// 1 菜单 / 2 资源（SMALLINT+CHECK 迁移建）
    pub kind: i16,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
