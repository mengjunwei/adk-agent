//! 插件内 MCP 配置解析（兼容 Claude/Codex/Agent Plugins 常见形态）：
//! - 外层包 `{"mcpServers": {...}}` 或顶层平铺 `{"server-name": {...}}`；
//! - stdio：`command` + 可选 `args`/`env`；http：`url`（或 `baseUrl`）+ 可选 `headers`；
//! - `type`/`transport` 字段显式声明时校验与字段一致性，显式拒绝不兼容传输（如 sse/ws），
//!   任一配置项畸形即整包报错回滚，绝不静默跳过半装半残。

use std::collections::HashMap;

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct ParsedPluginMcp {
    pub slug: String,
    pub display_name: String,
    pub transport: i16,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub base_url: Option<String>,
    pub headers: HashMap<String, String>,
}

impl ParsedPluginMcp {
    pub fn is_stdio(&self) -> bool {
        self.transport == 1
    }

    pub fn to_input(&self, enabled: bool) -> ::mcp::admin::McpServerInput {
        ::mcp::admin::McpServerInput {
            slug: self.slug.clone(),
            display_name: self.display_name.clone(),
            transport: self.transport,
            command: self.command.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            base_url: self.base_url.clone(),
            headers: self.headers.clone(),
            enabled,
        }
    }
}

/// 与 mcp-admin upsert 同规则：`[a-z0-9_-]{1,64}` 且禁 `__`。
pub fn is_valid_mcp_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && !slug.contains("__")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// 将插件 MCP 键名归一化为内核合法 slug（小写、非法字符折叠为 `-`、消 `__`）。
pub fn normalize_mcp_slug(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let mut out = String::with_capacity(lower.len());
    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed: String = out.trim_matches('-').chars().take(64).collect();
    let final_s = trimmed.trim_end_matches('-').to_string();
    if is_valid_mcp_slug(&final_s) {
        Some(final_s)
    } else {
        None
    }
}

fn parse_string_map(
    v: Option<&Value>,
    label: &str,
    field: &str,
) -> Result<HashMap<String, String>, String> {
    let Some(v) = v else {
        return Ok(HashMap::new());
    };
    if v.is_null() {
        return Ok(HashMap::new());
    }
    let obj = v
        .as_object()
        .ok_or_else(|| format!("MCP 项「{label}」的 {field} 必须是字符串键值对象"))?;
    let mut out = HashMap::with_capacity(obj.len());
    for (k, val) in obj {
        let s = val
            .as_str()
            .ok_or_else(|| format!("MCP 项「{label}」的 {field}.{k} 值必须是字符串"))?;
        out.insert(k.clone(), s.to_string());
    }
    Ok(out)
}

fn parse_args(v: Option<&Value>, label: &str) -> Result<Vec<String>, String> {
    let Some(v) = v else {
        return Ok(Vec::new());
    };
    if v.is_null() {
        return Ok(Vec::new());
    }
    let arr = v
        .as_array()
        .ok_or_else(|| format!("MCP 项「{label}」的 args 必须是字符串数组"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("MCP 项「{label}」的 args 含非字符串元素"))?;
        out.push(s.to_string());
    }
    Ok(out)
}

