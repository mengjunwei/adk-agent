//! 角色-权限码纯关联表。perm_items 在协调库白名单（§2.4）：
//! FK 豁免条款①（规范 2）——不建 FK，引用完整性由应用层校验（迁移注释同步）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "role_permissions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub role_id: Uuid, // FK→roles CASCADE（迁移建）
    /// 权限码（域:动作 二段式，见设计 §4.1 命名规范）
    /// 复合主键 (role_id, perm_code)：角色-权限一对多，单列主键会限制每角色仅一条权限
    #[sea_orm(
        primary_key,
        auto_increment = false,
        column_type = "String(StringLen::N(64))"
    )]
    pub perm_code: String, // FK 豁免①：perm_items 在协调库，应用层校验
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
