//! SkillAdminService 管理服务五件套（create/update/set_enabled/delete/list）+
//! get_content 全文回读 + reconcile 启动对账 + 物化写穿。
//!
//! ============ 写穿原子性裁定（先文件后行 + 失败互补删除） ============
//!
//! 应用层补偿（非事务）。方向化裁定：
//! - **期望文件出现**的操作（create 启用 / update content / set_enabled(true)）：
//!   先写物化文件、后动 DB 行——文件写失败则行不变（无半态）；行操作失败则回滚
//!   删除刚写的文件（互补删除）。
//! - **期望文件消失**的操作（delete / set_enabled(false) / 禁用态 update）：
//!   先动 DB 行、后删物化文件——删文件失败仅 warn 留痕不回滚（行状态已达成业务
//!   语义，残留孤儿由启动对账收敛）。
//!
//! 极端崩溃残留（行文件互斥半态）一律由 `reconcile` 启动收敛兜底。
//!
//! ============ reconcile DB 权威语义 ============
//!
//! DB 是唯一事实源，物化文件只是运行时供给缓存：启用行的物化文件**缺失或内容
//! 漂移** → 以 DB content 重写（内容级对账，非仅存在性——被篡改/半写的缓存文件
//! 同属漂移）；物化目录中不对应任何启用行 slug 的 `.md` → 删除（禁用行/已删行
//! 的残留同面收敛）。非 `.md` 文件与无法解析为租户 id 的目录一律保守跳过。
use crate::error::{into_app_error, io_err};
use crate::store;
use config::SkillSection;
use sea_orm::Set;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use util::{AppError, AppResult};
use uuid::Uuid;

/// create 输入（slug/全文/启用态；builtin 不暴露——内置数据 V1 无播种面）。
#[derive(Debug, Clone)]
pub struct SkillInput {
    pub slug: String,
    /// 显示名（中文名称批：创建必填，列表主列展示；slug 小字辅助）
    pub display_name: String,
    pub content: String,
    pub enabled: bool,
}

/// update 补丁（content 变更走重解析刷新；slug 不可改——V1 裁剪，改名即删除重建）。
#[derive(Debug, Clone, Default)]
pub struct SkillPatch {
    pub content: Option<String>,
    pub enabled: Option<bool>,
    pub version: Option<String>,
    /// 显示名（中文名称批：编辑可改，trim 非空校验在端点层）
    pub display_name: Option<String>,
}

/// 行 → wire 协议 DTO 映射（Task 4 裁定落 skill crate——wire 保持纯协议 crate，
/// subagent P3 同款裁决）。**无 content 全文**——全文走 get_content 专用回读，
/// 列表面不携带 `.md` 全文（传输面收窄）。
/// 行 → wire DTO（QA-DEF-P3-GLOBALVIEW 二期聚合端点跨 crate 复用——pub 化，
/// wire 保持纯协议 crate 的既有裁决不变）。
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
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
    }
}

/// skill 管理服务：DB 单一事实源读写 + 本地物化目录写穿（框架 SkillToolset 文件
/// 系供给面）。bus 依赖仅用于写操作后的团队工具集失效广播（组织基座 Task 3.2：
/// TeamToolsetSource 缓存清空——变更面热生效）。
pub struct SkillAdminService {
    db: db_core::Database,
    cfg: SkillSection,
    materialize_root: PathBuf,
    bus: Option<bus::EventBus>,
}

