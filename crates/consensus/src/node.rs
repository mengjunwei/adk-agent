//! RaftNode 门面：openraft 0.10 的唯一装配与操作入口（上层只见本门面，不见 openraft
//! 内部类型；Raft 句柄经 raft() 供 RPC 端点与装配转发，设计 §3.2 trait 门面隔离）。
//!
//! 【0.10.x API】（0.10.2 锁定源码逐项核对，相对 brief 的 0.9 写法的差异）：
//! - `Raft::new(id, config, network, log_store, state_machine)` 五参形式保持；
//!   `Raft<C, SM>` 双泛型——SM 绑定本 crate 状态机类型（transport.rs 同构）；
//! - `change_membership` 参数从 0.9 的 `Into<ChangeMembers>`（BTreeMap 可直接传入）收紧为
//!   同名 trait 但 **BTreeMap 无 From impl**（0.10 blanket 仅覆盖 `IntoIterator<Item=NodeId>`
//!   → ReplaceAllVoters 且丢失节点地址）——显式构造 `ChangeMembers::ReplaceAllVoters`；
//!   0.10 的 `add_learner` 内部即 `AddNodes`（幂等登记 node 映射为 learner，已存在节点
//!   静默跳过），两步流程（登记 → 替换 voters）语义与 brief 一致；
//! - `Config::validate()` 返回 `Config`（非 Arc）；`metrics()` 返回 tokio watch Receiver；
//! - `install_snapshot_timeout` 默认 200ms（0.10 快照流 RPCOption 硬超时直接取该值，
//!   传输层 soft_ttl = 3/4 × hard_ttl = 150ms）——显式调大，见 open() 内注释。
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use openraft::BasicNode;
use openraft::ChangeMembers;
use openraft::Raft;
use openraft::type_config::async_runtime::WatchReceiver;
use util::AppError;
use util::AppResult;

use crate::drive::LeadershipSource;
use crate::store::RaftDb;
use crate::store::RaftLogStore;
use crate::store::RaftStateMachineStore;
use crate::transport::HttpRaftNetworkFactory;
use crate::types::ClientRequest;
use crate::types::NodeId;
use crate::types::NodeRecord;
use crate::types::TypeConfig;

/// bootstrap 内等待本节点成为 Leader 的上限（首次组建：选举超时 150-300ms + 多数派
/// 确认 + SetMembers 提交；单节点毫秒级，三节点秒级，10s 为宽松上界）。
const BOOTSTRAP_LEADER_TIMEOUT: Duration = Duration::from_secs(10);

pub struct RaftNode {
    raft: Raft<TypeConfig, RaftStateMachineStore>,
    id: NodeId,
    state_machine: RaftStateMachineStore,
}

impl RaftNode {
    /// 打开节点（打开/创建本地 Raft SQLite 文件并启动 Raft 核心任务）。
    pub async fn open(node_id: NodeId, db_path: &Path) -> AppResult<Self> {
        let db = RaftDb::open(db_path)
            .map_err(|e| AppError::Internal(format!("raft 存储打开失败：{e}")))?;
        let config = openraft::Config {
            cluster_name: "adk-agent-meta".into(),
            election_timeout_min: 150,
            election_timeout_max: 300,
            heartbeat_interval: 50,
            // Task 6 审查硬要求①：显式调大 install_snapshot_timeout（openraft 默认
            // 200ms——整体快照传输的 soft_ttl 仅 150ms，必被掐断而无限重试）。0.10 中
            // 该值直接作为快照流 RPCOption 的 hard_ttl（soft_ttl = 3/4 × 10s = 7.5s）。
            install_snapshot_timeout: 10_000,
            snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(5000),
            // enable_pre_vote 决策（Task 6 审查硬要求①后半）：保持默认 disabled
            // （None → false）。理由：V1 三节点小集群、选举风暴风险低；0.10 pre_vote
            // 非默认启用且属行为增强。传输层 pre_vote 转发已就绪（transport.rs），
            // 后续开启只需改此处并补 pre_vote 选举测试。
            ..Default::default()
        };
        let config = Arc::new(
            config
                .validate()
                .map_err(|e| AppError::Internal(format!("raft 配置非法：{e}")))?,
        );
        let log_store = RaftLogStore::new(&db);
        let state_machine = RaftStateMachineStore::new(&db);
        let raft = Raft::new(
            node_id,
            config,
            HttpRaftNetworkFactory::new(),
            log_store,
            state_machine.clone(),
        )
        .await
        .map_err(|e| AppError::Internal(format!("raft 启动失败：{e}")))?;
        Ok(Self {
            raft,
            id: node_id,
            state_machine,
        })
    }

