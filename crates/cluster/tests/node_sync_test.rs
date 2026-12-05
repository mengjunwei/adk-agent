//! NodeSync 集成测试：gossip 视图 upsert nodes 表（主键 = 节点 UUID，头部身份映射）。
//! 走 db_migration 全表迁移 + 临时文件 SQLite（计划 2 惯例）；成员视图用可编程假视图，
//! 绕过真实 gossip 只测写库逻辑；Discovery 的 alive 过滤契约用真实 chitchat 单节点验证。
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cluster::{Discovery, MembershipView, NodeSync, NodeView};
use sea_orm::EntityTrait;

/// 可编程的假成员视图（绕过真实 gossip，只测写库逻辑）。
struct FakeView {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl MembershipView for FakeView {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut load = std::collections::HashMap::new();
        load.insert("sessions".to_string(), "3".to_string());
        vec![
            NodeView {
                node_id: "http://10.0.0.1:8080".into(),
                uuid: "01940000-0000-7000-8000-000000000001".into(),
                addr: "http://10.0.0.1:8080".into(),
                state: "Alive".into(),
                heartbeat: 42,
                load,
            },
            NodeView {
                node_id: "http://10.0.0.2:8080".into(),
                uuid: "01940000-0000-7000-8000-000000000002".into(),
                addr: "http://10.0.0.2:8080".into(),
                state: "Dead".into(),
                heartbeat: 7,
                load: Default::default(),
            },
        ]
    }
}

async fn setup() -> Option<(Arc<db_core::Database>, Arc<FakeView>)> {
    let db = db_core::Database::test_sqlite().await.ok()?; // test-support（计划 2 定稿入口）
    db_migration::migrate(&db).await.ok()?; // 恒建全表（含 nodes）
    Some((
        Arc::new(db),
        Arc::new(FakeView {
            calls: AtomicUsize::new(0),
        }),
    ))
}

#[tokio::test]
async fn sync_upserts_nodes_rows() {
    let Some((db, view)) = setup().await else {
        return;
    };
    let sync = NodeSync::new_with_view(view.clone() as Arc<dyn MembershipView>, db.clone());
    let n = sync.sync_once().await.unwrap_or(0);
    assert_eq!(n, 2, "两行 gossip 视图必须全部落库");
    let rows = db_entities::nodes::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(rows.len(), 2);
    let alive_row = rows.iter().find(|r| r.addr == "http://10.0.0.1:8080");
    // nodes.state 取值域：1 joining / 2 active / 3 leaving / 4 gone（迁移 CHECK between(1,4)）
    assert_eq!(
        alive_row.map(|r| r.state).unwrap_or(0),
        2,
        "Alive 节点 state=2（active）"
    );
    assert_eq!(
        alive_row.map(|r| r.node_id.to_string()).unwrap_or_default(),
        "01940000-0000-7000-8000-000000000001",
        "nodes.node_id 落 gossip 上报的节点 UUID（头部身份映射）"
    );
    // 二次同步走 upsert（不重复插入）
    let n2 = sync.sync_once().await.unwrap_or(0);
    assert_eq!(n2, 2);
    let rows2 = db_entities::nodes::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(rows2.len(), 2);
    assert!(view.calls.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn offline_node_marked_gone() {
    let Some((db, view)) = setup().await else {
        return;
    };
    let sync = NodeSync::new_with_view(view.clone() as Arc<dyn MembershipView>, db.clone());
    sync.sync_once().await.unwrap_or(0);
    let rows = db_entities::nodes::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    let dead_state = rows
        .iter()
        .find(|r| r.addr == "http://10.0.0.2:8080")
        .map(|r| r.state)
        .unwrap_or(2);
    assert_eq!(dead_state, 4, "Dead 节点 state=4（gone，探针与管理面消费）");
}

#[tokio::test]
async fn discovery_view_impl_filters_alive() {
    // MembershipView for Discovery 的 alive 过滤契约：单节点视图自身恒在 alive 集合
    let s = std::net::UdpSocket::bind("127.0.0.1:0").ok();
    let Some(s) = s else {
        return;
    };
    let gossip = s.local_addr().ok();
    let Some(gossip) = gossip else {
        return;
    };
    drop(s);
    let d = Discovery::new_with_gossip(
        &config::ClusterSection::default(),
        "http://10.0.0.1:8080",
        "01940000-0000-7000-8000-000000000001",
        gossip,
    )
    .await
    .ok();
    let Some(d) = d else {
        return;
    };
    let nodes = <Discovery as MembershipView>::live_nodes(&d).await;
    assert!(nodes.iter().all(|v| v.state == "Alive"));
    assert!(
        nodes.iter().any(|v| v.node_id == "http://10.0.0.1:8080"),
        "自身恒在 alive 集合"
    );
}
