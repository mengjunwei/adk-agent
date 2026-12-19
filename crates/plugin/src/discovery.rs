//! 五格式 manifest 发现（按优先级）：根 `plugin.json`（$schema: agent-plugins.org）=
//! Agent Plugins v1 → `.codex-plugin/plugin.json` → `.claude-plugin/plugin.json` →
//! `.cursor-plugin/plugin.json` → `.codebuddy-plugin/plugin.json`——统一 PluginManifest。
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const AGENT_PLUGIN_SCHEMA_PREFIX: &str = "https://agent-plugins.org/schemas/";

pub const LEGACY_PLUGIN_MANIFEST_PATHS: &[&str] = &[
    ".codex-plugin/plugin.json",
    ".claude-plugin/plugin.json",
    ".cursor-plugin/plugin.json",
    ".codebuddy-plugin/plugin.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginFormat {
    AgentPlugins,
    Codex,
    Claude,
    Cursor,
    CodeBuddy,
}

impl PluginFormat {
    pub fn db_value(&self) -> &'static str {
        match self {
            Self::AgentPlugins => "agent-plugins",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::CodeBuddy => "codebuddy",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PluginManifest {
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub manifest_path: PathBuf,
    pub format: PluginFormat,
    pub skills_dir: Option<PathBuf>,
    pub mcp_config_path: Option<PathBuf>,
}

#[derive(Deserialize)]
struct RawManifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
}

/// 顶层 manifest 发现：根 plugin.json 优先，legacy 四路径次之。
pub fn find_plugin_manifest(plugin_root: &Path) -> Option<(PathBuf, PluginFormat)> {
    let agent = plugin_root.join("plugin.json");
    if agent.is_file() {
        if let Ok(contents) = std::fs::read_to_string(&agent)
            && contents.contains(AGENT_PLUGIN_SCHEMA_PREFIX)
        {
            return Some((agent, PluginFormat::AgentPlugins));
        }
        // 有根 manifest 但非 agent-plugins schema：仍按 v1 解析（宽松）
        return Some((agent, PluginFormat::AgentPlugins));
    }
    for (path, format) in [
        (".codex-plugin/plugin.json", PluginFormat::Codex),
        (".claude-plugin/plugin.json", PluginFormat::Claude),
        (".cursor-plugin/plugin.json", PluginFormat::Cursor),
        (".codebuddy-plugin/plugin.json", PluginFormat::CodeBuddy),
    ] {
        let p = plugin_root.join(path);
        if p.is_file() {
            return Some((p, format));
        }
    }
    None
}

/// manifest 解析：JSON 反序列化（宽松——缺字段回退空串），skills/mcp 配置路径推导。
pub fn parse_manifest(
    plugin_root: &Path,
    manifest_path: &Path,
    contents: &str,
    _format: PluginFormat,
) -> Option<PluginManifest> {
    let raw: RawManifest = serde_json::from_str(contents).ok()?;
    let skills_dir = ["skills", ".claude/skills", ".codex/skills"]
        .iter()
        .map(|d| plugin_root.join(d))
        .find(|p| p.is_dir());
    let mcp_config_path = [".mcp.json", "mcp.json"]
        .iter()
        .map(|d| plugin_root.join(d))
        .find(|p| p.is_file());
    Some(PluginManifest {
        name: raw.name,
        version: Some(raw.version).filter(|v| !v.is_empty()),
        description: Some(raw.description).filter(|d| !d.is_empty()),
        manifest_path: manifest_path.to_path_buf(),
        format: _format,
        skills_dir,
        mcp_config_path,
    })
}
