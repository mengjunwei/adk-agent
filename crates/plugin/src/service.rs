//! 插件服务：zip / tar.gz 上传安装（安全解包 → 多格式/根 SKILL.md 发现 → 技能
//! 物化入团队 skills 表与 UUID 目录 + MCP 经 McpAdminService 真实登记 → 元数据落库）
//! / 启停联动（携带技能与归属 MCP 同步启停）/ 卸载硬删级联清理（DB + UUID 目录 +
//! 包缓存 + 插件独占存储目录 + 归属 MCP 零残留）/ 整包失败补偿回滚。
//!
//! 与旧骨架差异：旧实现只存元数据行、「原地读取」从未接进运行时（技能不进 skills 表、
//! 不进 SkillToolset；MCP 不登记进 mcp_servers 表；启停只改 status 数字；删除不清理
//! 派生资源），故「装了没用」。现全部接入真实域模型与写穿链。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use sha2::{Digest, Sha256};
use skill::archive_install::{ArchiveLimits, conflict_err, invalid_err, remove_dir_quiet};
use uuid::Uuid;

use crate::discovery::{self, PluginFormat};
use crate::mcp::{self, ParsedPluginMcp};
use crate::store;

pub struct PluginService {
    db: db_core::Database,
    /// 插件独占存储根目录：`{data}/plugins`（每个插件子目录 `{plugins_dir}/{plugin_id}`）。
    pub plugins_dir: PathBuf,
    skill_admin: Option<Arc<skill::SkillAdminService>>,
    mcp_admin: Option<Arc<::mcp::admin::McpAdminService>>,
    bus: Option<bus::EventBus>,
    limits: ArchiveLimits,
}

pub struct PluginArchiveInput {
    pub tenant_id: Uuid,
    pub team_id: Uuid,
    pub owner_user_id: Uuid,
    pub filename: Option<String>,
    pub bytes: Vec<u8>,
    pub replace: bool,
    /// 调用方已验证当前主体在目标团队持有 `mcp:manage`（外部命令型 stdio MCP 门控）
    pub allow_stdio_mcp: bool,
}

#[derive(Debug, Clone)]
pub struct InstalledMcpInfo {
    pub id: Uuid,
    pub slug: String,
    pub transport: i16,
    pub command: Option<String>,
    pub base_url: Option<String>,
}

#[derive(Debug)]
pub struct PluginInstallOutcome {
    pub id: Uuid,
    pub name: String,
    pub version: String,
    pub display_name: String,
    pub format: PluginFormat,
    pub skills: Vec<wire::dto::SkillDto>,
    pub mcps: Vec<InstalledMcpInfo>,
    pub replaced: bool,
}

struct McpPrevSnapshot {
    old_input: ::mcp::admin::McpServerInput,
    old_plugin_id: Option<Uuid>,
}

struct RollbackPlan {
    tenant_id: Uuid,
    team_id: Uuid,
    plugin_id: Uuid,
    owner_user_id: Uuid,
    created_skill_ids: Vec<Uuid>,
    prev_skill_rows: Vec<db_entities::skills::Model>,
    pkg_backup_root: PathBuf,
    created_mcp_ids: Vec<Uuid>,
    prev_mcp: HashMap<Uuid, McpPrevSnapshot>,
    prev_plugin_row: Option<db_entities::plugins::Model>,
    plugin_row_written: bool,
    plugin_dir_swapped: bool,
    old_plugin_dir_backup: PathBuf,
    had_old_plugin_dir: bool,
}

fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}

impl PluginService {
    pub fn new(db: db_core::Database, plugins_dir: PathBuf) -> Self {
        Self {
            db,
            plugins_dir,
            skill_admin: None,
            mcp_admin: None,
            bus: None,
            limits: ArchiveLimits::default(),
        }
    }

    pub fn with_skill_admin(mut self, svc: Option<Arc<skill::SkillAdminService>>) -> Self {
        self.skill_admin = svc;
        self
    }

    pub fn with_mcp_admin(mut self, svc: Option<Arc<::mcp::admin::McpAdminService>>) -> Self {
        self.mcp_admin = svc;
        self
    }

    pub fn with_bus(mut self, bus: Option<bus::EventBus>) -> Self {
        self.bus = bus;
        self
    }

