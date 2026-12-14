//! 会话表（设计 §2.2 会话域；列表索引 (team_id, owner_user_id, last_active_at DESC) 在迁移建）。
//! 会话归团队（组织与权限基座 spec §2.2）：team_id 是归属域，访问按团队作用域判定；
//! visibility 1 团队 / 2 私有（会话默认私有——属主、session:manage_any 或显式授权可读）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

/// visibility 列取值：团队内可见。
pub const VISIBILITY_TEAM: i16 = 1;
/// visibility 列取值：私有（属主、管理者与显式授权可见）。
pub const VISIBILITY_PRIVATE: i16 = 2;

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
    /// 所属团队（FK→teams，迁移建）
    pub team_id: Uuid,
    /// 1 团队 / 2 私有（SMALLINT+CHECK 迁移建；会话默认 2）
    pub visibility: i16,
    /// 所属项目（FK→projects，迁移建 Restrict；**必选语义**——P2 决策①，零存量
    /// 无回填）。goals 经本列 join 派生项目归属（不加列）。
    pub project_id: Uuid,
    /// 绑定供应商（FK→llm_providers，迁移建 Restrict；批4a-v2 **必选语义**——
    /// 会话选供应商本体，解析链以本列为一级锚）。
    pub provider_id: Uuid,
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
