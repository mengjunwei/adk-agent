//! 审批等待表落库迁移（等待表持久化批）：`approval_pending` 单表——窄接口
//! pending 行（REST approve/ask-answer 回填与工具重入 take_decision 的事实源），
//! 进程重启后挂起审批仍可回填（server 重启丢挂起审批缺口的落库面）。
//! - decision_json NULL=未决 / Some=已决（ApprovalDecision JSON 与 decided_at
//!   同行原子回填——CAS 回填面 `UPDATE ... WHERE decision_json IS NULL`、
//!   CAS 取走面 `UPDATE ... WHERE decision_json IS NOT NULL`，单行原子防重复消费）
//! - UNIQUE(tenant_id, function_call_id) = by_call 索引库形态（规范 13 租户前导；
//!   call_id 来自模型输出，无租户命名空间会跨租户串台）
//! - 无 FK：运行时短生命周期行（owner/session 父行存在性由域层装配保证；框架
//!   durable 参考 adk_approval_pending 同款无 FK TEXT 键口径），避免测试面
//!   免种父行的全量耦合
//! - answer 文本经 decision_json 的 Approve{answer} 承载（ask-answer 停靠回填
//!   既有收敛口径），不设独立 answer 列；answer_tx oneshot 通道不可持久化（内存）
//! - 三库方言：uuid/timestamp_with_time_zone/text 由 sea_query 按后端渲染
//!   （MySQL binary(16)/timestamp/text、PG uuid/timestamptz/text、SQLite text）
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 依赖 init 迁移已建的库结构（无 FK 父表依赖，时序仅按编号追加）
        manager.exec_stmt(create_approval_pending()).await?;
        // 普通索引单独建（SQLite 的 CREATE TABLE 不支持表内 INDEX 子句，goals 迁移同款）
        for idx in build_indexes() {
            manager.exec_stmt(idx).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(
                Table::drop()
                    .table(ApprovalPending::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}

// ---------- Iden 定义（goals 迁移同款惯例：枚举名 = 表名，变体 = 列名） ----------

#[derive(DeriveIden)]
enum ApprovalPending {
    Table,
    Id,
    TenantId,
    SessionId,
    OwnerUserId,
    RunId,
    FunctionCallId,
    Tool,
    Preview,
    CreatedAt,
    DecisionJson,
    DecidedAt,
}

fn create_approval_pending() -> TableCreateStatement {
    Table::create()
        .table(ApprovalPending::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(ApprovalPending::Id)
                .uuid()
                .not_null()
                .primary_key(),
        ) // = request_id，UUIDv7 应用层生成（规范 1）
        .col(ColumnDef::new(ApprovalPending::TenantId).uuid().not_null()) // 租户前导（规范 13）
        .col(ColumnDef::new(ApprovalPending::SessionId).uuid().not_null())
        .col(
            ColumnDef::new(ApprovalPending::OwnerUserId)
                .uuid()
                .not_null(),
        )
        .col(
            ColumnDef::new(ApprovalPending::RunId)
                .string_len(255)
                .not_null(),
        )
        .col(
            ColumnDef::new(ApprovalPending::FunctionCallId)
                .string_len(255)
                .not_null(),
        )
        .col(
            ColumnDef::new(ApprovalPending::Tool)
                .string_len(64)
                .not_null(),
        )
        .col(ColumnDef::new(ApprovalPending::Preview).text().not_null())
        .col(
            ColumnDef::new(ApprovalPending::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(ApprovalPending::DecisionJson).text().null()) // NULL=未决 / Some=已决
        .col(
            ColumnDef::new(ApprovalPending::DecidedAt)
                .timestamp_with_time_zone()
                .null(),
        )
        .to_owned()
}

fn build_indexes() -> Vec<IndexCreateStatement> {
    vec![
        // by_call 索引库形态：by_call 索引 = function_call_id 唯一约束（租户组键）
        Index::create()
            .name("uq_approval_pending_tenant_call")
            .table(ApprovalPending::Table)
            .col(ApprovalPending::TenantId)
            .col(ApprovalPending::FunctionCallId)
            .unique()
            .to_owned(),
        // list_pending / inbox_by_session 会话过滤面
        Index::create()
            .name("idx_approval_pending_tenant_session")
            .table(ApprovalPending::Table)
            .col(ApprovalPending::TenantId)
            .col(ApprovalPending::SessionId)
            .to_owned(),
    ]
}
