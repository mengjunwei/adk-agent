//! sea-orm-migration 编号迁移：编译期嵌入、按后端分支（设计 §1.2、§2.1 规范 11）。
//! feature 与 db-core 同步门控后端。恒建全表（设计 §1.3 连带行为矩阵：
//! feature 只裁服务实现不裁 schema，任意组合库结构一致，后续开启即用）。
pub mod m20250101_000001_init;
pub mod m20251206_000002_board;
pub mod m20261206_000001_goals;
pub mod m20261206_000003_subagent;
pub mod m20261206_000004_skill;
pub mod m20261206_000005_subagent_fork;
pub mod m20261208_000001_approval_pending;
pub mod m20261208_000002_goal_time;
pub mod m20261210_000001_event_kind_range;
pub mod m20261212_000001_org_rbac;
pub mod m20261214_000001_projects;
pub mod m20261214_000002_provider_binding;
pub mod m20261215_000001_sessions_provider_fk_drop;
pub mod m20261216_000001_rbac_derived_membership;
mod m20261219_000001_skill_mcp_display_name;
mod m20261219_000002_plugins;
mod m20261219_000003_tenant_management;
mod m20261220_000001_hard_delete_policy;
mod m20261220_000002_team_attribution;
mod m20261225_000001_plugin_archive_link;
mod m20261229_000001_project_workspace;
mod m20261231_000001_workspace_checkpoints;
pub mod m20261231_000002_board_target_text;
pub mod m20270101_000001_attachment_library;

use sea_orm_migration::MigratorTrait;
use util::{AppError, AppResult};

pub mod lock;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn sea_orm_migration::MigrationTrait>> {
        vec![
            Box::new(m20250101_000001_init::Migration),
            Box::new(m20261206_000001_goals::Migration),
            Box::new(m20251206_000002_board::Migration),
            Box::new(m20261206_000003_subagent::Migration),
            Box::new(m20261206_000004_skill::Migration),
            Box::new(m20261206_000005_subagent_fork::Migration),
            Box::new(m20261208_000001_approval_pending::Migration),
            Box::new(m20261208_000002_goal_time::Migration),
            // approval_resolved 终态行落库修复：session_events.kind 值域 1..15 → 1..16
            Box::new(m20261210_000001_event_kind_range::Migration),
            // 组织与权限基座：teams/成员表、资源表挂团队、权限目录与内置角色播种
            Box::new(m20261212_000001_org_rbac::Migration),
            // 项目域：projects 表 + sessions 可空挂点 + 权限目录 30→33 + 内置角色存量补码
            Box::new(m20261214_000001_projects::Migration),
            // 供应商绑定：sessions.provider_id 必填（批4a-v2 零存量一句话语义）
            Box::new(m20261214_000002_provider_binding::Migration),
            Box::new(m20261215_000001_sessions_provider_fk_drop::Migration),
            Box::new(m20261216_000001_rbac_derived_membership::Migration),
            Box::new(m20261219_000001_skill_mcp_display_name::Migration),
            Box::new(m20261219_000002_plugins::Migration),
            Box::new(m20261219_000003_tenant_management::Migration),
            // 硬删裁定：归属 FK 退役 + 存量软删行硬清 + 软删列退役 + 租户名唯一索引
            Box::new(m20261220_000001_hard_delete_policy::Migration),
            // E 件归属标注批：roles/shell_rules/approval_rules/audit_logs 补可空 team_id
            // （000002 顺延——000001 让位 hard_delete_policy，两迁移表面不相交无顺序依赖）
            Box::new(m20261220_000002_team_attribution::Migration),
            Box::new(m20261225_000001_plugin_archive_link::Migration),
            // item229 P1 worktree 基座：projects.workspace 工作区 provision 元数据列
            // （单向追加、零存量回填——主仓惰性 ensure，NULL=未 provision）
            Box::new(m20261229_000001_project_workspace::Migration),
            // P2-C1 检查点指针表：workspace_checkpoints 一行/project（epoch 围栏
            // CAS 只进不退的载体——先 S3 put 后指针 CAS 写序的指针面）
            Box::new(m20261231_000001_workspace_checkpoints::Migration),
            // DF-2：board 订阅 target 列 uuid/BINARY(16) → VARCHAR(64)（存量库
            // ALTER；新装库由 board 迁移直建文本型，本迁移幂等同型）
            Box::new(m20261231_000002_board_target_text::Migration),
            // item 316 G7 附件/产物库：attachments 补 origin/display_name/team_id
            // + 两游标索引 + 存量 display_name/origin 回填
            Box::new(m20270101_000001_attachment_library::Migration),
        ]
    }
}

