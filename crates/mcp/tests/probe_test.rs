//! 探活测试：is_closed/工具清单/错误归类（mock，不联网）。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Result, Tool, Toolset};
use mcp::probe;

struct OkSet;
#[async_trait::async_trait]
impl Toolset for OkSet {
    fn name(&self) -> &str {
        "ok"
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Ok(vec![])
    }
}
struct DeadSet;
#[async_trait::async_trait]
impl Toolset for DeadSet {
    fn name(&self) -> &str {
        "dead"
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Tool,
            adk_core::ErrorCategory::Unavailable,
            "mcp.transport.closed",
            "连接已关闭",
        ))
    }
}

/// 简易 ReadonlyContext 测试替身（形态对齐 crates/tools/tests 的 StubCtx）。
struct Ctx {
    content: adk_core::Content,
}

impl Ctx {
    fn new() -> Self {
        Self {
            content: adk_core::Content::new("user"),
        }
    }
}

#[async_trait::async_trait]
impl ReadonlyContext for Ctx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn app_name(&self) -> &str {
        "a"
    }
    fn session_id(&self) -> &str {
        "s"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &adk_core::Content {
        &self.content
    }
}

#[tokio::test]
async fn probe_reports_reachable_and_unreachable() {
    let ok_set: Arc<dyn Toolset> = Arc::new(OkSet);
    let dead_set: Arc<dyn Toolset> = Arc::new(DeadSet);
    let ok = probe(&ok_set, Arc::new(Ctx::new()))
        .await
        .unwrap_or_else(|_| mcp::McpProbe {
            reachable: false,
            tools: vec![],
            error: Some("x".into()),
        });
    assert!(ok.reachable && ok.error.is_none());

    let dead = probe(&dead_set, Arc::new(Ctx::new()))
        .await
        .unwrap_or_else(|_| mcp::McpProbe {
            reachable: true,
            tools: vec![],
            error: None,
        });
    assert!(!dead.reachable);
    assert!(dead.error.is_some(), "错误归入 MCP_UNREACHABLE 语义");
}
