//! 会话路由与接管（设计 §3.1）：sticky by session + 租约 + 宕机接管补写 run_interrupted。
//! MembershipView 为可测抽象：生产实现是 Discovery，测试用假视图。
use async_trait::async_trait;

use crate::NodeView;

/// 成员存活视图（发现层抽象）。
#[async_trait]
pub trait MembershipView: Send + Sync {
    /// 当前存活节点（state == "Alive"）。
    async fn live_nodes(&self) -> Vec<NodeView>;
}

#[async_trait]
impl MembershipView for crate::Discovery {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.members()
            .await
            .into_iter()
            .filter(|v| v.state == "Alive")
            .collect()
    }
}
