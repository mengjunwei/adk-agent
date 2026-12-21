//! SessionRouter 集成测试：sticky 路由 / 负载选节点 / 心跳续租 / 宕机接管补写 run_interrupted。
//! 环境夹具不可用时按惯例静默跳过（setup_db 返回 None → else return，Task 3 形态）。
mod common;

use std::sync::Arc;
use std::time::Duration;

use agent::SessionLease;
use common::FakeView;
use transcript::EventKind;

use cluster::{MembershipView, SessionRouter};

/// 测试用固定节点 UUID（与 addr 一一对应；头部身份映射）。
const UUID_A: &str = "01940000-0000-7000-8000-00000000000a";
const UUID_B: &str = "01940000-0000-7000-8000-00000000000b";
const UUID_C: &str = "01940000-0000-7000-8000-00000000000c";
const UUID_SELF: &str = "01940000-0000-7000-8000-000000000009";

async fn new_router(
    nodes: Vec<(String, String, u64)>,
) -> Option<(
    Arc<SessionRouter>,
    Arc<db_core::Database>,
    agent::StoreSessionLease,
)> {
    let db = common::setup_db().await?;
    let view = Arc::new(FakeView::with(nodes));
    let transcript = common::transcript_for(&db).await?;
    let (lease, _store, _clock) = common::lease_fixture();
    let router = Arc::new(SessionRouter::new(
        db.clone(),
        view,
        lease.clone(),
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        uuid::Uuid::parse_str(UUID_SELF).ok()?,
    ));
    Some((router, db, lease))
}

#[tokio::test]
async fn assign_is_sticky_within_lease() {
    let Some((router, _db, _lease)) = new_router(vec![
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
    let Some((router, _db, _lease)) = new_router(vec![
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

/// M4 接线回归锁（takeover_due 扫描面）：仅过期行进入接管（补写 run_interrupted、
/// 行易主）；未过期行不被触碰（不得误伤健康 sticky）。
#[tokio::test]
async fn takeover_due_scans_only_expired_rows() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else {
        return;
    };
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 5),
    ]));
    let transcript = common::transcript_for(&db).await;
    let Some(transcript) = transcript else {
        return;
    };
    let (lease, _store, _clock) = common::lease_fixture();
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view.clone(),
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    // 两个会话都 sticky 到 A（负载 0 < 本节点 5）
    let sid1 = uuid::Uuid::new_v4();
    let sid2 = uuid::Uuid::new_v4();
    let first = router.assign(sid1).await.ok();
    let Some(first) = first else {
        return;
    };
    let _second = router.assign(sid2).await.ok();
    common::seed_session(&db, sid1).await;
    common::seed_session(&db, sid2).await;
    common::insert_tail_events(&db, sid1, &[EventKind::RUN_STARTED, EventKind::MESSAGE]).await;
    // 故障注入：A 宕机（视图消失）+ 仅 sid1 的 assignment 行过期（sid2 保持新鲜
    // sticky——心跳面正常运转的健康会话）
    {
        let mut nodes = view.nodes.lock().await;
        nodes.retain(|v| v.uuid != first.to_string());
    }
    common::expire_assignment(&db, sid1).await;
    let taken = router.takeover_due(50).await.ok().unwrap_or_default();
    assert_eq!(
        taken,
        vec![sid1],
        "扫描面必须恰好命中过期行（未过期 sticky 不误伤）"
    );
    // 过期行接管完成：补写恰一条 run_interrupted
    let n = common::count_events(&db, sid1, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 1, "过期行接管必须补写 run_interrupted");
    let n2 = common::count_events(&db, sid2, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n2, 0, "未过期行不得被触碰补写");
    // 未过期行属主不变（仍指向失联前的 A——sticky 新鲜期内不被重写）
    let row2 = common::assignment_row(&db, sid2).await;
    let Some(row2) = row2 else {
        panic!("未过期 assignment 行不得被删除");
    };
    assert_eq!(
        row2.node_id.to_string(),
        UUID_A,
        "未过期行属主不得被扫描面改写"
    );
}

