//! 外部身份表：全局小白名单表（认证入口，不随租户分片，§2.4；cluster 下进独立
//! 协调库——solo 下同 SQLite 文件的逻辑表组）。UNIQUE(provider, external_id) 在迁移建。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "user_identities")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    /// "oidc" 等提供商标识
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub provider: String,
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub external_id: String,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub raw: Option<Json>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
// 白名单表：无 tenant_id、无软删——不实现 TenantScoped（经 user_id join 上级表过滤）
