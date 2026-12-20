//! 角色表：租户级角色库（内置 + 自定义）；UNIQUE(tenant_id, code) 租户内唯一（规范 13）
//! 在迁移建。scope 说明角色能被分配在哪一级（组织与权限基座 spec §2.1 / §3.2）：
//! 1 租户级（挂 tenant_members）/ 2 团队级（挂 team_members）。内置角色权限集是代码常量
//! （authz::perms::BUILTIN_ROLES），builtin=true 拒改拒删。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

/// scope 列取值：租户级角色。
pub const ROLE_SCOPE_TENANT: i16 = 1;
/// scope 列取值：团队级角色。
pub const ROLE_SCOPE_TEAM: i16 = 2;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "roles")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub code: String,
    /// 显示名
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    /// 1 租户级 / 2 团队级（SMALLINT+CHECK 迁移建）
    pub scope: i16,
    /// 团队锚（E 件归属标注 ③）：scope=2 时可锚定具体团队（NULL = 租户全域——
    /// 存量语义，任意团队可挂）；scope=1 恒 NULL。锚定后仅该团队可挂此角色
    pub team_id: Option<Uuid>,
    /// 内置角色：权限集由代码常量播种，拒改拒删
    pub builtin: bool,
    pub created_at: DateTimeUtc,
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
