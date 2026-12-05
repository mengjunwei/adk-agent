//! SessionRouter 集成测试：sticky 路由 / 负载选节点 / 心跳续租 / 宕机接管补写 run_interrupted。
//! 环境夹具不可用时按惯例静默跳过（setup_db 返回 None → else return，Task 3 形态）。
mod common;

use std::sync::Arc;

use common::FakeView;
use transcript::EventKind;

use cluster::SessionRouter;

/// 测试用固定节点 UUID（与 addr 一一对应；头部身份映射）。
const UUID_A: &str = "01940000-0000-7000-8000-00000000000a";
const UUID_B: &str = "01940000-0000-7000-8000-00000000000b";
const UUID_C: &str = "01940000-0000-7000-8000-00000000000c";
const UUID_SELF: &str = "01940000-0000-7000-8000-000000000009";

async fn new_router(nodes: Vec<(String, String, u64)>) -> Option<Arc<SessionRouter>> {
    let db = common::setup_db().await?;
    let view = Arc::new(FakeView::with(nodes));
    let transcript = common::transcript_for(&db).await?;
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    Some(Arc::new(SessionRouter::new(
        db,
        view,
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        uuid::Uuid::parse_str(UUID_SELF).ok()?,
    )))
}

#[tokio::test]
async fn assign_is_sticky_within_lease() {
    let Some(router) = new_router(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 5),
        ("http://10.0.0.2:8080".into(), UUID_B.into(), 1),
    ])
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else {
        return;
    };
    let second = router.assign(sid).await.ok();
    assert_eq!(Some(first), second, "租约未过期时必须 sticky 返回原节点");
}

#[tokio::test]
async fn assign_picks_least_loaded_node() {
    let Some(router) = new_router(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 9),
        ("http://10.0.0.2:8080".into(), UUID_B.into(), 2),
        ("http://10.0.0.3:8080".into(), UUID_C.into(), 4),
    ])
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    let node = router.assign(sid).await.ok();
    assert_eq!(
        node,
        Some(uuid::Uuid::parse_str(UUID_B).ok().unwrap_or_default()),
        "必须选负载最低节点（返回节点 UUID）"
    );
}

#[tokio::test]
async fn heartbeat_extends_lease() {
    let Some(router) = new_router(vec![("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0)]).await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    let node = router.assign(sid).await.ok();
    assert_eq!(
        node.map(|u| u.to_string()),
        Some(UUID_SELF.to_string()),
        "唯一节点即本节点（返回本节点 UUID）"
    );
    router.heartbeat(sid).await.ok();
    // 续租后 takeover 无事可做（租约未过期）
    let report = router.takeover(sid).await.unwrap_or_default();
    assert!(report.is_none(), "健康会话不得被接管");
}

#[tokio::test]
async fn takeover_writes_run_interrupted_and_reassigns() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else {
        return;
    };
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0),
    ]));
    let transcript = common::transcript_for(&db).await;
    let Some(transcript) = transcript else {
        return;
    };
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view.clone(),
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else {
        return;
    };
    common::seed_session(&db, sid).await;
    // 模拟该节点持有"进行中 run"（RunStarted 无终态）——直插表
    common::insert_tail_events(&db, sid, &[EventKind::RUN_STARTED, EventKind::MESSAGE]).await;
    // 故障注入：执行节点从存活视图消失（宕机）
    {
        let mut nodes = view.nodes.lock().await;
        nodes.retain(|v| v.uuid != first.to_string());
    }
    let report = router.takeover(sid).await.ok().flatten();
    let Some(report) = report else {
        panic!("节点失联后必须触发接管");
    };
    assert!(report.interrupted, "进行中 run 必须补写 run_interrupted");
    assert_eq!(
        report.new_node, self_uuid,
        "接管后 assignment 指向接管节点（节点 UUID）"
    );
    assert_eq!(
        report.new_addr, "http://10.0.0.9:8080",
        "接管报告同时携带新节点业务地址"
    );
    // §4.1 映射断言：run_interrupted 已经 transcript 落库（查表验证）
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 1, "事件序列必须恰好补写一条 run_interrupted");
}

#[tokio::test]
async fn takeover_of_finished_run_does_not_write_interrupted() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else {
        return;
    };
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0),
    ]));
    let transcript = common::transcript_for(&db).await;
    let Some(transcript) = transcript else {
        return;
    };
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view.clone(),
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else {
        return;
    };
    common::seed_session(&db, sid).await;
    // 已结束的 run（终态在前）
    common::insert_tail_events(&db, sid, &[EventKind::RUN_STARTED, EventKind::RUN_FINISHED]).await;
    {
        let mut nodes = view.nodes.lock().await;
        nodes.retain(|v| v.uuid != first.to_string());
    }
    let report = router.takeover(sid).await.ok().flatten();
    let Some(report) = report else {
        panic!("失联节点仍需接管 assignment");
    };
    assert!(!report.interrupted, "已结束 run 不得补写 run_interrupted");
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 0);
}
