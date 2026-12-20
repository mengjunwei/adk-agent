//! E 件归属标注批（item 45 五项之数据面）：`roles` / `shell_rules` /
//! `approval_rules` / `audit_logs` 四表补可空 `team_id` 归属列——
//! - roles：团队级角色可锚定具体团队（NULL = 租户全域，存量语义原样兼容——
//!   全部存量行 NULL，挂载与判定行为零变化）；
//! - shell_rules / approval_rules：规则行挂团队（NULL = 租户全域规则，既有
//!   三层裁决/常驻放行行为零变化）；管理列表过滤与展示面见 routes/rules.rs；
//! - audit_logs：审计行 team 上下文透出（分区表加列随分区自动传播，PG 原生
//!   ALTER 语义；三后端统一可空列，不建 FK/索引——纯展示字段）。
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["roles", "shell_rules", "approval_rules", "audit_logs"] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .add_column_if_not_exists(
                            ColumnDef::new(Alias::new("team_id")).uuid().null(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["audit_logs", "approval_rules", "shell_rules", "roles"] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .drop_column(Alias::new("team_id"))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
