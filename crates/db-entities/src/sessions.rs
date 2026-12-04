//! 会话表（设计 §2.2 会话域；索引 (tenant_id, owner_user_id, last_active_at DESC) 在迁移建）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "sessions")]
pub struct Model {
    /// UUIDv7（规范 1：应用层生成）
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_user_id: Uuid, // FK→users，迁移建 ON DELETE CASCADE
    /// 列表标题物化列（截断在域层做）
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub title: Option<String>,
    pub model_id: Option<Uuid>, // FK→llm_models（Task 5 定义，迁移建）
    /// 仅会话级覆盖项（思考级别/审批策略/沙箱档；规范 7：结构化项禁塞 JSON）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub settings: Option<Json>,
    /// 1 web / 2 desktop / 3 api（规范 5：SMALLINT + CHECK 在迁移建）
    pub source: i16,
    /// fork 源会话（前缀共享零复制，见 transcript::fork）
    pub fork_session_id: Option<Uuid>,
    /// fork 点（fork_ordinal，src 会话的 ordinal 上界）
    pub fork_ordinal: Option<i64>,
    /// 物化活跃时间（列表排序不碰 events，设计 §2.3 读路径预算）
    pub last_active_at: DateTimeUtc,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    pub archived_at: Option<DateTimeUtc>, // 软删语义（规范 12：不进任何唯一键）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::OwnerUserId",
        to = "super::users::Column::Id"
    )]
    Owner,
}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        Some(Column::ArchivedAt)
    }
}
