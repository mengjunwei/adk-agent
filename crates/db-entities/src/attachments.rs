//! 入站附件表（设计 §2.2 文件域）。object_key 指向对象存储；digest 供代理读校验。
//! 索引 (tenant_id, owner_user_id, created_at) 在迁移建。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "attachments")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_user_id: Uuid, // FK→users CASCADE（迁移建）
    /// FK SET NULL：会话删除后附件仍归用户（设计 §2.2）
    pub session_id: Option<Uuid>,
    /// 1 image / 2 doc / 3 file（SMALLINT+CHECK 迁移建）
    pub kind: i16,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub mime: String,
    pub size: i64,
    #[sea_orm(column_type = "String(StringLen::N(512))")]
    pub object_key: String,
    #[sea_orm(column_type = "Binary(32)")]
    pub digest: Vec<u8>,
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
        None // 生命周期回收走 artifact 域任务
    }
}
