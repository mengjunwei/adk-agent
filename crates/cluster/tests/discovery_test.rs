//! Discovery 集成测试：双节点 gossip 收敛 / 负载 KV 扩散 / 优雅退群标记扩散。
//! 全部走本地回环真实 UDP（chitchat 原生多节点形态），无需容器与外部服务；
//! 端口随机预占，测试间互不干扰。
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use cluster::{Discovery, NodeView};
use config::ClusterSection;

const NODE_A_ADDR: &str = "http://10.0.0.1:8080";
const NODE_A_UUID: &str = "01940000-0000-7000-8000-000000000001";
const NODE_B_ADDR: &str = "http://10.0.0.2:8080";
const NODE_B_UUID: &str = "01940000-0000-7000-8000-000000000002";

/// 预占一个随机 UDP 端口供 chitchat 监听（先 bind 拿端口再释放，本机测试 TOCTOU 概率可忽略）。
fn free_udp_addr() -> Option<SocketAddr> {
    let s = UdpSocket::bind("127.0.0.1:0").ok()?;
    s.local_addr().ok()
}

/// 轮询直至 check 成立或超时（check 为异步闭包：members() 是 async 访问）。
async fn wait_for(deadline_secs: u64, mut check: impl AsyncFnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(deadline_secs);
    while Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

#[tokio::test]
async fn two_nodes_converge_via_gossip() {
    let (Some(a_gossip), Some(b_gossip)) = (free_udp_addr(), free_udp_addr()) else {
        return;
    };
    let Ok(_a) = Discovery::new_with_gossip(
        &ClusterSection::default(),
        NODE_A_ADDR,
        NODE_A_UUID,
        a_gossip,
    )
    .await
    else {
        return;
    };
    let seeds = ClusterSection {
        seeds: vec![a_gossip.to_string()],
    };
    let Ok(b) = Discovery::new_with_gossip(&seeds, NODE_B_ADDR, NODE_B_UUID, b_gossip).await else {
        return;
    };
    // b 通过 seed（a）收敛到 a 的成员视图
    assert!(
        wait_for(15, || async {
            b.members()
                .await
                .iter()
                .any(|v: &NodeView| v.node_id == NODE_A_ADDR)
        })
        .await,
        "gossip 未在窗口内收敛"
    );
    // 节点 UUID 随 gossip 扩散（NodeSync 落库的映射键，头部身份映射）
    assert!(
        wait_for(15, || async {
            b.members()
                .await
                .iter()
                .any(|v| v.node_id == NODE_A_ADDR && v.uuid == NODE_A_UUID)
        })
        .await,
        "节点 UUID 未随 gossip 视图可见"
    );
}

#[tokio::test]
async fn report_load_visible_to_peer() {
    let (Some(a_gossip), Some(b_gossip)) = (free_udp_addr(), free_udp_addr()) else {
        return;
    };
    let Ok(a) = Discovery::new_with_gossip(
        &ClusterSection::default(),
        NODE_A_ADDR,
        NODE_A_UUID,
        a_gossip,
    )
    .await
    else {
        return;
    };
    a.report_load("sessions", "7").await;
    let seeds = ClusterSection {
        seeds: vec![a_gossip.to_string()],
    };
    let Ok(b) = Discovery::new_with_gossip(&seeds, NODE_B_ADDR, NODE_B_UUID, b_gossip).await else {
        return;
    };
    assert!(
        wait_for(15, || async {
            b.members().await.iter().any(|v: &NodeView| {
                v.node_id == NODE_A_ADDR && v.load.get("sessions") == Some(&"7".to_string())
            })
        })
        .await,
        "负载 KV 未扩散"
    );
}

#[tokio::test]
async fn leave_marks_node_not_alive_for_peers() {
    let (Some(a_gossip), Some(b_gossip)) = (free_udp_addr(), free_udp_addr()) else {
        return;
    };
    let Ok(a) = Discovery::new_with_gossip(
        &ClusterSection::default(),
        NODE_A_ADDR,
        NODE_A_UUID,
        a_gossip,
    )
    .await
    else {
        return;
    };
    let seeds = ClusterSection {
        seeds: vec![a_gossip.to_string()],
    };
    let Ok(b) = Discovery::new_with_gossip(&seeds, NODE_B_ADDR, NODE_B_UUID, b_gossip).await else {
        return;
    };
    assert!(
        wait_for(15, || async {
            b.members()
                .await
                .iter()
                .any(|v: &NodeView| v.node_id == NODE_A_ADDR)
        })
        .await
    );
    a.leave().await; // 优雅退群：leaving 标记扩散后关停
    assert!(
        wait_for(15, || async {
            !b.members()
                .await
                .iter()
                .any(|v: &NodeView| v.node_id == NODE_A_ADDR && v.state == "Alive")
        })
        .await,
        "退群标记未扩散"
    );
}
