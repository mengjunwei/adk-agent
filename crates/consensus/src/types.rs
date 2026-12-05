//! Raft 类型配置与元数据状态机类型（openraft 0.10 declare_raft_types! 宏，
//! 只显式声明 D/R；其余取宏默认：NodeId=u64 / Node=BasicNode / Term=u64 /
//! LeaderId=leader_id_adv::LeaderId<u64, u64> / Entry=Entry<Self::CommittedLeaderId, Payload>
//! / AsyncRuntime=TokioRuntime）。
//!
//! 注意 0.10 变化：SnapshotData 不再是 TypeConfig 关联类型，已移至
//! `RaftStateMachine::SnapshotData` / `RaftSnapshotBuilder::SnapshotData`（store.rs 定义）。
use serde::{Deserialize, Serialize};

pub type NodeId = u64;

openraft::declare_raft_types!(
    /// adk-agent 集群元数据 Raft 类型配置（0.10 宏形态；升级需过本 crate trait 门面）
    pub TypeConfig:
        D = ClientRequest,
        R = ClientResponse,
);

/// 应用写请求：V1 仅显式成员表覆盖（日常变更走 change_membership 的配置日志，
/// SetMembers 供运维手工修复 ClusterMeta）。
///
/// 0.10 `AppData` 为 blanket impl（要求 `Debug + Display + 'static`），
/// 故手动补 Display（Raft 日志展示用，中文描述）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ClientRequest {
    SetMembers { members: Vec<NodeRecord> },
}

impl std::fmt::Display for ClientRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientRequest::SetMembers { members } => {
                write!(f, "SetMembers[")?;
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        write!(f, ",")?;
                    }
                    write!(f, "{}@{}", m.node_id, m.addr)?;
                }
                write!(f, "]")
            }
        }
    }
}

/// 应用响应：提交日志的 index（调用方据此确认）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientResponse {
    pub log_index: u64,
}

/// 集群成员记录：node_id + 业务 http 地址（含 scheme；即 Raft RPC 对端地址，
/// openraft 的 BasicNode.addr 直接承载，网络层无需另一张地址表）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeRecord {
    pub node_id: NodeId,
    pub addr: String,
}

/// 元数据状态机内容（设计 §1.2：成员表/集群配置的权威快照）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClusterMeta {
    pub members: Vec<NodeRecord>,
}
