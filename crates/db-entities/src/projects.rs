//! projects 表实体（P2 项目域批 1，owner 需求「项目挂在团队下，会话/任务新建选项目」）：
//! 团队内的项目分组容器。UNIQUE(team_id, name) 在迁移建——同团队名唯一、跨团队同名
//! 天然隔离（owner 隔离要求在存储层的延续）。删除 = 硬删（2026-12-20 owner 裁定：
//! 全平台删除一律硬删——绑定会话先移团队默认项目再删行，无归档态）。
//! 会话挂点为 sessions.project_id 可空列；goals 经 session join 派生归属（不加列）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "projects")]
pub struct Model {
    /// UUIDv7（规范 1：应用层生成）
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// 所属团队（FK→teams，迁移建 Restrict）——项目的作用域边界
    pub team_id: Uuid,
    /// 同团队内唯一（UNIQUE(team_id, name) 迁移建）；跨团队同名互不干扰
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub name: String,
    #[sea_orm(column_type = "String(StringLen::N(2048))")]
    pub description: Option<String>,
    pub created_by: Uuid, // 创建者溯源列（2026-12-20 起 FK 退役，不再约束删除）
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    /// 工作区 provision 元数据（item229 P1 worktree 基座·DB 一列，单向追加迁移
    /// 零存量回填）：`{kind: "managed"|"git_clone", state: "empty"|"provisioning"|
    /// "ready"|"failed", provisioned_at, error}`——主仓惰性 provision（acquire 锁内
    /// ensure_main_repo）完成后 best-effort 落 ready；state 兼作跨节点乐观占位
    /// （P4 集群 claim：UPDATE … WHERE state IN ('empty','failed')）。git_clone
    /// kind 为 P5 另票（D8）。
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub workspace: Option<Json>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
}
