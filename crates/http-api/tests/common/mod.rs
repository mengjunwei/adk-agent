//! http-api 集群路由测试基建：与 cluster/tests/common/mod.rs 同源的裁剪版
//! （仅保留 routing_test 用到的 FakeView / setup_db / transcript_for——测试目录
//! 不跨 crate 共享，复制裁剪；未用项会触发 dead_code 挂 clippy -D warnings）。
//! SQLite 内存库经 db-migration 恒建全表 + 可编程成员视图。
use std::collections::HashMap;
use std::sync::Arc;

use cluster::NodeView;

/// 可编程视图：节点集合与负载可变（tokio::sync::Mutex）。
/// 节点以 (addr, uuid, load) 三元组描述——uuid 即协调库行映射键（头部身份映射）。
pub struct FakeView {
    pub nodes: tokio::sync::Mutex<Vec<NodeView>>,
}

#[async_trait::async_trait]
impl cluster::MembershipView for FakeView {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.nodes.lock().await.clone()
    }
}

impl FakeView {
    pub fn with(nodes: Vec<(String, String, u64)>) -> Self {
        Self {
            nodes: tokio::sync::Mutex::new(
                nodes
                    .into_iter()
                    .map(|(addr, uuid, sessions)| NodeView {
                        node_id: addr.clone(),
                        uuid,
                        addr,
                        state: "Alive".into(),
                        heartbeat: 1,
                        load: HashMap::from([("sessions".to_string(), sessions.to_string())]),
                    })
                    .collect(),
            ),
        }
    }
}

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

/// 真 TranscriptStore（SessionRouter 构造参数所需）。
pub async fn transcript_for(db: &Arc<db_core::Database>) -> Option<transcript::TranscriptStore> {
    let root = std::env::temp_dir().join(format!(
        "adk-http-routing-tr-{}",
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&root).ok()?;
    let storage = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })
    .ok()?;
    Some(transcript::TranscriptStore::new(
        db.as_ref().clone(),
        storage,
    ))
}
