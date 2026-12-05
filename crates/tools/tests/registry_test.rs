//! ToolRegistry：注册、命名、Toolset 形态、并发策略分派。
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_core::{Tool, ToolContext, ToolEffect, Toolset};
use tools::{ConcurrencyPolicy, ToolRegistry};

/// 简易 ToolContext 测试替身（只需 execute 能拿到 ctx；未用到的 trait 方法给默认值）。
struct StubCtx {
    content: adk_core::Content,
}

impl StubCtx {
    fn new() -> Self {
        Self {
            content: adk_core::Content::new("user"),
        }
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for StubCtx {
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
#[async_trait::async_trait]
impl adk_core::CallbackContext for StubCtx {
    fn artifacts(&self) -> Option<std::sync::Arc<dyn adk_core::Artifacts>> {
        None
    }
}
#[async_trait::async_trait]
impl ToolContext for StubCtx {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> adk_core::EventActions {
        adk_core::EventActions::default()
    }
    fn set_actions(&self, _actions: adk_core::EventActions) {}
    async fn search_memory(&self, _query: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}

struct CountingTool {
    name: &'static str,
    effect: ToolEffect,
    hits: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl Tool for CountingTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "计数测试工具"
    }
    fn effect(&self) -> ToolEffect {
        self.effect
    }
    fn is_concurrency_safe(&self) -> bool {
        self.effect == ToolEffect::ReadOnly
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn ToolContext>,
        _args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({"ok": true}))
    }
}

#[tokio::test]
async fn registry_lists_and_exposes_toolset() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(CountingTool {
        name: "read",
        effect: ToolEffect::ReadOnly,
        hits: hits.clone(),
    }));
    reg.register(Arc::new(CountingTool {
        name: "shell",
        effect: ToolEffect::NonIdempotent,
        hits: hits.clone(),
    }));
    let names = reg.names();
    assert!(names.contains(&"read".to_string()) && names.contains(&"shell".to_string()));
    assert_eq!(Toolset::name(&reg), "builtin");
    let tools = Toolset::tools(&reg, Arc::new(StubCtx::new()))
        .await
        .unwrap_or_default();
    assert_eq!(tools.len(), 2);
}

#[tokio::test]
async fn readonly_calls_run_concurrently() {
    let hits = Arc::new(AtomicUsize::new(0));
    let tool: Arc<dyn Tool> = Arc::new(CountingTool {
        name: "r",
        effect: ToolEffect::ReadOnly,
        hits: hits.clone(),
    });
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());
    let calls = vec![
        (tool.clone(), ctx.clone(), serde_json::json!({})),
        (tool.clone(), ctx.clone(), serde_json::json!({})),
        (tool.clone(), ctx.clone(), serde_json::json!({})),
    ];
    let out = tools::execute_all(
        calls,
        ConcurrencyPolicy::default(),
        std::time::Duration::from_secs(5),
    )
    .await;
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|r| r.is_ok()));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}