    pub fn with_limits(mut self, limits: ArchiveLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn plugin_dir(&self, id: Uuid) -> PathBuf {
        self.plugins_dir.join(id.to_string())
    }

    async fn publish_toolset_invalidation(&self) {
        if let Some(bus) = &self.bus
            && let Err(e) = bus.publish_toolset_invalidation().await
        {
            tracing::warn!(error = %e, "插件变更后团队工具集失效广播失败");
        }
    }

    pub fn limits(&self) -> ArchiveLimits {
        self.limits
    }

    /// 以 usize 配置段直接设置压缩包限制（server-core 装配免引 archive-install 类型）。
    pub fn with_archive_sizes(
        mut self,
        max_archive_bytes: usize,
        max_unpacked_bytes: usize,
        max_files: usize,
    ) -> Self {
        self.limits = ArchiveLimits {
            max_archive_bytes: u64::try_from(max_archive_bytes).unwrap_or(u64::MAX),
            max_unpacked_bytes: u64::try_from(max_unpacked_bytes).unwrap_or(u64::MAX),
            max_files,
        };
        self
    }

    pub async fn install_archive(
        &self,
        input: PluginArchiveInput,
    ) -> util::AppResult<PluginInstallOutcome> {
        if (input.bytes.len() as u64) > self.limits.max_archive_bytes {
            return Err(util::AppError::Org(
                util::ErrorCode::ARCHIVE_TOO_LARGE,
                format!(
                    "插件压缩包超过大小上限 {} MiB",
                    self.limits.max_archive_bytes / (1024 * 1024)
                ),
            ));
        }
        tokio::fs::create_dir_all(&self.plugins_dir)
            .await
            .map_err(|e| util::AppError::Internal(format!("创建插件根目录失败：{e}")))?;
        // 独占暂存目录位于 plugins_dir 内（同卷 rename），随函数退出自动清理
        let stage = tempfile::Builder::new()
            .prefix(".plugin-stage-")
            .tempdir_in(&self.plugins_dir)
            .map_err(|e| util::AppError::Internal(format!("创建插件暂存目录失败：{e}")))?;
        let extract_dir = stage.path().join("extract");
        let ex = extract_dir.clone();
        let bytes = input.bytes.clone();
        let filename = input.filename.clone();
        let limits = self.limits;
        tokio::task::spawn_blocking(move || {
            skill::archive_install::extract_archive(&bytes, filename.as_deref(), &ex, &limits)
        })
        .await
        .map_err(|e| util::AppError::Internal(format!("插件解压任务失败：{e}")))??;

        let plugin_root = discovery::resolve_plugin_root(&extract_dir);
        // ===== 发现 manifest 或纯技能包 =====
        let manifest: discovery::PluginManifest = if let Some((mpath, fmt)) =
            discovery::find_plugin_manifest(&plugin_root)
        {
            let mpath_clone = mpath.clone();
            let contents = tokio::fs::read_to_string(&mpath)
                .await
                .map_err(|e| invalid_err(format!("读取插件 manifest 失败：{e}")))?;
            discovery::parse_manifest(&plugin_root, &mpath_clone, &contents, fmt)
                .map_err(invalid_err)?
        } else {
            // 无 manifest：根级 SKILL.md 单技能包（cortex 9b7c653）或 skills/ 目录纯技能包
            let skill_admin = self.skill_admin.as_ref();
            let root_md = plugin_root.join("SKILL.md");
            if root_md.is_file() {
                let Some(sa) = skill_admin else {
                    return Err(invalid_err(
                        "本节点未开启 skill 域，无法安装根级 SKILL.md 插件包",
                    ));
                };
                let (slug, _) = sa.validate_skill_dir(&plugin_root).await?;
                discovery::skill_package_manifest(&plugin_root, &slug)
            } else {
                let fallback_name = plugin_root
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "skill-plugin".into());
                let m = discovery::skill_package_manifest(&plugin_root, &fallback_name);
                let probe = self.skill_dirs_or_empty(&plugin_root, &m);
                if probe.is_empty() {
                    return Err(invalid_err(
                        "未识别到插件清单（plugin.json 或 .claude-plugin/plugin.json 等）或技能（SKILL.md）",
                    ));
                }
                // 名称取首个技能 slug（保证 [a-z0-9-] 干净且团队内可预期冲突语义）
                if let Some(sa) = skill_admin {
                    let (slug, _) = sa.validate_skill_dir(&probe[0]).await?;
                    discovery::skill_package_manifest(&plugin_root, &slug)
                } else {
                    m
                }
            }
        };

        // 纯技能包补充 description/version（来自首个技能 frontmatter）
        let mut version = manifest.version.clone().unwrap_or_default();
        let mut description = manifest.description.clone().unwrap_or_default();
        if manifest.format == PluginFormat::SkillPackage {
            let root_md = plugin_root.join("SKILL.md");
            if root_md.is_file()
                && let Ok(raw) = tokio::fs::read_to_string(&root_md).await
                && let Ok(parsed) = adk_skill::parse_skill_markdown(Path::new("SKILL.md"), &raw)
            {
                if version.is_empty() {
                    version = parsed.version.unwrap_or_default();
                }
                if description.is_empty() {
                    description = parsed.description;
                }
            }
        }
        if version.chars().count() > 64 {
            version = version.chars().take(64).collect();
        }
        let display_name = manifest.name.clone();

        // ===== 既有插件冲突与替换目标解析（plugins 表 UNIQUE(team_id, name)） =====
        let prev_plugin_row =
            store::find_by_team_name(&self.db, input.team_id, &manifest.name).await?;
        if prev_plugin_row.is_some() && !input.replace {
            return Err(conflict_err(format!(
                "插件「{}」在本团队已安装（同名冲突），如需覆盖请勾选覆盖安装（replace=true）",
                manifest.name
            )));
        }
        let plugin_id = prev_plugin_row
            .as_ref()
            .map(|p| p.id)
            .unwrap_or_else(Uuid::now_v7);
        let plugin_enabled = prev_plugin_row
            .as_ref()
            .map(|p| p.status == 1)
            .unwrap_or(true);
        let plugin_dir_target = self.plugin_dir(plugin_id);

        // ===== 技能发现与整包预检（任一不合规在写任何东西前整包拒绝） =====
        let skill_dirs = discovery::collect_skill_dirs(&plugin_root, &manifest);
        if !skill_dirs.is_empty() && self.skill_admin.is_none() {
            return Err(invalid_err(
                "本节点 skill 域未装配/未开启，无法安装含技能的插件（已整包拒绝）",
            ));
        }
        let mut seen_slugs: HashSet<String> = HashSet::new();
        let mut planned_skills: Vec<(PathBuf, String)> = Vec::with_capacity(skill_dirs.len());
        let mut prev_skill_rows: Vec<db_entities::skills::Model> = Vec::new();
        for dir in &skill_dirs {
            let sa = self
                .skill_admin
                .as_ref()
                .ok_or_else(|| invalid_err("skill 管理服务未装配"))?;
            let (slug, _) = sa.validate_skill_dir(dir).await?;
            if !seen_slugs.insert(slug.clone()) {
                return Err(invalid_err(format!(
                    "插件内存在多个同名技能 slug「{slug}」，无法在同一团队共存"
                )));
            }
            let existing = db_entities::skills::Entity::find()
                .filter(db_entities::skills::Column::TenantId.eq(input.tenant_id))
                .filter(db_entities::skills::Column::TeamId.eq(input.team_id))
                .filter(db_entities::skills::Column::Slug.eq(&slug))
                .one(self.db.conn())
                .await
                .map_err(db_err)?;
            if let Some(row) = existing {
                if row.builtin {
                    return Err(conflict_err(format!(
                        "插件内技能「{slug}」与本团队内置技能同名，拒绝覆盖"
                    )));
                }
                // F-5 归属保护（与 MCP 非本插件不覆盖完全对齐）：凡 plugin_id 为 NULL
                //（非插件独立技能）或不等于当前 plugin_id（属于另一插件）一律拒绝，不改写归属、不覆盖目录
                if row.plugin_id != Some(plugin_id) {
                    let who = match row.plugin_id {
                        None => "非插件用户独立技能".to_string(),
                        Some(other_pid) => format!("另一插件（plugin_id={other_pid}）"),
                    };
                    return Err(conflict_err(format!(
                        "技能名「{slug}」已被非本插件资源占用（现有归属：{who}），不可覆盖（即使 replace=true 也不改其归属）"
                    )));
                }
                if !input.replace {
                    return Err(conflict_err(format!(
                        "插件内技能 slug「{slug}」在本团队已存在（本插件同名技能需 replace=true 覆盖）"
                    )));
                }
                prev_skill_rows.push(row);
            }
            planned_skills.push((dir.clone(), slug));
        }

        // ===== MCP 解析与整包预检（格式错误/不支持传输/缺权限/非本插件冲突一律整包拒绝） =====
        let mcp_specs: Vec<ParsedPluginMcp> = if let Some(p) = &manifest.mcp_config_path {
            let raw = tokio::fs::read_to_string(p)
                .await
                .map_err(|e| invalid_err(format!("读取插件 MCP 配置失败：{e}")))?;
            let val: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|e| invalid_err(format!("插件 MCP 配置 JSON 解析失败：{e}")))?;
            mcp::parse_mcp_value(&val).map_err(invalid_err)?
        } else if let Some(inline) = &manifest.inline_mcp {
            mcp::parse_mcp_value(inline).map_err(invalid_err)?
        } else {
            Vec::new()
        };
        let mut prev_mcp: HashMap<Uuid, McpPrevSnapshot> = HashMap::new();
        if !mcp_specs.is_empty() {
            let Some(mcp_svc) = &self.mcp_admin else {
                return Err(invalid_err(
                    "本节点未装配 MCP 管理域，无法登记插件 MCP（已整包拒绝）",
                ));
            };
            let stdio_specs: Vec<&ParsedPluginMcp> =
                mcp_specs.iter().filter(|s| s.is_stdio()).collect();
            if !stdio_specs.is_empty() && !input.allow_stdio_mcp {
                let names: Vec<&str> = stdio_specs.iter().map(|s| s.slug.as_str()).collect();
                return Err(util::AppError::Org(
                    3001,
                    format!(
                        "插件包含外部命令型（stdio）MCP：{}，出于安全需要当前团队的 mcp:manage 权限方可登记；本次未安装任何内容",
                        names.join("、")
                    ),
                ));
            }
            for spec in &mcp_specs {
                let existing = db_entities::mcp_servers::Entity::find()
                    .filter(db_entities::mcp_servers::Column::TeamId.eq(input.team_id))
                    .filter(db_entities::mcp_servers::Column::Slug.eq(&spec.slug))
                    .one(self.db.conn())
                    .await
                    .map_err(db_err)?;
                if let Some(row) = existing {
                    if row.plugin_id != Some(plugin_id) {
                        return Err(conflict_err(format!(
                            "插件 MCP slug「{}」与团队内已有 MCP 配置冲突（非本插件登记项不覆盖），已整包取消安装",
                            spec.slug
                        )));
                    }
                    // 同插件覆盖更新：快照旧解密配置供回滚恢复
                    let old = mcp_svc
                        .get_config_by_id_for_guard(input.tenant_id, row.id)
                        .await
                        .map_err(|e| {
                            invalid_err(format!(
                                "读取既有插件 MCP 配置失败：{}",
                                util::ErrorEnvelope::from(e).message
                            ))
                        })?;
                    prev_mcp.insert(
                        row.id,
                        McpPrevSnapshot {
                            old_input: ::mcp::admin::McpServerInput {
                                slug: old.slug,
                                display_name: spec.display_name.clone(),
                                transport: old.transport,
                                command: old.command,
                                args: old.args,
                                env: old.env,
                                base_url: old.base_url,
                                headers: old.headers,
                                enabled: old.enabled,
                            },
                            old_plugin_id: row.plugin_id,
                        },
                    );
                }
            }
        }

