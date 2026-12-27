//! SkillAdminService 管理服务（CRUD/启停/删除/list/get_content）+ 压缩包安装 +
//! reconcile 启动对账 + 目录级物化写穿。
//!
//! ============ 物化布局（owner 裁定：UUID 目录方案） ============
//!
//! - 运行时物化目录：`{materialize_root}/{team_id}/{skill_uuid}/SKILL.md` 及包内全部
//!   子目录/资源文件（references/assets/scripts 等）——`skill_uuid` 取 `skills.id`，
//!   与 slug 解耦：覆盖更新/同名替换只换该 UUID 目录内容，卸载/禁用按 DB 行 id 精确
//!   清理目录，绝不按 slug 模糊删目录。运行时 `SkillIndex` 索引键为 frontmatter
//!   `name`（校验链强制等于 `slug`，团队内 `UNIQUE(team_id, slug)` 保证唯一）。
//! - 包缓存目录：`{materialize_root}/_packages/{team_id}/{skill_uuid}/` 存完整包树
//!   供禁用后重新启用恢复全部资源（DB `content` 只存 SKILL.md 正文，不够恢复子资源）。
//!   `_packages` 非 UUID 目录名，运行时只扫 `{materialize_root}/{team_id}`，reconcile
//!   只遍历 UUID 团队目录——两处均不会把它扫进索引或误删。
//! - 原子换入：`.tmp-` 暂存副本 → rename 旧目录到 `.old-` 备份 → rename 新目录就位
//!   （失败回滚 `.old-`），Drop 兜底清理未提交暂存目录。
//!
//! ============ 写穿原子性裁定 ============
//!
//! 先完整暂存并换入文件、后动 DB 行；DB 写失败用预先备份的旧包目录/旧物化目录回滚
//! 文件面（新建行失败直接清理刚建目录），保证「DB 写失败不留污染文件」。
//! 禁用/删除方向：先动 DB 行后删目录，残留孤儿由 `reconcile` 按 DB 权威收敛。

use crate::archive_install::{
    ArchiveLimits, conflict_err, extract_archive, invalid_err, remove_dir_quiet, stage_dir_in,
    sweep_swap_root,
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::error::{into_app_error, io_err};
use crate::store;
use config::SkillSection;
use util::{AppError, AppResult};

const SKILL_MD_FILENAME: &str = "SKILL.md";
/// 包缓存根目录名（下划线前缀非 UUID，与团队 UUID 目录天然隔离）。
const PACKAGE_CACHE_DIRNAME: &str = "_packages";
/// 独立换入暂存/旧备份根（位于 materialize_root 下、任何 team_dir 之外）。
const SWAP_DIRNAME: &str = ".staging";

/// create 输入（slug/全文/启用态；builtin 不暴露——内置数据 V1 无播种面）。
#[derive(Debug, Clone)]
pub struct SkillInput {
    pub slug: String,
    pub display_name: String,
    pub content: String,
    pub enabled: bool,
}

/// update 补丁（content 变更走重解析刷新；slug 不可改——改名即删除重建）。
#[derive(Debug, Clone, Default)]
pub struct SkillPatch {
    pub content: Option<String>,
    pub enabled: Option<bool>,
    pub version: Option<String>,
    pub display_name: Option<String>,
}

/// 压缩包上传安装输入（技能上传端点直调）。
#[derive(Debug, Clone)]
pub struct SkillArchiveInstall {
    pub tenant_id: Uuid,
    pub team_id: Uuid,
    pub owner_user_id: Uuid,
    pub filename: Option<String>,
    pub bytes: Vec<u8>,
    /// 可选显示名；缺省回退 frontmatter name（slug）
    pub display_name: Option<String>,
    /// 同名冲突时是否原子覆盖同团队同 slug 的那一行（false=冲突拒绝）
    pub replace: bool,
}

/// 已解包目录安装输入（插件内技能复用同一写库+物化链，不重复解包）。
#[derive(Debug, Clone)]
pub struct SkillDirInstall<'a> {
    pub tenant_id: Uuid,
    pub team_id: Uuid,
    pub owner_user_id: Uuid,
    pub skill_dir: &'a Path,
    pub display_name: Option<String>,
    pub replace: bool,
    /// 插件来源 id（独立压缩包安装为 None）
    pub plugin_id: Option<Uuid>,
    pub enabled: bool,
    /// 是否立即广播工具集失效（插件批量安装由插件收尾统一广播一次可传 false）
    pub publish: bool,
}

/// 行 → wire DTO（无 content 全文；`plugin_id` 标注插件来源）。
pub fn to_dto(m: db_entities::skills::Model) -> wire::dto::SkillDto {
    wire::dto::SkillDto {
        id: m.id.to_string(),
        team_id: m.team_id.to_string(),
        slug: m.slug,
        display_name: m.display_name,
        version: m.version,
        description: m.description,
        tags: serde_json::from_value(m.tags).unwrap_or_default(),
        allowed_tools: serde_json::from_value(m.allowed_tools).unwrap_or_default(),
        trigger_only: m.trigger_only,
        builtin: m.builtin,
        enabled: m.enabled,
        plugin_id: m.plugin_id.map(|u| u.to_string()),
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
    }
}

pub struct SkillAdminService {
    db: db_core::Database,
    cfg: SkillSection,
    materialize_root: PathBuf,
    bus: Option<bus::EventBus>,
}

