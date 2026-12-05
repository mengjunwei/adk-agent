//! transport 装配：http 走 adk-tool 的 McpHttpClientBuilder；stdio 走 rmcp child process。
use std::sync::Arc;

use adk_core::Toolset;
use adk_tool::mcp::rmcp::ServiceExt;
use adk_tool::mcp::{McpAuth as AdkMcpAuth, McpHttpClientBuilder, McpToolset, RefreshConfig};
use util::{AppError, AppResult};

use crate::config::{McpAuth, McpServerConfig, McpTransport};
use crate::naming::NamedToolset;

/// 装配一个服务端的 Toolset（含命名空间包装）。
pub async fn build_toolset(cfg: &McpServerConfig) -> AppResult<Arc<dyn Toolset>> {
    cfg.validate_slug()?;
    match &cfg.transport {
        McpTransport::Http { endpoint, auth } => {
            // 证据：adk-tool/src/mcp/http.rs:363 new / :429 with_auth / :598 connect -> McpToolset<()>
            let mut b = McpHttpClientBuilder::new(endpoint.clone());
            b = match auth {
                McpAuth::None => b,
                McpAuth::Bearer { token } => b.with_auth(AdkMcpAuth::bearer(token.clone())),
                McpAuth::ApiKey { header, value } => {
                    b.with_auth(AdkMcpAuth::api_key(header.clone(), value.clone()))
                }
            };
            let toolset: McpToolset<()> = b
                .connect()
                .await
                .map_err(|e| AppError::Upstream(format!("MCP 连接失败：{e}")))?;
            let toolset = tune(toolset, cfg);
            Ok(Arc::new(NamedToolset::new(
                cfg.slug.clone(),
                Arc::new(toolset),
            )))
        }
        McpTransport::Stdio { command, args, env } => {
            // 证据：adk-tool/src/mcp/toolset.rs:667-697 doc 示例——`().serve(transport)`，
            // `()` 即 rmcp 默认客户端 handler；mod.rs:47 `pub use rmcp;`
            let mut cmd = tokio::process::Command::new(command);
            cmd.args(args);
            for (k, v) in env {
                cmd.env(k, v);
            }
            // 纵深防御：rmcp ChildWithCleanup::Drop 与 McpToolset::close 均会杀子进程，
            // kill_on_drop 兜底 tokio Child 句柄自身被丢弃的场景
            cmd.kill_on_drop(true);
            let transport = adk_tool::mcp::rmcp::transport::TokioChildProcess::new(cmd)
                .map_err(|e| AppError::Upstream(format!("stdio 启动失败：{e}")))?;
            let client = ()
                .serve(transport) // adk_tool::mcp::rmcp::ServiceExt::serve
                .await
                .map_err(|e| AppError::Upstream(format!("stdio 握手失败：{e}")))?;
            let toolset = tune(McpToolset::new(client), cfg);
            Ok(Arc::new(NamedToolset::new(
                cfg.slug.clone(),
                Arc::new(toolset),
            )))
        }
    }
}

/// 统一 tune：重连策略 + 缓存 TTL + allowlist
/// （均为 McpToolset builder 方法：toolset.rs:970 with_refresh_config / :894 TTL / :1024 with_tools；
/// builder 无 with_refresh_config，须在 connect 后统一应用）。
fn tune(toolset: McpToolset<()>, cfg: &McpServerConfig) -> McpToolset<()> {
    let t = toolset.with_refresh_config(RefreshConfig {
        max_attempts: 3,
        retry_delay_ms: 1000,
        log_reconnections: true,
    });
    let mut t = t.with_tool_list_cache_ttl(std::time::Duration::from_secs(
        cfg.tool_list_cache_secs.max(1),
    ));
    if !cfg.tool_allowlist.is_empty() {
        let refs: Vec<&str> = cfg.tool_allowlist.iter().map(|s| s.as_str()).collect();
        t = t.with_tools(&refs);
    }
    t
}
