//! tenant SkillIndex 装载 + SkillToolset 组装（渐进披露工具集挂载入口）。
//!
//! ============ 索引装载调用形态（discovery 语义定案） ============
//!
//! 框架发现规则（锁定源码 discovery.rs）：根目录直放的 `.md` **不会**被发现，
//! 只扫 `{root}/.skills/` 与 `{root}/.claude/skills/` 两个约定目录 + extras
//! （`extra_dirs: &[PathBuf]`——额外目录路径列表，绝对路径原样进扫描）。
//! 平台物化布局 `{materialize_root}/{tenant_id}/{slug}.md` 直放 tenant 目录，
//! 因此调用形态为 **root 与 extras 同传 tenant 目录**：
//! `load_skill_index_with_extras(tenant_dir, &[tenant_dir])`——约定目录在
//! tenant 目录下不存在静默跳过、约定文件（AGENTS.md 等全树扫）对纯
//! `{slug}.md` 目录零命中，extras 使全部物化文件入索引。物化布局零改动
//!（布局单一入口 admin.rs `tenant_dir`/`materialized_path` 保持权威）。
//!
//! 解析失败行框架 warn 跳过（index.rs `warn_unparsed_skill`：仅带
//! frontmatter 的坏文件告警）——索引装载不因单个坏文件失败；管理侧 create/
//! update 已全量校验，此处容错只防物化后磁盘侧损坏。
//!
//! ============ Permissive 裁定 ============
//!
//! `validation_mode: Permissive`：mcp 动态工具不在 PlatformToolRegistry
//! 快照（同步 resolve vs 异步 tools(ctx) 错位，见 registry.rs 头注），Strict
//! 会把声明 mcp 工具名的 skill 整体拒绝激活。Permissive 下声明快照外工具的
//! skill 照常激活、未知工具在 resolve_business_tools 静默省略 + tracing 留痕
//! ——安装期 allowed-tools "仅警告不拒绝"的运行时对应面。升级路径：Strict +
//! 动态注册表（异步 resolve 桥）留后续批次。
//!
//! ============ 装载阻塞语义 ============
//!
//! `load_skill_index_with_extras` 为框架同步 fs 扫描，本函数以 async 出口
//! 包装（crate 全异步风格统一）；装配期一次性调用，物化规模 = skill 数，
//! 阻塞成本与启动路径 db migrate 同级，无需 spawn_blocking。
use std::path::Path;
use std::sync::Arc;

use adk_core::{ToolRegistry, Toolset};
use adk_skill::{
    ResourceAccessPolicy, SkillToolset, SkillToolsetConfig, ValidationMode,
    load_skill_index_with_extras,
};
use config::SkillSection;
use uuid::Uuid;

use crate::error::into_app_error;

/// 装载 team 物化目录并组装 SkillToolset（组织基座 Task 3.2：运行时索引按团队）。
///
/// 空 team（零 skill / 目录不存在）→ `Ok(None)`——零 skill 零工具面，
/// 不空挂三核心工具；非空 → `Some(Arc<dyn Toolset>)`（CombinedToolset
/// member 形态，与 mcp toolset 装配同构——Task 5 / TeamToolsetSource 消费）。
pub async fn build_skill_toolset(
    materialize_root: &Path,
    team_id: Uuid,
    registry: Arc<dyn ToolRegistry>,
    cfg: &SkillSection,
) -> util::AppResult<Option<Arc<dyn Toolset>>> {
    // 与 admin.rs team_dir 同构的布局消费点：{materialize_root}/{team_id}
    let team_dir = materialize_root.join(team_id.to_string());
    // root 与 extras 同传 team 目录（见模块头注发现规则定案）
    let extras = [team_dir.clone()];
    let index = load_skill_index_with_extras(&team_dir, &extras).map_err(into_app_error)?;
    if index.is_empty() {
        return Ok(None);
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
    Ok(Some(Arc::new(toolset) as Arc<dyn Toolset>))
}