pub fn parse_mcp_value(value: &Value) -> Result<Vec<ParsedPluginMcp>, String> {
    let map = value
        .as_object()
        .ok_or_else(|| "MCP 配置顶层必须是 JSON object".to_string())?;
    let servers: &serde_json::Map<String, Value> = match map.get("mcpServers") {
        Some(ms) => ms
            .as_object()
            .ok_or_else(|| "MCP 配置的 mcpServers 字段必须是 JSON object".to_string())?,
        None => {
            if map.contains_key("$schema") {
                return Err("Agent Plugins MCP 配置缺少 mcpServers 字段".to_string());
            }
            map
        }
    };
    let mut keys: Vec<&String> = servers.keys().collect();
    keys.sort();
    let mut result = Vec::with_capacity(keys.len());
    for key in keys {
        let cfg = servers
            .get(key)
            .and_then(Value::as_object)
            .ok_or_else(|| format!("MCP 项「{key}」必须是 JSON object"))?;
        let slug = normalize_mcp_slug(key)
            .ok_or_else(|| format!("MCP 名称「{key}」无法归一为合法 slug（[a-z0-9_-]）"))?;
        if result.iter().any(|r: &ParsedPluginMcp| r.slug == slug) {
            return Err(format!(
                "多个 MCP 名称归一后 slug 冲突（「{key}」→「{slug}」）"
            ));
        }
        let explicit_ty = cfg
            .get("type")
            .or_else(|| cfg.get("transport"))
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_lowercase());
        let command = cfg
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let url = cfg
            .get("url")
            .or_else(|| cfg.get("baseUrl"))
            .or_else(|| cfg.get("base_url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let transport: i16 = match explicit_ty.as_deref() {
            Some("stdio") => 1,
            Some("http") | Some("streamable-http") | Some("streamable_http") => 2,
            Some(other) => {
                return Err(format!(
                    "MCP 项「{key}」声明了不兼容的传输类型「{other}」（仅支持 stdio/http）"
                ));
            }
            None => {
                if command.is_some() {
                    1
                } else if url.is_some() {
                    2
                } else {
                    return Err(format!(
                        "MCP 项「{key}」缺少 command（stdio）或 url（http）字段"
                    ));
                }
            }
        };
        if transport == 1 {
            let cmd =
                command.ok_or_else(|| format!("MCP 项「{key}」stdio 传输缺少非空 command"))?;
            if cmd.chars().count() > 512 {
                return Err(format!("MCP 项「{key}」command 超过 512 字符上限"));
            }
            result.push(ParsedPluginMcp {
                slug,
                display_name: key.clone(),
                transport,
                command: Some(cmd.to_string()),
                args: parse_args(cfg.get("args"), key)?,
                env: parse_string_map(cfg.get("env"), key, "env")?,
                base_url: None,
                headers: HashMap::new(),
            });
        } else {
            let endpoint = url.ok_or_else(|| format!("MCP 项「{key}」http 传输缺少非空 url"))?;
            if endpoint.chars().count() > 512
                || !(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
            {
                return Err(format!(
                    "MCP 项「{key}」url 非法（须 http:// 或 https:// 且 ≤512 字符）"
                ));
            }
            result.push(ParsedPluginMcp {
                slug,
                display_name: key.clone(),
                transport,
                command: None,
                args: Vec::new(),
                env: HashMap::new(),
                base_url: Some(endpoint.to_string()),
                headers: parse_string_map(cfg.get("headers"), key, "headers")?,
            });
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_wrapped_and_flat_and_rejects_bad() {
        let v: Value = serde_json::json!({
            "mcpServers": {
                "My Docs Search": { "command": "npx", "args": ["-y", "docs-mcp"], "env": { "A": "1" } },
                "remote-api": { "type": "http", "url": "https://mcp.example.com/mcp" }
            }
        });
        let list = parse_mcp_value(&v).unwrap_or_else(|e| panic!("parse: {e}"));
        assert_eq!(list.len(), 2);
        assert!(list[0].is_stdio());
        assert_eq!(list[0].slug, "my-docs-search");
        assert!(!list[1].is_stdio());

        // 平铺格式
        let flat: Value = serde_json::json!({ "local-fs": { "command": "uvx", "args": ["fs"] } });
        assert_eq!(parse_mcp_value(&flat).map(|l| l.len()).unwrap_or(0), 1);

        // 不支持 sse / 缺字段 / 非对象一律整包拒绝
        let bad_sse: Value =
            serde_json::json!({ "mcpServers": { "s": { "type": "sse", "url": "https://a" } } });
        assert!(parse_mcp_value(&bad_sse).is_err());
        let bad_nocmd: Value = serde_json::json!({ "mcpServers": { "s": { "args": ["a"] } } });
        assert!(parse_mcp_value(&bad_nocmd).is_err());
        let bad_arr: Value = serde_json::json!({ "mcpServers": { "s": [1] } });
        assert!(parse_mcp_value(&bad_arr).is_err());
    }
}
