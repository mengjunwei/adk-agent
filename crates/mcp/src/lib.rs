//! MCP 装配薄适配（设计 §1.2 内核层 mcp）：不自研客户端，直接装配
//! `adk_tool::mcp::McpToolset`，只做配置映射、命名空间 `mcp__{slug}__{tool}` 与探活。
/// admin 模块（原 mcp-admin crate，item 160 期 4 并入）：MCP 管理面——
/// mcp_servers 配置 CRUD/加密/失效广播 + KernelMcpRuntime；feature "admin" 门控。
#[cfg(feature = "admin")]
pub mod admin;
pub mod build;
pub mod config;
pub mod naming;
pub mod probe;

pub use build::build_toolset;
pub use config::{McpAuth, McpServerConfig, McpTransport};
pub use naming::{NamedTool, NamedToolset};
pub use probe::{McpProbe, probe};

use std::collections::HashMap;
use std::sync::Arc;

use adk_core::Toolset;
use util::AppResult;

/// slug → Toolset 登记（serve 生命周期内持有，关停时 close_all）。
#[derive(Default)]
pub struct McpRegistry {
    entries: dashmap::DashMap<String, Arc<dyn Toolset>>,
}

impl McpRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&self, slug: String, toolset: Arc<dyn Toolset>) {
        self.entries.insert(slug, toolset);
    }
    pub fn get(&self, slug: &str) -> Option<Arc<dyn Toolset>> {
        self.entries.get(slug).map(|e| e.clone())
    }
    pub fn all(&self) -> HashMap<String, Arc<dyn Toolset>> {
        self.entries
            .iter()
            .map(|e| (e.key().clone(), e.value().clone()))
            .collect()
    }
    pub async fn close_all(&self) {
        // 先克隆再关停：dashmap 迭代持有分片读锁，不可跨 await。
        let toolsets: Vec<Arc<dyn Toolset>> =
            self.entries.iter().map(|e| e.value().clone()).collect();
        for t in toolsets {
            t.close().await;
        }
        self.entries.clear();
    }
}

/// 装配全部服务端配置（失败的单个服务端不阻塞其它服务端，逐个返回结果）。
pub async fn build_all(cfgs: &[McpServerConfig]) -> Vec<(String, AppResult<Arc<dyn Toolset>>)> {
    let mut out = Vec::with_capacity(cfgs.len());
    for c in cfgs {
        out.push((c.slug.clone(), build_toolset(c).await));
    }
    out
}
