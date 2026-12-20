//! shell 命令规则表（三层命令安全第一层，设计 §2.2 工具与安全域）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "shell_rules")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// 数值越小优先级越高（域层约定：priority 升序首个命中生效）
    pub priority: i32,
    #[sea_orm(column_type = "String(StringLen::N(512))")]
    pub pattern: String,
    /// 0 deny / 1 ask / 2 allow（SMALLINT+CHECK 迁移建）
    pub action: i16,
    /// 团队锚（E 件归属标注 ④）：NULL = 租户全域规则（存量语义）；锚定后仅该
    /// 团队会话参与裁决，管理列表可按团队过滤
    pub team_id: Option<Uuid>,
    pub enabled: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
