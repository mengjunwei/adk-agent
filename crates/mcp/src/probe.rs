//! 探活：列工具即健康（McpToolset 无 probe() 方法，镜像 toolset.rs:1067 仅 is_closed）。
//!
//! tools() 链路自身无超时（rmcp `PeerRequestOptions::no_options()` 默认 None 无限等待；
//! stdio 无 HTTP 层兜底），probe 必须 timeout 包装——半僵死子进程不能把探活拖成挂起点。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{ReadonlyContext, Toolset};
use serde::{Deserialize, Serialize};
use util::AppResult;

/// 探活超时：tools/list 往返的防御性上限（健康服务毫秒级返回）。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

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
    let listed = tokio::time::timeout(PROBE_TIMEOUT, toolset.tools(ctx)).await;
    match listed {
        Ok(Ok(tools)) => Ok(McpProbe {
            reachable: true,
            tools: tools.iter().map(|t| t.name().to_string()).collect(),
            error: None,
        }),
        Ok(Err(e)) => Ok(McpProbe {
            reachable: false,
            tools: vec![],
            error: Some(format!("{} {}", e.code, e.message)),
        }),
        Err(_) => Ok(McpProbe {
            reachable: false,
            tools: vec![],
            error: Some(format!("probe 超时（>{:?}）——服务无响应", PROBE_TIMEOUT)),
        }),
    }
}
