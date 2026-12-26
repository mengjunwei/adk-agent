//! chitchat 0.14 封装：节点发现 / 存活 / 负载 gossip（设计 §1.2 cluster crate 职责）。
//! API 按 chitchat 0.14.0 源码核对：ChitchatConfig 字段公开构造（0.14 较 0.11 新增
//! extra_cluster_ids 与 protocol_version 两字段）、spawn_chitchat(config, kvs, &UdpTransport)、
//! ChitchatHandle::{with_chitchat, gossip, initiate_shutdown}、
//! NodeState::{set, set_with_ttl(2 参，TTL 走集群级 marked_for_deletion_grace_period),
//! get, key_values, heartbeat}、u64::from(Heartbeat)。
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chitchat::transport::UdpTransport;
use chitchat::{
    ChitchatConfig, ChitchatHandle, ChitchatId, FailureDetectorConfig, ProtocolVersion,
};
use config::ClusterSection;
use util::{AppError, AppResult};

/// gossip 监听端口（设计 §0.2 D4：chitchat 走 7946 UDP）。
pub const GOSSIP_PORT: u16 = 7946;
/// 自定义 KV：本节点业务 http 地址（307 重定向与节点寻址用；值含 scheme）。
pub const KEY_HTTP_ADDR: &str = "node/http_addr";
/// 自定义 KV：本节点 UUID（头部身份映射——gossip 视图行到协调库行的唯一映射键）。
pub const KEY_NODE_UUID: &str = "node/uuid";
/// 负载 KV 键前缀（report_load 上报：load/sessions 等）。
pub const KEY_LOAD_PREFIX: &str = "load/";
/// 优雅退群标记键（set_with_ttl 写入，存活窗口 = marked_for_deletion_grace_period；
/// 成员视图读到该键即视为非 Alive）。
pub const KEY_LEAVING: &str = "node/leaving";
/// 优雅退群标记的存活窗口（秒）：写标记后留足扩散时间再关停，到期被 gossip GC。
const LEAVING_GRACE_PERIOD: Duration = Duration::from_secs(60);
/// 退群标记主动扩散后的等待时延（毫秒）：覆盖一轮对端握手的本机时延余量。
const LEAVING_PROPAGATION_DELAY: Duration = Duration::from_millis(300);

/// 发现层成员视图快照（非权威）。Serialize/Deserialize：管理面 JSON 视图 wire
/// （server-core 内部集群端点 /internal/cluster/status 与 admin-cli status 消费）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeView {
    /// gossip 标识（http origin，chitchat ChitchatId.node_id）。
    pub node_id: String,
    /// 节点 UUID 字符串（KEY_NODE_UUID 上报；协调库行的映射键，未上报时为空串）。
    pub uuid: String,
    /// 业务 http 地址（含 scheme，来自 KEY_HTTP_ADDR 上报）。
    pub addr: String,
    /// "Alive" | "Dead"（失败探测器判定 + leaving 标记合并）。
    pub state: String,
    pub heartbeat: u64,
    /// gossip 自定负载 KV（键不含前缀）。
    pub load: HashMap<String, String>,
}

pub struct Discovery {
    handle: ChitchatHandle,
    node_id: String,
}

impl Discovery {
    /// 生产装配入口：gossip 监听 self_addr 的主机部分 + 7946 端口。
    /// self_addr 为业务 http origin（如 `http://10.0.0.1:8080`），主机段提取剥 scheme 与端口。
    pub async fn new(
        cfg: &ClusterSection,
        self_addr: &str,
        self_node_uuid: &str,
    ) -> AppResult<Self> {
        let host = self_addr
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .split(':')
            .next()
            .unwrap_or("127.0.0.1");
        let gossip: SocketAddr = format!("{host}:{GOSSIP_PORT}").parse().map_err(|e| {
            AppError::Invalid(format!("gossip 地址解析失败 {host}:{GOSSIP_PORT}：{e}"))
        })?;
        Self::new_with_gossip(cfg, self_addr, self_node_uuid, gossip).await
    }

