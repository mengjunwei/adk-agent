//! goal 活跃时长计量迁移（后端联动批 2）：goals 表追加两列——累计活跃秒数与
//! 当前活跃段起点。快照派生 `time_used_seconds = active_seconds +
//! (active_since 非空 ? now - active_since : 0)`，GoalBar 已用时长从
//! "createdAt 起算近似"升级为活跃段精确计量（暂停/阻塞/预算耗尽期不计入）。
//! - 三方言 ALTER TABLE ADD COLUMN 追加（既有链不改——既有 migration 零触碰）；
//!   列类型由 sea_query 按后端渲染（bigint/big_integer、timestamptz/timestamp_with_time_zone）
//! - 存量行：active_seconds 默认 0、active_since NULL（无活跃段在途）——存量
//!   目标时长由前端回落 createdAt 近似（time_used_seconds=0 时），不倒退
//! - 结账语义在 goal 域 crate（跨 active 边界写路径的 store 侧结账，非本迁移）
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // SQLite 的 ALTER TABLE 单语句只支持一列（sea-query "Sqlite doesn't
        // support multiple alter options"）——逐列独立 ALTER（三方言通用）
        manager
            .alter_table(
                Table::alter()
                    .table(Goals::Table)
                    .add_column(
                        ColumnDef::new(Goals::ActiveSeconds)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Goals::Table)
                    .add_column(ColumnDef::new(Goals::ActiveSince).timestamp_with_time_zone())
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Goals::Table)
                    .drop_column(Goals::ActiveSince)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Goals::Table)
                    .drop_column(Goals::ActiveSeconds)
                    .to_owned(),
            )
            .await
    }
}

// ---------- Iden 定义（goals 迁移同款惯例） ----------

#[derive(DeriveIden)]
enum Goals {
    Table,
    ActiveSeconds,
    ActiveSince,
}
