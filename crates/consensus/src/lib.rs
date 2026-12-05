//! openraft 0.10 封装：强一致元数据（ClusterMeta）+ Leader 选举（设计 §3.1 权威层）。
//! 业务零直接依赖（设计 §1.2）：上层只见本 crate 的 RaftNode 门面，不见 openraft 类型。
//!
//! 【版本纪律】本 crate 全部代码按 openraft **0.10.x API** 编写（0.10.2 锁定源码逐项核对）；
//! openraft 官方声明 1.0 前 API 不稳定，后续升级只改本 crate 内部（trait 门面隔离，
//! 设计 §3.2 风险对策）。Raft log/state 落节点本地独立 SQLite 文件（与业务协调库分离），
//! PRAGMA synchronous=FULL + WAL（commit 即落盘）。
//!
//! 【分层注记】本 crate 依赖 axum/reqwest 属 Raft RPC 协议边界需要（Task 6 传输层），
//! Raft RPC wire 类型不得泄漏到 http-api 之外的任何 crate。
pub mod drive; // 占位（Task 7 实现）
pub mod node; // 占位（Task 7 实现）
pub mod store;
pub mod transport;
pub mod types;

pub use store::{RaftDb, RaftLogStore, RaftStateMachineStore};
pub use transport::{HttpRaftNetwork, HttpRaftNetworkFactory, raft_routes};
pub use types::{ClientRequest, ClientResponse, ClusterMeta, NodeId, NodeRecord, TypeConfig};
