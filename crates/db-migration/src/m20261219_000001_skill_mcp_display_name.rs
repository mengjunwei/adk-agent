//! 中文名称字段批（PM 派单：Skill/MCP 补 display_name——slug 为框架硬约束英文
//! 标识、无显示名，列表只能显示英文 slug）：skills / mcp_servers 补 `display_name`
//! 列（**非空**——PM 裁定 display_name 创建必填非 Option；DEFAULT '' 兜 ALTER
//! 存量行，随回填补真值 slug）。create/upsert 端点接收 display_name（必填校验
//! trim 非空）、list 端点携带（路由/DTO 侧同批）。
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["skills", "mcp_servers"] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        // 非空列（PM 裁定：display_name 创建必填非 Option）——
                        // DEFAULT '' 兜住 ALTER 时存量行，随回填补真值 slug
                        .add_column_if_not_exists(
                            ColumnDef::new(Alias::new("display_name"))
                                .string_len(256)
                                .not_null()
                                .default(""),
                        )
                        .to_owned(),
                )
                .await?;
            // 回填=slug（存量数据不丢信息——列表优先显示名、slug 小字辅助）
            manager
                .get_connection()
                // W-NEW-16（QA 代码级发现采信）：列为 NOT NULL DEFAULT ''——存量
                // 行得空串非 NULL，原 WHERE IS NULL 永不命中（有存量环境的回填
                // 会落空）。改空串命中：仅覆写 DEFAULT 空串行（端点写入的真值
                // display_name 不被迁移覆盖）
                .execute_unprepared(&format!(
                    "UPDATE {table} SET display_name = slug WHERE display_name = '';"
                ))
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["skills", "mcp_servers"] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .drop_column(Alias::new("display_name"))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
