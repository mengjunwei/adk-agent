//! 节点注册协调（共享 DB `nodes` 表自注册心跳）。
//! **P5 起 raft（openraft）与 chitchat gossip 整体退役**（蓝图 §5 P5）：成员/活性
//! 事实源 = 共享 DB nodes 表——节点启动即自注册心跳（NodeSync），健康与寻址走
//! 共享 DB + 直连地址，无 gossip 端口、无 leader 概念；P4 已退役 sticky 路由/
//! 307/`session_assignments` 写面（`router.rs` 整体下线，表保留只读供二进制级
//! 回滚）。运维读改面在 admin-cli `cluster` 子命令（同库直连，与节点侧同口径）。
pub mod node_sync;

pub use node_sync::NodeSync;
