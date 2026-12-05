//! MCP 服务端配置（L3 mcp 域 mcp_servers 行 → 装配输入）。
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum McpAuth {
    None,
    Bearer { token: String },
    ApiKey { header: String, value: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum McpTransport {
    Http {
        endpoint: String,
        auth: McpAuth,
    },
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// 命名空间段（`mcp__{slug}__{tool}` 的 slug，须 [a-z0-9_-]）
    pub slug: String,
    pub transport: McpTransport,
    /// 非空则只暴露列出的工具（McpToolset::with_tools）
    pub tool_allowlist: Vec<String>,
    pub tool_list_cache_secs: u64,
}

impl McpServerConfig {
    pub fn validate_slug(&self) -> util::AppResult<()> {
        // 禁止连续下划线：全名 `mcp__{slug}__{tool}` 以 `__` 为分界，slug 含 `__`
        // 会使解析归属歧义（权限表按 slug 归属即错乱）。
        let ok = !self.slug.is_empty()
            && self.slug.len() <= 64
            && !self.slug.contains("__")
            && self
                .slug
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if ok {
            Ok(())
        } else {
            Err(util::AppError::Invalid(
                "slug 必须是 [a-z0-9_-]{1,64} 且不含连续下划线".into(),
            ))
        }
    }
}
