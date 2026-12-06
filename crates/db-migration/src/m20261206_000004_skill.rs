//! `skills` 表迁移（二期 skill P2 Task 1，agentskills.io 规范 skill 体系）：
//! - DB 单一事实源：`.md` 全文 content TEXT 列 + frontmatter 解析冗余列
//!   （description/tags/allowed_tools/refs/trigger_only/version）——管理 API 写库
//!   即写物化目录（Task 2 物化写穿），运行时供给文件只是缓存（启动对账 DB 权威）
//! - 单活跃版本：UNIQUE(tenant_id, slug)（规范 12/13 唯一键两列全 NOT NULL +
//!   tenant_id 前导；框架 SkillIndex 按 name 去重无多版本语义，更新即覆盖）
//! - **无 hash 列**：运行时内容 hash 由框架按内容现算（内容寻址 id），
//!   DB 行更新后物化文件重写 hash 自然更新，零漂移面
//! - enabled 启停（禁用删物化文件、表行保留）；builtin 内置保护
//!   （V1 无内置数据但语义先行——拒删/拒禁用）
//! - 不建 FK：skills 不随其他业务行级联（租户删除走域层清理，mcp_servers 同款）；
//!   恒建全表（feature 只裁服务实现不裁 schema，db-migration 头注既有纪律）
//! - 三库单一生成器通吃（同 goals 迁移形态）：uuid/timestamp_with_time_zone 列
//!   由 sea_query 按后端渲染（MySQL binary(16)/timestamp、PG uuid/timestamptz、
//!   SQLite text）
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.exec_stmt(create_skills()).await?;
        // 普通索引单独建（SQLite 的 CREATE TABLE 不支持表内 INDEX 子句，goals 同款
        // 惯例；唯一键走表内 CONSTRAINT 形态，惯例同 init 的 users 表）
        manager.exec_stmt(build_indexes()).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(Table::drop().table(Skills::Table).if_exists().to_owned())
            .await
    }
}

// ---------- Iden 定义（sea-orm-migration DeriveIden；变体 = 列名，枚举名 = 表名） ----------

#[derive(DeriveIden)]
enum Skills {
    Table,
    Id,
    TenantId,
    Slug,
    Version,
    Description,
    Tags,
    AllowedTools,
    Refs,
    TriggerOnly,
    Content,
    Builtin,
    Enabled,
    CreatedAt,
    UpdatedAt,
}

fn create_skills() -> TableCreateStatement {
    Table::create()
        .table(Skills::Table)
        .if_not_exists()
        .col(ColumnDef::new(Skills::Id).uuid().not_null().primary_key()) // UUIDv7 应用层生成（规范 1）
        .col(ColumnDef::new(Skills::TenantId).uuid().not_null()) // 租户前导（规范 13）
        .col(ColumnDef::new(Skills::Slug).string_len(64).not_null()) // = frontmatter name，[a-z0-9-]{1,64}（框架校验即路径安全边界）
        .col(ColumnDef::new(Skills::Version).string_len(128)) // frontmatter version（可空）
        .col(
            ColumnDef::new(Skills::Description)
                .string_len(1024)
                .not_null(),
        ) // frontmatter 必填 description（解析冗余列）
        // JSON 冗余列恒有值（空数组序列化为 `[]`，无 nullable 面）——列表/回读免重复解析
        .col(ColumnDef::new(Skills::Tags).json_binary().not_null())
        .col(
            ColumnDef::new(Skills::AllowedTools)
                .json_binary()
                .not_null(),
        )
        .col(ColumnDef::new(Skills::Refs).json_binary().not_null())
        .col(
            ColumnDef::new(Skills::TriggerOnly)
                .boolean()
                .not_null()
                .default(false), // true = 仅显式调用（frontmatter trigger 透传）
        )
        .col(ColumnDef::new(Skills::Content).text().not_null()) // `.md` 全文（DB 单源）
        .col(
            ColumnDef::new(Skills::Builtin)
                .boolean()
                .not_null()
                .default(false), // 内置保护：拒删/拒禁用
        )
        .col(
            ColumnDef::new(Skills::Enabled)
                .boolean()
                .not_null()
                .default(true), // 启停：禁用删物化文件、表行保留
        )
        .col(
            ColumnDef::new(Skills::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(Skills::UpdatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        // 规范 12/13：唯一键两列全 NOT NULL + tenant_id 前导（单活跃版本）
        .index(
            Index::create()
                .name("uq_skills_tenant_slug")
                .table(Skills::Table)
                .col(Skills::TenantId)
                .col(Skills::Slug)
                .unique(),
        )
        .to_owned()
}

fn build_indexes() -> IndexCreateStatement {
    // 租户列表（管理面 list 与物化对账的 scope 入口）
    Index::create()
        .name("idx_skills_tenant")
        .table(Skills::Table)
        .col(Skills::TenantId)
        .to_owned()
}