const DESCRIPTION_MAX_BYTES: usize = 1024;
const VERSION_MAX_CHARS: usize = 128;

fn archive_limits(cfg: &SkillSection) -> ArchiveLimits {
    ArchiveLimits {
        max_archive_bytes: u64::try_from(cfg.max_archive_bytes).unwrap_or(u64::MAX),
        max_unpacked_bytes: u64::try_from(cfg.max_unpacked_bytes).unwrap_or(u64::MAX),
        max_files: cfg.max_archive_files,
    }
}

/// 在解压目录定位单技能根：优先根级 SKILL.md，其次单层包裹目录内 SKILL.md
///（忽略 macOS `__MACOSX`/`.DS_Store`），最后做有限深度（≤2）兜底查找。
pub fn locate_skill_root(extract_dir: &Path) -> AppResult<PathBuf> {
    if find_skill_md_direct(extract_dir).is_some() {
        return Ok(extract_dir.to_path_buf());
    }
    let Ok(rd) = std::fs::read_dir(extract_dir) else {
        return Err(invalid_err("压缩包解压目录不可读"));
    };
    let mut visible: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            name != "__MACOSX" && name != ".DS_Store"
        })
        .collect();
    visible.sort();
    if visible.len() == 1 && visible[0].is_dir() && find_skill_md_direct(&visible[0]).is_some() {
        return Ok(visible[0].clone());
    }
    // 有限深度（≤2）浅层查找：找第一个直接含 SKILL.md 的子目录
    for entry in &visible {
        if !entry.is_dir() {
            continue;
        }
        if find_skill_md_direct(entry).is_some() {
            return Ok(entry.clone());
        }
        if let Ok(sub) = std::fs::read_dir(entry) {
            let mut subdirs: Vec<PathBuf> = sub
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort();
            for d in subdirs {
                if find_skill_md_direct(&d).is_some() {
                    return Ok(d);
                }
            }
        }
    }
    Err(invalid_err(
        "压缩包内缺少 SKILL.md（支持根目录 SKILL.md 或单层目录包裹 SKILL.md）",
    ))
}

fn find_skill_md_direct(dir: &Path) -> Option<PathBuf> {
    let exact = dir.join(SKILL_MD_FILENAME);
    if exact.is_file() {
        return Some(exact);
    }
    // 大小写宽松兼容（仅同目录内唯一 skill.md 形态）
    let entries = std::fs::read_dir(dir).ok()?;
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name();
        if name
            .to_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(SKILL_MD_FILENAME))
            && e.path().is_file()
        {
            return Some(e.path());
        }
    }
    None
}

impl SkillAdminService {
    pub fn new(
        db: db_core::Database,
        cfg: SkillSection,
        materialize_root: PathBuf,
        bus: Option<bus::EventBus>,
    ) -> Self {
        Self {
            db,
            cfg,
            materialize_root,
            bus,
        }
    }

    pub fn db(&self) -> &db_core::Database {
        &self.db
    }

    fn publish_invalidation(&self) {
        if let Some(bus) = &self.bus
            && let Err(e) = futures::executor::block_on(bus.publish_toolset_invalidation())
        {
            tracing::warn!(error = %e, "团队工具集失效广播失败（缓存滞留至下次变更）");
        }
    }

    // ===== 路径唯一入口 =====

    pub fn team_dir(&self, team_id: Uuid) -> PathBuf {
        self.materialize_root.join(team_id.to_string())
    }

    /// 运行时物化目录 `{materialize_root}/{team_id}/{skill_uuid}/`。
    pub fn materialized_dir(&self, team_id: Uuid, skill_id: Uuid) -> PathBuf {
        self.team_dir(team_id).join(skill_id.to_string())
    }

    /// 运行时物化主文件 `{materialize_root}/{team_id}/{skill_uuid}/SKILL.md`。
    pub fn materialized_path(&self, team_id: Uuid, skill_id: Uuid) -> PathBuf {
        self.materialized_dir(team_id, skill_id)
            .join(SKILL_MD_FILENAME)
    }

    /// 完整包缓存目录 `{materialize_root}/_packages/{team_id}/{skill_uuid}/`。
    pub fn package_dir(&self, team_id: Uuid, skill_id: Uuid) -> PathBuf {
        self.materialize_root
            .join(PACKAGE_CACHE_DIRNAME)
            .join(team_id.to_string())
            .join(skill_id.to_string())
    }

    /// 换入暂存/备份专用根 `{materialize_root}/.staging`（绝不落在 `{team_id}` 目录树内，
    /// 且 reconcile 启动时全量清扫其中残留的 staging-*/backup-* 项）。
    pub fn swap_root(&self) -> PathBuf {
        self.materialize_root.join(SWAP_DIRNAME)
    }

    /// 团队内 DB 启用行 UUID 集合（供运行时 SkillIndex DB 启用白名单）。
    pub async fn enabled_skill_ids(
        &self,
        team_id: Uuid,
    ) -> AppResult<std::collections::HashSet<Uuid>> {
        store::list_enabled_ids(&self.db, team_id).await
    }

    fn legacy_flat_path(&self, team_id: Uuid, slug: &str) -> PathBuf {
        self.team_dir(team_id).join(format!("{slug}.md"))
    }

    // ===== 校验链 =====

