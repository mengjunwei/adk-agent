//! 租户表（设计 §2.2 身份与权限域）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "tenants")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    /// 品牌资源对象存储引用（禁 data URL 入库，设计 §2.2）
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub brand_ref: Option<String>,
    /// 租户创建者（QA-DEF-P3-RBAC 派生模型自举锚：创建者恒为租户管理员；
    /// 迁移回填自派生前 tenant_admin 成员行，零存量后非 NULL）
    #[sea_orm(nullable)]
    pub created_by: Option<Uuid>,
    /// 1 启用 / 0 停用（批③ QA 收口终态语义：停用/软删租户在判定层整体出界——
    /// 成员读/写/登录显式拒绝，authz::tenant_is_alive 单一事实源）
    pub status: i16,
    /// 软删时间（对齐 teams/projects 软删口径；NULL=未删）
    #[sea_orm(nullable)]
    pub archived_at: Option<DateTimeUtc>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::Id // 租户表自身主键即作用域键
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
