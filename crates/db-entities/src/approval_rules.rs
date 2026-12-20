//! 常驻审批规则表。两处规范落点：
//! ① session_id 用哨兵 00000000-…-00000000 而非 NULL（NULL 免检会令唯一约束对
//!   scope=0 整体失效，规范 12）；scope=1 时为真实会话 id，应用层校验归属；
//! ② prefix_digest（sha256）进唯一索引，唯一索引禁含原串（规范 7）。
//! UNIQUE(user_id, scope, session_id, tool, prefix_digest) 在迁移建。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "approval_rules")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    /// 0 user（常驻）/ 1 session（会话内）（SMALLINT+CHECK 迁移建）
    pub scope: i16,
    /// 哨兵零值 UUID（非 NULL，规范 12）
    #[sea_orm(default_value = "00000000-0000-0000-0000-000000000000")]
    pub session_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub tool: Option<String>,
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub prefix: Option<String>,
    /// prefix 的 sha256 摘要（唯一索引用，规范 7）
    #[sea_orm(column_type = "Binary(32)", nullable)]
    pub prefix_digest: Option<Vec<u8>>,
    /// 完整命令 sha256（fingerprint_of）——逐命令白名单，命令 prefix 外任何部分变化即失效回 Ask（原设计"工具声明指纹"口径由本注释修订吸收，approval 域实现为准）
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub fingerprint: Option<String>,
    /// 团队锚（E 件归属标注 ④）：NULL = 租户全域规则（存量语义）；锚定后仅该
    /// 团队会话参与常驻放行判定，管理列表可按团队过滤
    pub team_id: Option<Uuid>,
    pub enabled: bool,
    pub expires_at: Option<DateTimeUtc>,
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
        None // enabled + expires_at 管理生效性
    }
}
