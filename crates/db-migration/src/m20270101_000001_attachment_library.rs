//! item 316 G7 附件/产物库迁移（B-1，2027-01-01）：`attachments` 补三列 + 两索引
//! + 存量回填（D-316-2 / D-316-3 owner 拍板：回填=做）。
//!
//! - `origin` SMALLINT NOT NULL DEFAULT 0：来源类型（0 存量未知 / 1 上传 / 2 vision
//!   编辑产物 / 3 工作区产物抄送 / 4 框架适配桥；常量单源在
//!   `attachments::artifact::ORIGIN_*`）；存量启发回填 `vision-` 前缀的 PNG → 2
//!   （仅表现层标签，无权限含义——误标风险仅限用户恰好命名 `vision-*.png` 的上传）。
//! - `display_name` VARCHAR(255) NULL：原始展示名（sanitize 后保大小写）；存量行
//!   用 Rust 分页回填为对象 key 末段（SQLite/PG 同码，避免两方言字符串函数分歧；
//!   幂等：仅回填 `display_name IS NULL` 行——重放/半途中断可续）。
//! - `team_id` UUID NULL：资产归属团队（上传路由写 `ctx.team_id`；其余行留 NULL，
//!   读取时回落绑定会话 team_id；无 FK——纯归属标注，删除语义不挂级联）。
//! - 两索引支撑 S1 三臂 keyset 游标：`idx_attachments_owner_created
//!   (owner_user_id, created_at, id)`（本人臂）与 `idx_attachments_session_created
//!   (session_id, created_at, id)`（绑定臂；`session_id` 此前无索引）。
//!
//! 方言：MySQL 支持已下线（owner 2026-12-31 裁定），仅 SQLite/PostgreSQL；建索引
//! `CREATE INDEX IF NOT EXISTS` 两方言同语法，回填走 `db_core::dialect::build_stmt`
//! 编号占位符（`?N`/`$N`）分派。
use db_core::dialect::build_stmt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Value};
use sea_orm_migration::prelude::*;

