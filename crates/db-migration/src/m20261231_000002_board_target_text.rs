//! DF-2 缺陷修复（QA P2-D F15）：board 订阅目标列 `target` 由 uuid 改文本型。
//!
//! 缺陷链（PG 部署实测）：
//! - `m20251206_000002_board` 原按 `uuid_column_type(backend)` 把
//!   `board_subscriptions.target` / `board_subscription_opt_outs.target` 建成
//!   PG `uuid`；
//! - 但 `target_kind=0` 的频道类目标运行时是频道名文本（`validate_target` 按
//!   board_channels(board_id,name) 校验，工具 schema「Target channel name」），
//!   `target_kind=1` 的线程目标是 root 帖 UUID 文本形态（`validate_target` 已按
//!   `Uuid::parse_str` 校验）——两态同属文本域；
//! - PG 实证：subscribe 报 `column "target" is of type uuid but expression is of
//!   type text`；notify_targets 报 `operator does not exist: uuid = text` →
//!   订阅表 0 行 / pending_injections 恒 0 行，F15「drain 恰一次」在 PG 不可达。
//!   SQLite 的 BLOB 动态类型把单测全瞒过（文本原样存取）。
//!
//! 本迁移 = 存量库修正（迁移链单向追加惯例，不改写历史版本）：新建库由
//! m20251206_000002_board 直接建 `VARCHAR(64)`（与 board_channels.name 同型；
//! 本迁移对其 ALTER 同型幂等无害）。方言面（MySQL 支持已按 owner 2026-12-31
//! 裁定下线，不留 MySQL 存量迁移臂）：
//! - **PG**：`ALTER COLUMN target TYPE VARCHAR(64) USING target::text`——存量
//!   uuid（kind=1 线程目标）转规范小写连字符文本；kind=0 频道名此前根本写不进，
//!   无数据形态问题。列在复合主键内，PG 支持主键列改型（重建索引）。
//! - **SQLite**：列型为动态亲和（BLOB/TEXT 均按存储类文本存取），存量库无需
//!   重建——空操作（无 DDL）。
//!
//! # 回滚
//! down 有意 no-op：文本→uuid 回退会重新引入缺陷，且频道名文本无法转回 uuid
//! （数据不可逆）；回滚只回代码不回列型（先例 event_kind_range / fk_drop）。
use sea_orm::DatabaseBackend;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// 两表同构同病（订阅表 + 退订 opt_out 表）。
pub const TARGET_TABLES: [&str; 2] = ["board_subscriptions", "board_subscription_opt_outs"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        for table in TARGET_TABLES {
            for sql in upgrade_statements(backend, table) {
                exec_raw(manager, sql).await?;
            }
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // 有意 no-op（见模块注释「回滚」节）：文本→uuid 不可逆，回滚链仍可步进。
        Ok(())
    }
}

/// 按后端生成存量表修正语句（纯函数出口：迁移体与 dialect 迁移断言共用同一份
/// SQL，防测试锚点与执行体漂移；SQLite/已下线后端返回空集 = 空操作）。
pub fn upgrade_statements(backend: DatabaseBackend, table: &str) -> Vec<String> {
    match backend {
        DatabaseBackend::Postgres => vec![format!(
            "ALTER TABLE {table} ALTER COLUMN target TYPE VARCHAR(64) USING target::text"
        )],
        // SQLite：动态类型无需重建；MySQL 支持已下线（owner 2026-12-31 裁定）
        _ => Vec::new(),
    }
}

/// 裸 SQL 执行（board 迁移同款惯例）。
async fn exec_raw(manager: &SchemaManager<'_>, sql: String) -> Result<(), DbErr> {
    manager
        .get_connection()
        .execute_unprepared(&sql)
        .await
        .map(|_| ())
}
