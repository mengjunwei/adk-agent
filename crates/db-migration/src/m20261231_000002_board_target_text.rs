//! DF-2 缺陷修复（QA P2-D F15）：board 订阅目标列 `target` 由 uuid/BINARY(16) 改文本型。
//!
//! 缺陷链（PG 部署实测）：
//! - `m20251206_000002_board` 原按 `uuid_column_type(backend)` 把
//!   `board_subscriptions.target` / `board_subscription_opt_outs.target` 建成
//!   PG `uuid`、MySQL `BINARY(16)`；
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
//! 本迁移对其 ALTER 同型幂等无害）。三库方言：
//! - **PG**：`ALTER COLUMN target TYPE VARCHAR(64) USING target::text`——存量
//!   uuid（kind=1 线程目标）转规范小写连字符文本；kind=0 频道名此前根本写不进，
//!   无数据形态问题。列在复合主键内，PG 支持主键列改型（重建索引）。
//! - **MySQL**：BINARY(16) 直改 VARCHAR 对原始二进制字节不可靠（非 UTF-8 字节在
//!   严格模式可能 1366 失败），分三步：`MODIFY target VARBINARY(64)`（字节保真扩宽）
//!   → UPDATE 归一化存量行（kind=1 且恰 16 字节原始 UUID → 连字符文本；kind=0
//!   频道名去 BINARY(16) 右补 0x00）→ `MODIFY target VARCHAR(64)`。主键含 target：
//!   board_id 16B + kind 2B + target 64×4 + agent 64×4 = 530B < InnoDB 3072B 上限。
//! - **SQLite**：列型为动态亲和（BLOB/TEXT 均按存储类文本存取），存量库无需
//!   重建——空操作（空操作后即返回，无 DDL）。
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
/// SQL，防测试锚点与执行体漂移；SQLite 返回空集 = 空操作）。
pub fn upgrade_statements(backend: DatabaseBackend, table: &str) -> Vec<String> {
    match backend {
        DatabaseBackend::Postgres => vec![format!(
            "ALTER TABLE {table} ALTER COLUMN target TYPE VARCHAR(64) USING target::text"
        )],
        DatabaseBackend::MySql => vec![
            // ① BINARY(16) → VARBINARY(64)：字节保真扩宽（避免无效 UTF-8 字节在
            //    直接改 VARCHAR 时被严格模式拒绝）
            format!("ALTER TABLE {table} MODIFY COLUMN target VARBINARY(64) NOT NULL"),
            // ② 存量行归一化：kind=1 的 16 字节原始 UUID → 连字符文本（UUID 无
            //    NUL 字节，长度 16 恰为原始 16 字节形态；kind=0 频道名去掉
            //    BINARY(16) 右补零）。ASCII 频道名经 utf8mb4 转换恒合法。
            format!(
                "UPDATE {table} SET target = CASE \
                 WHEN target_kind = 1 AND OCTET_LENGTH(target) = 16 \
                 THEN CONCAT(LOWER(SUBSTRING(HEX(target),1,8)),'-',\
                 SUBSTRING(HEX(target),9,4),'-',SUBSTRING(HEX(target),13,4),'-',\
                 SUBSTRING(HEX(target),17,4),'-',SUBSTRING(HEX(target),21,12)) \
                 ELSE CONVERT(TRIM(TRAILING 0x00 FROM target) USING utf8mb4) END"
            ),
            // ③ VARBINARY(64) → VARCHAR(64)：文本型终态（与 board_channels.name 同型）
            format!("ALTER TABLE {table} MODIFY COLUMN target VARCHAR(64) NOT NULL"),
        ],
        // SQLite（及未来后端）：动态类型，无需重建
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
