//! 会话事件表：transcript 事实源，append-only；复合主键 (session_id, ordinal)（规范 1 例外条款）。
//! 分区表：MySQL KEY(session_id) / PG HASH(session_id)（规范 10）——分区表不建 FK（规范 2 豁免②），
//! session 域删除与 TTL 归档任务负责级联清理；tenant_id 冗余列使 L3 分片路由自包含（§2.4）。
//! 回放：WHERE session_id=? AND ordinal>:cursor ORDER BY ordinal（规范 9 增量游标，禁全量拉取）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "session_events")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub session_id: Uuid,
    pub tenant_id: Uuid, // 冗余列：写入随会话带入（transcript::append 负责）
    /// 会话内单调；写入方持会话租约（lease）保证无并发分配
    #[sea_orm(primary_key, auto_increment = false)]
    pub ordinal: i64,
    /// 15 种（message/tool_call/tool_result/thinking/usage/checkpoint/model_switched/
    /// compacted/artifact/steer/run_started/run_finished/run_error/run_interrupted/
    /// approval_requested；13 种与 SSE 事件一一对应，checkpoint/model_switched 不下发）
    pub kind: i16,
    /// 1 user / 2 assistant / 3 system / 4 tool
    pub role: Option<i16>,
    /// 子代理路径（二期 multi-agent 预留，root=''）
    #[sea_orm(default_value = "", column_type = "String(StringLen::N(128))")]
    pub agent_path: String,
    /// ≤64KB 内联（规范 8 大块外置）
    #[sea_orm(column_type = "Text", nullable)]
    pub text: Option<String>,
    /// >64KB 外置对象存储 key（内容寻址，见 transcript::append）
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub content_ref: Option<String>,
    /// sha256(32 字节)：读路径校验兜底 Windows 掉电残余（设计 §3.4）
    #[sea_orm(column_type = "Binary(32)", nullable)]
    pub content_digest: Option<Vec<u8>>,
    /// 工具名/耗时/模型 id 等（可索引字段抽列，规范 7）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub meta: Option<Json>,
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {} // 分区表 FK 豁免②：运行时 join 由域层显式过滤

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // append-only 事实表：无软删
    }
}
