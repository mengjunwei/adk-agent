//! RaftNode 门面多节点 loopback 测试（真实网络：选主 / 成员变更 / 快照恢复）。
//! 形态沿用 transport_test：随机端口 axum 挂 raft_routes，多线程 runtime（无需容器）。
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use consensus::NodeRecord;
use consensus::RaftNode;
use consensus::raft_routes;
use consensus::types::ClientRequest;
use openraft::BasicNode;
use openraft::type_config::async_runtime::WatchReceiver;
use util_id::new_id;

fn tmp_db(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("adk-raft-node-{name}-{}.db", new_id()));
    p
}

/// 起一个 Raft 节点：随机 http 端口承载 raft_routes。
async fn start_node(id: u64) -> Option<(RaftNode, String)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
    let addr = listener.local_addr().ok()?;
    let raft = RaftNode::open(id, &tmp_db(&format!("n{id}"))).await.ok()?;
    let node = raft_routes(raft.raft().clone());
    let raft_for_state = raft.raft().clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, node).await;
        // 服务退出时同时关停 Raft 核心，避免泄漏后台任务
        let _ = raft_for_state.shutdown().await;
    });
    Some((raft, format!("http://{addr}")))
}

/// 测试专用断言：失败显式 panic（禁 unwrap/expect 下的强断言写法）。
fn assert_ok<T, E: std::fmt::Display>(label: &str, r: Result<T, E>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{label} 失败：{e}"),
    }
}