    /// 集群首次组建（幂等性：已初始化的集群再调返回 Err，由调用方判定）。
    ///
    /// 两步：① initialize 写 membership 配置日志；② 等待本节点当选 Leader 后写一笔
    /// SetMembers 应用日志，使 ClusterMeta（read_meta 的成员表权威快照，设计 §3.1）
    /// 与初始成员一致——membership 配置日志不更新 ClusterMeta（store.rs apply 语义）。
    ///
    /// 崩溃窗口与运维修复路径：① 已提交、② 未完成时进程崩溃，重启后再调 bootstrap
    /// 返回 Err（Raft 已初始化）。此时集群选主不受影响（membership 配置日志已持久），
    /// 仅 ClusterMeta 成员表缺一笔应用日志——修复：对当选 Leader 节点对现成员清单
    /// 执行一次 change_membership（内部写 SetMembers 同步 ClusterMeta，§3.1 成员
    /// 资格仲裁幂等），即补齐快照。
    pub async fn bootstrap(&self, members: BTreeMap<NodeId, BasicNode>) -> AppResult<()> {
        self.raft
            .initialize(members.clone())
            .await
            .map(|_| ())
            .map_err(|e| AppError::Internal(format!("raft initialize 失败：{e}")))?;
        self.wait_local_leader(BOOTSTRAP_LEADER_TIMEOUT).await?;
        self.write_members_meta(members).await
    }

    /// 成员变更（只经 Raft 提交——设计 §3.1 成员资格仲裁；gossip 不改成员资格）：
    /// ① 对每个不在本集群的新节点 add_learner（阻塞追平日志；0.10 内部即 AddNodes
    ///    幂等登记，本节点已是 voter 跳过）
    /// ② change_membership 提交一致性 voters 配置（retain=false：移除不在清单中的节点）
    /// ③ 写 SetMembers 同步 ClusterMeta（成员表权威快照，与 ② 的配置保持一致视图）
    pub async fn change_membership(&self, nodes: Vec<NodeRecord>) -> AppResult<()> {
        for n in &nodes {
            if n.node_id == self.id {
                continue;
            }
            self.raft
                .add_learner(n.node_id, BasicNode::new(n.addr.clone()), true)
                .await
                .map_err(|e| {
                    AppError::Internal(format!("add_learner({}) 失败：{}", n.node_id, e))
                })?;
        }
        // 0.10 适配：显式 ReplaceAllVoters（各 voter 的 node 已由 initialize/add_learner
        // 登记在 membership 的 nodes 映射中）
        let voters: BTreeSet<NodeId> = nodes.iter().map(|n| n.node_id).collect();
        self.raft
            .change_membership(ChangeMembers::ReplaceAllVoters(voters), false)
            .await
            .map(|_| ())
            .map_err(|e| AppError::Internal(format!("change_membership 失败：{e}")))?;
        self.write_members_records(nodes).await
    }

    /// 本节点号（管理面端点展示用）。
    pub fn node_id(&self) -> NodeId {
        self.id
    }

    /// 当前 Leader（metrics watch 快照；None = 未决）。
    pub fn leader(&self) -> Option<NodeId> {
        self.raft.metrics().borrow_watched().current_leader
    }

    pub fn is_leader(&self) -> bool {
        self.leader() == Some(self.id)
    }

    /// 元数据状态机只读快照。
    pub async fn read_meta(&self) -> AppResult<crate::types::ClusterMeta> {
        self.state_machine.read_meta().await
    }

    /// openraft 句柄（RPC 端点与装配转发用；不外泄到业务层）。
    pub fn raft(&self) -> &Raft<TypeConfig, RaftStateMachineStore> {
        &self.raft
    }

    pub async fn shutdown(&self) -> AppResult<()> {
        self.raft
            .shutdown()
            .await
            .map_err(|e| AppError::Internal(format!("raft 关停失败：{e}")))?;
        Ok(())
    }

    /// 等待本节点成为 Leader（bootstrap/change_membership 的写前置条件）。
    async fn wait_local_leader(&self, timeout: Duration) -> AppResult<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if self.is_leader() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err(AppError::Internal("等待本节点成为 Leader 超时".to_string()))
    }

    /// 写一笔 SetMembers 应用日志，使 ClusterMeta.members 与给定成员表一致。
    async fn write_members_meta(&self, members: BTreeMap<NodeId, BasicNode>) -> AppResult<()> {
        let records: Vec<NodeRecord> = members
            .into_iter()
            .map(|(node_id, node)| NodeRecord {
                node_id,
                addr: node.addr,
            })
            .collect();
        self.write_members_records(records).await
    }

    async fn write_members_records(&self, records: Vec<NodeRecord>) -> AppResult<()> {
        self.raft
            .client_write(ClientRequest::SetMembers { members: records })
            .await
            .map(|_| ())
            .map_err(|e| AppError::Internal(format!("成员表写入 ClusterMeta 失败：{e}")))
    }
}

impl LeadershipSource for RaftNode {
    fn is_leader(&self) -> bool {
        RaftNode::is_leader(self)
    }
}
