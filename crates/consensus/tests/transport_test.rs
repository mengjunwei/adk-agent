//! consensus 传输层测试（HttpRaftNetworkFactory / HttpRaftNetwork / raft_routes）。
//! 离线运行：用例一、二不依赖可达对端（serde roundtrip / 保留端口连接拒绝），
//! 用例三为两节点 loopback HTTP 真实互通（选举 + 复制全链路，随机端口自组网）。
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use openraft::BasicNode;
use openraft::Config;
use openraft::Raft;
use openraft::Vote;
use openraft::error::RPCError;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::RaftNetworkV2;
use openraft::raft::VoteRequest;

use consensus::HttpRaftNetworkFactory;
use consensus::raft_routes;
use consensus::store::RaftDb;
use consensus::store::RaftLogStore;
use consensus::store::RaftStateMachineStore;
use consensus::types::ClientRequest;
use consensus::types::NodeRecord;
use consensus::types::TypeConfig;

/// 测试专用断言：Box<dyn Error> 失败显式 panic（禁 unwrap/expect 下的强断言写法）。
fn expect_box<T>(label: &str, r: Result<T, Box<dyn std::error::Error>>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{label} 失败：{e}"),
    }
}

fn tmp_db(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "adk-raft-transport-{name}-{}.db",
        util_id::new_id()
    ));
    p
}

/// RPC 请求类型可 JSON roundtrip（wire 依赖 openraft serde feature）。
/// 0.10：VoteRequest 以 TypeConfig 为类型参数，经 VoteRequest::new 构造
/// （leadership_transfer_from 字段缺省 None）。
#[test]
fn vote_request_serde_roundtrip() {
    let req = VoteRequest::<TypeConfig>::new(Vote::new(2, 7), None);
    let json = serde_json::to_string(&req).unwrap_or_default();
    assert!(
        !json.is_empty() && json.contains("leader_id"),
        "serde feature 未生效：{json}"
    );
    let fallback = VoteRequest::<TypeConfig>::new(Vote::new(0, 0), None);
    let back: VoteRequest<TypeConfig> = serde_json::from_str(&json).unwrap_or(fallback);
    assert_eq!(back.vote, req.vote);
}

/// 对不可达对端发 vote RPC：连接类错误必须映射为 RPCError::Unreachable
/// （openraft 对 Unreachable 走 backoff 不立即重试——trait 文档语义）。
/// 制造"立即连接失败"用多播地址（OS 拒绝对多播地址建立 TCP 连接，reqwest
/// is_connect()=true）；Windows 对未监听的 loopback 端口表现为静默丢包超时
/// （connection refused 不立即返回），不可用于此断言。
#[tokio::test]
async fn http_network_maps_connect_error_to_unreachable() {
    let mut factory = HttpRaftNetworkFactory::new();
    let mut net = factory
        .new_client(9, &BasicNode::new("http://224.0.0.1:9"))
        .await;
    let req = VoteRequest::<TypeConfig>::new(Vote::new(1, 1), None);
    let option = RPCOption::new(Duration::from_millis(200));
    // 显式路径调用：RaftNetworkV2 与 blanket NetVote 同名方法需消歧
    let res = RaftNetworkV2::vote(&mut net, req, option).await;
    assert!(
        matches!(res, Err(RPCError::Unreachable(_))),
        "期望 Unreachable，实际 {res:?}"
    );
}

/// soft_ttl 超时路径：Windows 对保留端口（如 1）静默丢包，请求在 soft_ttl 到期后
/// 以超时失败——必须映射为 RPCError::Network（非连接拒绝类，可立即重试）。
#[tokio::test]
async fn http_network_maps_soft_ttl_timeout_to_network() {
    let mut factory = HttpRaftNetworkFactory::new();
    let mut net = factory
        .new_client(9, &BasicNode::new("http://127.0.0.1:1"))
        .await;
    let req = VoteRequest::<TypeConfig>::new(Vote::new(1, 1), None);
    let option = RPCOption::new(Duration::from_millis(200));
    let res = RaftNetworkV2::vote(&mut net, req, option).await;
    assert!(
        matches!(res, Err(RPCError::Network(_))),
        "期望 Network（soft_ttl 超时），实际 {res:?}"
    );
}

