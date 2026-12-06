//! goals 五态表迁移（goal 无人值守；状态机 CASE 语义由 goal 域 crate 承载，本迁移只落表）。
//! - 单会话单 goal：`UNIQUE(tenant_id, session_id)`（规范 12/13：唯一键两列全 NOT NULL + tenant_id 前导）
//! - 五态 SMALLINT+CHECK：1=active 2=paused 3=blocked 4=budget_limited 5=complete（规范 5）；
//!   仅 complete 是"可被新目标覆盖"的终态（覆盖语义在域层）
//! - **goals 表不带任何租约列**（D9 划界：认领下沉 adk_runs 租约；run_seq 是续跑轮序号非租约语义）
//! - goal 删除走会话级联（FK ON DELETE CASCADE，无软删列）
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 依赖 init 迁移已建 sessions（FK 父表），本迁移排在其后
        manager.exec_stmt(create_goals()).await?;
        // 普通索引单独建（SQLite 的 CREATE TABLE 不支持表内 INDEX 子句；
        // 唯一键走表内 CONSTRAINT 形态，惯例同 init 的 users 表）
        manager.exec_stmt(build_indexes()).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(Table::drop().table(Goals::Table).if_exists().to_owned())
            .await
    }
}

// ---------- Iden 定义（sea-orm-migration DeriveIden；变体 = 列名） ----------

#[derive(DeriveIden)]
enum Goals {
    Table,
    GoalId,
    TenantId,
    SessionId,
    Objective,
    Status,
    PauseReason,
    TokenBudget,
    TokensUsed,
    RunSeq,
    ConsecutiveEmptyRuns,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Sessions {
    Table,
    Id,
}

fn create_goals() -> TableCreateStatement {
    // 三库单一生成器通吃（同 init 的 sessions 表）：无分区诉求、无 nullable-unique、
    // 无哨兵默认值——uuid/timestamp_with_time_zone 列由 sea_query 按后端渲染
    // （MySQL binary(16)/timestamp、PG uuid/timestamptz、SQLite text）
    Table::create()
        .table(Goals::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(Goals::GoalId)
                .uuid()
                .not_null()
                .primary_key(),
        ) // UUIDv7 应用层生成（规范 1）
        .col(ColumnDef::new(Goals::TenantId).uuid().not_null()) // 租户前导（规范 13）
        .col(ColumnDef::new(Goals::SessionId).uuid().not_null())
        .col(ColumnDef::new(Goals::Objective).string_len(4096).not_null()) // 域层校验长度上限
        .col(
            ColumnDef::new(Goals::Status)
                .small_integer()
                .not_null()
                .default(1) // 缺省 active
                .check(Expr::col((Goals::Table, Goals::Status)).between(1, 5)),
        )
        // 置 paused 原因（无人值守轮遇审批存命令文本；恢复 active 时由域层 update CASE 清空）
        .col(ColumnDef::new(Goals::PauseReason).string_len(2048))
        .col(ColumnDef::new(Goals::TokenBudget).big_integer()) // NULL = 不限预算
        .col(
            ColumnDef::new(Goals::TokensUsed)
                .big_integer()
                .not_null()
                .default(0), // 跨轮累计（数据源 = usage 事件，两段式幂等）
        )
        .col(
            ColumnDef::new(Goals::RunSeq)
                .big_integer()
                .not_null()
                .default(0), // 续跑轮序号（enqueue 幂等键成分；非租约列，D9）
        )
        .col(
            ColumnDef::new(Goals::ConsecutiveEmptyRuns)
                .small_integer()
                .not_null()
                .default(0), // 连续空转计数（达阈值置 blocked）
        )
        .col(
            ColumnDef::new(Goals::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(Goals::UpdatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_goals_session")
                .from(Goals::Table, Goals::SessionId)
                .to(Sessions::Table, Sessions::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        // 规范 12/13：唯一键两列全 NOT NULL + tenant_id 前导（单会话单 goal）
        .index(
            Index::create()
                .name("uq_goals_tenant_session")
                .table(Goals::Table)
                .col(Goals::TenantId)
                .col(Goals::SessionId)
                .unique(),
        )
        .to_owned()
}

fn build_indexes() -> IndexCreateStatement {
    // worker 候选查询与管理面列表（回读/列表覆盖索引惯例同 init 的 build_indexes）
    Index::create()
        .name("idx_goals_tenant_status_updated")
        .table(Goals::Table)
        .col(Goals::TenantId)
        .col(Goals::Status)
        .col(Goals::UpdatedAt)
        .to_owned()
}
