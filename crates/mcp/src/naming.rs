//! 命名空间包装：`mcp__{slug}__{tool}`（本项目对外契约）。
//!
//! 镜像侧 `McpToolset` 不加前缀（toolset.rs:1942）、`PrefixedToolset` 只生成单下划线、
//! 双下划线仅在 `McpServerManager` 冲突时出现——因此 `mcp__{slug}__{tool}` 必须由本模块
//! 自行包装。
use std::sync::Arc;

use adk_core::{BatchGroup, ReadonlyContext, Result, Tool, ToolEffect, Toolset};

pub const NS_SEP: &str = "__";
pub const NS_PREFIX: &str = "mcp";

/// 工具改名包装：覆盖 name()，其余方法委托 inner。
///
/// annotations/origin/egress/approval_evidence 等元信息必须透传：MCP 工具的
/// `annotations` 与 `mcp:{toolset}` origin 供 plan 5 的工具列表与权限表消费。
/// `declaration()` 保持 trait 默认拼装——它基于 `self.name()`（新名）与委托后的
/// description/parameters/response，保证声明里的工具名带命名空间。
pub struct NamedTool {
    name: String,
    inner: Arc<dyn Tool>,
}

impl NamedTool {
    pub fn new(slug: &str, inner: Arc<dyn Tool>) -> Self {
        Self {
            name: format!("{NS_PREFIX}{NS_SEP}{slug}{NS_SEP}{}", inner.name()),
            inner,
        }
    }

    /// 命名空间内的原始工具名。
    pub fn inner_name(&self) -> &str {
        self.inner.name()
    }
}

#[async_trait::async_trait]
impl Tool for NamedTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    fn enhanced_description(&self) -> String {
        self.inner.enhanced_description()
    }
    fn is_long_running(&self) -> bool {
        self.inner.is_long_running()
    }
    fn is_builtin(&self) -> bool {
        self.inner.is_builtin()
    }
    fn parameters_schema(&self) -> Option<serde_json::Value> {
        self.inner.parameters_schema()
    }
    fn response_schema(&self) -> Option<serde_json::Value> {
        self.inner.response_schema()
    }
    fn annotations(&self) -> Option<&serde_json::Value> {
        self.inner.annotations()
    }
    fn origin(&self) -> &str {
        self.inner.origin()
    }
    fn required_scopes(&self) -> &[&str] {
        self.inner.required_scopes()
    }
    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }
    fn effect(&self) -> ToolEffect {
        self.inner.effect()
    }
    fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
        self.inner.timeout_override()
    }
    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }
    fn batch_group(&self) -> Option<BatchGroup> {
        self.inner.batch_group()
    }
    fn is_agent_delegation(&self) -> bool {
        self.inner.is_agent_delegation()
    }
    fn egress(&self, args: &serde_json::Value) -> adk_core::egress::ToolEgress {
        self.inner.egress(args)
    }
    fn approval_evidence(&self, args: &serde_json::Value) -> Vec<adk_core::Evidence> {
        self.inner.approval_evidence(args)
    }
    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.inner.execute(ctx, args).await
    }
}

/// 带命名空间的 Toolset。
pub struct NamedToolset {
    slug: String,
    /// 完整 set 名 `mcp__{slug}`（`Toolset::name` 返回 `&str` 无法现场 `format!`，预生成）。
    name: String,
    inner: Arc<dyn Toolset>,
}

impl NamedToolset {
    pub fn new(slug: String, inner: Arc<dyn Toolset>) -> Self {
        let name = format!("{NS_PREFIX}{NS_SEP}{slug}");
        Self { slug, name, inner }
    }

    pub fn slug(&self) -> &str {
        &self.slug
    }

    pub fn inner(&self) -> &Arc<dyn Toolset> {
        &self.inner
    }
}

#[async_trait::async_trait]
impl Toolset for NamedToolset {
    fn name(&self) -> &str {
        &self.name
    }
    async fn tools(&self, ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        let inner = self.inner.tools(ctx).await?;
        Ok(inner
            .into_iter()
            .map(|t| Arc::new(NamedTool::new(&self.slug, t)) as Arc<dyn Tool>)
            .collect())
    }
    async fn close(&self) {
        self.inner.close().await;
    }
}