/// 装配一个测试节点：临时 SQLite 存储 + HttpRaftNetworkFactory + axum raft_routes
/// 挂到给定 listener（loopback 随机端口）。
async fn spawn_node(
    node_id: u64,
    listener: tokio::net::TcpListener,
) -> Result<
    (
        Raft<TypeConfig, RaftStateMachineStore>,
        RaftStateMachineStore,
        tokio::task::JoinHandle<()>,
    ),
    Box<dyn std::error::Error>,
> {
    let db = RaftDb::open(&tmp_db(&format!("n{node_id}")))?;
    let log = RaftLogStore::new(&db);
    let sm = RaftStateMachineStore::new(&db);
    let sm_handle = sm.clone();
    let config = Arc::new(
        Config {
            cluster_name: "consensus-transport-test".to_string(),
            ..Default::default()
        }
        .validate()?,
    );
    let raft = Raft::new(node_id, config, HttpRaftNetworkFactory::new(), log, sm).await?;
    // 测试形态无内部令牌（None=路由鉴权放行——HA H3 令牌面单测覆盖）
    let app = raft_routes(raft.clone(), None);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((raft, sm_handle, handle))
}

/// 轮询等待本节点认知的 Leader（超时 panic）。
async fn wait_leader(raft: &Raft<TypeConfig, RaftStateMachineStore>, timeout: Duration) -> u64 {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(leader) = raft.current_leader().await {
            return leader;
        }
        if Instant::now() > deadline {
            panic!("等待 Leader 超时（{timeout:?}）");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 两节点 loopback HTTP 互通：选举收敛（vote RPC 全链路）+ 日志复制
/// （append RPC 全链路）——Leader 写入成员表后 follower 状态机读到相同 ClusterMeta。
#[tokio::test(flavor = "multi_thread")]
async fn two_node_cluster_elects_and_replicates_over_http() -> Result<(), Box<dyn std::error::Error>>
{
    // 先 bind 拿真实端口，再装配 Raft（成员地址需在 initialize 前确定）
    let l1 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr1 = format!("http://{}", l1.local_addr()?);
    let addr2 = format!("http://{}", l2.local_addr()?);

    let mut members = BTreeMap::new();
    members.insert(1u64, BasicNode::new(addr1.clone()));
    members.insert(2u64, BasicNode::new(addr2.clone()));

    let (raft1, sm1, t1) = spawn_node(1, l1).await?;
    let (raft2, sm2, t2) = spawn_node(2, l2).await?;

    // 两节点以相同成员表各自 initialize（官方示例同构：互认后自发选举）
    let r1 = raft1.initialize(members.clone()).await;
    let r2 = raft2.initialize(members.clone()).await;
    expect_box(
        "节点1 initialize",
        r1.map_err(|e| Box::new(e) as Box<dyn std::error::Error>),
    );
    expect_box(
        "节点2 initialize",
        r2.map_err(|e| Box::new(e) as Box<dyn std::error::Error>),
    );

    let leader1 = wait_leader(&raft1, Duration::from_secs(15)).await;
    let leader2 = wait_leader(&raft2, Duration::from_secs(15)).await;
    assert_eq!(leader1, leader2, "两节点必须收敛到同一 Leader");

    // Leader 写入成员表：验证 append → apply 全链路
    let writer = if leader1 == 1 { &raft1 } else { &raft2 };
    let records = vec![
        NodeRecord {
            node_id: 1,
            addr: addr1.clone(),
        },
        NodeRecord {
            node_id: 2,
            addr: addr2.clone(),
        },
    ];
    let wrote = writer
        .client_write(ClientRequest::SetMembers { members: records })
        .await;
    expect_box(
        "Leader client_write",
        wrote.map_err(|e| Box::new(e) as Box<dyn std::error::Error>),
    );

    // follower 状态机最终读到相同 ClusterMeta（复制延迟容忍轮询窗口）
    let follower_sm = if leader1 == 1 { &sm2 } else { &sm1 };
    let deadline = Instant::now() + Duration::from_secs(15);
    let synced = loop {
        match follower_sm.read_meta().await {
            Ok(meta) if meta.members.len() == 2 => break true,
            _ => {}
        }
        if Instant::now() > deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(synced, "follower 状态机必须在超时前同步 ClusterMeta");

    raft1.shutdown().await.ok();
    raft2.shutdown().await.ok();
    t1.abort();
    t2.abort();
    Ok(())
}
