//! 集群发现层（chitchat 0.14 封装）与节点协调（nodes 表同步、会话路由与接管）。
//! 分层定位（设计 §3.1）：发现要快要容忍过期（视图可能过期，非权威）；
//! 成员资格权威在 consensus（Raft 集群配置）；业务强一致在共享 DB。
pub mod discovery;
pub mod node_sync;
pub mod router; // Task 4 提供 MembershipView 消费，Task 8 扩展 SessionRouter

pub use discovery::{Discovery, NodeView};
pub use node_sync::NodeSync;
pub use router::{MembershipView, SessionRouter, TakeoverReport};
