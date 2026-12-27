//! MCP 域服务（L3，仅管理面）：mcp_servers 配置 CRUD、probe 连通性探测、
//! 变更经 bus 失效广播热生效（§5.5）。连通性探测与运行时挂载经内核
//! `crate::{build_toolset, probe}`（adk_tool::mcp::McpToolset，契约 F）。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use std::collections::HashMap;
use std::sync::Arc;
use util::{AppError, AppResult};
use uuid::Uuid;

const TRANSPORT_STDIO: i16 = 1;
const TRANSPORT_HTTP: i16 = 2;

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

#[derive(Debug, Clone)]
pub struct McpServerInput {
    pub slug: String,
    /// 显示名（中文名称批：创建必填，列表主列展示；slug 小字辅助）
    pub display_name: String,
    pub transport: i16,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub base_url: Option<String>,
    pub headers: HashMap<String, String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct McpServerPatch {
    /// 显示名（编辑可改，trim 非空校验在 update 内）
    pub display_name: Option<String>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub base_url: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct ResolvedMcpConfig {
    pub slug: String,
    pub transport: i16,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub base_url: Option<String>,
    pub headers: HashMap<String, String>,
    pub enabled: bool,
}

/// 行 → wire DTO（QA-DEF-P3-GLOBALVIEW 二期聚合端点跨 crate 复用）。
pub fn to_dto(m: db_entities::mcp_servers::Model) -> wire::dto::McpServerDto {
    wire::dto::McpServerDto {
        id: m.id.to_string(),
        team_id: m.team_id.to_string(),
        slug: m.slug,
        display_name: m.display_name,
        transport: i32::from(m.transport),
        command: m.command,
        args: m
            .args
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        env_mask: m
            .env_mask
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        base_url: m.base_url,
        headers_mask: m
            .headers_mask
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        enabled: m.enabled,
    }
}

pub struct McpAdminService {
    db: db_core::Database,
    runtime: Option<Arc<dyn McpRuntime>>,
    event_bus: bus::EventBus,
    key: Arc<dyn util::crypto::KeyProvider>,
}

/// 内核 MCP 运行时入口（L2 `crate::build_toolset` / `crate::probe` 的封装；接口反转便于
/// 测试注入 mock Toolset）。`None` = 本节点不做运行时探测（管理面只读写配置）。
#[async_trait::async_trait]
pub trait McpRuntime: Send + Sync {
    async fn build_toolset(
        &self,
        cfg: &crate::McpServerConfig,
    ) -> AppResult<Arc<dyn adk_core::Toolset>>;
    async fn probe(&self, toolset: &Arc<dyn adk_core::Toolset>) -> crate::McpProbe;
}

/// 默认实现：直通内核 L2 mcp（ReadonlyContext 最小桩由其持有——必填方法
/// 以镜像 `adk-core/src/tool.rs` TestContext 为准核对）。
pub struct KernelMcpRuntime;

#[async_trait::async_trait]
impl McpRuntime for KernelMcpRuntime {
    async fn build_toolset(
        &self,
        cfg: &crate::McpServerConfig,
    ) -> AppResult<Arc<dyn adk_core::Toolset>> {
        crate::build_toolset(cfg).await
    }
    async fn probe(&self, toolset: &Arc<dyn adk_core::Toolset>) -> crate::McpProbe {
        crate::probe(toolset, Arc::new(ProbeCtx::new()))
            .await
            .unwrap_or(crate::McpProbe {
                reachable: false,
                tools: vec![],
                error: Some("探活失败".into()),
            })
    }
}

/// Authorization 头存裸 token：写入侧剥离值首部 "Bearer " 前缀。读取侧
/// `to_kernel_config` 折叠为 `McpAuth::Bearer{token}` 时只加单前缀——若存带前缀值
/// 会产出 "Bearer Bearer x" 双前缀破坏授权语义。
fn strip_bearer_prefix(v: &str) -> String {
    v.strip_prefix("Bearer ").unwrap_or(v).to_string()
}

fn seal_map(
    key: &[u8; 32],
    map: &HashMap<String, String>,
    aad: &str,
) -> AppResult<(Vec<u8>, Vec<String>)> {
    let plain =
        serde_json::to_vec(map).map_err(|e| AppError::Internal(format!("env 序列化失败：{e}")))?;
    let sealed = util::crypto::envelope::seal(key, &plain, aad.as_bytes())?;
    let mut mask: Vec<String> = map.keys().cloned().collect();
    mask.sort();
    Ok((sealed, mask))
}

fn open_map(
    key: &[u8; 32],
    sealed: Option<Vec<u8>>,
    aad: &str,
) -> AppResult<HashMap<String, String>> {
    let Some(sealed) = sealed else {
        return Ok(HashMap::new());
    };
    let plain = util::crypto::envelope::open(key, &sealed, aad.as_bytes())?;
    serde_json::from_slice(&plain).map_err(|e| AppError::Internal(format!("env 反序列化失败：{e}")))
}

impl McpAdminService {
    pub fn new(
        db: db_core::Database,
        runtime: Option<Arc<dyn McpRuntime>>,
        event_bus: bus::EventBus,
        key: Arc<dyn util::crypto::KeyProvider>,
    ) -> Self {
        Self {
            db,
            runtime,
            event_bus,
            key,
        }
    }

    /// 测试可达总线。
    pub fn bus(&self) -> &bus::EventBus {
        &self.event_bus
    }

    /// upsert：同租户同 slug 覆盖（admin-cli import 幂等依赖此语义）。
    /// 新增或按 (team_id, slug) 覆盖。`team_id` 是归属团队、`owner_user_id` 是属主
    /// （新建行落 owner_user_id；覆盖已有行不改属主）——两者由调用方解析并校验。
    pub async fn upsert(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        input: McpServerInput,
    ) -> AppResult<Uuid> {
        // slug 写入侧对齐内核 `crate::McpServerConfig::validate_slug`（[a-z0-9_-]{1,64} 且禁 `__`，
        // 与内核 mcp/src/config.rs 同一规则）：构造空壳配置复用内核实现防两处漂移。
        // 含大写或 `__` 的 slug 一旦入库，`mcp__{slug}__{tool}` 命名空间解析歧义、probe 永远失败，
        // 故入库前以 Invalid 拦截。patch 不提供 slug 修改路径（McpServerPatch 无 slug 字段）。
        crate::McpServerConfig {
            slug: input.slug.clone(),
            transport: crate::McpTransport::Stdio {
                command: String::new(),
                args: vec![],
                env: vec![],
            },
            tool_allowlist: vec![],
            tool_list_cache_secs: 0,
        }
        .validate_slug()?;
        if !matches!(input.transport, TRANSPORT_STDIO | TRANSPORT_HTTP) {
            return Err(AppError::Invalid(
                "transport 必须为 1(stdio)/2(http)".into(),
            ));
        }
        if input.transport == TRANSPORT_STDIO
            && input.command.as_deref().unwrap_or_default().is_empty()
        {
            return Err(AppError::Invalid("stdio 传输必须提供 command".into()));
        }
        if input.transport == TRANSPORT_HTTP
            && input.base_url.as_deref().unwrap_or_default().is_empty()
        {
            return Err(AppError::Invalid("http 传输必须提供 base_url".into()));
        }
        let key = self.key.master_key()?;
        let aad = format!("mcp_servers:{tenant_id}:{}", input.slug);
        let (env_enc, env_mask) = seal_map(&key, &input.env, &aad)?;
        // Authorization 存裸 token（M3）：写入侧统一剥前缀，读取侧折叠只加单前缀
        let mut headers_plain = input.headers.clone();
        if let Some(v) = headers_plain.get_mut("Authorization") {
            *v = strip_bearer_prefix(v);
        }
        let (headers_enc, headers_mask) = seal_map(&key, &headers_plain, &aad)?;
        // 同团队同 slug 唯一（UNIQUE(team_id, slug)）；tenant_id 一并收窄防脏数据
        let existing = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .filter(db_entities::mcp_servers::Column::TeamId.eq(team_id))
            .filter(db_entities::mcp_servers::Column::Slug.eq(&input.slug))
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        if let Some(m) = existing {
            let mut am = m.into_active_model();
            am.transport = Set(input.transport);
            am.command = Set(input.command);
            am.args = Set(Some(serde_json::json!(input.args)));
            am.env_enc = Set(Some(env_enc));
            am.env_mask = Set(Some(serde_json::json!(env_mask)));
            am.base_url = Set(input.base_url);
            am.headers_enc = Set(Some(headers_enc));
            am.headers_mask = Set(Some(serde_json::json!(headers_mask)));
            am.enabled = Set(input.enabled);
            let m = am.update(self.db.conn()).await.map_err(db_err)?;
            self.invalidate(tenant_id).await?;
            return Ok(m.id);
        }
        let id = Uuid::now_v7();
        db_entities::mcp_servers::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            slug: Set(input.slug),
            display_name: Set(input.display_name.trim().to_string()),
            transport: Set(input.transport),
            command: Set(input.command),
            args: Set(Some(serde_json::json!(input.args))),
            env_enc: Set(Some(env_enc)),
            env_mask: Set(Some(serde_json::json!(env_mask))),
            base_url: Set(input.base_url),
            headers_enc: Set(Some(headers_enc)),
            headers_mask: Set(Some(serde_json::json!(headers_mask))),
            enabled: Set(input.enabled),
            plugin_id: Set(None),
            team_id: Set(team_id),
            // 新建的 MCP server 对全团队可见（团队共享是默认；属主可改私有）
            visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
            owner_user_id: Set(owner_user_id),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        self.invalidate(tenant_id).await?;
        Ok(id)
    }

    /// 团队列表投影（组织基座 Task 3.2：列表按团队面——团队是资源归属域）。
    pub async fn list(&self, team_id: Uuid) -> AppResult<Vec<wire::dto::McpServerDto>> {
        let rows = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TeamId.eq(team_id))
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        Ok(rows.into_iter().map(to_dto).collect())
    }

    /// 解密配置（`crate::build_toolset` 装配输入 / probe 前置）。
    pub async fn get_config(&self, tenant_id: Uuid, slug: &str) -> AppResult<ResolvedMcpConfig> {
        let m = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .filter(db_entities::mcp_servers::Column::Slug.eq(slug))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let key = self.key.master_key()?;
        let aad = format!("mcp_servers:{tenant_id}:{slug}");
        Ok(ResolvedMcpConfig {
            slug: m.slug,
            transport: m.transport,
            command: m.command,
            args: m
                .args
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default(),
            env: open_map(&key, m.env_enc, &aad)?,
            base_url: m.base_url,
            headers: open_map(&key, m.headers_enc, &aad)?,
            enabled: m.enabled,
        })
    }

    /// 按 id 取解密配置（http-api 管理端点 probe 前的 egress 守卫用）：http 传输
    /// 需先读 base_url 判公网再放行内核 probe；未命中行报 NotFound（3002）。
    pub async fn get_config_by_id_for_guard(
        &self,
        tenant_id: Uuid,
        id: Uuid,
    ) -> AppResult<ResolvedMcpConfig> {
        let m = db_entities::mcp_servers::Entity::find_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        self.get_config(tenant_id, &m.slug).await
    }

    pub async fn patch(&self, tenant_id: Uuid, id: Uuid, patch: McpServerPatch) -> AppResult<()> {
        let m = db_entities::mcp_servers::Entity::find_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let key = self.key.master_key()?;
        let aad = format!("mcp_servers:{tenant_id}:{}", m.slug);
        let mut am = m.into_active_model();
        // display_name（中文名称批）：trim 非空校验+应用（编辑可改）
        if let Some(dn) = patch.display_name.as_deref() {
            let dn = dn.trim();
            if dn.is_empty() {
                return Err(AppError::Invalid(
                    "display_name 必填：列表主列展示名（建议中文）".into(),
                ));
            }
            am.display_name = Set(dn.to_string());
        }
        if let Some(c) = patch.command {
            am.command = Set(Some(c));
        }
        if let Some(a) = patch.args {
            am.args = Set(Some(serde_json::json!(a)));
        }
        if let Some(env) = patch.env {
            let (enc, mask) = seal_map(&key, &env, &aad)?;
            am.env_enc = Set(Some(enc));
            am.env_mask = Set(Some(serde_json::json!(mask)));
        }
        if let Some(b) = patch.base_url {
            am.base_url = Set(Some(b));
        }
        if let Some(h) = patch.headers {
            // Authorization 存裸 token（M3）：patch 重加密分支同样剥前缀
            let mut h = h;
            if let Some(v) = h.get_mut("Authorization") {
                *v = strip_bearer_prefix(v);
            }
            let (enc, mask) = seal_map(&key, &h, &aad)?;
            am.headers_enc = Set(Some(enc));
            am.headers_mask = Set(Some(serde_json::json!(mask)));
        }
        if let Some(e) = patch.enabled {
            am.enabled = Set(e);
        }
        am.update(self.db.conn()).await.map_err(db_err)?;
        self.invalidate(tenant_id).await?;
        Ok(())
    }

    pub async fn set_enabled(&self, tenant_id: Uuid, id: Uuid, enabled: bool) -> AppResult<()> {
        self.patch(
            tenant_id,
            id,
            McpServerPatch {
                enabled: Some(enabled),
                ..Default::default()
            },
        )
        .await
    }

    /// 删除：删前 find 校验租户归属与存在性——未命中报 NotFound（3002），与
    /// patch/probe 判定一致（delete_by_id 影响行数区分不了"不存在"与"租户不符"，
    /// 直接删会静默成功并掩盖越权/重复删除）。
    pub async fn delete(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        db_entities::mcp_servers::Entity::find_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        db_entities::mcp_servers::Entity::delete_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        self.invalidate(tenant_id).await?;
        Ok(())
    }

    /// 连通性探测：解密配置 → McpRuntime::build_toolset + probe（列工具即健康）。
    /// build/probe 失败一律折叠为 `ProbeResult{ok:false}`（探测端点不向上抛错）。
    pub async fn probe(&self, tenant_id: Uuid, id: Uuid) -> AppResult<wire::dto::ProbeResult> {
        let m = db_entities::mcp_servers::Entity::find_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let cfg = self.get_config(tenant_id, &m.slug).await?;
        let rt = self
            .runtime
            .as_ref()
            .ok_or_else(|| AppError::Invalid("MCP 运行时未注入（本节点无 agent 能力）".into()))?;
        let toolset = match rt.build_toolset(&cfg.to_kernel_config()).await {
            Ok(t) => t,
            Err(e) => {
                return Ok(wire::dto::ProbeResult {
                    ok: false,
                    message: util::ErrorEnvelope::from(e).message,
                    models: vec![],
                });
            }
        };
        let p = rt.probe(&toolset).await;
        Ok(wire::dto::ProbeResult {
            ok: p.reachable,
            message: p.error.unwrap_or_default(),
            models: p.tools,
        })
    }

    async fn invalidate(&self, tenant_id: Uuid) -> AppResult<()> {
        self.event_bus
            .publish_invalidation(tenant_id, &["mcp_servers".into()])
            .await
    }

    /// 启动挂载输入：enabled 行 → 内核装配配置（server-core Task 13 消费）。
    /// 返回 `(可用配置, 解密失败行 slug 清单)`：解密失败的行（如密钥轮换后旧密文）
    /// 不进结果集，逐条 `warn`（只记 slug 与脱敏错误，不记密文/明文）后由调用方按
    /// §1.3 连带行为矩阵忽略挂载失败并告警。
    pub async fn load_enabled_configs(
        &self,
        team_id: Uuid,
    ) -> AppResult<(Vec<crate::McpServerConfig>, Vec<String>)> {
        // 组织基座 Task 3.2：配置装载按团队面（团队是资源归属域）；解密 AAD 仍绑
        // 行的租户身份（信封加密口径不变）。
        let rows = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TeamId.eq(team_id))
            .filter(db_entities::mcp_servers::Column::Enabled.eq(true))
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let mut configs = Vec::new();
        let mut failed_slugs = Vec::new();
        for r in rows {
            match self.get_config(r.tenant_id, &r.slug).await {
                Ok(c) => configs.push(c.to_kernel_config()),
                Err(e) => {
                    tracing::warn!(slug = %r.slug, error = %e, "解密失败，跳过挂载");
                    failed_slugs.push(r.slug);
                }
            }
        }
        Ok((configs, failed_slugs))
    }
}

