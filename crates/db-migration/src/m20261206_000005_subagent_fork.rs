//! `subagent_launches` 加 `fork_src_ordinal` 列迁移（二期 subagent Fork 模式 Task 1）：
//! - `fork_src_ordinal BIGINT NULL`——fork 复制点上界（父会话 ordinal 口径）；
//!   NULL = fresh 模式，或 fork 复制前崩溃的残条
//! - **登记属性非状态列**（红线不破说明）：该列是 launch 描述的一部分（同
//!   task/mode 列性质——登记时一次写入后不再变更），`subagent_launches` 表
//!   仍无状态列、无 result 列、无租约列——状态/结果/预算全由
//!   `SubagentRecord::from_runs(launch, runs)` 派生
//! - 子会话 `sessions` 行**不写** `fork_session_id`/`fork_ordinal` 引用列的裁定：
//!   fork 是物理拷贝（子会话自有事件行），非前缀引用；写引用列会触发 audit
//!   归档 Restrict 联动（父会话 purge/archive 被子会话卡住）——fork 溯源改走
//!   本列
//! - 无索引需求：无按该列查询的面（登记属性只随行读取）
//! - 两方言方言收敛（MySQL 支持已下线）：big_integer 由 sea_query 按后端渲染（同本表 depth 列口径——
//!   SQLite integer/PG bigint）
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.alter_table(add_fork_src_ordinal()).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 反向删列（`if_exists` 是 drop_table 形态，alter 侧直接按名删——
        // 本迁移只增此列，down 与 up 严格互逆）
        manager.alter_table(drop_fork_src_ordinal()).await
    }
}

// ---------- Iden 定义（同 m20261206_000003 惯例：枚举名 = 表名，变体 = 列名） ----------

#[derive(DeriveIden)]
enum SubagentLaunches {
    Table,
    ForkSrcOrdinal,
}

fn add_fork_src_ordinal() -> TableAlterStatement {
    Table::alter()
        .table(SubagentLaunches::Table)
        .add_column(
            ColumnDef::new(SubagentLaunches::ForkSrcOrdinal)
                .big_integer()
                .null(),
        )
        .to_owned()
}

fn drop_fork_src_ordinal() -> TableAlterStatement {
    Table::alter()
        .table(SubagentLaunches::Table)
        .drop_column(SubagentLaunches::ForkSrcOrdinal)
        .to_owned()
}