        // F-4：计算本插件旧有但新包已移除的技能行（只限 plugin_id == 本插件的行，绝不碰非本插件）
        let old_plugin_skills = db_entities::skills::Entity::find()
            .filter(db_entities::skills::Column::PluginId.eq(plugin_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        let planned_slug_set: HashSet<&str> =
            planned_skills.iter().map(|(_, s)| s.as_str()).collect();
        let removed_rows: Vec<db_entities::skills::Model> = old_plugin_skills
            .iter()
            .filter(|r| !planned_slug_set.contains(r.slug.as_str()))
            .cloned()
            .collect();
        let mut rollback_skill_rows = prev_skill_rows.clone();
        for r in &removed_rows {
            if !rollback_skill_rows.iter().any(|x| x.id == r.id) {
                rollback_skill_rows.push(r.clone());
            }
        }

        // ===== 备份既有目录供补偿回滚（含被覆盖行与被移除行，位于暂存目录内自动清理） =====
        let pkg_backup_root = stage.path().join("rollback-pkg");
        for prev in &rollback_skill_rows {
            let sa = self
                .skill_admin
                .as_ref()
                .ok_or_else(|| invalid_err("skill 管理服务未装配"))?;
            let src_pkg = sa.package_dir(prev.team_id, prev.id);
            if src_pkg.is_dir() {
                let dst = pkg_backup_root.join(prev.id.to_string());
                let dst_c = dst.clone();
                tokio::task::spawn_blocking(move || {
                    skill::archive_install::copy_dir_all(&src_pkg, &dst_c)
                })
                .await
                .map_err(|e| util::AppError::Internal(format!("包备份任务失败：{e}")))??;
            }
        }
        let old_plugin_dir_backup = stage.path().join("old-plugin-dir");
        let had_old_plugin_dir = plugin_dir_target.is_dir();
        if had_old_plugin_dir {
            let dst = old_plugin_dir_backup.clone();
            let src = plugin_dir_target.clone();
            tokio::task::spawn_blocking(move || skill::archive_install::copy_dir_all(&src, &dst))
                .await
                .map_err(|e| util::AppError::Internal(format!("旧插件目录备份失败：{e}")))??;
        }

        // 预暂存插件独占存储目录副本（commit 前不动线上 `{plugins_dir}/{id}`）
        let plugin_root_c = plugin_root.clone();
        let plugin_dir_c = plugin_dir_target.clone();
        let plugin_stage_st = tokio::task::spawn_blocking(move || {
            skill::archive_install::stage_dir(&plugin_root_c, &plugin_dir_c)
        })
        .await
        .map_err(|e| util::AppError::Internal(format!("插件目录暂存失败：{e}")))??;

        let mut plan = RollbackPlan {
            tenant_id: input.tenant_id,
            team_id: input.team_id,
            plugin_id,
            owner_user_id: input.owner_user_id,
            created_skill_ids: Vec::new(),
            prev_skill_rows: rollback_skill_rows.clone(),
            pkg_backup_root: pkg_backup_root.clone(),
            created_mcp_ids: Vec::new(),
            prev_mcp,
            prev_plugin_row: prev_plugin_row.clone(),
            plugin_row_written: false,
            plugin_dir_swapped: false,
            old_plugin_dir_backup: old_plugin_dir_backup.clone(),
            had_old_plugin_dir,
        };

        // ===== 执行落地（失败即整包补偿回滚） =====
        let mut installed_skills: Vec<wire::dto::SkillDto> =
            Vec::with_capacity(planned_skills.len());
        for (dir, _slug) in &planned_skills {
            let sa = self
                .skill_admin
                .as_ref()
                .ok_or_else(|| invalid_err("skill 管理服务未装配"))?;
            let r = sa
                .install_from_dir(skill::SkillDirInstall {
                    tenant_id: input.tenant_id,
                    team_id: input.team_id,
                    owner_user_id: input.owner_user_id,
                    skill_dir: dir,
                    display_name: None,
                    // 冲突策略已在上方预检按 input.replace 严格把关，此处用 true 保证批量落库幂等一致
                    replace: true,
                    plugin_id: Some(plugin_id),
                    enabled: plugin_enabled,
                    publish: false,
                })
                .await;
            match r {
                Ok(dto) => {
                    let uid = Uuid::parse_str(&dto.id).unwrap_or(Uuid::nil());
                    if !prev_skill_rows.iter().any(|p| p.id == uid) {
                        plan.created_skill_ids.push(uid);
                    }
                    installed_skills.push(dto);
                }
                Err(e) => {
                    self.rollback(&plan).await;
                    return Err(e);
                }
            }
        }

        // F-4 执行清理新包已移除的旧归属技能：精确按行删 DB 行 + UUID 目录 + _packages 缓存；
        // 已纳入 plan.prev_skill_rows 与备份，后续任一步失败 rollback 会把它们完整恢复。
        for r in &removed_rows {
            let del_res = db_entities::skills::Entity::delete_by_id(r.id)
                .exec(self.db.conn())
                .await;
            match del_res {
                Ok(_) => {
                    if let Some(sa) = &self.skill_admin {
                        sa.remove_skill_cache(r.team_id, r.id).await;
                    }
                }
                Err(e) => {
                    self.rollback(&plan).await;
                    return Err(db_err(e));
                }
            }
        }

        let mut installed_mcps: Vec<InstalledMcpInfo> = Vec::with_capacity(mcp_specs.len());
        if let Some(mcp_svc) = &self.mcp_admin {
            for spec in &mcp_specs {
                let upserted = mcp_svc
                    .upsert(
                        input.tenant_id,
                        input.team_id,
                        input.owner_user_id,
                        spec.to_input(plugin_enabled),
                    )
                    .await;
                let mid = match upserted {
                    Ok(id) => id,
                    Err(e) => {
                        self.rollback(&plan).await;
                        return Err(e);
                    }
                };
                // 标记来源 plugin_id（归属本插件，随插件启停/卸载联动）
                let upd = db_entities::mcp_servers::ActiveModel {
                    id: Set(mid),
                    plugin_id: Set(Some(plugin_id)),
                    display_name: Set(spec.display_name.clone()),
                    ..Default::default()
                }
                .update(self.db.conn())
                .await;
                let is_new_mcp = !plan.prev_mcp.contains_key(&mid);
                if let Err(e) = upd {
                    if is_new_mcp {
                        plan.created_mcp_ids.push(mid);
                    }
                    self.rollback(&plan).await;
                    return Err(db_err(e));
                }
                if is_new_mcp {
                    plan.created_mcp_ids.push(mid);
                }
                installed_mcps.push(InstalledMcpInfo {
                    id: mid,
                    slug: spec.slug.clone(),
                    transport: spec.transport,
                    command: spec.command.clone(),
                    base_url: spec.base_url.clone(),
                });
            }
        }

        // ===== 插件元数据行落库 + 独占目录原子换入 =====
        let digest_input = match &manifest.manifest_path {
            Some(mp) => tokio::fs::read(mp)
                .await
                .unwrap_or_else(|_| input.bytes.clone()),
            None => input.bytes.clone(),
        };
        let digest_hex = format!("{:x}", Sha256::digest(&digest_input));
        let now = chrono::Utc::now();
        let installed_at = prev_plugin_row
            .as_ref()
            .map(|p| p.installed_at)
            .unwrap_or(now);
        let owner_for_row = prev_plugin_row
            .as_ref()
            .map(|p| p.owner_user_id)
            .unwrap_or(input.owner_user_id);
        let manifest_json = serde_json::json!({
            "manifest_path": manifest.manifest_path.as_ref().map(|p| p.to_string_lossy().to_string()),
            "archive_format": "archive",
            "source_file": input.filename,
            "skills_count": installed_skills.len(),
            "mcp_count": installed_mcps.len(),
            "storage_dir": plugin_dir_target.to_string_lossy(),
        });
        let am = store::ActiveModel {
            id: Set(plugin_id),
            team_id: Set(input.team_id),
            name: Set(manifest.name.clone()),
            version: Set(version.clone()),
            display_name: Set(display_name.clone()),
            description: Set(description.clone()),
            source_format: Set(manifest.format.db_value().to_string()),
            status: Set(if plugin_enabled { 1 } else { 0 }),
            owner_user_id: Set(owner_for_row),
            has_mcp: Set(!installed_mcps.is_empty()),
            manifest_digest: Set(digest_hex),
            manifest_json: Set(manifest_json),
            installed_at: Set(installed_at),
            updated_at: Set(now),
        };
        let db_res: Result<store::Model, sea_orm::DbErr> = if prev_plugin_row.is_some() {
            am.update(self.db.conn()).await
        } else {
            am.insert(self.db.conn()).await
        };
        if let Err(e) = db_res {
            self.rollback(&plan).await;
            return Err(db_err(e));
        }
        plan.plugin_row_written = true;
        if let Err(e) = plugin_stage_st.commit() {
            self.rollback(&plan).await;
            return Err(e);
        }
        plan.plugin_dir_swapped = true;

        self.publish_toolset_invalidation().await;
        Ok(PluginInstallOutcome {
            id: plugin_id,
            name: manifest.name,
            version,
            display_name,
            format: manifest.format,
            skills: installed_skills,
            mcps: installed_mcps,
            replaced: prev_plugin_row.is_some(),
        })
    }

    fn skill_dirs_or_empty(
        &self,
        plugin_root: &Path,
        m: &discovery::PluginManifest,
    ) -> Vec<PathBuf> {
        discovery::collect_skill_dirs(plugin_root, m)
    }

    /// 整包失败补偿回滚：把已创建的技能/插件行与 MCP、被覆盖的旧技能/MCP 全部恢复，
    /// 磁盘目录回到安装前状态，并广播工具集失效防半态缓存。
    async fn rollback(&self, plan: &RollbackPlan) {
        tracing::warn!(plugin_id = %plan.plugin_id, "插件安装中途失败，执行整包补偿回滚");
        let conn = self.db.conn();
        // 1. 清理本次新建技能行与目录（按精确 skill UUID）
        if let Some(sa) = &self.skill_admin {
            for id in &plan.created_skill_ids {
                if let Ok(Some(row)) = db_entities::skills::Entity::find_by_id(*id).one(conn).await
                {
                    sa.remove_skill_cache(row.team_id, row.id).await;
                    if let Err(e) = db_entities::skills::Entity::delete_by_id(row.id)
                        .exec(conn)
                        .await
                    {
                        tracing::error!(skill_id = %id, error = %e, "回滚删除新建技能行失败");
                    }
                }
            }
            // 2. 恢复被覆盖/被移除前的技能行（存在则全字段 Set 覆盖，不存在则插回原行）+ 包缓存 + 物化目录
            for prev in &plan.prev_skill_rows {
                let am = skill_model_full_active(prev);
                let exists = db_entities::skills::Entity::find_by_id(prev.id)
                    .one(conn)
                    .await
                    .ok()
                    .flatten()
                    .is_some();
                let db_r = if exists {
                    am.update(conn).await.map(|_| ())
                } else {
                    am.insert(conn).await.map(|_| ())
                };
                if let Err(e) = db_r {
                    tracing::error!(skill_id = %prev.id, error = %e, "回滚恢复技能 DB 行失败");
                }
                let pkg_dir = sa.package_dir(prev.team_id, prev.id);
                remove_dir_quiet(&pkg_dir);
                let bak = plan.pkg_backup_root.join(prev.id.to_string());
                if bak.is_dir()
                    && let Err(e) =
                        skill::archive_install::stage_dir(&bak, &pkg_dir).and_then(|s| s.commit())
                {
                    tracing::error!(skill_id = %prev.id, error = %e, "回滚恢复包缓存目录失败");
                }
                if let Err(e) = sa
                    .restore_from_package_dir(prev.team_id, prev.id, prev.enabled, &prev.content)
                    .await
                {
                    tracing::error!(skill_id = %prev.id, error = %e, "回滚恢复物化目录失败");
                }
            }
        }
        // 3. 清理新建 MCP 行 + 恢复旧 MCP 配置
        for mid in &plan.created_mcp_ids {
            let _ = db_entities::mcp_servers::Entity::delete_by_id(*mid)
                .exec(conn)
                .await;
        }
        if let Some(mcp_svc) = &self.mcp_admin {
            for snap in plan.prev_mcp.values() {
                if let Ok(mid) = mcp_svc
                    .upsert(
                        plan.tenant_id,
                        plan.team_id,
                        plan.owner_user_id,
                        snap.old_input.clone(),
                    )
                    .await
                {
                    let _ = db_entities::mcp_servers::ActiveModel {
                        id: Set(mid),
                        plugin_id: Set(snap.old_plugin_id),
                        ..Default::default()
                    }
                    .update(conn)
                    .await;
                }
            }
        }
        // 4. 插件 DB 行与独占存储目录
        if plan.plugin_row_written {
            if let Some(prev) = &plan.prev_plugin_row {
                let am = plugin_model_full_active(prev);
                if let Err(e) = am.update(conn).await {
                    tracing::error!(plugin_id = %prev.id, error = %e, "回滚恢复插件 DB 行失败");
                }
            } else {
                let _ = store::Entity::delete_by_id(plan.plugin_id).exec(conn).await;
            }
        }
        let plugin_dest = self.plugin_dir(plan.plugin_id);
        if plan.plugin_dir_swapped {
            remove_dir_quiet(&plugin_dest);
            if plan.had_old_plugin_dir && plan.old_plugin_dir_backup.is_dir() {
                let _ =
                    skill::archive_install::stage_dir(&plan.old_plugin_dir_backup, &plugin_dest)
                        .and_then(|s| s.commit());
            }
        }
        self.publish_toolset_invalidation().await;
    }

    /// 插件启停联动：插件 status 更新 + 归属技能（skills.plugin_id）与归属 MCP
    ///（mcp_servers.plugin_id）同步启停并广播工具集缓存失效。
    pub async fn set_enabled(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> util::AppResult<()> {
        let row = store::find_by_id_for_team(&self.db, team_id, id)
            .await?
            .ok_or(util::AppError::NotFound)?;
        let target_status: i16 = if enabled { 1 } else { 0 };
        // F-7：去掉只看 status 的早退——上次若中途失败导致 status 已是目标但子技能/MCP 未同步，
        // 重试同目标必须继续按实际状态补齐所有子资源；子项尽力全部跑完再汇总首个错误返回，
        // 最后统一广播失效保证工具集缓存不滞留半态。
        let mut first_err: Option<util::AppError> = None;
        if row.status != target_status {
            let mut am: store::ActiveModel = row.clone().into_active_model();
            am.status = Set(target_status);
            am.updated_at = Set(chrono::Utc::now());
            if let Err(e) = am.update(self.db.conn()).await {
                return Err(db_err(e));
            }
        }
        if let Some(sa) = &self.skill_admin {
            match sa.list_by_plugin(id).await {
                Ok(rows) => {
                    for r in rows {
                        if r.tenant_id == tenant_id
                            && let Err(e) = sa.set_enabled(tenant_id, r.id, enabled).await
                            && first_err.is_none()
                        {
                            first_err = Some(e);
                        }
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(mcp_svc) = &self.mcp_admin {
            let mcps_res = db_entities::mcp_servers::Entity::find()
                .filter(db_entities::mcp_servers::Column::PluginId.eq(id))
                .all(self.db.conn())
                .await;
            match mcps_res {
                Ok(mcps) => {
                    for m in mcps {
                        if m.tenant_id == tenant_id
                            && m.enabled != enabled
                            && let Err(e) = mcp_svc.set_enabled(tenant_id, m.id, enabled).await
                            && first_err.is_none()
                        {
                            first_err = Some(e);
                        }
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(db_err(e));
                    }
                }
            }
        }
        self.publish_toolset_invalidation().await;
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }

    /// 插件卸载（硬删级联，平台硬删裁定不留孤儿）：
    /// 按 `plugin_id` 精确删归属技能 DB 行 + UUID 物化目录 + 包缓存目录，
    /// 删归属 MCP 行，删插件行，删插件独占存储目录 `{plugins_dir}/{id}`。
    pub async fn uninstall(&self, team_id: Uuid, id: Uuid) -> util::AppResult<()> {
        let row = store::find_by_id_for_team(&self.db, team_id, id)
            .await?
            .ok_or(util::AppError::NotFound)?;
        // 派生技能清理（先删 DB 行再按精确 UUID 清目录；失败留痕可经对账收敛）
        let skill_rows = db_entities::skills::Entity::find()
            .filter(db_entities::skills::Column::PluginId.eq(id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        db_entities::skills::Entity::delete_many()
            .filter(db_entities::skills::Column::PluginId.eq(id))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        if let Some(sa) = &self.skill_admin {
            for r in &skill_rows {
                sa.remove_skill_cache(r.team_id, r.id).await;
            }
        }
        // 派生 MCP 清理（按归属 plugin_id 精确删行，不碰手工 MCP）
        db_entities::mcp_servers::Entity::delete_many()
            .filter(db_entities::mcp_servers::Column::PluginId.eq(id))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        store::Entity::delete_by_id(row.id)
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        let dir = self.plugin_dir(row.id);
        tokio::task::spawn_blocking(move || remove_dir_quiet(&dir))
            .await
            .map_err(|e| util::AppError::Internal(format!("清理插件目录任务失败：{e}")))?;
        self.publish_toolset_invalidation().await;
        Ok(())
    }
}

/// 技能 Model → 全字段 `Set` ActiveModel（避免 IntoActiveModel 全 Unchanged 不更新列）。
fn skill_model_full_active(m: &db_entities::skills::Model) -> db_entities::skills::ActiveModel {
    db_entities::skills::ActiveModel {
        id: Set(m.id),
        tenant_id: Set(m.tenant_id),
        slug: Set(m.slug.clone()),
        display_name: Set(m.display_name.clone()),
        version: Set(m.version.clone()),
        description: Set(m.description.clone()),
        tags: Set(m.tags.clone()),
        allowed_tools: Set(m.allowed_tools.clone()),
        refs: Set(m.refs.clone()),
        trigger_only: Set(m.trigger_only),
        content: Set(m.content.clone()),
        builtin: Set(m.builtin),
        enabled: Set(m.enabled),
        plugin_id: Set(m.plugin_id),
        team_id: Set(m.team_id),
        visibility: Set(m.visibility),
        owner_user_id: Set(m.owner_user_id),
        created_at: Set(m.created_at),
        updated_at: Set(chrono::Utc::now()),
    }
}

/// 插件 Model → 全字段 `Set` ActiveModel（回滚恢复用）。
fn plugin_model_full_active(m: &store::Model) -> store::ActiveModel {
    store::ActiveModel {
        id: Set(m.id),
        team_id: Set(m.team_id),
        name: Set(m.name.clone()),
        version: Set(m.version.clone()),
        display_name: Set(m.display_name.clone()),
        description: Set(m.description.clone()),
        source_format: Set(m.source_format.clone()),
        status: Set(m.status),
        owner_user_id: Set(m.owner_user_id),
        has_mcp: Set(m.has_mcp),
        manifest_digest: Set(m.manifest_digest.clone()),
        manifest_json: Set(m.manifest_json.clone()),
        installed_at: Set(m.installed_at),
        updated_at: Set(chrono::Utc::now()),
    }
}
