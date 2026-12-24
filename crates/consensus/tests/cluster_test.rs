//! RaftNode 门面多节点 loopback 测试（真实网络：选主 / 成员变更 / 快照恢复）。
//! 形态沿用 transport_test：随机端口 axum 挂 raft_routes，多线程 runtime（无需容器）。
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
/// 任何步骤失败直接 panic（不再返回 Option 让测试静默跳过——消除假绿）。
async fn start_node(id: u64) -> (RaftNode, String) {
    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => panic!("节点 {id} 端口绑定失败：{e}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => panic!("节点 {id} 本地地址读取失败：{e}"),
    };
    // 测试形态无内部令牌（None=路由鉴权放行——HA H3 的令牌面由单测覆盖）
    let raft = match RaftNode::open(id, &tmp_db(&format!("n{id}")), None).await {
        Ok(r) => r,
        Err(e) => panic!("节点 {id} RaftNode 打开失败：{e}"),
    };
    let node = raft_routes(raft.raft().clone(), None);
    let raft_for_state = raft.raft().clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, node).await;
        // 服务退出时同时关停 Raft 核心，避免泄漏后台任务
        let _ = raft_for_state.shutdown().await;
    });
    (raft, format!("http://{addr}"))
}

/// 测试专用断言：失败显式 panic（禁 unwrap/expect 下的强断言写法）。
///
/// 诊断口径（item 95 核查令③）：`util::AppError::Internal` 的 `Display` 恒为「内部错误」
/// （信封侧刻意不透细节，util/src/error.rs:96/135），单看 Display 无法定位底层原因
/// （选主超时/存储打开失败/IO 竞争等）。故同时打印 `Debug`（含 `Internal(String)` 内层
/// 具体原因文本），避免后续门禁把环境资源抖动误判为 bootstrap 逻辑竞态。
fn assert_ok<T, E: std::fmt::Debug + std::fmt::Display>(label: &str, r: Result<T, E>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{label} 失败：display={e} detail={e:?}"),
    }
}

/// 组建有限重试（诊断友好，item 95 核查令③）：`bootstrap` 自身幂等（已初始化集群
/// 复跑安全、任意节点可并行同清单组建——见 consensus/src/node.rs 注释），且生产
/// serve 侧 `ADK_BOOTSTRAP_MEMBERS` 就是后台重试回路（node.rs「等待超时返回 Err，
/// 由调用方重试」）。测试侧按同语义做有限次重试吸收并行冷构建高负载下的选主/存储
/// 抖动；每次失败的完整 Debug 诊断都留存，全部尝试仍失败时一并上抛——真·bootstrap
/// 逻辑竞态在重试后依旧会失败，不会被本重试掩盖。
async fn bootstrap_with_retry(
    label: &str,
    node: &RaftNode,
    members: BTreeMap<u64, BasicNode>,
    attempts: u32,
    pause_ms: u64,
) -> Result<(), String> {
    let mut log: Vec<String> = Vec::new();
    for attempt in 1..=attempts {
        match node.bootstrap(members.clone()).await {
            Ok(()) => return Ok(()),
            Err(e) => log.push(format!(
                "第 {attempt}/{attempts} 次 display={e} detail={e:?}"
            )),
        }
        tokio::time::sleep(Duration::from_millis(pause_ms)).await;
    }
    Err(format!(
        "{label} bootstrap 连续 {attempts} 次失败（逐次诊断）：{}",
        log.join("；")
    ))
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
    let (r1, a1) = start_node(1).await;
    let (r2, a2) = start_node(2).await;
    let (r3, a3) = start_node(3).await;
    let mut members = BTreeMap::new();
    for (id, addr) in [(1u64, a1.clone()), (2, a2.clone()), (3, a3.clone())] {
        members.insert(id, BasicNode::new(addr));
    }
    // 组建重试口径见 bootstrap_with_retry 注释（item 95：并行冷构建高负载下选主/
    // 存储抖动属环境时序，非 bootstrap 逻辑竞态；重试失败仍会带完整 Debug 诊断上抛）
    assert_ok(
        "bootstrap",
        bootstrap_with_retry("三节点选主", &r1, members, 5, 250).await,
    );
    assert!(
        wait_until(30, || async {
            let leaders = [r1.leader(), r2.leader(), r3.leader()];
            leaders.iter().any(|l| l.is_some()) && leaders.iter().all(|l| *l == leaders[0])
        })
        .await,
        "30 秒内未选出唯一 Leader"
    );
    assert!(
        [r1.leader(), r2.leader(), r3.leader()]
            .iter()
            .any(|l| l.is_some())
    );
}

