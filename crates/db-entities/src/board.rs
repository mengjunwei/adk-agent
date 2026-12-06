//! board 域 6 表实体（二期 board P4，best-practices §12.5）：跨会话用户消息板。
//! 表结构平移 cortex board（订阅制 + opt_out + at-most-once 投递），剥离项见
//! 计划文档 docs/superpowers/plans/2026-12-06-board-p4.md：
//! - agent 身份值语义 = 发帖者 session_id 单段（cortex 的 {thread_id}::{agent_path} 剥离）
//! - pending_injections.kind 收敛单值 1（board_post；CHECK 留扩展位零迁移可扩）
//! - 板子表不带 tenant_id（纯从属表经 board JOIN 过滤，规范 4 豁免路径）
pub mod board_channels;
pub mod board_posts;
pub mod board_subscription_opt_outs;
pub mod board_subscriptions;
pub mod boards;
pub mod pending_injections;
