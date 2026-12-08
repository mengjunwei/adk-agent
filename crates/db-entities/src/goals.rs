//! goals 五态表（goal 无人值守；迁移建 UNIQUE(tenant_id, session_id) 单会话单 goal）。
//! 状态机 CASE 语义在 goal 域 crate；本实体只落结构与租户作用域。
//! 无软删列——goal 删除走会话级联（FK ON DELETE CASCADE）；无租约列（D9：
//! 认领下沉 adk_runs 租约，run_seq 是续跑轮序号非租约语义）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "goals")]
pub struct Model {
    /// UUIDv7（规范 1：应用层生成）
    #[sea_orm(primary_key, auto_increment = false)]
    pub goal_id: Uuid,
    pub tenant_id: Uuid,
    /// FK→sessions，迁移建 ON DELETE CASCADE；UNIQUE(tenant_id, session_id) 单会话单 goal
    pub session_id: Uuid,
    /// 目标描述（长度上限 4096，域层校验）
    #[sea_orm(column_type = "String(StringLen::N(4096))")]
    pub objective: String,
    /// 1 active / 2 paused / 3 blocked / 4 budget_limited / 5 complete
    /// （规范 5：SMALLINT + CHECK 在迁移建；仅 complete 是可覆盖终态）
    pub status: i16,
    /// 置 paused 原因（无人值守轮遇审批存命令文本；恢复 active 时由域层 CASE 清空）
    #[sea_orm(column_type = "String(StringLen::N(2048))")]
    pub pause_reason: Option<String>,
    /// 单目标 token 预算（NULL = 不限预算）
    pub token_budget: Option<i64>,
    /// 跨轮累计（数据源 = usage 事件，两段式幂等）
    pub tokens_used: i64,
    /// 续跑轮序号（enqueue 幂等键成分；非租约列——认领下沉 adk_runs，D9）
    pub run_seq: i64,
    /// 连续空转计数（达阈值置 blocked）
    pub consecutive_empty_runs: i16,
    /// 累计活跃秒数（离开 active 的结账写入；快照 time_used_seconds 的基段）
    pub active_seconds: i64,
    /// 当前活跃段起点（进入 active 记 now、离开清空；NULL = 无在途活跃段）
    pub active_since: Option<DateTimeUtc>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::sessions::Entity",
        from = "Column::SessionId",
        to = "super::sessions::Column::Id"
    )]
    Session,
}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    // 无软删列：goal 随会话删除级联消亡
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
