//! `subagent_launches` 登记表迁移（二期 subagent P3 Task 1，best-practices §12.4）：
//! - launch 身份面（scope 查询入口 parent_session_id + start 幂等键 start_key UNIQUE）
//! - **无状态列、无 result 列、无租约列**（存储裁定红线：SubagentRecord 为
//!   from_runs 派生视图，事实源 = (launch, runs)——launches 行只是登记，非状态机；
//!   执行权归 adk_runs lease，D9 双租约划界）
//! - parent 明细 JSON 列无损落库（锁定源码 SubagentRecord::from_runs 以
//!   launch.parent.clone() 派生 record，行面必须能重建完整 SubagentParent——
//!   计划 DDL 无明细列与契约冲突的最小 diff 对齐，登记 deviations）
//! - 不建 FK：子会话 `subagent-{id}` 落 adk_runs（run store 域），业务库仅登记；
//!   孤儿残条由 sweeper 按 created_at 窗口清理（Task 5），不走引用级联
//! - 三库单一生成器通吃（同 goals 迁移形态）：uuid/timestamp_with_time_zone 列
//!   由 sea_query 按后端渲染（MySQL binary(16)/timestamp、PG uuid/timestamptz、SQLite text）
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 依赖 init 迁移已建 sessions（语义父表），本迁移排在其后；不建 FK（见头注）
        manager.exec_stmt(create_launches()).await?;
        // 普通索引单独建（SQLite 的 CREATE TABLE 不支持表内 INDEX 子句，goals 同款惯例）
        manager.exec_stmt(build_indexes()).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(
                Table::drop()
                    .table(SubagentLaunches::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}

// ---------- Iden 定义（sea-orm-migration DeriveIden；变体 = 列名，枚举名 = 表名） ----------

#[derive(DeriveIden)]
enum SubagentLaunches {
    Table,
    Id,
    TenantId,
    ParentSessionId,
    Name,
    Target,
    Parent,
    Mode,
    Depth,
    NotifyParent,
    Task,
    StartKey,
    CreatedAt,
}

fn create_launches() -> TableCreateStatement {
    Table::create()
        .table(SubagentLaunches::Table)
        .if_not_exists()
        // VARCHAR(255) PK：brief 写 TEXT——MySQL TEXT 列落不了主键，取三库可行上限
        // （id 内容为 util-id UUID string，36 字符，255 足够；登记 deviations）
        .col(
            ColumnDef::new(SubagentLaunches::Id)
                .string_len(255)
                .not_null()
                .primary_key(),
        ) // UUIDv7 应用层生成（规范 1）
        .col(ColumnDef::new(SubagentLaunches::TenantId).uuid().not_null()) // 租户键（scope 双键之一）
        .col(
            ColumnDef::new(SubagentLaunches::ParentSessionId)
                .uuid()
                .not_null(),
        ) // 父会话（scope 查询入口）
        .col(
            ColumnDef::new(SubagentLaunches::Name)
                .string_len(255)
                .not_null(),
        )
        .col(
            ColumnDef::new(SubagentLaunches::Target)
                .string_len(255)
                .not_null(),
        )
        // SubagentParent 全字段 serde JSON（camelCase）——from_runs 派生的无损重组面
        .col(ColumnDef::new(SubagentLaunches::Parent).text().not_null())
        .col(
            ColumnDef::new(SubagentLaunches::Mode)
                .string_len(16)
                .not_null(),
        ) // "fresh"/"fork"
        .col(
            ColumnDef::new(SubagentLaunches::Depth)
                .big_integer()
                .not_null(),
        )
        .col(
            ColumnDef::new(SubagentLaunches::NotifyParent)
                .boolean()
                .not_null(),
        )
        .col(ColumnDef::new(SubagentLaunches::Task).text().not_null())
        // start 幂等键（UNIQUE；NULL 不参与唯一约束——无幂等键各行独立，三库同语义）
        .col(
            ColumnDef::new(SubagentLaunches::StartKey)
                .string_len(512)
                .unique_key(),
        )
        .col(
            ColumnDef::new(SubagentLaunches::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}

fn build_indexes() -> IndexCreateStatement {
    // host list(scope) 的父会话入口索引
    Index::create()
        .name("idx_subagent_launches_parent")
        .table(SubagentLaunches::Table)
        .col(SubagentLaunches::ParentSessionId)
        .to_owned()
}