/// 迁移体分支兜底：MySQL 支持已下线（owner 2026-12-31 裁定），迁移链仅支持
/// SQLite/PostgreSQL 两方言。
///
/// 选型说明（复读而非静默）：`sea_orm::DatabaseBackend` 为 `#[non_exhaustive]`
/// 外部枚举，`MySql` 变体编译期恒在、无法用 feature 从类型上排除；而 config
/// 加载校验（`config::AppConfig::validate`）与连接工厂（`db_core::Database::connect`）
/// 已在入口显式拒绝 mysql 后端。迁移体各 match 的 `_` 臂统一落本函数——正常
/// 路径不可达，一旦有装配回归（绕过入口校验直接构造 MySql 连接）立即 fail-fast
/// panic，而不是静默落入 SQLite/PostgreSQL 的 SQL 分支产生错方言 DDL。
pub(crate) fn mysql_unsupported() -> ! {
    unreachable!("MySQL 支持已下线（仅支持 sqlite/postgres）：迁移链不应收到 MySql 后端")
}

/// 迁移入口（server-core 启动第 3 步：db(迁移校验)，设计 §5.1）。
///
/// 并发首启（全新空库多进程同时起）串行化：PG 后端先在同一池上取会话级
/// `pg_advisory_lock` 再跑 `Migrator::up`，迁移体无论成败都显式解锁（`Drop` 兜底
/// 关物理连接释放会话锁）——QA P1 A1 已 CONFIRMED 的 `seaql_migrations` 建表竞态
/// 修法。SQLite 后端零改动（SQLite 单写者 + busy_timeout 已覆盖）。
pub async fn migrate(db: &db_core::Database) -> AppResult<()> {
    migrate_with(db, lock::PgMigrationLock::new(db)).await
}

/// 迁移体包裹：`lock` 覆盖 `Migrator::up` 全程，成功/失败均显式解锁。
/// 与 [`lock::migrate_with_lock`] 的分工：本函数只负责「迁移体是跑 `Migrator::up`」，
/// 锁的取/解由调用方（`migrate` = PG advisory lock；测试 = 记录型替身）决定。
pub async fn migrate_with<L: lock::MigrationLock>(
    db: &db_core::Database,
    lock: L,
) -> AppResult<()> {
    lock::migrate_with_lock(lock, async {
        Migrator::up(db.conn(), None)
            .await
            .map_err(|e| AppError::Database(format!("迁移失败：{e}")))?;
        Ok(())
    })
    .await
}

/// 协调库白名单表组（设计 §2.4：cluster 拆独立协调库预留；V1 同库逻辑分组，
/// 拆库决策归第 5 份装配计划）。
pub const COORDINATOR_TABLES: &[&str] = &[
    "perm_items",
    "user_identities",
    "api_tokens",
    "nodes",
    "leases",
    "session_assignments",
];

/// 矩阵测试辅助：校验 cluster 后端两张分区表确实分区（SQLite 返回 Ok——不适用）。
pub async fn verify_partitioned_tables(db: &db_core::Database) -> AppResult<()> {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let backend = db.backend();
    let sql = match backend {
        DatabaseBackend::Postgres => {
            "SELECT COUNT(*) FROM pg_partitioned_table pt \
             JOIN pg_class c ON c.oid = pt.partrelid \
             WHERE c.relname IN ('session_events','audit_logs');"
        }
        // SQLite：无分区诉求，直接通过
        DatabaseBackend::Sqlite => return Ok(()),
        _ => mysql_unsupported(),
    };
    let n: i64 = db
        .conn()
        .query_one_raw(Statement::from_string(backend, sql))
        .await
        .map_err(|e| AppError::Database(e.to_string()))?
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0);
    if n >= 2 {
        Ok(())
    } else {
        Err(AppError::Database("分区表校验失败：期望 2 张分区表".into()))
    }
}