/// M1 修复回归锁：assign（新建/过期重指派）不再落会话 guard——目标节点随后的
/// 首个 run acquire 不得被 assign 的 30s guard 挡成 None。原实现：桥接防重入对
/// 未过期 current 一律拒绝（无论 owner 是否自己）→ 集群态每次新建/过期重指派后
/// 的 POST /run 都落 4002「会话已有活跃 run」（happy-path 阻断）。
#[tokio::test]
async fn assign_does_not_grant_session_guard() {
    let Some((router, _db, lease)) =
        new_router(vec![("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0)]).await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    let node = router.assign(sid).await.ok();
    assert_eq!(
        node.map(|u| u.to_string()),
        Some(UUID_SELF.to_string()),
        "唯一节点即本节点"
    );
    // run 侧 acquire（与生产 NodeScopedSessionLease 同构路径）：assign 后立即
    // acquire 必须成功（600s 执行 guard 到手）——guard 域只归执行面
    let guard = lease
        .acquire(
            sid,
            uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default(),
            Duration::from_secs(600),
        )
        .await
        .ok()
        .flatten();
    assert!(
        guard.is_some(),
        "assign 后首个 run acquire 必须立即可达（assign 不得落 guard）"
    );
}

#[tokio::test]
async fn heartbeat_extends_lease() {
    let Some((router, db, _lease)) =
        new_router(vec![("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0)]).await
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
    // P2-1：先注入过期行，心跳后读表断言 lease_expires_at 确实被延长（不再只看旁证）
    common::expire_assignment(&db, sid).await;
    let stale = common::assignment_row(&db, sid).await;
    let Some(stale) = stale else {
        panic!("assign 后 assignment 行必须存在");
    };
    assert!(
        stale.lease_expires_at <= chrono::Utc::now(),
        "注入后行必须处于过期状态"
    );
    router.heartbeat(sid).await.ok();
    let renewed = common::assignment_row(&db, sid).await;
    let Some(renewed) = renewed else {
        panic!("心跳不得删除 assignment 行");
    };
    assert!(
        renewed.lease_expires_at > chrono::Utc::now(),
        "心跳必须把 lease_expires_at 延长到未来（读表验证）"
    );
    assert!(
        renewed.lease_expires_at > stale.lease_expires_at,
        "续租必须严格延长"
    );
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
    let (lease, _store, clock) = common::lease_fixture();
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
    // 时间快进：宕机节点的 lease guard 已过 TTL——接管互斥门①要求 guard 过期才可接管
    // （防止分区场景旧节点仍在跑时抢行造成双主）
    common::expire_guard(&clock);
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
    let (lease, _store, clock) = common::lease_fixture();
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
    // 时间快进：宕机节点的 lease guard 已过 TTL（互斥门①前提，同上）
    common::expire_guard(&clock);
    let report = router.takeover(sid).await.ok().flatten();
    let Some(report) = report else {
        panic!("失联节点仍需接管 assignment");
    };
    assert!(!report.interrupted, "已结束 run 不得补写 run_interrupted");
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 0);
}

/// P3-4：节点仍在存活视图（活着）但心跳停摆（assignment 行过期）——接管的 expired
/// 路径。断言接管成功、行指向接管节点、generation 严格 +1（fencing token 单调）。
#[tokio::test]
async fn expired_but_node_alive_takeover() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else {
        return;
    };
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 1),
    ]));
    let transcript = common::transcript_for(&db).await;
    let Some(transcript) = transcript else {
        return;
    };
    let (lease, _store, clock) = common::lease_fixture();
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view,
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
    common::insert_tail_events(&db, sid, &[EventKind::RUN_STARTED, EventKind::MESSAGE]).await;
    let before = common::assignment_row(&db, sid).await;
    let Some(before) = before else {
        panic!("assign 后 assignment 行必须存在");
    };
    assert_eq!(before.node_id, first, "行应指向被接管节点");
    // 故障注入：节点 A 仍在存活视图，但 assignment 行与 lease guard 均已过 TTL（心跳与
    // 执行路径双双停摆——典型网络分区）
    common::expire_assignment(&db, sid).await;
    common::expire_guard(&clock);
    let report = router.takeover(sid).await.ok().flatten();
    let Some(report) = report else {
        panic!("行过期且 guard 过期必须触发接管（节点存活与否不影响 expired 判定）");
    };
    assert!(report.interrupted, "进行中 run 必须补写 run_interrupted");
    assert_eq!(report.new_node, self_uuid, "接管后行指向本节点");
    let after = common::assignment_row(&db, sid).await;
    let Some(after) = after else {
        panic!("接管不得删除 assignment 行");
    };
    assert_eq!(after.node_id, self_uuid, "行必须重写为接管节点");
    assert_eq!(
        after.generation,
        before.generation + 1,
        "takeover 后行 generation 必须严格 +1（fencing 单调）"
    );
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 1, "恰好补写一条 run_interrupted");
}

