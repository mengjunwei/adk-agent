//! DurableRunStore 连接工厂（Task 5）：adk-session run store 构造器统一出口。
//!
//! 装配层（Task 9 server-core）经本工厂拿 `Arc<dyn DurableRunStore>`，worker 循环
//! 与 Runner 挂点（agent::build_runner）共享同一实例。
//!
//! # 双池并发风险裁决（best-practices §12.6，Task 5 结论落点）
//!
//! SQLite 下 sea_orm 池与 adk-session sqlx 池是**两个独立连接池**，WAL 单写者下
//! 并发写可能撞 `SQLITE_BUSY`。裁决：
//!
//! - **solo 形态**：`adk_runs` 用**独立 SQLite 文件**（数据目录 `adk-runs.db`，与
//!   业务库物理隔离）——零共池改造、零串行化开销，双池互不争写；两库各自
//!   `busy_timeout`（sea_orm 侧 PRAGMA 5000ms / sqlx 侧默认 5s）兜底残余交叉。
//!   并发测试锁结论：`dual_pool_concurrent_writes_no_busy_failure` 同文件交错写
//!   50×2 无 busy 失败（Task 9 装配传独立文件 URL）。
//! - **集群形态**：无此问题（PG MVCC 多写并发），run store 复用共享库 URL。
use std::sync::Arc;

use adk_core::DurableRunStore;
use adk_session::SqliteRunStore;
use util::{AppError, AppResult};

/// run store 后端类型（装配层按部署形态选择）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStoreKind {
    /// 独立 SQLite 文件（solo 默认；URL 形态 `sqlite://{数据目录}/adk-runs.db?mode=rwc`）
    Sqlite,
    /// 共享 PostgreSQL 库（cluster 链经 `goal/postgres` feature 透传开启）
    Postgres,
}

/// 连接 run store 并完成 `adk_runs` 表迁移（构造后立即可 enqueue/claim）。
///
/// - sqlite：`adk-session` 的 `SqliteRunStore`（sqlite feature，根声明恒开）；
/// - postgres：`PostgresRunStore` 需 `goal/postgres` feature（cluster 链透传）；
///   未编译进二进制时返回 [`AppError::Invalid`] 提示。
///
/// # Errors
///
/// 连接失败或迁移失败归 [`AppError::Database`]；postgres feature 未开启归
/// [`AppError::Invalid`]。
pub async fn connect_run_store(
    url: &str,
    kind: RunStoreKind,
) -> AppResult<Arc<dyn DurableRunStore>> {
    match kind {
        RunStoreKind::Sqlite => {
            let store = SqliteRunStore::new(url).await.map_err(|e| {
                AppError::Database(format!("run store 连接失败：{} {}", e.code, e.message))
            })?;
            store.migrate().await.map_err(|e| {
                AppError::Database(format!("adk_runs 迁移失败：{} {}", e.code, e.message))
            })?;
            Ok(Arc::new(store) as Arc<dyn DurableRunStore>)
        }
        RunStoreKind::Postgres => {
            #[cfg(feature = "postgres")]
            {
                let store = adk_session::PostgresRunStore::new(url).await.map_err(|e| {
                    AppError::Database(format!("run store 连接失败：{} {}", e.code, e.message))
                })?;
                store.migrate().await.map_err(|e| {
                    AppError::Database(format!("adk_runs 迁移失败：{} {}", e.code, e.message))
                })?;
                Ok(Arc::new(store) as Arc<dyn DurableRunStore>)
            }
            #[cfg(not(feature = "postgres"))]
            {
                let _ = url; // 未开启 feature 时 url 不消费
                Err(AppError::Invalid(
                    "postgres run store 未编译入本二进制（goal/postgres feature 由 cluster 链开启）"
                        .into(),
                ))
            }
        }
    }
}
