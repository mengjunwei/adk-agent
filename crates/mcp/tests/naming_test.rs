//! 命名包装测试：mock Toolset 不联网。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Result, Tool, Toolset};
use mcp::NamedToolset;

struct StubTool(&'static str);
#[async_trait::async_trait]
impl Tool for StubTool {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        "mock"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        _args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
}

struct StubSet(Vec<Arc<dyn Tool>>);
#[async_trait::async_trait]
impl Toolset for StubSet {
    fn name(&self) -> &str {
        "mock-set"
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Ok(self.0.clone())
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
async fn tools_are_prefixed_with_mcp_slug_namespace() {
    let inner = StubSet(vec![
        Arc::new(StubTool("read_file")),
        Arc::new(StubTool("list")),
    ]);
    let named = NamedToolset::new("fs".into(), Arc::new(inner));
    let tools = Toolset::tools(&named, Arc::new(Ctx::new()))
        .await
        .unwrap_or_default();
    let names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
    assert!(names.contains(&"mcp__fs__read_file".to_string()));
    assert!(names.contains(&"mcp__fs__list".to_string()));
    assert_eq!(Toolset::name(&named), "mcp__fs");
}