/// P1-2 双主锁死：行过期但旧节点活着且持有效 lease guard（分区场景）——acquire 仲裁
/// 必须放弃接管：不写行、不补写，待 guard 过期后再接管。
/// （M1 修复后 guard 直接经执行面语义取得——assign 不再落 guard，接管仲裁的
/// guard 域即 run 执行 guard；旧节点「仍在跑 run、只是心跳停了」直接模拟。）
#[tokio::test]
async fn takeover_aborts_while_guard_held() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else {
        return;
    };
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 1),
    ]));
    let transcript = common::transcript_for(&db).await;
    let Some(transcript) = transcript else {
        return;
    };
    let (lease, _store, _clock) = common::lease_fixture();
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view,
        lease.clone(),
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
    common::insert_tail_events(&db, sid, &[EventKind::RUN_STARTED, EventKind::MESSAGE]).await;
    let before = common::assignment_row(&db, sid).await;
    let Some(before) = before else {
        panic!("assign 后 assignment 行必须存在");
    };
    // 故障注入：仅 assignment 行过期；A 仍在存活视图且其 run guard 未过期
    // （lease 表直接落 A 的执行 guard = 模拟旧节点仍在跑 run、只是心跳回路停了）
    let _a_guard = lease
        .acquire(sid, first, Duration::from_secs(600))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("前置：A 的执行 guard 必须成功获取"));
    common::expire_assignment(&db, sid).await;
    let report = router.takeover(sid).await.ok().flatten();
    assert!(
        report.is_none(),
        "guard 有效持有期间必须放弃接管（双主锁死：acquire 仲裁）"
    );
    let after = common::assignment_row(&db, sid).await;
    let Some(after) = after else {
        panic!("放弃接管不得删除 assignment 行");
    };
    assert_eq!(after.node_id, first, "放弃接管不得改写行属主");
    assert_eq!(
        after.generation, before.generation,
        "放弃接管不得递增 generation（行 CAS 未发生）"
    );
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 0, "放弃接管不得补写 run_interrupted");
}