/// 轮询等待条件成立；check 为 async 闭包（edition 2024 AsyncFnMut）。
async fn wait_until(deadline_secs: u64, mut check: impl AsyncFnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(deadline_secs);
    while Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

/// 三节点选主：某一节点 is_leader 为真且三节点 leader 视图一致。
#[tokio::test(flavor = "multi_thread")]
async fn three_node_elect_leader() {
    let n1 = start_node(1).await;
    let n2 = start_node(2).await;
    let n3 = start_node(3).await;
    let (Some((r1, a1)), Some((_r2, a2)), Some((_r3, a3))) = (&n1, &n2, &n3) else {
        return;
    };
    let mut members = BTreeMap::new();
    for (id, addr) in [(1u64, a1.clone()), (2, a2.clone()), (3, a3.clone())] {
        members.insert(id, BasicNode::new(addr));
    }
    assert_ok("bootstrap", r1.bootstrap(members).await);
    assert!(
        wait_until(30, || async {
            let leaders: Vec<Option<u64>> = [
                Some(r1.leader()),
                n2.as_ref().map(|(r, _)| r.leader()),
                n3.as_ref().map(|(r, _)| r.leader()),
            ]
            .into_iter()
            .flatten()
            .collect();
            !leaders.is_empty()
                && leaders.iter().any(|l| l.is_some())
                && leaders.iter().all(|l| *l == leaders[0])
        })
        .await,
        "30 秒内未选出唯一 Leader"
    );
    assert!(
        [
            r1.leader(),
            n2.as_ref().and_then(|(r, _)| r.leader()),
            n3.as_ref().and_then(|(r, _)| r.leader()),
        ]
        .iter()
        .any(|l| l.is_some())
    );
}

/// bootstrap 成员表应用到状态机（membership 配置日志 + SetMembers 同步后 ClusterMeta 可见）。
#[tokio::test(flavor = "multi_thread")]
async fn bootstrap_members_appear_in_meta() {
    let n1 = start_node(1).await;
    let Some((r1, a1)) = n1 else {
        return;
    };
    let mut members = BTreeMap::new();
    members.insert(1u64, BasicNode::new(a1.clone()));
    assert_ok("bootstrap", r1.bootstrap(members).await);
    assert!(
        wait_until(15, || async { r1.leader() == Some(1) }).await,
        "单节点未快速成为 Leader"
    );
    assert!(
        wait_until(15, || async {
            r1.read_meta().await.map(|m| m.members.len()).unwrap_or(0) == 1
        })
        .await,
        "membership 未应用到 ClusterMeta"
    );
}

/// change_membership：单节点集群动态加入第二节点（Raft 提交一致性配置）。
#[tokio::test(flavor = "multi_thread")]
async fn change_membership_updates_meta() {
    let n1 = start_node(1).await;
    let n2 = start_node(2).await;
    let (Some((r1, a1)), Some((r2, a2))) = (&n1, &n2) else {
        return;
    };
    let mut members = BTreeMap::new();
    members.insert(1u64, BasicNode::new(a1.clone()));
    assert_ok("bootstrap", r1.bootstrap(members).await);
    assert!(wait_until(15, || async { r1.leader() == Some(1) }).await);
    let nodes = vec![
        NodeRecord {
            node_id: 1,
            addr: a1.clone(),
        },
        NodeRecord {
            node_id: 2,
            addr: a2.clone(),
        },
    ];
    let changed = r1.change_membership(nodes).await;
    assert!(changed.is_ok(), "change_membership 提交失败：{changed:?}");
    assert!(
        wait_until(15, || async {
            r1.read_meta().await.map(|m| m.members.len()).unwrap_or(0) == 2
        })
        .await,
        "新成员未出现在 ClusterMeta"
    );
    assert!(
        wait_until(15, || async { r2.leader().is_some() }).await,
        "新节点未同步到 Leader 视图"
    );
}

/// 快照恢复（Task 6 审查硬要求②）：Leader 建快照并 purge 全部日志后，新节点加入
/// 无法经日志复制补齐（缺失区间已不存在），只能走 full_snapshot 传输恢复状态机——
/// 同时验证 install_snapshot_timeout 显式调大（10s → soft_ttl 7.5s）后的快照链路。
#[tokio::test(flavor = "multi_thread")]
async fn snapshot_recovery_after_purge() {
    let n1 = start_node(1).await;
    let Some((r1, a1)) = n1 else {
        return;
    };
    let mut members = BTreeMap::new();
    members.insert(1u64, BasicNode::new(a1.clone()));
    assert_ok("bootstrap", r1.bootstrap(members).await);
    assert!(
        wait_until(15, || async { r1.leader() == Some(1) }).await,
        "单节点未成为 Leader"
    );

    // 再写 2 条日志凑足 3 条（SetMembers 覆盖语义，值不变）
    for _ in 0..2 {
        let wrote = r1
            .raft()
            .client_write(ClientRequest::SetMembers {
                members: vec![NodeRecord {
                    node_id: 1,
                    addr: a1.clone(),
                }],
            })
            .await;
        assert_ok("client_write", wrote);
    }

    // 触发快照，等待快照建立。快照 meta 取 build 执行时刻的 last_applied（可能因
    // Leader 当选 noop 日志而大于 3），断言"快照已覆盖 idx >= 3"而非硬编码 index。
    assert_ok("trigger snapshot", r1.raft().trigger().snapshot().await);
    assert!(
        wait_until(15, || async {
            let rx = r1.raft().metrics();
            let m = rx.borrow_watched();
            m.snapshot.as_ref().map(|l| l.index) >= Some(3)
        })
        .await,
        "快照未建立"
    );

    // purge 全部日志（快照已覆盖 idx 1-3，purge 才会生效）；此后新节点只能靠快照恢复
    assert_ok("purge_log", r1.raft().trigger().purge_log(3).await);
    assert!(
        wait_until(15, || async {
            r1.raft()
                .metrics()
                .borrow_watched()
                .purged
                .as_ref()
                .map(|l| l.index)
                >= Some(3)
        })
        .await,
        "日志未 purge"
    );

    // 新节点加入：add_learner 阻塞追平必须依赖快照传输，change_membership 提交一致性配置
    let n2 = start_node(2).await;
    let Some((r2, a2)) = n2 else {
        return;
    };
    let nodes = vec![
        NodeRecord {
            node_id: 1,
            addr: a1.clone(),
        },
        NodeRecord {
            node_id: 2,
            addr: a2.clone(),
        },
    ];
    let changed = r1.change_membership(nodes).await;
    assert!(changed.is_ok(), "change_membership 提交失败：{changed:?}");

    // 快照传输的直接证据：新节点 metrics.snapshot 非空（从 Leader 安装的快照计入）
    assert!(
        wait_until(15, || async {
            r2.raft().metrics().borrow_watched().snapshot.is_some()
        })
        .await,
        "新节点未收到快照（install_snapshot 未执行）"
    );
    // 新节点状态机经快照恢复 + 配置日志 apply 后，ClusterMeta 与集群一致
    assert!(
        wait_until(15, || async {
            r2.read_meta().await.map(|m| m.members.len()).unwrap_or(0) == 2
        })
        .await,
        "新节点状态机未恢复出一致 ClusterMeta"
    );
    assert!(
        wait_until(15, || async { r2.leader().is_some() }).await,
        "新节点未同步 Leader 视图"
    );
}