    /// 按 frontmatter 解析并取 slug（slug = parsed.name，框架名校验通过）。
    fn validate_skill_md(&self, content: &str) -> AppResult<(String, adk_skill::ParsedSkill)> {
        let parsed = adk_skill::parse_skill_markdown(Path::new(SKILL_MD_FILENAME), content)
            .map_err(into_app_error)?;
        let slug = parsed.name.clone();
        adk_skill::validate_skill_name(&slug).map_err(into_app_error)?;
        if content.len() > self.cfg.max_content_bytes {
            return Err(AppError::Invalid(format!(
                "content {} 字节超上限 {}（max_content_bytes）",
                content.len(),
                self.cfg.max_content_bytes
            )));
        }
        if parsed.description.len() > DESCRIPTION_MAX_BYTES {
            return Err(AppError::Invalid(format!(
                "description {} 字节超列宽上限 {DESCRIPTION_MAX_BYTES}",
                parsed.description.len()
            )));
        }
        if let Some(v) = &parsed.version
            && v.chars().count() > VERSION_MAX_CHARS
        {
            return Err(AppError::Invalid(format!(
                "version {} 字符超列宽上限 {VERSION_MAX_CHARS}",
                v.chars().count()
            )));
        }
        Ok((slug, parsed))
    }

    fn validate_content(&self, slug: &str, content: &str) -> AppResult<adk_skill::ParsedSkill> {
        let (parsed_slug, parsed) = self.validate_skill_md(content)?;
        if parsed_slug != slug {
            return Err(AppError::Invalid(format!(
                "frontmatter name（{parsed_slug}）与 slug（{slug}）不一致——防双名漂移"
            )));
        }
        Ok(parsed)
    }

    /// 供插件安装预检：读取目录 SKILL.md 并做完整安装校验，返回 `(slug, content)`。
    pub async fn validate_skill_dir(&self, skill_dir: &Path) -> AppResult<(String, String)> {
        let md_path = find_skill_md_direct(skill_dir).ok_or_else(|| {
            invalid_err(format!("技能目录 {} 缺少 SKILL.md", skill_dir.display()))
        })?;
        let content = tokio::fs::read_to_string(&md_path)
            .await
            .map_err(|e| invalid_err(format!("读取 SKILL.md 失败（需 UTF-8 文本）：{e}")))?;
        let (slug, _) = self.validate_skill_md(&content)?;
        Ok((slug, content))
    }

    // ===== 五件套 =====

    pub async fn create(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        input: SkillInput,
    ) -> AppResult<Uuid> {
        let parsed = self.validate_content(&input.slug, &input.content)?;
        let count = store::count_tenant(&self.db, tenant_id).await?;
        if usize::try_from(count).unwrap_or(usize::MAX) >= self.cfg.max_per_tenant {
            return Err(AppError::Invalid(format!(
                "租户 skill 数已达上限 {}（max_per_tenant）",
                self.cfg.max_per_tenant
            )));
        }
        if store::find_by_slug(&self.db, tenant_id, team_id, &input.slug)
            .await?
            .is_some()
        {
            return Err(crate::archive_install::conflict_err(format!(
                "slug {} 在本团队已存在（同名冲突）",
                input.slug
            )));
        }
        let id = util::id::new_id();
        if input.enabled {
            self.write_file(team_id, id, &input.content).await?;
        }
        let mut am = self.build_active_model(SkillModelParts {
            id,
            tenant_id,
            team_id,
            slug: input.slug.clone(),
            owner_user_id,
            display_name: input.display_name.trim().to_string(),
            content: input.content.clone(),
            enabled: input.enabled,
            plugin_id: None,
            builtin: false,
            visibility: db_entities::sessions::VISIBILITY_TEAM,
            created_at: chrono::Utc::now(),
        });
        store::apply_parsed(&mut am, &parsed);
        match store::insert(&self.db, am).await {
            Ok(m) => {
                self.publish_invalidation();
                Ok(m.id)
            }
            Err(e) => {
                if input.enabled {
                    self.remove_materialized_dir(team_id, id).await;
                }
                Err(e)
            }
        }
    }

    pub async fn update(&self, tenant_id: Uuid, id: Uuid, patch: SkillPatch) -> AppResult<()> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        if m.builtin && patch.enabled == Some(false) {
            return Err(AppError::Invalid(
                "内置 skill 禁止禁用（builtin 保护）".into(),
            ));
        }
        if let Some(v) = &patch.version
            && v.chars().count() > VERSION_MAX_CHARS
        {
            return Err(AppError::Invalid(format!(
                "version {} 字符超列宽上限 {VERSION_MAX_CHARS}",
                v.chars().count()
            )));
        }
        if let Some(dn) = patch.display_name.as_deref() {
            let dn = dn.trim();
            if dn.is_empty() {
                return Err(AppError::Invalid(
                    "display_name 必填：列表主列展示名（建议中文）".into(),
                ));
            }
            if dn.chars().count() > 256 {
                return Err(AppError::Invalid(format!(
                    "display_name {} 字符超列宽上限 256",
                    dn.chars().count()
                )));
            }
        }
        let mut parsed_opt = None;
        let new_content = match &patch.content {
            Some(c) => {
                parsed_opt = Some(self.validate_content(&m.slug, c)?);
                c.clone()
            }
            None => m.content.clone(),
        };
        let content_changed = parsed_opt.is_some();
        let final_enabled = patch.enabled.unwrap_or(m.enabled);