/// P1-1 并发接管互斥：两节点同时对同一过期会话 takeover，必须恰好一个赢家——
/// 恰一份接管报告、恰一条 run_interrupted 补写、行指向唯一赢家。
#[tokio::test]
async fn concurrent_takeovers_single_winner() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else {
        return;
    };
    // 两 router 共享同一存活视图（同一底层数据），不同 self 身份
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 1),
        ("http://10.0.0.2:8080".into(), UUID_B.into(), 1),
    ]));
    let tr1 = common::transcript_for(&db).await;
    let tr2 = common::transcript_for(&db).await;
    let (Some(tr1), Some(tr2)) = (tr1, tr2) else {
        return;
    };
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let b_uuid = uuid::Uuid::parse_str(UUID_B).ok().unwrap_or_default();
    let shared_view: Arc<dyn MembershipView> = view.clone();
    let (shared_lease, _store, clock) = common::lease_fixture();
    let r1 = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        Arc::clone(&shared_view),
        shared_lease.clone(),
        Arc::new(tr1),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let r2 = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        shared_view,
        shared_lease,
        Arc::new(tr2),
        "http://10.0.0.2:8080",
        b_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    let first = r1.assign(sid).await.ok();
    let Some(first) = first else {
        return;
    };
    assert_eq!(first.to_string(), UUID_A, "负载最低节点 A 被指派");
    common::seed_session(&db, sid).await;
    common::insert_tail_events(&db, sid, &[EventKind::RUN_STARTED, EventKind::MESSAGE]).await;
    let before = common::assignment_row(&db, sid).await;
    let Some(before) = before else {
        panic!("assign 后 assignment 行必须存在");
    };
    // 故障注入：A 宕机（从视图消失）+ 行与 guard 均过 TTL；两节点并发接管
    {
        let mut nodes = view.nodes.lock().await;
        nodes.retain(|v| v.uuid != first.to_string());
    }
    common::expire_assignment(&db, sid).await;
    common::expire_guard(&clock);
    let (ra, rb) = tokio::join!(r1.takeover(sid), r2.takeover(sid));
    let winner_a = ra.ok().flatten();
    let winner_b = rb.ok().flatten();
    assert!(
        winner_a.is_some() || winner_b.is_some(),
        "至少一方必须接管成功"
    );
    assert!(
        !(winner_a.is_some() && winner_b.is_some()),
        "并发接管必须互斥（P1-1：CAS + acquire 双门只放行一个赢家）"
    );
    let winner = if winner_a.is_some() {
        self_uuid
    } else {
        b_uuid
    };
    let after = common::assignment_row(&db, sid).await;
    let Some(after) = after else {
        panic!("接管后 assignment 行必须存在");
    };
    assert_eq!(after.node_id, winner, "行必须指向唯一接管赢家");
    assert_eq!(
        after.generation,
        before.generation + 1,
        "generation 严格 +1（单次 CAS，无并发重复递增到 +2）"
    );
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 1, "补写仅由 CAS 赢家执行一次，无重复补写");
}

/// Task 11 硬要求②（接管遗留 guard 释放通道）：takeover 成功后 guard 在尾部软释放
/// ——接管节点上的首个 run acquire（owner 统一为节点 UUID，与 takeover 的 acquire
/// 同域）立即可抢占，不再被 takeover 遗留 guard（acquire 写入的 30s TTL）顶成 4002。
#[tokio::test]
async fn takeover_releases_guard_for_immediate_run_acquire() {
    let Some(db) = common::setup_db().await else {
        return;
    };
    // 视图仅含远端 A：assign 落 A（本节点 SELF 不在视图，接管语义 = 本节点代 A 收尸）
    let view = Arc::new(FakeView::with(vec![(
        "http://10.0.0.1:8080".into(),
        UUID_A.into(),
        0,
    )]));
    let Some(transcript) = common::transcript_for(&db).await else {
        return;
    };
    let (lease, _store, clock) = common::lease_fixture();
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view.clone() as Arc<dyn MembershipView>,
        lease.clone(),
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    // 会话先路由到远端节点 A（assignment 行 + guard 都指向 A）
    let first = router.assign(sid).await.ok();
    let Some(first) = first else {
        return;
    };
    assert_eq!(first.to_string(), UUID_A, "前置：会话路由到远端 A");
    // 故障注入：A 宕机（视图消失）+ A 的 guard 过期——接管互斥门① 前提
    {
        let mut nodes = view.nodes.lock().await;
        nodes.retain(|v| v.uuid != first.to_string());
    }
    common::expire_guard(&clock);
    let report = router.takeover(sid).await.ok().flatten();
    let Some(report) = report else {
        panic!("节点失联后必须触发接管");
    };
    assert_eq!(report.new_node, self_uuid, "接管成功（行指向本节点）");
    // 释放通道断言：本节点（owner = 节点 UUID，与 run 侧装饰器统一口径）经同一桥接
    // （与生产 run 路径同构——agent 桥接防重入语义）acquire 立即可抢占过期行——若
    // takeover 未尾部释放 guard，此处被 30s TTL 挡成 None（上层归 4002 会话冲突）
    let run_guard = lease
        .acquire(sid, self_uuid, Duration::from_secs(600))
        .await
        .ok()
        .flatten();
    let Some(run_guard) = run_guard else {
        panic!("takeover 后首个 run acquire 必须立即可达（遗留 guard 已尾部释放）");
    };
    assert_eq!(
        run_guard.owner, self_uuid,
        "run guard owner 是节点 UUID（owner 口径统一后的消费形态）"
    );
}

