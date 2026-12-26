//! 集群发现层（chitchat 0.14 封装）与节点协调（nodes 表同步）。
//! 分层定位（设计 §3.1）：发现要快要容忍过期（视图可能过期，非权威）；
//! 成员资格权威在 consensus（Raft 集群配置）；业务强一致在共享 DB。
//! P4 起 sticky 路由/307/`session_assignments` 写面已退役（`router.rs` 整体下线，
//! 表保留只读供二进制级回滚）；`Discovery`/`NodeSync` 为 P5 退役范围。
pub mod discovery;
pub mod node_sync;

pub use discovery::{Discovery, MembershipView, NodeView};
pub use node_sync::NodeSync;