    /// 测试/自定义端口装配入口（单进程多节点测试用 127.0.0.1 随机端口）。
    pub async fn new_with_gossip(
        cfg: &ClusterSection,
        self_addr: &str,
        self_node_uuid: &str,
        gossip_addr: SocketAddr,
    ) -> AppResult<Self> {
        // generation_id：节点代次（重启递增），取启动时间秒
        let generation = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let chitchat_id = ChitchatId::new(self_addr.to_string(), generation, gossip_addr);
        let config = ChitchatConfig {
            chitchat_id,
            cluster_id: "adk-agent".into(),
            extra_cluster_ids: HashSet::new(),
            gossip_interval: Duration::from_millis(1000),
            listen_addr: gossip_addr,
            seed_nodes: cfg.seeds.clone(),
            failure_detector_config: FailureDetectorConfig::default(),
            // 与 KEY_LEAVING 存活窗口一致：退群标记在窗口内可见、到期被 GC
            marked_for_deletion_grace_period: LEAVING_GRACE_PERIOD,
            catchup_callback: None,
            extra_liveness_predicate: None,
            // V0 为保守值（0.14 起引入协议版本协商；V1 压缩摘要需全集群升级后才可启用）
            protocol_version: ProtocolVersion::V0,
        };
        let initial = vec![
            (KEY_HTTP_ADDR.to_string(), self_addr.to_string()),
            (KEY_NODE_UUID.to_string(), self_node_uuid.to_string()),
        ];
        let handle = chitchat::spawn_chitchat(config, initial, &UdpTransport)
            .await
            .map_err(|e| AppError::Internal(format!("chitchat 启动失败：{e}")))?;
        Ok(Self {
            handle,
            node_id: self_addr.to_string(),
        })
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// 当前成员视图（含自身；Dead 节点在垃圾回收窗口内仍会出现）。
    pub async fn members(&self) -> Vec<NodeView> {
        self.handle
            .with_chitchat(|c| {
                let live: HashSet<String> =
                    c.live_nodes().map(|id| id.node_id.to_string()).collect();
                let mut views = Vec::new();
                for (id, state) in c.node_states() {
                    let mut addr = id.node_id.to_string();
                    let mut uuid = String::new();
                    let mut load = HashMap::new();
                    for (k, v) in state.key_values() {
                        if k == KEY_HTTP_ADDR {
                            addr = v.to_string();
                        } else if k == KEY_NODE_UUID {
                            uuid = v.to_string();
                        } else if let Some(name) = k.strip_prefix(KEY_LOAD_PREFIX) {
                            load.insert(name.to_string(), v.to_string());
                        }
                    }
                    let leaving = state.get(KEY_LEAVING) == Some("1");
                    let alive = live.contains(id.node_id.as_ref()) && !leaving;
                    views.push(NodeView {
                        node_id: id.node_id.to_string(),
                        uuid,
                        addr,
                        state: if alive { "Alive".into() } else { "Dead".into() },
                        heartbeat: u64::from(state.heartbeat()),
                        load,
                    });
                }
                views
            })
            .await
    }

    /// 自身负载 KV 上报（gossip 携带扩散；如 sessions=活跃会话数）。
    pub async fn report_load(&self, key: &str, value: &str) {
        let full_key = format!("{KEY_LOAD_PREFIX}{key}");
        let val = value.to_string();
        // with_chitchat 闭包为 FnMut（0.14），捕获值借用传入（set 接 impl ToString）
        self.handle
            .with_chitchat(|c| c.self_node_state().set(&full_key, &val))
            .await;
    }

    /// 优雅退群（设计 §5.2 第 5 步）：先写 leaving 标记（DeleteAfterTtl，存活窗口 60s），
    /// 随即主动向已知对端各发起一轮 gossip 确保标记即时扩散（不等下一轮 interval），
    /// 留出握手时延后关停 gossip 服务。chitchat 无原生 leave 广播，标记键即应用层协议。
    pub async fn leave(&self) {
        self.handle
            .with_chitchat(|c| {
                c.self_node_state().set_with_ttl(KEY_LEAVING, "1");
            })
            .await;
        let peers: Vec<SocketAddr> = self
            .handle
            .with_chitchat(|c| {
                let self_addr = c.self_chitchat_id().gossip_advertise_addr;
                c.node_states()
                    .keys()
                    .map(|id| id.gossip_advertise_addr)
                    .filter(|addr| *addr != self_addr)
                    .collect()
            })
            .await;
        for addr in peers {
            let _ = self.handle.gossip(addr);
        }
        tokio::time::sleep(LEAVING_PROPAGATION_DELAY).await;
        let _ = self.handle.initiate_shutdown();
    }
}

// ---------------------------------------------------------------------------
// 成员存活视图抽象（P4 起 sticky 路由/307 已退役；本 trait 仅剩 NodeSync 的
// gossip 视图 → nodes 表同步消费面，P5 评估 Discovery 整体退役时一并处理）
// ---------------------------------------------------------------------------

/// 成员存活视图（发现层抽象：生产是 Discovery，测试用假视图）。
#[async_trait::async_trait]
pub trait MembershipView: Send + Sync {
    /// 当前存活节点（state == "Alive"）。
    async fn live_nodes(&self) -> Vec<NodeView>;
}

#[async_trait::async_trait]
impl MembershipView for Discovery {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.members()
            .await
            .into_iter()
            .filter(|v| v.state == "Alive")
            .collect()
    }
}
