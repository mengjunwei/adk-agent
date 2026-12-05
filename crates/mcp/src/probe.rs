//! 探活：列工具即健康（McpToolset 无 probe() 方法，镜像 toolset.rs:1067 仅 is_closed）。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Toolset};
use serde::{Deserialize, Serialize};
use util::AppResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpProbe {
    pub reachable: bool,
    pub tools: Vec<String>,
    pub error: Option<String>,
}

pub async fn probe(
    toolset: &Arc<dyn Toolset>,
    ctx: Arc<dyn ReadonlyContext>,
) -> AppResult<McpProbe> {
    match toolset.tools(ctx).await {
        Ok(tools) => Ok(McpProbe {
            reachable: true,
            tools: tools.iter().map(|t| t.name().to_string()).collect(),
            error: None,
        }),
        Err(e) => Ok(McpProbe {
            reachable: false,
            tools: vec![],
            error: Some(format!("{} {}", e.code, e.message)),
        }),
    }
}
