//! http-api 集群执行面会话门测试基建：测试目录不跨 crate 共享，复制裁剪；
//! 未用项会触发 dead_code 挂 clippy -D warnings。P4 起 307/sticky 判定面退役，
//! FakeView / transcript_for 随之删除，仅保留 setup_db。
use std::sync::Arc;

/// 建测试库（临时文件 SQLite，读写双池）+ 迁移建全表。
/// migrate 失败 panic 化（P3-5）：schema 漂移/迁移损坏必须显式失败，不得经 `?`
/// 静默跳过造成"环境不可用"假绿通道（test_sqlite 失败仍按环境不可用跳过惯例）。
pub async fn setup_db() -> Option<Arc<db_core::Database>> {
    let db = db_core::Database::test_sqlite().await.ok()?;
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("测试库迁移失败（schema 漂移即显式失败）: {e}"));
    Some(Arc::new(db))
}