/// 列宽常量（skills 表 DDL 定宽列——前置校验拒绝，不让超长以 DB 裸错误浮出）。
const DESCRIPTION_MAX_BYTES: usize = 1024;
const VERSION_MAX_CHARS: usize = 128;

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

    /// 写操作后的失效广播（None bus = 测试/无广播形态，静默跳过）。block_on：
    /// 调用点全为 async 上下文——改 await 侵入五件套签名（旁路面不值得），
    /// memory/redis pubsub 的 publish 均毫秒级。
    fn publish_invalidation(&self) {
        if let Some(bus) = &self.bus
            && let Err(e) = futures::executor::block_on(bus.publish_toolset_invalidation())
        {
            tracing::warn!(error = %e, "团队工具集失效广播失败（缓存滞留至下次变更）");
        }
    }

    // ===== 物化路径唯一入口（布局如需调整只改以下两个函数 + reconcile 扫描 +
    // runtime.rs build_skill_toolset 的同构消费点（其 team_dir join 与此互认，见
    // 该处注释），消费面零散点为零）=====

    /// 团队物化目录：`{materialize_root}/{team_id}`（组织基座 Task 3.2：团队是
    /// 资源归属域，物化布局与运行时索引全按团队）。
    pub fn team_dir(&self, team_id: Uuid) -> PathBuf {
        self.materialize_root.join(team_id.to_string())
    }

    /// 物化文件路径：`{materialize_root}/{team_id}/{slug}.md`。
    pub fn materialized_path(&self, team_id: Uuid, slug: &str) -> PathBuf {
        self.team_dir(team_id).join(format!("{slug}.md"))
    }

    // ===== 校验链（create / update-content 共享）=====

    /// 安装期校验链：框架名规则 → 框架解析 → 双名一致 → 全文字节上限 →
    /// description 字节列宽 → version 字符列宽。全部 422 面（AppError::Invalid）。
    fn validate_content(&self, slug: &str, content: &str) -> AppResult<adk_skill::ParsedSkill> {
        // ① 框架名规则（[a-z0-9-]{1,64} 不以连字符首尾）——物化路径安全边界
        adk_skill::validate_skill_name(slug).map_err(into_app_error)?;
        // ② 框架解析（frontmatter 格式唯一权威）
        let parsed =
            adk_skill::parse_skill_markdown(Path::new(slug), content).map_err(into_app_error)?;
        // ③ 双名一致（防 frontmatter.name 与路由 slug 漂移——框架按 name 索引，
        //    漂移会让物化文件名与索引名错位）
        if parsed.name != slug {
            return Err(AppError::Invalid(format!(
                "frontmatter name（{}）与 slug（{slug}）不一致——防双名漂移",
                parsed.name
            )));
        }
        // ④ 全文字节上限
        if content.len() > self.cfg.max_content_bytes {
            return Err(AppError::Invalid(format!(
                "content {} 字节超上限 {}（max_content_bytes）",
                content.len(),
                self.cfg.max_content_bytes
            )));
        }
        // ⑤ description 列宽（VARCHAR(1024)）——字节口径（len()）：description 是
        //    模型可读语义字段，DB VARCHAR 按字节截断风险面按字节挡最保守；
        // ⑥ version 列宽（VARCHAR(128)）——字符口径（chars().count()）：version 是
        //    纯展示串（无语义消费面），字符数即用户感知长度。
        // 两口径并置系评审裁定保留（终审 T2 M-1）：description 字节 ≥ 字符（多字节
        // UTF-8 下更严），保守侧偏差不构成漏洞——统一口径属行为变更，不动。
        if parsed.description.len() > DESCRIPTION_MAX_BYTES {
            return Err(AppError::Invalid(format!(
                "description {} 字节超列宽上限 {DESCRIPTION_MAX_BYTES}",
                parsed.description.len()
            )));
        }
        // ⑥ version 列宽（VARCHAR(128)）
        if let Some(v) = &parsed.version
            && v.chars().count() > VERSION_MAX_CHARS
        {
            return Err(AppError::Invalid(format!(
                "version {} 字符超列宽上限 {VERSION_MAX_CHARS}",
                v.chars().count()
            )));
        }
        Ok(parsed)
    }

    // ===== 五件套 =====

    /// 创建：校验链 → 上限/唯一治理 → 写穿（先文件后行，插行失败删文件）→ id。
    /// `team_id` 是归属团队、`owner_user_id` 是属主，由调用方解析并校验；新建的
    /// skill 对全团队可见。
    pub async fn create(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        input: SkillInput,
    ) -> AppResult<Uuid> {
        let parsed = self.validate_content(&input.slug, &input.content)?;
        // 租户数上限（计数 < max_per_tenant 才放行）
        let count = store::count_tenant(&self.db, tenant_id).await?;
        if usize::try_from(count).unwrap_or(usize::MAX) >= self.cfg.max_per_tenant {
            return Err(AppError::Invalid(format!(
                "租户 skill 数已达上限 {}（max_per_tenant）",
                self.cfg.max_per_tenant
            )));
        }
        // 同团队同 slug 唯一（UNIQUE 前置——裸约束冲突以 Database 错误浮出不贴管理面）
        if store::find_by_slug(&self.db, tenant_id, team_id, &input.slug)
            .await?
            .is_some()
        {
            return Err(AppError::Conflict(format!(
                "slug {} 在本团队已存在（单活跃版本）——更新请走 update，改名请删除重建",
                input.slug
            )));
        }
        // 写穿（期望文件出现方向）：先文件后行
        if input.enabled {
            self.write_file(team_id, &input.slug, &input.content)
                .await?;
        }
        let mut am = db_entities::skills::ActiveModel {
            id: Set(util_id::new_id()),
            tenant_id: Set(tenant_id),
            slug: Set(input.slug.clone()),
            display_name: Set(input.display_name.trim().to_string()),
            version: Set(None),
            description: Set(String::new()),
            tags: Set(serde_json::json!([])),
            allowed_tools: Set(serde_json::json!([])),
            refs: Set(serde_json::json!([])),
            trigger_only: Set(false),
            content: Set(input.content.clone()),
            builtin: Set(false), // V1 无内置播种面，恒 false（保护语义测试面直插）
            enabled: Set(input.enabled),
            team_id: Set(team_id),
            visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
            owner_user_id: Set(owner_user_id),
            created_at: Set(chrono::Utc::now()),
            updated_at: Set(chrono::Utc::now()),
        };
        store::apply_parsed(&mut am, &parsed);
        match store::insert(&self.db, am).await {
            Ok(m) => {
                self.publish_invalidation();
                Ok(m.id)
            }
            Err(e) => {
                // 互补删除：插行失败回滚刚写的物化文件
                if input.enabled {
                    self.remove_file_quiet(team_id, &input.slug).await;
                }
                Err(e)
            }
        }
    }

    /// 更新：content 变更 → 重解析校验 + 冗余列刷新 + 物化重写；version 显式
    /// 覆盖；enabled 变更与 set_enabled 同语义（builtin 拒禁用 + 文件联动）。
    pub async fn update(&self, tenant_id: Uuid, id: Uuid, patch: SkillPatch) -> AppResult<()> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        if m.builtin && patch.enabled == Some(false) {
            return Err(AppError::Invalid(
                "内置 skill 禁止禁用（builtin 保护）".into(),
            ));
        }
        // patch.version 显式覆盖列宽前置校验（独立于 frontmatter 解析的写入路径，
        // 与 validate_content ⑥ 同口径——防超长以 DB 裸错误浮出；置于写穿之前，
        // 校验失败无任何文件/行副作用）
        if let Some(v) = &patch.version
            && v.chars().count() > VERSION_MAX_CHARS
        {
            return Err(AppError::Invalid(format!(
                "version {} 字符超列宽上限 {VERSION_MAX_CHARS}",
                v.chars().count()
            )));
        }
        // display_name（中文名称批）：trim 非空+列宽校验（独立写路径，同 version
        // 口径——校验失败无副作用），应用置 Set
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
        // content 重解析（slug 不变——双名校验复用 validate_content）
        let mut parsed_opt = None;
        let new_content;
        if let Some(c) = &patch.content {
            parsed_opt = Some(self.validate_content(&m.slug, c)?);
            new_content = c.clone();
        } else {
            new_content = m.content.clone();
        }
        let content_changed = parsed_opt.is_some();
        let final_enabled = patch.enabled.unwrap_or(m.enabled);
        // 写穿（期望文件出现方向）：先文件后行——content 变更须重写；禁用态翻
        // 启用（无 content 变更）文件先前已被删除，须写回（与 set_enabled(true)
        // 同语义，维持"启用行必有物化文件"不变式）。物化路径按行的归属团队。
        if final_enabled && (content_changed || !m.enabled) {
            self.write_file(m.team_id, &m.slug, &new_content).await?;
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
            team_id: Set(m.team_id),
            visibility: Set(m.visibility),
            owner_user_id: Set(m.owner_user_id),
            updated_at: Set(chrono::Utc::now()),
            created_at: Set(m.created_at),
        };
        if let Some(p) = &parsed_opt {
            store::apply_parsed(&mut am, p);
        }
        // 显式 version patch 优先于 frontmatter 透传（冗余列不变式让位显式意图）
        if let Some(v) = &patch.version {
            am.version = Set(Some(v.clone()));
        }
        if content_changed {
            am.content = Set(new_content);
        }
        match store::update(&self.db, am).await {
            Ok(_) => {}
            Err(e) => {
                // 互补删除：更行失败回滚刚写的物化文件（条件与上方写穿一致）。
                // 次生效应（终审 T2 M-2 登记）：启用行原文件已被 write_file 覆盖，
                // 此处 quiet 删除后 DB 行仍是旧 content + enabled=true——出现
                // 「启用行暂无物化文件」窗口（write_file 成功后更行失败才走到）。
                // 兜底：启动对账 reconcile（DB 权威）按行重写物化，重启自愈。
                // 原子写已落地（tmp+rename）：write_file 内部失败不会破坏旧目标，
                // 窗口仅剩「覆盖成功后更行失败」一态，半截内容可见面已消除。
                if final_enabled && (content_changed || !m.enabled) {
                    self.remove_file_quiet(m.team_id, &m.slug).await;
                }
                return Err(e);
            }
        }
        // 期望文件消失方向：更行成功后删文件（失败已 quiet warn，对账收敛）
        if !final_enabled {
            self.remove_file_quiet(m.team_id, &m.slug).await;
        }
        self.publish_invalidation();
        Ok(())
    }

    /// 启停：启用 → 物化写文件；禁用 → 删物化文件（表保留——管理面历史不丢）；
    /// builtin=true 拒禁用（内置保护——V1 无内置数据但语义先行）。
    pub async fn set_enabled(&self, tenant_id: Uuid, id: Uuid, enabled: bool) -> AppResult<()> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        if m.builtin && !enabled {
            return Err(AppError::Invalid(
                "内置 skill 禁止禁用（builtin 保护）".into(),
            ));
        }
        if m.enabled == enabled {
            return Ok(()); // 幂等早退：等值启停不重写文件不动行
        }
        // 先取字段（into_active_model 消费 owned Model）
        let slug = m.slug.clone();
        let content = m.content.clone();
        let team_id = m.team_id;
        if enabled {
            // 期望文件出现方向：先文件后行
            self.write_file(team_id, &slug, &content).await?;
            let mut am = sea_orm::IntoActiveModel::into_active_model(m);
            am.enabled = Set(true);
            am.updated_at = Set(chrono::Utc::now());
            if let Err(e) = store::update(&self.db, am).await {
                self.remove_file_quiet(team_id, &slug).await;
                return Err(e);
            }
        } else {
            // 期望文件消失方向：先行后删
            let mut am = sea_orm::IntoActiveModel::into_active_model(m);
            am.enabled = Set(false);
            am.updated_at = Set(chrono::Utc::now());
            store::update(&self.db, am).await?;
            self.remove_file_quiet(team_id, &slug).await;
        }
        self.publish_invalidation();
        Ok(())
    }

    /// 删除：builtin=true 拒删（内置保护）；删行 + 删物化文件。
    pub async fn delete(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        if m.builtin {
            return Err(AppError::Invalid(
                "内置 skill 禁止删除（builtin 保护）".into(),
            ));
        }
        // 期望文件消失方向：先删行后删文件（失败 quiet warn，对账收敛）。
        // 物化路径按行的归属团队（组织基座 Task 3.2）。
        let team_id = m.team_id;
        store::delete_by_id(&self.db, tenant_id, id).await?;
        self.remove_file_quiet(team_id, &m.slug).await;
        self.publish_invalidation();
        Ok(())
    }

    /// 团队列表投影（wire SkillDto——无 content 全文，全文走 get_content 专用回读）。
    /// 组织基座 Task 3.2：列表按团队面（团队是资源归属域）。
    pub async fn list(&self, team_id: Uuid) -> AppResult<Vec<wire::dto::SkillDto>> {
        let rows = store::list_team(&self.db, team_id).await?;
        Ok(rows.into_iter().map(to_dto).collect())
    }

    /// 全文回读（管理面查看/编辑起点）。
    pub async fn get_content(&self, tenant_id: Uuid, id: Uuid) -> AppResult<String> {
        let m = store::find_by_id(&self.db, tenant_id, id)
            .await?
            .ok_or(AppError::NotFound)?;
        Ok(m.content)
    }

    // ===== 物化写穿原语 =====

    /// 写物化文件（父目录幂等创建；全文以 DB 行 content 为准逐字节落盘）。
    ///
    /// 原子写（终审 T2 M-2 落地）：同目录临时文件写全 → `persist` 原子改名落位
    /// ——读侧（runtime 装载 / reconcile 比对）不会观察到半截内容窗口。
    /// Windows 语义：`NamedTempFile::persist` 以 MOVEFILE_REPLACE_EXISTING 落位，
    /// 覆盖已存在目标与 POSIX rename 等价；persist 失败时临时文件随 drop 清理，
    /// 目标保持旧内容（失败路径不破坏既有物化面）。临时文件带 `.skill-tmp-`
    /// 前缀，异常残留可辨识（正常路径 persist/drop 双向消费不残留）。
    async fn write_file(&self, team_id: Uuid, slug: &str, content: &str) -> AppResult<()> {
        let dir = self.team_dir(team_id);
        tokio::fs::create_dir_all(&dir).await.map_err(io_err)?;
        // 临时文件与目标同目录（同卷 rename 才原子）；内容 KB 级，同步写即可
        let tmp = tempfile::Builder::new()
            .prefix(".skill-tmp-")
            .tempfile_in(&dir)
            .map_err(io_err)?;
        {
            use std::io::Write as _;
            let mut f = tmp.as_file();
            f.write_all(content.as_bytes()).map_err(io_err)?;
            f.flush().map_err(io_err)?;
            f.sync_all().map_err(io_err)?;
        }
        tmp.persist(self.materialized_path(team_id, slug))
            .map(|_| ())
            .map_err(|e| io_err(e.error))
    }

    /// 静默删物化文件：NotFound 视为已达成；其余失败 warn 留痕（残留孤儿由
    /// reconcile 收敛——期望文件消失方向不因缓存清理失败回滚行状态）。
    async fn remove_file_quiet(&self, team_id: Uuid, slug: &str) {
        let path = self.materialized_path(team_id, slug);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => tracing::info!(team_id = %team_id, slug = %slug, "物化文件已删除"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(team_id = %team_id, slug = %slug, error = %e, "物化文件删除失败（启动对账将收敛）")
            }
        }
    }

    // ===== 启动对账 =====

    /// 物化对账（DB 权威）：启用行文件缺失/内容漂移 → 重写；目录多余 `.md`
    ///（无对应启用行）→ 删除。启动期同步调用（Task 5 装配段），失败即配置级
    /// 故障语义（装配段裁定 panic）。组织基座 Task 3.2：物化布局按团队——
    /// 目录名解析为 team id（非 UUID 目录名保守跳过）。
    pub async fn reconcile(&self) -> AppResult<()> {
        let rows = store::list_all(&self.db).await?;
        // 1) 启用行 → 缺失/漂移重写（内容级对账；物化路径按行的归属团队）
        for m in rows.iter().filter(|m| m.enabled) {
            let path = self.materialized_path(m.team_id, &m.slug);
            let drifted = match tokio::fs::read_to_string(&path).await {
                Ok(cur) => cur != m.content,
                Err(_) => true,
            };
            if drifted {
                tracing::warn!(team_id = %m.team_id, slug = %m.slug, "物化文件缺失/漂移，对账重写");
                self.write_file(m.team_id, &m.slug, &m.content).await?;
            }
        }
        // 2) 目录扫描 → 非启用集合内的 `.md` 清除（目录名 = team id）
        let enabled_keys: HashSet<(Uuid, String)> = rows
            .iter()
            .filter(|m| m.enabled)
            .map(|m| (m.team_id, m.slug.clone()))
            .collect();
        let mut teams = match tokio::fs::read_dir(&self.materialize_root).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()), // 根不存在 → 无孤儿面
            Err(e) => return Err(io_err(e)),
        };
        while let Some(t_entry) = teams.next_entry().await.map_err(io_err)?
        // 团队子目录遍历
        {
            if !t_entry.file_type().await.map_err(io_err)?.is_dir() {
                continue;
            }
            let Ok(team_id) = Uuid::parse_str(&t_entry.file_name().to_string_lossy()) else {
                continue; // 非团队 id 目录名保守跳过（非本服务产物）
            };
            let mut files = tokio::fs::read_dir(t_entry.path()).await.map_err(io_err)?;
            while let Some(f_entry) = files.next_entry().await.map_err(io_err)? {
                let path = f_entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                let Some(slug) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !enabled_keys.contains(&(team_id, slug.to_string())) {
                    tracing::warn!(team_id = %team_id, slug = %slug, "孤儿物化文件，对账清除");
                    tokio::fs::remove_file(&path).await.map_err(io_err)?;
                }
            }
        }
        Ok(())
    }
}
