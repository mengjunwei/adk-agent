//! session_events.kind 值域扩展迁移（approval_resolved 终态行落库修复）：
//! `EventKind::APPROVAL_RESOLVED = 16`（后端联动批 6 引入）超出建表 CHECK
//! `kind BETWEEN 1 AND 15`——SQLite/MySQL 拒写、终态行落库恒"数据库错误"，回放
//! 侧交互卡永远回退"等待审批"误导态（真机：点允许→刷新→又是审批按钮的落库侧
//! 根因之一；旧 TTL 超时行同病）。本迁移把值域扩到 1..16。
//!
//! - SQLite：CHECK 不可 ALTER——表重建（CREATE new + INSERT SELECT + RENAME +
//!   重建 idx_session_events_tenant）；无外键指向本表（init FK 豁免②），重建安全。
//! - MySQL：`ALTER TABLE ... DROP CHECK / ADD CONSTRAINT`（8.0.19+；行内 CHECK
//!   自动名 `<table>_chk_N` 按列定义序——kind 为 chk_1、role 为 chk_2）。
//! - Postgres：`ALTER TABLE ... DROP CONSTRAINT / ADD CONSTRAINT`（行内 CHECK
//!   自动名 `<table>_<column>_check`）。分区表（init PG 分支 HASH ×16）的约束
//!   变更按 PG 语义作用于父表；若特定 PG 版本拒绝分区父表 ADD CONSTRAINT，
//!   迁移在此显式失败（好过静默不修）。
//!
//! down 为空操作（安全反向）：收窄 CHECK 回 1..15 会拒绝已写入的 kind=16 行，
//! 数据不可逆——值域扩展前向单向，回滚只回代码不回数据。
use sea_orm::DatabaseBackend;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            DatabaseBackend::Sqlite => rebuild_sqlite(manager).await,
            DatabaseBackend::Postgres => {
                manager
                    .get_connection()
                    .execute_unprepared(
                        "ALTER TABLE session_events \
                         DROP CONSTRAINT IF EXISTS session_events_kind_check;",
                    )
                    .await?;
                manager
                    .get_connection()
                    .execute_unprepared(
                        "ALTER TABLE session_events \
                         ADD CONSTRAINT session_events_kind_check CHECK (kind BETWEEN 1 AND 16);",
                    )
                    .await?;
                Ok(())
            }
            // MySQL（及未来后端）：行内 CHECK 自动名 `<table>_chk_N` 按列定义序
            // ——kind 为 chk_1、role 为 chk_2（8.0.19+ 支持 DROP CHECK）
            _ => {
                manager
                    .get_connection()
                    .execute_unprepared(
                        "ALTER TABLE session_events \
                         DROP CHECK session_events_chk_1, \
                         ADD CONSTRAINT session_events_chk_1 CHECK (kind BETWEEN 1 AND 16);",
                    )
                    .await?;
                Ok(())
            }
        }
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // 值域扩展前向单向：收窄会拒绝已落库的 kind=16 行（approval_resolved
        // 终态证据），数据不可逆——down 保持空操作，回滚只回代码不回数据。
        Ok(())
    }
}

/// SQLite 表重建（CHECK 约束不可 ALTER）：新表带 kind 1..16 值域，数据全量
/// 搬迁后换名，回放索引重建。表名/列名与 init 完全一致——sea-orm 实体映射
/// 与 `migration_test` 的建表 SQL 断言（PRIMARY KEY (session_id, ordinal)）不变。
///
/// 语句合并为**单次** `execute_unprepared`（raw_sql 多语句脚本、单连接跑完）：
/// 拆开逐条执行时会命中连接池多连接——DROP TABLE 在连接 A 提交后，RENAME 在
/// 连接 B 上仍见到旧表名（schema 快照滞后），报 "already another table ... 
/// session_events"（真机迁移失败教训）。
async fn rebuild_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let script = concat!(
        "CREATE TABLE session_events_new (",
        "session_id uuid_text NOT NULL, tenant_id uuid_text NOT NULL, ordinal integer NOT NULL, ",
        "kind smallint NOT NULL CHECK (kind BETWEEN 1 AND 16), ",
        "role smallint CHECK (role BETWEEN 1 AND 4), ",
        "agent_path varchar(128) NOT NULL DEFAULT '', text text, content_ref varchar(512), ",
        "content_digest blob(32), meta jsonb_text, input_tokens integer, output_tokens integer, ",
        "created_at timestamp_with_time_zone_text NOT NULL, PRIMARY KEY (session_id, ordinal)); ",
        "INSERT INTO session_events_new ",
        "(session_id, tenant_id, ordinal, kind, role, agent_path, text, content_ref, ",
        "content_digest, meta, input_tokens, output_tokens, created_at) ",
        "SELECT session_id, tenant_id, ordinal, kind, role, agent_path, text, content_ref, ",
        "content_digest, meta, input_tokens, output_tokens, created_at FROM session_events; ",
        "DROP TABLE session_events; ",
        "ALTER TABLE session_events_new RENAME TO session_events; ",
        "CREATE INDEX IF NOT EXISTS idx_session_events_tenant ",
        "ON session_events (tenant_id, session_id, ordinal);",
    );
    manager.get_connection().execute_unprepared(script).await?;
    Ok(())
}
