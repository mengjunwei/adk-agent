//! team SkillIndex 白名单装载 + SkillToolset 组装（渐进披露工具集挂载入口）。
//!
//! ============ 索引白名单裁定（防暂存/备份/内嵌资源 md 污染） ============
//!
//! adk-skill 3.1.0 discovery 源码定案：`discover_skill_files_from_dirs` 对 root 的
//! `.skills`/`.claude/skills` 与所有 `extra_dirs` 用 WalkDir **全递归**收 `.md`，
//! 只排除 `references`/`agents`/`scripts` 路径分量（不排除 `assets/`，也不跳过
//! `.` 开头的目录）；`load_skill_index_with_extras` 还全树扫约定文件名
//! （AGENTS.md/CLAUDE.md 等），按 frontmatter `name` 去重。故整传 `team_dir` 会把
//! 包内 `assets/*.md`（带 frontmatter）或 `.tmp-`/`.old-` 残留目录扫进索引。
//!
//! 本模块只保留白名单集合内的主文件：
//! - `team_dir` **直接一级子目录**且目录名是规范连字符 UUID 字符串（`.` 开头/非 UUID
//!   目录天然排除，staging/backup 又全部建在 `{materialize_root}/.staging` 在 team_dir 外）；
//! - 该目录下的精确文件 `SKILL.md`（`symlink_metadata` 确认为普通文件非链接）；
//! - 若传入 `enabled_ids`（生产 `TeamToolsetSource` 传 DB 启用行 UUID 集），还要求
//!   目录 UUID 属于 DB 启用集合——确保 `list_skills` 计数与 DB 启用技能一致。
//!
//! 过滤采用 canonical 路径比对：只过滤索引条目，**绝不删磁盘资源文件**，因此
//! `load_skill` 读到的 `SkillDocument.path` 就是线上 `{team}/{uuid}/SKILL.md`，
//! `load_skill_resource` 仍以 `skill.path.parent()` 读 assets/references/scripts 资源。
//!
//! `validation_mode: Permissive` 保持既有裁定（mcp 动态工具不在装配期静态快照，
//! 声明快照外工具照常激活、未知工具省略并留痕）。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use adk_core::{ToolRegistry, Toolset};
use adk_skill::{
    ResourceAccessPolicy, SkillIndex, SkillToolset, SkillToolsetConfig, ValidationMode,
    load_skill_index_with_extras,
};
use config::SkillSection;
use uuid::Uuid;

use crate::error::into_app_error;

/// 按白名单装载团队运行时 SkillIndex（索引键 frontmatter name，仅含精确 SKILL.md 路径）。
pub fn load_whitelisted_skill_index(
    materialize_root: &Path,
    team_id: Uuid,
    enabled_ids: Option<&HashSet<Uuid>>,
) -> util::AppResult<SkillIndex> {
    let team_dir = materialize_root.join(team_id.to_string());
    let mut candidates: Vec<PathBuf> = Vec::new();
    match fs::read_dir(&team_dir) {
        Ok(rd) => {
            for entry in rd.filter_map(Result::ok) {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                // file_type 不跟随 symlink：拒绝符号链接目录，防外指
                if !ft.is_dir() || ft.is_symlink() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let Ok(uid) = Uuid::parse_str(&name) else {
                    continue;
                };
                if name != uid.to_string() {
                    continue; // 严格规范 UUID 目录名（排除大小写/无连字符等别名）
                }
                if let Some(ids) = enabled_ids
                    && !ids.contains(&uid)
                {
                    continue;
                }
                let md = entry.path().join("SKILL.md");
                if fs::symlink_metadata(&md)
                    .map(|m| m.is_file() && !m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    candidates.push(md);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SkillIndex::new(Vec::new()));
        }
        Err(e) => return Err(crate::error::io_err(e)),
    }
    if candidates.is_empty() {
        return Ok(SkillIndex::new(Vec::new()));
    }
    candidates.sort();
    let mut whitelist: HashSet<PathBuf> = HashSet::new();
    let mut extras: Vec<PathBuf> = Vec::with_capacity(candidates.len());
    for md in &candidates {
        if let Ok(canon) = fs::canonicalize(md) {
            whitelist.insert(canon);
        }
        if let Some(parent) = md.parent() {
            extras.push(parent.to_path_buf());
        }
    }
    if whitelist.is_empty() {
        return Ok(SkillIndex::new(Vec::new()));
    }
    let raw = load_skill_index_with_extras(&team_dir, &extras).map_err(into_app_error)?;
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut docs = Vec::new();
    for doc in raw.skills() {
        let in_whitelist = fs::canonicalize(&doc.path)
            .map(|cp| whitelist.contains(&cp))
            .unwrap_or(false);
        if in_whitelist && seen_names.insert(doc.name.clone()) {
            docs.push(doc.clone());
        }
    }
    Ok(SkillIndex::new(docs))
}

fn toolset_from_index(
    index: SkillIndex,
    registry: Arc<dyn ToolRegistry>,
    cfg: &SkillSection,
) -> Option<Arc<dyn Toolset>> {
    if index.is_empty() {
        return None;
    }
    let toolset = SkillToolset::new(
        Arc::new(index),
        registry,
        SkillToolsetConfig {
            resource_access: ResourceAccessPolicy::ActivatedOnly,
            validation_mode: ValidationMode::Permissive,
            max_active_skills: cfg.max_active_skills,
            max_instruction_chars: cfg.max_instruction_chars,
            max_resource_chars: cfg.max_resource_chars,
        },
    );
    Some(Arc::new(toolset) as Arc<dyn Toolset>)
}

/// 文件系统白名单装载 team 的 SkillToolset（只认 `{team_dir}/{规范UUID}/SKILL.md`；
/// 供纯文件树测试/无 DB 挂点使用；生产 `TeamToolsetSource` 用带 DB 启用集的版本）。
pub async fn build_skill_toolset(
    materialize_root: &Path,
    team_id: Uuid,
    registry: Arc<dyn ToolRegistry>,
    cfg: &SkillSection,
) -> util::AppResult<Option<Arc<dyn Toolset>>> {
    let index = load_whitelisted_skill_index(materialize_root, team_id, None)?;
    Ok(toolset_from_index(index, registry, cfg))
}

/// 按 DB 启用行 UUID 白名单装载 team 的 SkillToolset（生产 `TeamToolsetSource` 消费）：
/// canonical `SKILL.md` 路径同时满足「位于启用 UUID 目录的主 SKILL.md」才进索引。
pub async fn build_skill_toolset_with_enabled(
    materialize_root: &Path,
    team_id: Uuid,
    enabled_ids: &HashSet<Uuid>,
    registry: Arc<dyn ToolRegistry>,
    cfg: &SkillSection,
) -> util::AppResult<Option<Arc<dyn Toolset>>> {
    let index = load_whitelisted_skill_index(materialize_root, team_id, Some(enabled_ids))?;
    Ok(toolset_from_index(index, registry, cfg))
}