        // 启用行写穿：包内 SKILL.md 原地原子覆盖（保留同目录资源文件）
        if final_enabled && (content_changed || !m.enabled) {
            if !m.enabled && self.package_dir(m.team_id, m.id).is_dir() {
                self.materialize_from_package(m.team_id, m.id, &new_content)
                    .await?;
            } else {
                self.write_file(m.team_id, m.id, &new_content).await?;
            }
            if content_changed && self.package_dir(m.team_id, m.id).is_dir() {
                self.write_package_md(m.team_id, m.id, &new_content).await?;
            }
        }
        let mut am = db_entities::skills::ActiveModel {
            id: Set(m.id),
            tenant_id: Set(m.tenant_id),
            slug: Set(m.slug.clone()),
            display_name: Set(patch.display_name.clone().unwrap_or(m.display_name.clone())),
            version: Set(m.version.clone()),
            description: Set(m.description.clone()),
            tags: Set(m.tags.clone()),
            allowed_tools: Set(m.allowed_tools.clone()),
            refs: Set(m.refs.clone()),
            trigger_only: Set(m.trigger_only),
            content: Set(m.content.clone()),
            builtin: Set(m.builtin),
            enabled: Set(final_enabled),
            plugin_id: Set(m.plugin_id),
            team_id: Set(m.team_id),
            visibility: Set(m.visibility),
            owner_user_id: Set(m.owner_user_id),
            updated_at: Set(chrono::Utc::now()),
            created_at: Set(m.created_at),
        };
        if let Some(p) = &parsed_opt {
            store::apply_parsed(&mut am, p);
        }
        if let Some(v) = &patch.version {
            am.version = Set(Some(v.clone()));
        }
        if content_changed {
            am.content = Set(new_content.clone());
        }
        if let Err(e) = store::update(&self.db, am).await {
            if final_enabled && (content_changed || !m.enabled) {
                // 文件已写成功但 DB 失败：尽量恢复旧正文（不动其他资源文件）
                if !m.enabled {
                    self.remove_materialized_dir(m.team_id, m.id).await;
                } else {
                    let _ = self.write_file(m.team_id, m.id, &m.content).await;
                    if content_changed && self.package_dir(m.team_id, m.id).is_dir() {
                        let _ = self.write_package_md(m.team_id, m.id, &m.content).await;
                    }
                }
            }
            return Err(e);
        }
        if !final_enabled {
            self.remove_materialized_dir(m.team_id, m.id).await;
        }
        self.publish_invalidation();
        Ok(())
    }

    pub async fn set_enabled(&self, tenant_id: Uuid, id: Uuid, enabled: bool) -> AppResult<()> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        if m.builtin && !enabled {
            return Err(AppError::Invalid(
                "内置 skill 禁止禁用（builtin 保护）".into(),
            ));
        }
        let team_id = m.team_id;
        // F-7 自愈：仅当 DB 标志与磁盘物化状态一致才早退；若上次中途失败或磁盘缺失/残留，
        // 即使目标状态相同也继续执行补齐收敛，保证失败后重试同目标可成功收敛。
        let dir_ok = if enabled {
            self.materialized_path(team_id, id).is_file()
        } else {
            !self.materialized_dir(team_id, id).exists()
        };
        if m.enabled == enabled && dir_ok {
            return Ok(());
        }
        if enabled {
            self.materialize_from_package(team_id, id, &m.content)
                .await?;
            let was_enabled = m.enabled;
            let mut am = sea_orm::IntoActiveModel::into_active_model(m);
            am.enabled = Set(true);
            am.updated_at = Set(chrono::Utc::now());
            if let Err(e) = store::update(&self.db, am).await {
                if !was_enabled {
                    self.remove_materialized_dir(team_id, id).await;
                }
                return Err(e);
            }
        } else {
            let mut am = sea_orm::IntoActiveModel::into_active_model(m);
            am.enabled = Set(false);
            am.updated_at = Set(chrono::Utc::now());
            store::update(&self.db, am).await?;
            self.remove_materialized_dir(team_id, id).await;
        }
        self.publish_invalidation();
        Ok(())
    }

    pub async fn delete(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        if m.builtin {
            return Err(AppError::Invalid(
                "内置 skill 禁止删除（builtin 保护）".into(),
            ));
        }
        let team_id = m.team_id;
        store::delete_by_id(&self.db, tenant_id, id).await?;
        self.remove_skill_cache(team_id, id).await;
        let legacy = self.legacy_flat_path(team_id, &m.slug);
        let _ = tokio::fs::remove_file(legacy).await;
        self.publish_invalidation();
        Ok(())
    }

    pub async fn list(&self, team_id: Uuid) -> AppResult<Vec<wire::dto::SkillDto>> {
        let rows = store::list_team(&self.db, team_id).await?;
        Ok(rows.into_iter().map(to_dto).collect())
    }

    pub async fn get_content(&self, tenant_id: Uuid, id: Uuid) -> AppResult<String> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        Ok(m.content)
    }

    // ===== 压缩包安装 =====

    /// 上传压缩包安装：安全解压到独占暂存目录 → 定位 SKILL.md 根 → 校验 →
    /// 冲突治理 → 原子换入包缓存与 UUID 物化目录 → DB 落行（失败回滚文件）。
    pub async fn install_archive(
        &self,
        input: SkillArchiveInstall,
    ) -> AppResult<wire::dto::SkillDto> {
        let limits = archive_limits(&self.cfg);
        if (input.bytes.len() as u64) > limits.max_archive_bytes {
            return Err(AppError::Org(
                util::ErrorCode::ARCHIVE_TOO_LARGE,
                format!(
                    "压缩包大小超过上限 {} MiB（max_archive_bytes）",
                    limits.max_archive_bytes / (1024 * 1024)
                ),
            ));
        }
        tokio::fs::create_dir_all(&self.materialize_root)
            .await
            .map_err(io_err)?;
        let stage = tempfile::Builder::new()
            .prefix(".skill-archive-")
            .tempdir_in(&self.materialize_root)
            .map_err(io_err)?;
        let extract_dir = stage.path().join("extract");
        let bytes = input.bytes;
        let filename = input.filename;
        let ex = extract_dir.clone();
        tokio::task::spawn_blocking(move || {
            extract_archive(&bytes, filename.as_deref(), &ex, &limits)
        })
        .await
        .map_err(|e| AppError::Internal(format!("压缩包解压任务失败：{e}")))??;
        let root_dir = locate_skill_root(&extract_dir)?;
        self.install_from_dir(SkillDirInstall {
            tenant_id: input.tenant_id,
            team_id: input.team_id,
            owner_user_id: input.owner_user_id,
            skill_dir: &root_dir,
            display_name: input.display_name,
            replace: input.replace,
            plugin_id: None,
            enabled: true,
            publish: true,
        })
        .await
    }

    /// 从已解包/已定位的技能目录安装（插件内每个技能目录复用本入口）。
    /// 同一团队内 slug 唯一（DB `uq_skills_team_slug` 兜底）；replace=true 仅覆盖
    /// 同 `(tenant_id, team_id, slug)` 行并保持该行 id（UUID 目录随之原位原子替换）。
    pub async fn install_from_dir(
        &self,
        args: SkillDirInstall<'_>,
    ) -> AppResult<wire::dto::SkillDto> {
        let (slug, content) = self.validate_skill_dir(args.skill_dir).await?;
        let parsed = self.validate_content(&slug, &content)?;
        let display_name = match args.display_name.as_deref() {
            Some(dn) if !dn.trim().is_empty() => {
                let dn = dn.trim();
                if dn.chars().count() > 256 {
                    return Err(invalid_err("display_name 超过 256 字符上限"));
                }
                dn.to_string()
            }
            _ => slug.clone(),
        };
        let existing = store::find_by_slug(&self.db, args.tenant_id, args.team_id, &slug).await?;
        if let Some(m) = &existing {
            if m.builtin {
                return Err(AppError::Invalid(format!(
                    "内置 skill（{slug}）禁止被上传包覆盖"
                )));
            }
            // 归属一致性硬边界：非插件技能只能被非插件上传覆盖，插件技能只能被同 plugin_id 覆盖
            if m.plugin_id != args.plugin_id {
                let cur_desc = m
                    .plugin_id
                    .map(|u| format!("插件 {u}"))
                    .unwrap_or_else(|| "非插件独立资源".to_string());
                return Err(conflict_err(format!(
                    "技能名「{slug}」已被非本插件资源占用（现有归属：{cur_desc}），不可覆盖（即使 replace=true 也不改其归属）"
                )));
            }
            if !args.replace {
                return Err(conflict_err(format!(
                    "slug「{slug}」在本团队已存在（同名冲突），如需覆盖请勾选覆盖安装（replace=true）"
                )));
            }
        } else {
            let count = store::count_tenant(&self.db, args.tenant_id).await?;
            if usize::try_from(count).unwrap_or(usize::MAX) >= self.cfg.max_per_tenant {
                return Err(AppError::Invalid(format!(
                    "租户 skill 数已达上限 {}（max_per_tenant）",
                    self.cfg.max_per_tenant
                )));
            }
        }

        let id = existing
            .as_ref()
            .map(|m| m.id)
            .unwrap_or_else(util::id::new_id);
        let now = chrono::Utc::now();
        let (owner_user_id, visibility, created_at) = match &existing {
            Some(m) => (m.owner_user_id, m.visibility, m.created_at),
            None => (
                args.owner_user_id,
                db_entities::sessions::VISIBILITY_TEAM,
                now,
            ),
        };

        // 先把新包复制到同卷暂存目录（未触碰线上目录），同时备份旧目录供 DB 失败回滚
        let root_dir = args.skill_dir.to_path_buf();
        let pkg_target = self.package_dir(args.team_id, id);
        let mat_target = self.materialized_dir(args.team_id, id);
        let team_dir = self.team_dir(args.team_id);
        tokio::fs::create_dir_all(&team_dir).await.map_err(io_err)?;
        let swap_root = self.swap_root();
        let swap_root_c = swap_root.clone();
        let backup_stage = tempfile::Builder::new()
            .prefix(".skill-backup-")
            .tempdir_in(&self.materialize_root)
            .map_err(io_err)?;
        let old_pkg_bak = backup_stage.path().join("pkg");
        let old_mat_bak = backup_stage.path().join("mat");
        let had_pkg = pkg_target.is_dir();
        let had_mat = mat_target.is_dir();
        let enabled = args.enabled;
        let content_for_stage = content.clone();
        let old_pkg_bak_c = old_pkg_bak.clone();
        let old_mat_bak_c = old_mat_bak.clone();

        // 暂存副本与旧备份全部放入 materialize_root/.staging（team_dir 之外），
        // 团队目录内只会在 commit rename 时原子出现 {skill_uuid}/ 最终目录
        let (pkg_st, mat_st) = tokio::task::spawn_blocking(move || -> AppResult<(
            crate::archive_install::StagedDir,
            Option<crate::archive_install::StagedDir>,
        )> {
            if had_pkg {
                crate::archive_install::copy_dir_all(&pkg_target, &old_pkg_bak_c)?;
            }
            if had_mat {
                crate::archive_install::copy_dir_all(&mat_target, &old_mat_bak_c)?;
            }
            std::fs::create_dir_all(&swap_root_c).map_err(io_err)?;
            let work = tempfile::Builder::new()
                .prefix("staging-norm-")
                .tempdir_in(&swap_root_c)
                .map_err(io_err)?;
            let norm = work.path().join("skill");
            crate::archive_install::copy_dir_all(&root_dir, &norm)?;
            if let Ok(rd) = std::fs::read_dir(&norm) {
                for e in rd.filter_map(Result::ok) {
                    if e.file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(SKILL_MD_FILENAME)
                        && e.path().is_file()
                    {
                        std::fs::remove_file(e.path()).map_err(io_err)?;
                    }
                }
            }
            std::fs::write(norm.join(SKILL_MD_FILENAME), content_for_stage.as_bytes())
                .map_err(io_err)?;
            let pkg_st = stage_dir_in(&swap_root_c, &norm, &pkg_target)?;
            let mat_st = if enabled {
                Some(stage_dir_in(&swap_root_c, &norm, &mat_target)?)
            } else {
                None
            };
            drop(work);
            Ok((pkg_st, mat_st))
        })
        .await
        .map_err(|e| AppError::Internal(format!("技能包暂存任务失败：{e}")))??;

        let mut am = self.build_active_model(SkillModelParts {
            id,
            tenant_id: args.tenant_id,
            team_id: args.team_id,
            slug: slug.clone(),
            owner_user_id,
            display_name,
            content: content.clone(),
            enabled,
            plugin_id: args.plugin_id,
            builtin: false,
            visibility,
            created_at,
        });
        store::apply_parsed(&mut am, &parsed);

        // 统一事务段：目录换入与 DB 写任一步失败都进入同一补偿回滚（不留半换新包缓存半旧行）
        let exec_result: AppResult<db_entities::skills::Model> = async {
            pkg_st.commit()?;
            if let Some(ms) = mat_st {
                ms.commit()?;
            }
            if !enabled {
                self.remove_materialized_dir(args.team_id, id).await;
            }
            if existing.is_some() {
                store::update(&self.db, am).await
            } else {
                store::insert(&self.db, am).await
            }
        }
        .await;

        match exec_result {
            Ok(model) => {
                let legacy = self.legacy_flat_path(args.team_id, &slug);
                if let Err(e) = tokio::fs::remove_file(&legacy).await
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(path = %legacy.display(), error = %e, "旧平铺 .md 清理失败（reconcile 兜底）");
                }
                if args.publish {
                    self.publish_invalidation();
                }
                Ok(to_dto(model))
            }
            Err(e) => {
                self.rollback_install(InstallRollback {
                    id,
                    team_id: args.team_id,
                    old_pkg_bak: &old_pkg_bak,
                    old_mat_bak: &old_mat_bak,
                    had_pkg,
                    had_mat,
                    prev_row: &existing,
                    swap_root: &swap_root,
                })
                .await;
                Err(e)
            }
        }
    }

    /// 安装/换入失败的补偿回滚：DB 行恢复原状 + 包缓存与 UUID 物化目录恢复旧版，
    /// 所有恢复动作失败均 WARN/ERROR 留痕（启动 reconcile 按 DB 权威二次收敛），不静默吞错。
    async fn rollback_install(&self, rb: InstallRollback<'_>) {
        let InstallRollback {
            id,
            team_id,
            old_pkg_bak,
            old_mat_bak,
            had_pkg,
            had_mat,
            prev_row,
            swap_root,
        } = rb;
        let db_conn = self.db.conn();
        match prev_row {
            Some(prev) => match store::find_by_id(&self.db, prev.tenant_id, id).await {
                Ok(Some(_)) => {
                    let am = model_to_full_active(prev);
                    if let Err(re) = am.update(db_conn).await {
                        tracing::error!(skill_id = %id, error = %re, "回滚恢复旧技能 DB 行失败");
                    }
                }
                Ok(None) => {
                    let am = model_to_full_active(prev);
                    if let Err(re) = am.insert(db_conn).await {
                        tracing::error!(skill_id = %id, error = %re, "回滚重新插入旧技能 DB 行失败");
                    }
                }
                Err(re) => tracing::error!(skill_id = %id, error = %re, "回滚查询技能 DB 行失败"),
            },
            None => {
                if let Err(re) = db_entities::skills::Entity::delete_by_id(id)
                    .exec(db_conn)
                    .await
                {
                    tracing::error!(skill_id = %id, error = %re, "回滚删除新建技能行失败");
                }
            }
        }

        let pkg_t = self.package_dir(team_id, id);
        let mat_t = self.materialized_dir(team_id, id);
        let old_pkg_c = old_pkg_bak.to_path_buf();
        let old_mat_c = old_mat_bak.to_path_buf();
        let swap_c = swap_root.to_path_buf();
        let r = tokio::task::spawn_blocking(move || -> AppResult<()> {
            if had_pkg && old_pkg_c.is_dir() {
                stage_dir_in(&swap_c, &old_pkg_c, &pkg_t).and_then(|s| s.commit())?;
            } else {
                remove_dir_quiet(&pkg_t);
            }
            if had_mat && old_mat_c.is_dir() {
                stage_dir_in(&swap_c, &old_mat_c, &mat_t).and_then(|s| s.commit())?;
            } else {
                remove_dir_quiet(&mat_t);
            }
            Ok(())
        })
        .await;
        match r {
            Ok(Ok(())) => {}
            Ok(Err(re)) => {
                tracing::error!(skill_id = %id, error = %re, "安装失败回滚物化目录恢复失败（reconcile 兜底）")
            }
            Err(re) => {
                tracing::error!(skill_id = %id, error = %re, "安装失败回滚任务异常（reconcile 兜底）")
            }
        }
        if let Err(re) = tokio::fs::remove_dir_all(old_pkg_bak).await
            && re.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %re, "回滚临时备份清理失败");
        }
    }

    /// 按来源插件精确清理技能物化目录与包缓存目录（插件卸载/回滚用，不动 DB 行）。
    pub async fn remove_skill_cache(&self, team_id: Uuid, skill_id: Uuid) {
        self.remove_materialized_dir(team_id, skill_id).await;
        let pkg = self.package_dir(team_id, skill_id);
        tokio::task::spawn_blocking(move || remove_dir_quiet(&pkg))
            .await
            .ok();
    }

    /// 按来源插件列出技能行（供插件服务联动启停/卸载）。
    pub async fn list_by_plugin(
        &self,
        plugin_id: Uuid,
    ) -> AppResult<Vec<db_entities::skills::Model>> {
        store::find_by_plugin(&self.db, plugin_id).await
    }

    /// 从包缓存恢复 UUID 物化目录（供插件回滚恢复被覆盖前状态使用）。
    pub async fn restore_from_package_dir(
        &self,
        team_id: Uuid,
        skill_id: Uuid,
        enabled: bool,
        content: &str,
    ) -> AppResult<()> {
        self.remove_materialized_dir(team_id, skill_id).await;
        if enabled {
            self.materialize_from_package(team_id, skill_id, content)
                .await?;
        }
        Ok(())
    }

    // ===== 物化写穿原语 =====

    fn build_active_model(&self, p: SkillModelParts) -> db_entities::skills::ActiveModel {
        db_entities::skills::ActiveModel {
            id: Set(p.id),
            tenant_id: Set(p.tenant_id),
            slug: Set(p.slug),
            display_name: Set(p.display_name),
            version: Set(None),
            description: Set(String::new()),
            tags: Set(serde_json::json!([])),
            allowed_tools: Set(serde_json::json!([])),
            refs: Set(serde_json::json!([])),
            trigger_only: Set(false),
            content: Set(p.content),
            builtin: Set(p.builtin),
            enabled: Set(p.enabled),
            plugin_id: Set(p.plugin_id),
            team_id: Set(p.team_id),
            visibility: Set(p.visibility),
            owner_user_id: Set(p.owner_user_id),
            created_at: Set(p.created_at),
            updated_at: Set(chrono::Utc::now()),
        }
    }

    async fn write_file(&self, team_id: Uuid, skill_id: Uuid, content: &str) -> AppResult<()> {
        let dir = self.materialized_dir(team_id, skill_id);
        tokio::fs::create_dir_all(&dir).await.map_err(io_err)?;
        self.write_atomic_in(&dir, SKILL_MD_FILENAME, content.as_bytes())
            .await
    }

    async fn write_package_md(
        &self,
        team_id: Uuid,
        skill_id: Uuid,
        content: &str,
    ) -> AppResult<()> {
        let dir = self.package_dir(team_id, skill_id);
        tokio::fs::create_dir_all(&dir).await.map_err(io_err)?;
        self.write_atomic_in(&dir, SKILL_MD_FILENAME, content.as_bytes())
            .await
    }

    async fn write_atomic_in(&self, dir: &Path, file_name: &str, bytes: &[u8]) -> AppResult<()> {
        let dir = dir.to_path_buf();
        let file_name = file_name.to_string();
        let bytes = bytes.to_vec();
        tokio::task::spawn_blocking(move || -> AppResult<()> {
            use std::io::Write as _;
            let tmp = tempfile::Builder::new()
                .prefix(".skill-tmp-")
                .tempfile_in(&dir)
                .map_err(io_err)?;
            {
                let mut f = tmp.as_file();
                f.write_all(&bytes).map_err(io_err)?;
                f.flush().map_err(io_err)?;
            }
            tmp.persist(dir.join(&file_name))
                .map(|_| ())
                .map_err(|e| io_err(e.error))
        })
        .await
        .map_err(|e| AppError::Internal(format!("物化原子写任务失败：{e}")))?
    }

    /// 从 `_packages` 完整包目录恢复 UUID 物化目录（原子整目录替换）；无包缓存则回退写单 SKILL.md。
    async fn materialize_from_package(
        &self,
        team_id: Uuid,
        skill_id: Uuid,
        content: &str,
    ) -> AppResult<()> {
        let pkg = self.package_dir(team_id, skill_id);
        if pkg.is_dir() {
            self.write_package_md(team_id, skill_id, content).await?;
            let dest = self.materialized_dir(team_id, skill_id);
            let swap_root = self.swap_root();
            tokio::task::spawn_blocking(move || {
                stage_dir_in(&swap_root, &pkg, &dest).and_then(|s| s.commit())
            })
            .await
            .map_err(|e| AppError::Internal(format!("物化恢复任务失败：{e}")))??;
        }
        // 始终校准 SKILL.md 正文与 DB content 一致
        self.write_file(team_id, skill_id, content).await
    }

    async fn remove_materialized_dir(&self, team_id: Uuid, skill_id: Uuid) {
        let dir = self.materialized_dir(team_id, skill_id);
        match tokio::fs::remove_dir_all(&dir).await {
            Ok(()) => tracing::info!(team_id = %team_id, skill_id = %skill_id, "物化目录已删除"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(team_id = %team_id, skill_id = %skill_id, error = %e, "物化目录删除失败（启动对账将收敛）")
            }
        }
    }

    // ===== 启动对账（DB 权威，UUID 目录布局） =====

    pub async fn reconcile(&self) -> AppResult<()> {
        let rows = store::list_all(&self.db).await?;
        // 1) 启用行 → 缺失或正文漂移时从包缓存重写；包内资源随包缓存同步落位
        for m in rows.iter().filter(|m| m.enabled) {
            let path = self.materialized_path(m.team_id, m.id);
            let drifted = match tokio::fs::read_to_string(&path).await {
                Ok(cur) => cur != m.content,
                Err(_) => true,
            };
            if drifted {
                tracing::warn!(team_id = %m.team_id, skill_id = %m.id, "物化缺失或内容漂移，对账重写");
                self.materialize_from_package(m.team_id, m.id, &m.content)
                    .await?;
            }
        }
        // 2) 团队目录扫描：非启用行 UUID 目录一律清除；清 .tmp-/.old- 残留与旧布局平铺 .md
        let mut teams = match tokio::fs::read_dir(&self.materialize_root).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io_err(e)),
        };
        while let Some(t_entry) = teams.next_entry().await.map_err(io_err)? {
            if !t_entry.file_type().await.map_err(io_err)?.is_dir() {
                continue;
            }
            let Ok(team_id) = Uuid::parse_str(&t_entry.file_name().to_string_lossy()) else {
                continue; // `_packages` 等非 UUID 目录保守跳过
            };
            let enabled_ids: HashSet<String> = rows
                .iter()
                .filter(|m| m.enabled && m.team_id == team_id)
                .map(|m| m.id.to_string())
                .collect();
            let mut files = tokio::fs::read_dir(t_entry.path()).await.map_err(io_err)?;
            while let Some(f_entry) = files.next_entry().await.map_err(io_err)? {
                let name = f_entry.file_name().to_string_lossy().to_string();
                let path = f_entry.path();
                let ft = f_entry.file_type().await.map_err(io_err)?;
                if ft.is_dir() {
                    if enabled_ids.contains(&name) {
                        continue;
                    }
                    if name.starts_with('.')
                        && !name.starts_with(".tmp-")
                        && !name.starts_with(".old-")
                    {
                        continue; // 非本服务点目录保守跳过
                    }
                    tracing::warn!(team_id = %team_id, dir = %name, "孤儿/停用物化目录，对账清除");
                    tokio::task::spawn_blocking(move || remove_dir_quiet(&path))
                        .await
                        .map_err(|e| AppError::Internal(format!("对账清理失败：{e}")))?;
                } else if name.ends_with(".md") || name.starts_with(".skill-tmp-") {
                    // 旧平铺 `{slug}.md` 已由 UUID 目录取代；启用行正文已在上方落盘
                    tokio::fs::remove_file(&path).await.map_err(io_err)?;
                }
            }
        }
        // 3) 独立换入暂存根清扫：启动清理所有残留 staging-*/backup-*（防中断残留）
        let swap_root = self.swap_root();
        let cleaned = tokio::task::spawn_blocking(move || sweep_swap_root(&swap_root))
            .await
            .map_err(|e| AppError::Internal(format!("清理换入暂存根任务失败：{e}")))?;
        if cleaned > 0 {
            tracing::info!(count = cleaned, "启动对账已清理换入暂存根历史残留");
        }
        Ok(())
    }
}

struct InstallRollback<'a> {
    id: Uuid,
    team_id: Uuid,
    old_pkg_bak: &'a Path,
    old_mat_bak: &'a Path,
    had_pkg: bool,
    had_mat: bool,
    prev_row: &'a Option<db_entities::skills::Model>,
    swap_root: &'a Path,
}

struct SkillModelParts {
    id: Uuid,
    tenant_id: Uuid,
    team_id: Uuid,
    slug: String,
    owner_user_id: Uuid,
    display_name: String,
    content: String,
    enabled: bool,
    plugin_id: Option<Uuid>,
    builtin: bool,
    visibility: i16,
    created_at: chrono::DateTime<chrono::Utc>,
}

/// 完整字段 `Set` 的 ActiveModel（`IntoActiveModel` 默认全 `Unchanged` 不可直接用于回滚覆盖写）。
fn model_to_full_active(m: &db_entities::skills::Model) -> db_entities::skills::ActiveModel {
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