/// display_name 回填批大小（分页扫描，避免一次性载入全表）。
pub const BACKFILL_BATCH_SIZE: u64 = 500;
/// display_name 列宽上限（VARCHAR(255)）。
pub const DISPLAY_NAME_MAX_CHARS: usize = 255;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// 强制包事务（QA G7 验收 Low-1）：`sea-orm-migration` 的默认口径是
    /// `use_transaction() == None ⇒ 仅 Postgres 包事务、SQLite 不包`
    /// （`migrator/exec.rs should_use_transaction`）。本迁移是多步 DDL+DML 组合
    /// （三列 ALTER + Rust 分页回填 + origin 回填 + 两索引），SQLite 下若不包事务，
    /// 中途失败/崩溃（加列后、写 `seaql_migrations` 行前）会残留半途列/索引而无迁移
    /// 行，重放即 `ADD COLUMN` 重复列 → 5002 且无法自愈。SQLite 支持事务性 DDL：
    /// 覆写为 `Some(true)` 后，`exec_up_with`/`exec_down_with` 以 `SchemaManager::new(
    /// &transaction)` 执行本迁移（manager 连接即事务连接，DDL/回填/索引与迁移行
    /// 写入同事务原子提交或回滚）——中途失败不留半途状态，重放可自愈。
    /// PG 默认即事务，本覆写对 PG 语义不变。
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 逐列 ALTER（SQLite 每条 ALTER TABLE 仅支持一个 ADD COLUMN）。
        for def in column_defs() {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("attachments"))
                        .add_column_if_not_exists(def)
                        .to_owned(),
                )
                .await?;
        }
        backfill_display_names(manager).await?;
        for sql in origin_backfill_statements() {
            exec_raw(manager, sql).await?;
        }
        for sql in index_statements() {
            exec_raw(manager, sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for sql in drop_index_statements() {
            exec_raw(manager, sql).await?;
        }
        for col in ["display_name", "team_id", "origin"] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("attachments"))
                        .drop_column(Alias::new(col))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

/// 三列定义（origin / display_name / team_id）。
fn column_defs() -> Vec<ColumnDef> {
    let origin = ColumnDef::new(Alias::new("origin"))
        .small_integer()
        .not_null()
        .default(0)
        .to_owned();
    let display_name = ColumnDef::new(Alias::new("display_name"))
        .string_len(DISPLAY_NAME_MAX_CHARS as u32)
        .null()
        .to_owned();
    let team_id = ColumnDef::new(Alias::new("team_id"))
        .uuid()
        .null()
        .to_owned();
    vec![origin, display_name, team_id]
}

/// 存量 origin 启发回填语句（纯函数出口：迁移体与测试断言同源）。
/// 仅对 `origin = 0` 的 PNG 且对象 key 末段以 `vision-` 开头的行标 2（`store_edited`
/// 命名形态 `vision-{label}-{uuid}.png`；key 已小写化，`/vision-` 只能落在末段）。
pub fn origin_backfill_statements() -> Vec<String> {
    vec![
        "UPDATE attachments SET origin = 2 WHERE origin = 0 AND mime = 'image/png' AND object_key LIKE '%/vision-%'"
            .to_string(),
    ]
}

/// 两条游标索引（两方言同语法）。
pub fn index_statements() -> Vec<String> {
    vec![
        "CREATE INDEX IF NOT EXISTS idx_attachments_owner_created ON attachments (owner_user_id, created_at, id)"
            .to_string(),
        "CREATE INDEX IF NOT EXISTS idx_attachments_session_created ON attachments (session_id, created_at, id)"
            .to_string(),
    ]
}

fn drop_index_statements() -> Vec<String> {
    vec![
        "DROP INDEX IF EXISTS idx_attachments_owner_created".to_string(),
        "DROP INDEX IF EXISTS idx_attachments_session_created".to_string(),
    ]
}

/// 对象 key 末段展示名（空段回落 `"file"`；与 attachments 域
/// `filename_of_object_key` 同口径——迁移期域 crate 不可用，此处独立小函数）。
pub fn display_name_from_key(object_key: &str) -> String {
    let seg = object_key
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("file");
    seg.chars().take(DISPLAY_NAME_MAX_CHARS).collect()
}

/// 存量 `display_name IS NULL` 行 Rust 分页回填（每批 500 行；SQLite/PG 同码）。
/// 只以 `object_key` 文本与 `Value::Uuid` 主键绑定，无方言函数分歧；循环直到无
/// 待回填行（幂等可重入）。
async fn backfill_display_names(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let backend = manager.get_database_backend();
    let conn = manager.get_connection();
    loop {
        let select = build_stmt(
            backend,
            "SELECT id, object_key FROM attachments WHERE display_name IS NULL ORDER BY id LIMIT {0}",
            &[Value::BigInt(Some(BACKFILL_BATCH_SIZE as i64))],
        );
        let rows = conn.query_all_raw(select).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: uuid::Uuid = row.try_get("", "id")?;
            let object_key: String = row.try_get("", "object_key")?;
            let display = display_name_from_key(&object_key);
            let update = build_stmt(
                backend,
                "UPDATE attachments SET display_name = {0} WHERE id = {1}",
                &[Value::String(Some(display)), Value::Uuid(Some(id))],
            );
            conn.execute_raw(update).await?;
        }
    }
    Ok(())
}

/// 裸 SQL 执行（board 迁移同款惯例；两方言语法一致语句直跑）。
async fn exec_raw(manager: &SchemaManager<'_>, sql: String) -> Result<(), DbErr> {
    manager
        .get_connection()
        .execute_unprepared(&sql)
        .await
        .map(|_| ())
}

/// 方言断言辅助（测试/评审用）：MySQL 已下线，仅两方言合法。
pub fn assert_supported_backend(backend: DatabaseBackend) -> Result<(), &'static str> {
    match backend {
        DatabaseBackend::Sqlite | DatabaseBackend::Postgres => Ok(()),
        _ => Err("MySQL 支持已下线（仅支持 sqlite/postgres）"),
    }
}
