//! 技能/插件压缩包上传安装配套：`skills` 与 `mcp_servers` 补可空 `plugin_id` 来源列。
//! - `plugin_id = NULL`：手工/压缩包直装的独立资源，生命周期不受插件影响；
//! - `plugin_id = Some(pid)`：插件携带装入的技能或登记的 MCP——跟随插件启停、
//!   卸载时按此列精确级联硬清（不建 FK，与全平台归属 FK 退役口径一致，跨方言只加列）。
//!
//! 唯一约束不新增：`skills` 既有 `uq_skills_team_slug`（team_id, slug）与
//! `mcp_servers` 既有团队内 slug 唯一索引即团队内唯一锚；索引只加非唯一查询索引。
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (table, idx) in [
            ("skills", "idx_skills_plugin_id"),
            ("mcp_servers", "idx_mcp_servers_plugin_id"),
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .add_column_if_not_exists(
                            ColumnDef::new(Alias::new("plugin_id")).uuid().null(),
                        )
                        .to_owned(),
                )
                .await?;
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name(idx)
                        .table(Alias::new(table))
                        .col(Alias::new("plugin_id"))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (table, idx) in [
            ("skills", "idx_skills_plugin_id"),
            ("mcp_servers", "idx_mcp_servers_plugin_id"),
        ] {
            manager
                .drop_index(
                    Index::drop()
                        .if_exists()
                        .name(idx)
                        .table(Alias::new(table))
                        .to_owned(),
                )
                .await?;
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .drop_column(Alias::new("plugin_id"))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
