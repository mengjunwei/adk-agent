//! 审批等待表落库（等待表持久化批）：窄接口 pending 行——REST approve/ask-answer
//! 回填与工具重入 take_decision 的事实源，进程重启后挂起审批仍可回填。
//! - decision_json：None=未决；Some=已决（ApprovalDecision JSON 与 decided_at 同行
//!   原子写——回填/取走都是单行条件 UPDATE（CAS），原子性由行级写保证）
//! - UNIQUE(tenant_id, function_call_id)：by_call 索引的库形态（call_id 来自模型
//!   输出，无租户命名空间会跨租户串台——同内存版组键语义，迁移建）
//! - 无 FK（登记 deviations）：运行时短生命周期行，owner/session 父行存在性由域层
//!   装配保证，测试面免种父行；框架参考 adk_approval_pending 同为无 FK TEXT 键口径
//! - answer 文本不落独立列：经 decision_json 的 Approve{answer} 承载（ask-answer
//!   停靠回填路径既有收敛口径）；answer_tx oneshot 通道不可持久化，留内存
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "approval_pending")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid, // = request_id（UUIDv7 应用层生成，规范 1）
    pub tenant_id: Uuid,
    pub session_id: Uuid,
    /// 等待项属主（会话属主）——approve/ask-answer 端点归属过滤事实源
    pub owner_user_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub run_id: String,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub function_call_id: String,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub tool: String,
    /// 工具参数预览（已脱敏；approve remember 落规则的命令事实源）
    #[sea_orm(column_type = "Text")]
    pub preview: String,
    /// TTL 锚点（写入期惰性回收）
    pub created_at: DateTimeUtc,
    /// None=未决；Some=已决（ApprovalDecision JSON）
    #[sea_orm(column_type = "Text", nullable)]
    pub decision_json: Option<String>,
    /// 已决时点（排障面；未决 NULL）
    pub decided_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // TTL 惰性回收 + cancel 显式删行，无软删列
    }
}