// ---------------------------------------------------------------------------
// 评审 I-2 锁定：SessionRouter 租约路径经桥接防重入（与 run 侧同源单实例）——
// 同 owner（本节点）未过期重入必须被拒，不重授予/不挂断活 run 租约。
// ---------------------------------------------------------------------------

/// I-2 锁定 A（assign 指回本节点不顶租约）：本节点 run 持 600s guard + assignment
/// 行心跳停摆的异常态下，assign 重指派回本节点不得触碰租约域（M1 修复后 assign
/// 完全不 acquire——守卫语义由「无接触」承担，锁保留防回归：run guard 的 epoch
/// 与 600s 窗口必须原样，他节点 takeover 门① 不得被提前放行）。
#[tokio::test]
async fn assign_back_to_self_does_not_clobber_live_run_guard() {
    let Some(db) = common::setup_db().await else {
        return;
    };
    // 仅本节点存活：重指派目标必然是本节点
    let view = Arc::new(FakeView::with(vec![(
        "http://10.0.0.9:8080".into(),
        UUID_SELF.into(),
        0,
    )]));
    let Some(transcript) = common::transcript_for(&db).await else {
        return;
    };
    let (lease, store, clock) = common::lease_fixture();
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view,
        lease.clone(),
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else {
        return;
    };
    assert_eq!(first, self_uuid, "前置：会话路由到本节点（唯一存活节点）");
    // 注入"run 活跃"：assign 的 30s guard 过期后，执行路径（agent 桥接同 owner）
    // 持有 600s run guard——与生产 run 进行中时序同构
    common::expire_guard(&clock);
    let run_guard = lease
        .acquire(sid, self_uuid, Duration::from_secs(600))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("guard 过期后 run acquire 必须成功"));
    // 故障注入：assignment 行心跳停摆（触发 assign 走重指派分支，目标仍 = 本节点）
    common::expire_assignment(&db, sid).await;
    let retargeted = router.assign(sid).await.ok();
    assert_eq!(
        retargeted,
        Some(self_uuid),
        "重指派仍返回本节点（路由语义不变）"
    );
    // 不顶租约断言：run guard 的 epoch 与 600s 窗口原样保留（重授予会 epoch+1 且
    // TTL 顶成 30s——两者任一发生即失败）
    let cur = store
        .current(&format!("session:{sid}"))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("活 run 的租约行必须仍在（未 released/未过期）"));
    assert_eq!(
        cur.epoch as i64, run_guard.generation,
        "assign 同 owner 重入不得重授予（epoch 必须保持 run guard 的授予值）"
    );
    assert!(
        cur.expires_at > chrono::Utc::now() + chrono::Duration::seconds(500),
        "run guard 的 600s 窗口不得被顶成 30s（他节点 takeover 门提前放行 = 双主窗口）"
    );
}

