//! 多格式插件清单发现与解析（对齐 cortex 五格式 + 本仓 root plugin.json 宽松约定 +
//! 根级 SKILL.md / skills/ 目录技能包兜底识别）：
//! 1. 根 `plugin.json`（Agent Plugins v1 / 宽松接受无 `$schema` 的根 plugin.json）
//! 2. `.codex-plugin/plugin.json`、`.claude-plugin/plugin.json`、`.cursor-plugin/plugin.json`、
//!    `.codebuddy-plugin/plugin.json`
//! 3. 无 manifest 时：根级 `SKILL.md` 视为单技能插件包（`PluginFormat::SkillPackage`）。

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
    /// 无 manifest 的纯技能包（根级 SKILL.md 或 skills/ 目录直接携带技能）
    SkillPackage,
}

impl PluginFormat {
    pub fn db_value(&self) -> &'static str {
        match self {
            Self::AgentPlugins => "agent-plugins",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::CodeBuddy => "codebuddy",
            Self::SkillPackage => "skill",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PluginManifest {
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub manifest_path: Option<PathBuf>,
    pub format: PluginFormat,
    /// 包内扫描技能的根目录（仅含解析后位于 plugin_root 内的安全相对路径）
    pub skills_dirs: Vec<PathBuf>,
    /// 外部 MCP JSON 配置文件路径（.mcp.json / mcp.json / manifest 声明路径）
    pub mcp_config_path: Option<PathBuf>,
    /// manifest 内联 `mcpServers` 对象（与 mcp_config_path 二选一）
    pub inline_mcp: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawManifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    skills: Option<serde_json::Value>,
    #[serde(default, rename = "mcpServers", alias = "mcp_servers")]
    mcp_servers: Option<serde_json::Value>,
    #[serde(default)]
    mcp: Option<serde_json::Value>,
}

/// 顶层 manifest 发现：根 `plugin.json` 优先（本仓既有宽松约定：不要求 `$schema`），
/// legacy 四路径次之。路径本身须为普通文件（非 symlink）。
pub fn find_plugin_manifest(plugin_root: &Path) -> Option<(PathBuf, PluginFormat)> {
    let agent = plugin_root.join("plugin.json");
    if agent.is_file() {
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

fn resolve_rel_dir(plugin_root: &Path, raw: &str) -> Result<Option<PathBuf>, String> {
    let rel = skill::archive_install::safe_relative_path(raw)
        .map_err(|e| format!("manifest 路径 {raw} 不安全：{e}"))?;
    let Some(rel) = rel else {
        return Ok(None);
    };
    Ok(Some(plugin_root.join(rel)))
}

/// manifest 解析：严格解析 JSON；`skills` 支持字符串或字符串数组，`mcpServers` 支持
/// 内联对象或 JSON 文件路径字符串，`mcp` 字符串亦兼容为 MCP 文件路径。
pub fn parse_manifest(
    plugin_root: &Path,
    manifest_path: &Path,
    contents: &str,
    format: PluginFormat,
) -> Result<PluginManifest, String> {
    let raw: RawManifest =
        serde_json::from_str(contents).map_err(|e| format!("manifest JSON 解析失败：{e}"))?;
    let mut name = raw.name.trim().to_string();
    if name.is_empty() {
        name = plugin_root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(|c| c.is_control()) {
        return Err(format!(
            "manifest name 为空或超 128 字符上限/含控制字符：{name}"
        ));
    }

    let mut skills_dirs: Vec<PathBuf> = Vec::new();
    if let Some(sk) = raw.skills {
        match sk {
            serde_json::Value::String(s) => {
                if let Some(p) = resolve_rel_dir(plugin_root, &s)? {
                    skills_dirs.push(p);
                }
            }
            serde_json::Value::Array(arr) => {
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| "manifest skills 数组元素必须为字符串".to_string())?;
                    if let Some(p) = resolve_rel_dir(plugin_root, s)? {
                        skills_dirs.push(p);
                    }
                }
            }
            _ => return Err("manifest skills 字段须为字符串或字符串数组".to_string()),
        }
    }
    // manifest 未声明 skills 时按常见约定目录探测
    if skills_dirs.is_empty() {
        for d in ["skills", ".claude/skills", ".codex/skills"] {
            skills_dirs.push(plugin_root.join(d));
        }
    }
    skills_dirs.retain(|p| p.is_dir());
    skills_dirs.sort();
    skills_dirs.dedup();

    let mut mcp_config_path: Option<PathBuf> = None;
    for cand in [".mcp.json", "mcp.json"] {
        let p = plugin_root.join(cand);
        if p.is_file() {
            mcp_config_path = Some(p);
            break;
        }
    }
    if let Some(m) = raw.mcp {
        if let Some(s) = m.as_str() {
            if let Some(p) = resolve_rel_dir(plugin_root, s)? {
                mcp_config_path = Some(p);
            }
        } else if m.is_object() {
            return Err("manifest mcp 字段仅支持文件路径字符串（内联请用 mcpServers）".into());
        }
    }

    let mut inline_mcp: Option<serde_json::Value> = None;
    if let Some(ms) = raw.mcp_servers {
        match ms {
            serde_json::Value::Object(_) => inline_mcp = Some(ms),
            serde_json::Value::String(s) => {
                let p = resolve_rel_dir(plugin_root, &s)?
                    .ok_or_else(|| "manifest mcpServers 路径无效".to_string())?;
                mcp_config_path = Some(p);
            }
            _ => return Err("manifest mcpServers 须为内联对象或 JSON 文件路径字符串".to_string()),
        }
    }
    if let Some(p) = &mcp_config_path
        && !p.is_file()
    {
        return Err(format!(
            "manifest 声明的 MCP 配置文件不存在：{}",
            p.display()
        ));
    }

    Ok(PluginManifest {
        name,
        version: raw
            .version
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        description: raw
            .description
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty()),
        manifest_path: Some(manifest_path.to_path_buf()),
        format,
        skills_dirs,
        mcp_config_path,
        inline_mcp,
    })
}

/// 无 manifest 的纯技能包 manifest 派生（根 SKILL.md 单技能或 skills/ 目录携带技能）。
pub fn skill_package_manifest(plugin_root: &Path, name_hint: &str) -> PluginManifest {
    let skills_dirs = ["skills", ".claude/skills", ".codex/skills"]
        .iter()
        .map(|d| plugin_root.join(d))
        .filter(|p| p.is_dir())
        .collect::<Vec<_>>();
    let mcp_config_path = [".mcp.json", "mcp.json"]
        .iter()
        .map(|d| plugin_root.join(d))
        .find(|p| p.is_file());
    PluginManifest {
        name: name_hint.to_string(),
        version: None,
        description: None,
        manifest_path: None,
        format: PluginFormat::SkillPackage,
        skills_dirs,
        mcp_config_path,
        inline_mcp: None,
    }
}

/// 解包目录顶层包裹目录展开（兼容 GitHub `-main`/`-v1.0.0` 单层或多层目录包裹）：
/// 若当前目录无插件特征标记且去掉 `__MACOSX` 后只剩一个子目录，则下钻（最多 3 层）。
pub fn resolve_plugin_root(extract_dir: &Path) -> PathBuf {
    fn has_marker(dir: &Path) -> bool {
        find_plugin_manifest(dir).is_some()
            || dir.join("SKILL.md").is_file()
            || dir.join("skills").is_dir()
            || dir.join("mcp.json").is_file()
            || dir.join(".mcp.json").is_file()
    }
    let mut cur = extract_dir.to_path_buf();
    for _ in 0..3 {
        if has_marker(&cur) {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&cur) else {
            break;
        };
        let dirs: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.file_name().map(|n| n != "__MACOSX").unwrap_or(false))
            .collect();
        let entries_count = std::fs::read_dir(&cur)
            .map(|r| r.filter_map(Result::ok).count())
            .unwrap_or(0);
        if dirs.len() == 1 && entries_count == 1 {
            cur = dirs[0].clone();
        } else {
            break;
        }
    }
    cur
}

/// 扫描插件内技能目录：根级 SKILL.md 存在时作为单技能优先（若根技能已覆盖则不再
/// 递归纳入其内嵌 skills/ 子技能，避免物化后根目录内嵌套重复技能被索引）；
/// 否则按 `skills_dirs` 每个直接子目录含 `SKILL.md` 收集。
pub fn collect_skill_dirs(plugin_root: &Path, manifest: &PluginManifest) -> Vec<PathBuf> {
    let root_skill = plugin_root.join("SKILL.md");
    let mut result: Vec<PathBuf> = Vec::new();
    if root_skill.is_file() {
        result.push(plugin_root.to_path_buf());
        // 根技能包若另有 manifest 显式声明的独立 skills 目录且与根不冲突，仍可并入
        for sd in &manifest.skills_dirs {
            if sd.starts_with(plugin_root) && sd != plugin_root {
                collect_children_skills(sd, &mut result);
            }
        }
    } else {
        for sd in &manifest.skills_dirs {
            collect_children_skills(sd, &mut result);
        }
    }
    let mut canon: Vec<PathBuf> = Vec::new();
    result.retain(|p| {
        let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        if canon.contains(&c) {
            false
        } else {
            canon.push(c);
            true
        }
    });
    result.sort();
    result
}

fn collect_children_skills(sd: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(sd) else {
        return;
    };
    let mut children: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("SKILL.md").is_file())
        .collect();
    children.sort();
    out.extend(children);
}
