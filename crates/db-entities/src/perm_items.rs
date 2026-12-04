//! 权限码种子表：协调库白名单（§2.4；cluster 下进独立协调库）。
//! 种子与迁移分离：清单由 bootstrap/admin-cli 维护（设计 §5.3），本表只承载注册结构。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "perm_items")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub code: String, // UNIQUE（迁移建）
    pub parent_id: Option<Uuid>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