/// bootstrap 成员表应用到状态机（membership 配置日志 + SetMembers 同步后 ClusterMeta 可见）。
#[tokio::test(flavor = "multi_thread")]
async fn bootstrap_members_appear_in_meta() {
    let (r1, a1) = start_node(1).await;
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

/// bootstrap 幂等复跑（B1 修复回归锁）：已初始化集群再调 bootstrap 必须成功（原
/// V0 语义返回 Err——崩溃窗口①已提交②未完成后无修复入口），且 ClusterMeta 成员
/// 表不被复跑破坏。这是 serve 侧 ADK_BOOTSTRAP_MEMBERS 常驻复跑与 admin-cli init
/// 重入的共识面前提。
#[tokio::test(flavor = "multi_thread")]
async fn bootstrap_replay_is_idempotent() {
    let (r1, a1) = start_node(1).await;
    let mut members = BTreeMap::new();
    members.insert(1u64, BasicNode::new(a1.clone()));
    assert_ok("bootstrap 首次", r1.bootstrap(members.clone()).await);
    // 复跑：NotAllowed 容错跳过 initialize，选主/补写分支照常收敛
    assert_ok("bootstrap 复跑", r1.bootstrap(members).await);
    assert!(
        wait_until(15, || async { r1.leader() == Some(1) }).await,
        "复跑后集群必须仍是就绪态"
    );
    let meta = r1.read_meta().await.unwrap_or_default();
    assert_eq!(meta.members.len(), 1, "复跑不得重复追加 ClusterMeta 成员");
    assert_eq!(meta.members[0].node_id, 1);
    assert!(
        r1.is_initialized(),
        "初始化完成后 is_initialized 必须为 true"
    );
}

/// 三节点同成员表并行组建（B1 修复回归锁——ADK_BOOTSTRAP_MEMBERS 全节点同清单
/// 冷启动形态）：各节点 initialize 同内容收敛为单一 Leader；非当选节点 bootstrap
/// 同样返回成功（等待的是集群 Leader 而非本节点）；ClusterMeta 由当选者唯一补写
/// 并复制到全部节点——三节点成员表最终一致。
#[tokio::test(flavor = "multi_thread")]
async fn parallel_bootstrap_same_members_converges() {
    let (r1, a1) = start_node(1).await;
    let (r2, a2) = start_node(2).await;
    let (r3, a3) = start_node(3).await;
    let build = || {
        let mut members = BTreeMap::new();
        for (id, addr) in [(1u64, a1.clone()), (2, a2.clone()), (3, a3.clone())] {
            members.insert(id, BasicNode::new(addr));
        }
        members
    };
    let (b1, b2, b3) = tokio::join!(
        bootstrap_with_retry("节点 1 并行 bootstrap", &r1, build(), 5, 250),
        bootstrap_with_retry("节点 2 并行 bootstrap", &r2, build(), 5, 250),
        bootstrap_with_retry("节点 3 并行 bootstrap", &r3, build(), 5, 250),
    );
    assert_ok("节点 1 并行 bootstrap", b1);
    assert_ok("节点 2 并行 bootstrap", b2);
    assert_ok("节点 3 并行 bootstrap", b3);
    // 恰一个 Leader 且三节点视图一致（并行组建不得出现脑裂视图）
    assert!(
        wait_until(30, || async {
            let leaders = [r1.leader(), r2.leader(), r3.leader()];
            leaders.iter().any(|l| l.is_some()) && leaders.iter().all(|l| *l == leaders[0])
        })
        .await,
        "30 秒内未收敛出唯一 Leader 视图"
    );
    // ClusterMeta 三节点收敛（当选者补写 + Raft 复制）
    assert!(
        wait_until(15, || async {
            let lens = [
                r1.read_meta().await.map(|m| m.members.len()).unwrap_or(0),
                r2.read_meta().await.map(|m| m.members.len()).unwrap_or(0),
                r3.read_meta().await.map(|m| m.members.len()).unwrap_or(0),
            ];
            lens == [3, 3, 3]
        })
        .await,
        "并行组建后 ClusterMeta 未在三节点收敛到同一 3 成员表"
    );
}

/// 并行压力下 bootstrap 收敛（item 95 核查令③回归锁）：模拟门禁「并行冷构建 -j2 +
/// 多任务同时 bootstrap」高负载形态——同一 3 节点集群并发发起多轮组建（幂等复跑语义，
/// 与 ADK_BOOTSTRAP_MEMBERS 多节点同清单冷启动一致），叠加进程内 CPU 忙任务制造调度
/// 压力；断言在压力持续期间仍能收敛出唯一 Leader 视图与三节点一致的 3 成员
/// ClusterMeta。诊断口径同 [`assert_ok`]：失败打印完整 Debug 详情，避免把资源抖动
/// 误判为 bootstrap 逻辑竞态；收敛等待上界放宽到 60s（压力档），不改变业务语义。
#[tokio::test(flavor = "multi_thread")]
async fn parallel_bootstrap_under_pressure_converges() {
    let (r1, a1) = start_node(1).await;
    let (r2, a2) = start_node(2).await;
    let (r3, a3) = start_node(3).await;
    let (r1, r2, r3) = (Arc::new(r1), Arc::new(r2), Arc::new(r3));
    let mut members = BTreeMap::new();
    for (id, addr) in [(1u64, a1.clone()), (2, a2.clone()), (3, a3.clone())] {
        members.insert(id, BasicNode::new(addr));
    }

    // 调度压力：进程内 CPU 忙任务（blocking 线程池，不饿死异步调度器），覆盖组建+收敛全程
    let stop = Arc::new(AtomicBool::new(false));
    // RAII 兜底：断言 panic 解栈也置 stop=true，避免 Runtime Drop 无限 join 忙循环线程
    struct StopBusyOnDrop(Arc<AtomicBool>);
    impl Drop for StopBusyOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let _stop_guard = StopBusyOnDrop(stop.clone());
    let mut loads = Vec::new();
    for _ in 0..2 {
        let stop = stop.clone();
        loads.push(tokio::task::spawn_blocking(move || {
            let mut x = 0u64;
            while !stop.load(Ordering::Relaxed) {
                x = x.wrapping_add(1);
                std::hint::black_box(x);
            }
        }));
    }

    // 多任务同时 bootstrap：3 轮并发组建（每轮内三节点同清单并发组建），含有限重试
    let mut rounds = Vec::new();
    for round in 0..3u32 {
        let (n1, n2, n3) = (r1.clone(), r2.clone(), r3.clone());
        let (m1, m2, m3) = (members.clone(), members.clone(), members.clone());
        rounds.push(tokio::spawn(async move {
            let (b1, b2, b3) = tokio::join!(
                bootstrap_with_retry("并行压力节点 1", n1.as_ref(), m1, 5, 250),
                bootstrap_with_retry("并行压力节点 2", n2.as_ref(), m2, 5, 250),
                bootstrap_with_retry("并行压力节点 3", n3.as_ref(), m3, 5, 250),
            );
            let mut errs: Vec<String> = Vec::new();
            for (label, r) in [("节点 1", b1), ("节点 2", b2), ("节点 3", b3)] {
                if let Err(e) = r {
                    errs.push(format!("{label}: {e}"));
                }
            }
            if errs.is_empty() {
                Ok(())
            } else {
                Err(format!("round {round} 组建未收敛：{}", errs.join("；")))
            }
        }));
    }
    for h in rounds {
        let joined = match h.await {
            Ok(res) => res,
            Err(e) => Err(format!("压力组建任务 join 失败：{e:?}")),
        };
        assert_ok("并行压力 bootstrap 收敛", joined);
    }

    // 压力持续期间收敛：唯一 Leader 视图 + 三节点 ClusterMeta 均为 3 成员
    assert!(
        wait_until(60, || async {
            let leaders = [r1.leader(), r2.leader(), r3.leader()];
            leaders.iter().any(|l| l.is_some()) && leaders.iter().all(|l| *l == leaders[0])
        })
        .await,
        "并行压力下 60 秒内未收敛出唯一 Leader 视图"
    );
    assert!(
        wait_until(60, || async {
            let lens = [
                r1.read_meta().await.map(|m| m.members.len()).unwrap_or(0),
                r2.read_meta().await.map(|m| m.members.len()).unwrap_or(0),
                r3.read_meta().await.map(|m| m.members.len()).unwrap_or(0),
            ];
            lens == [3, 3, 3]
        })
        .await,
        "并行压力下 ClusterMeta 未在三节点收敛到同一 3 成员表"
    );

    stop.store(true, Ordering::Relaxed);
    for l in loads {
        let _ = l.await;
    }
}

/// change_membership：单节点集群动态加入第二节点（Raft 提交一致性配置）。
#[tokio::test(flavor = "multi_thread")]
async fn change_membership_updates_meta() {
    let (r1, a1) = start_node(1).await;
    let (r2, a2) = start_node(2).await;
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
    let (r1, a1) = start_node(1).await;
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
    let (r2, a2) = start_node(2).await;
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