impl ResolvedMcpConfig {
    /// L3 解密配置 → L2 装配输入（`crate::McpServerConfig`，契约 F）。
    /// Authorization 头折叠为 Bearer（值在写入侧已剥前缀存裸 token）；其余头经
    /// ApiKey 通道带出。V1 仅支持单授权头语义：无 Authorization 时多备选头按
    /// 头名字典序取首（HashMap 遍历无序，不排序则选择不确定）。
    pub fn to_kernel_config(&self) -> crate::McpServerConfig {
        let transport = if self.transport == TRANSPORT_STDIO {
            crate::McpTransport::Stdio {
                command: self.command.clone().unwrap_or_default(),
                args: self.args.clone(),
                env: self
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            }
        } else {
            let auth = match self.headers.get("Authorization") {
                Some(t) => crate::McpAuth::Bearer { token: t.clone() },
                None => self.headers.iter().min_by_key(|(h, _)| h.as_str()).map_or(
                    crate::McpAuth::None,
                    |(h, v)| crate::McpAuth::ApiKey {
                        header: h.clone(),
                        value: v.clone(),
                    },
                ),
            };
            crate::McpTransport::Http {
                endpoint: self.base_url.clone().unwrap_or_default(),
                auth,
            }
        };
        crate::McpServerConfig {
            slug: self.slug.clone(),
            transport,
            tool_allowlist: vec![],
            tool_list_cache_secs: 300,
        }
    }
}

/// ReadonlyContext 最小桩（crate::probe 只消费 `tools(ctx)`；必填 7 方法镜像
/// `adk-core/src/tool.rs` 测试内 TestContext——身份与 user_content 全空，探活不读元数据）。
struct ProbeCtx {
    content: adk_core::Content,
}

impl ProbeCtx {
    fn new() -> Self {
        Self {
            content: adk_core::Content::new("user"),
        }
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for ProbeCtx {
    fn invocation_id(&self) -> &str {
        ""
    }
    fn agent_name(&self) -> &str {
        ""
    }
    fn user_id(&self) -> &str {
        ""
    }
    fn app_name(&self) -> &str {
        ""
    }
    fn session_id(&self) -> &str {
        ""
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &adk_core::Content {
        &self.content
    }
}
