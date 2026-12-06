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
//! - perm_items 种子：`skill:manage` 权限码登记于本迁移（设计 §4.1/§5.3——权限码
//!   维护只经迁移；新库迁移即播、既有库升级同批生效；幂等播种与 admin-cli
//!   bootstrap 全量播种双面共存）
//! - 三库单一生成器通吃（同 goals 迁移形态）：uuid/timestamp_with_time_zone 列
//!   由 sea_query 按后端渲染（MySQL binary(16)/timestamp、PG uuid/timestamptz、
//!   SQLite text）
use sea_orm::DatabaseBackend;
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
        // 权限码种子（幂等——bootstrap/迁移双播种面共存，唯一键冲突静默跳过）
        exec_raw(
            manager,
            seed_skill_manage_perm(manager.get_database_backend()),
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 种子行随迁移回滚移除（迁移引入即迁移移除；bootstrap 重跑幂等恢复）
        exec_raw(
            manager,
            "DELETE FROM perm_items WHERE code = 'skill:manage'".to_string(),
        )
        .await?;
        manager
            .exec_stmt(Table::drop().table(Skills::Table).if_exists().to_owned())
            .await
    }
}

/// 裸 SQL 执行（种子/回滚原生语句；board 迁移 exec_raw 同款 helper）。
async fn exec_raw(manager: &SchemaManager<'_>, sql: String) -> Result<(), DbErr> {
    manager
        .get_connection()
        .execute_unprepared(&sql)
        .await
        .map(|_| ())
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

// ---------- perm_items 种子（skill:manage，设计 §4.1/§5.3） ----------

/// 种子行固定 id（确定性字面量——业务键是 perm_items.code 唯一约束 `uq_perm_items_code`，
/// id 非寻址键；固定值避开 UuidV7 应用层生成形态，与 bootstrap 动态生成行天然不撞 id）。
/// SQLite uuid 列实为 BLOB(16)（sea-orm Uuid 二进制编解码——36 字符串字面量会让
/// 实体读取解码失败），故三方言分别用 blob 字面量/uuid 字面量/UNHEX 形态。
const SEED_PERM_ID_HEX: &str = "a5e1f0b2c3d44e5f8a9b0c1d2e3f4a5b";
const SEED_PERM_ID: &str = "a5e1f0b2-c3d4-4e5f-8a9b-0c1d2e3f4a5b";
const SEED_PERM_CODE: &str = "skill:manage";

/// `skill:manage` 种子 SQL（三方言幂等）：与 admin-cli bootstrap 全量播种/test
/// 夹具播种双面共存——唯一键冲突静默跳过（SQLite OR IGNORE / PG ON CONFLICT DO
/// NOTHING / MySQL INSERT IGNORE）。新库迁移即播；既有库升级本迁移批次同批生效。
fn seed_skill_manage_perm(backend: DatabaseBackend) -> String {
    match backend {
        DatabaseBackend::Sqlite => format!(
            "INSERT OR IGNORE INTO perm_items (id, code) VALUES (X'{SEED_PERM_ID_HEX}', '{SEED_PERM_CODE}')"
        ),
        DatabaseBackend::Postgres => format!(
            "INSERT INTO perm_items (id, code) VALUES ('{SEED_PERM_ID}', '{SEED_PERM_CODE}') \
             ON CONFLICT (code) DO NOTHING"
        ),
        DatabaseBackend::MySql => format!(
            "INSERT IGNORE INTO perm_items (id, code) \
             VALUES (UNHEX('{SEED_PERM_ID_HEX}'), '{SEED_PERM_CODE}')"
        ),
        // sea-orm 2.x TiDB 变体：MySQL 语法族同源（INSERT IGNORE 兼容；board 迁移
        // 方言函数 `_` 兜底先例同款）
        _ => format!(
            "INSERT IGNORE INTO perm_items (id, code) \
             VALUES (UNHEX('{SEED_PERM_ID_HEX}'), '{SEED_PERM_CODE}')"
        ),
    }
}
