//! 审计日志表：按月 RANGE 分区、主键 (created_at, id)（规范 10：分区键天然含于主键；
//! 跨分区 id 唯一性由 UUIDv7 应用层保证）。分区表不建 FK（规范 2 豁免②）——user 归属
//! 应用层校验。三组覆盖索引（tenant/tenant+user/tenant+operation）在迁移建，随分区
//! 自动携带分区键。TTL 默认 12 个月，租户可配（0=永久）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "audit_logs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub created_at: DateTimeUtc, // 分区键在主键前导
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid, // UUIDv7，应用层全局唯一
    pub tenant_id: Uuid,
    /// 行内团队归宿（E 件归属标注：audit_mw 写行时的 team 上下文；可空——
    /// 租户级/平台级操作无团队解析面为 NULL。分区表无 FK，归属应用层校验）
    pub team_id: Option<Uuid>,
    pub user_id: Option<Uuid>, // FK 豁免②：分区表无 FK，归属应用层校验
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub operation: String,
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub resource_type: String,
    pub resource_id: Option<Uuid>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub detail: Option<Json>,
    #[sea_orm(column_type = "String(StringLen::N(45))", nullable)]
    pub ip: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // append-only：TTL 走分区维护任务
    }
}
