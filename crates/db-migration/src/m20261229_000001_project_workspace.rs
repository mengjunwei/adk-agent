//! item229 P1 worktree 基座·DB 一列：`projects` 表补可空 `workspace` JSON 列——
//! 工作区 provision 元数据（`{kind, state, provisioned_at, error}`，设计 §2.1）。
//! 单向追加迁移、零存量回填（存量项目行 NULL = 未 provision——主仓在 acquire 锁内
//! 惰性 ensure，无需迁移动作）；无 FK/索引（纯元数据，读面仅 glue 状态落盘）。
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Alias::new("projects"))
                    .add_column_if_not_exists(
                        ColumnDef::new(Alias::new("workspace"))
                            .json_binary()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Alias::new("projects"))
                    .drop_column(Alias::new("workspace"))
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
