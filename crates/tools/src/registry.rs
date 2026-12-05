//! 工具注册表：聚合 `adk_core::Tool` 并以 `Toolset` 形态交给 LlmAgent。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Result, Tool, Toolset};

pub struct ToolRegistry {
    name: String,
    tools: Vec<Arc<dyn Tool>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            name: "builtin".into(),
            tools: Vec::new(),
        }
    }
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(tool);
    }
    pub fn names(&self) -> Vec<String> {
        self.tools.iter().map(|t| t.name().to_string()).collect()
    }
}

#[async_trait::async_trait]
impl Toolset for ToolRegistry {
    fn name(&self) -> &str {
        &self.name
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Ok(self.tools.clone())
    }
}
