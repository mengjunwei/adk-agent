//! P2-C1 检查点指针表（集群批次 2 设计 §2.3②，冲突矩阵集成点 2）：`workspace_checkpoints`
//! 一行/project——主仓文件树检查点在对象存储的指针（object_key）与围栏锚
//! （epoch=工作区租约世代、generation=项目内检查点序号）。归属我方自有表的理由：
//! 框架 `RunCheckpointRef` 变体集固定（adk-core run_store.rs:123-157，3.1.0 锁版
//! 不可扩展，冲突矩阵 D-6）且框架不读此表（上游演化冲突=无）。
//! - 写序规格（§2.3③）：先对象存储 put 后指针 CAS——`UPDATE … WHERE
//!   project_id=? AND (epoch < ? OR (epoch = ? AND generation < ?))` 单调只进不退
//!   （affected=1 才认赢；zombie 旧 epoch 晚到恒拒——机制模型=框架 check_fence
//!   durable_transitions.rs:100-105 同构）；崩溃窗=对象已传指针未写 → 指针 stale
//!   =安全方向（冲突矩阵 D-1 时序②）。
//! - 无 FK（approval_pending 运行时行同款豁免）：项目硬删由 glue purge 路径显式
//!   清行（防孤儿指针指向已删项目）；GC 安全集按行内 object_key 判定（§2.3⑥）。
//! - 三库方言：uuid/timestamp_with_time_zone/text/big_integer 由 sea_query 按后端
//!   渲染（MySQL binary(16)/timestamp/text/bigint、PG uuid/timestamptz/text/bigint、
//!   SQLite text/int）。
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.exec_stmt(create_workspace_checkpoints()).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(
                Table::drop()
                    .table(WorkspaceCheckpoints::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}

// ---------- Iden 定义（approval_pending 迁移同款惯例：枚举名 = 表名，变体 = 列名） ----------

#[derive(DeriveIden)]
enum WorkspaceCheckpoints {
    Table,
    ProjectId,
    RunId,
    Epoch,
    Generation,
    ObjectKey,
    ManifestDigest,
    HostNodeUuid,
    BaseEventCount,
    WrittenAt,
}

fn create_workspace_checkpoints() -> TableCreateStatement {
    Table::create()
        .table(WorkspaceCheckpoints::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(WorkspaceCheckpoints::ProjectId)
                .uuid()
                .not_null()
                .primary_key(),
        ) // 一行/project（设计 §2.3②；项目 UUID，应用层已有）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::RunId)
                .text()
                .not_null(),
        ) // 胜出检查点的 durable run id（manifest 身份链核对）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::Epoch)
                .big_integer()
                .not_null(),
        ) // 工作区租约世代（fencing 锚——CAS 只进不退的比较键）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::Generation)
                .big_integer()
                .not_null(),
        ) // 项目内检查点序号（同 epoch 并发写的严格次序锚——同节点 slot 复用形态）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::ObjectKey)
                .text()
                .not_null(),
        ) // 对象存储 key（workspace-checkpoints/{pid}/{epoch}-{generation}.tar）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::ManifestDigest)
                .text()
                .not_null(),
        ) // tar 全量 sha256 hex（物化前完整性校验）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::HostNodeUuid)
                .text()
                .not_null(),
        ) // 上传节点身份（观测面；活性判定不在本列——nodes 表心跳口径）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::BaseEventCount)
                .big_integer()
                .not_null(),
        ) // manifest 一致性锚（§2.3⑤：恢复时与 DB 事件行数核对——对不齐=检查点陈旧告警）
        .col(
            ColumnDef::new(WorkspaceCheckpoints::WrittenAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}