/// I-2 锁定 B（同节点 takeover 不挂断活 run 租约）：assignment 行停摆而本节点 run
/// 仍持有效 guard 时，同节点 takeover 的门① acquire 必须被防重入挡下（放弃接管）——
/// 不得重授予 → 落行 → 尾部 release 把活 run 的租约挂断（released=TRUE 后他节点
/// takeover 门① 立即可抢 = 双主窗口）。
#[tokio::test]
async fn same_node_takeover_does_not_hang_live_run_lease() {
    let Some(db) = common::setup_db().await else {
        return;
    };
    let view = Arc::new(FakeView::with(vec![(
        "http://10.0.0.9:8080".into(),
        UUID_SELF.into(),
        0,
    )]));
    let Some(transcript) = common::transcript_for(&db).await else {
        return;
    };
    let (lease, store, clock) = common::lease_fixture();
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view,
        lease.clone(),
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else {
        return;
    };
    assert_eq!(first, self_uuid, "前置：会话路由到本节点");
    let before = common::assignment_row(&db, sid).await;
    let Some(before) = before else {
        panic!("assign 后 assignment 行必须存在");
    };
    // 注入"run 活跃"（同锁定 A 时序）：assign guard 过期后执行路径持 600s run guard
    common::expire_guard(&clock);
    let run_guard = lease
        .acquire(sid, self_uuid, Duration::from_secs(600))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("guard 过期后 run acquire 必须成功"));
    // 故障注入：assignment 行心跳停摆（takeover 的 expired 前提成立，但 run 活着）
    common::expire_assignment(&db, sid).await;
    let report = router.takeover(sid).await.ok().flatten();
    assert!(
        report.is_none(),
        "同节点 run 持有效 guard 时 takeover 必须放弃（防重入门① 拒绝同 owner 重授予）"
    );
    // 不挂断断言：run guard 仍有效持有（未 released、epoch/600s 窗口原样）
    let cur = store
        .current(&format!("session:{sid}"))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("takeover 放弃后活 run 的租约不得被尾部 release 挂断"));
    assert_eq!(
        cur.epoch as i64, run_guard.generation,
        "run guard epoch 不得被 takeover 的重授予覆盖"
    );
    assert!(
        cur.expires_at > chrono::Utc::now() + chrono::Duration::seconds(500),
        "run guard 的 600s 窗口保持（挂断后他节点立即可抢 = 双主窗口）"
    );
    // 行未被 takeover 改写（门② CAS 未发生）
    let after = common::assignment_row(&db, sid).await;
    let Some(after) = after else {
        panic!("放弃接管不得删除 assignment 行");
    };
    assert_eq!(after.node_id, self_uuid, "行属主不变（本节点）");
    assert_eq!(
        after.generation, before.generation,
        "放弃接管不得递增 generation（行 CAS 未发生）"
    );
}

/// HA H1-b 配置生效断言：with_ttl 注入的 assignment TTL 真实驱动接管窗口——
/// ttl=2s 的 router：新鲜行不接管；越过 2s（行过期、节点仍存活）takeover 立即
/// 接管。生产行为同构（[ha].assignment_ttl_secs 换算注入，fencing 兜底）。
#[tokio::test]
async fn configured_ttl_drives_takeover_window() {
    let Some(db) = common::setup_db().await else {
        return;
    };
    let view = Arc::new(common::FakeView::with(vec![
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0),
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
    ]));
    let Some(transcript) = common::transcript_for(&db).await else {
        return;
    };
    let (lease, _store, clock) = common::lease_fixture();
    let router = Arc::new(
        SessionRouter::new(
            db.clone(),
            view,
            lease,
            Arc::new(transcript),
            "http://10.0.0.9:8080",
            uuid::Uuid::parse_str(UUID_SELF).unwrap_or_default(),
        )
        .with_ttl(Duration::from_secs(2)),
    );
    assert_eq!(
        router.ttl(),
        Duration::from_secs(2),
        "with_ttl 覆盖必须生效（[ha].assignment_ttl_secs 注入位）"
    );
    // assign 时 self 负载 0 且 uuid 字符串序最小 → 行指向本节点
    let sid = uuid::Uuid::new_v4();
    let node = router.assign(sid).await.ok();
    assert_eq!(
        node.map(|u| u.to_string()),
        Some(UUID_SELF.to_string()),
        "最低负载决胜落本节点"
    );
    // 新鲜行（2s TTL 未过期）+ guard 未过期（TestClock 冻结在起点）→ 不接管
    let fresh = router.takeover(sid).await.ok().flatten();
    assert!(fresh.is_none(), "配置 TTL 窗口内的新鲜 assignment 不得接管");
    // 双时间轴齐过期（与生产接管前提同构）：真实时间越行 TTL（assignment 行判定走
    // chrono::now）+ 测试时钟越 guard TTL（lease 判定走 TestClock，见夹具注释）
    tokio::time::sleep(Duration::from_millis(2300)).await;
    clock.advance_seconds(3);
    let report = router.takeover(sid).await.ok().flatten();
    assert!(
        report.is_some(),
        "配置 TTL 过期后必须接管（配置生效断言——接管窗口随注入 TTL 缩短）"
    );
}
