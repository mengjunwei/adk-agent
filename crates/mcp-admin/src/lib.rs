//! MCP 域服务（L3，仅管理面）：mcp_servers 配置 CRUD、probe 连通性探测、
//! 变更经 bus 失效广播热生效（§5.5）。连通性探测与运行时挂载经内核
//! `mcp::{build_toolset, probe}`（adk_tool::mcp::McpToolset，契约 F）。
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

pub struct McpAdminService {
    db: db_core::Database,
    runtime: Option<Arc<dyn McpRuntime>>,
    event_bus: bus::EventBus,
    key: Arc<dyn util_crypto::KeyProvider>,
}

/// 内核 MCP 运行时入口（L2 `mcp::build_toolset` / `mcp::probe` 的封装；接口反转便于
/// 测试注入 mock Toolset）。`None` = 本节点不做运行时探测（管理面只读写配置）。
#[async_trait::async_trait]
pub trait McpRuntime: Send + Sync {
    async fn build_toolset(
        &self,
        cfg: &mcp::McpServerConfig,
    ) -> AppResult<Arc<dyn adk_core::Toolset>>;
    async fn probe(&self, toolset: &Arc<dyn adk_core::Toolset>) -> mcp::McpProbe;
}

/// 默认实现：直通内核 L2 mcp（ReadonlyContext 最小桩由其持有——必填方法
/// 以镜像 `adk-core/src/tool.rs` TestContext 为准核对）。
pub struct KernelMcpRuntime;

#[async_trait::async_trait]
impl McpRuntime for KernelMcpRuntime {
    async fn build_toolset(
        &self,
        cfg: &mcp::McpServerConfig,
    ) -> AppResult<Arc<dyn adk_core::Toolset>> {
        mcp::build_toolset(cfg).await
    }
    async fn probe(&self, toolset: &Arc<dyn adk_core::Toolset>) -> mcp::McpProbe {
        mcp::probe(toolset, Arc::new(ProbeCtx::new()))
            .await
            .unwrap_or(mcp::McpProbe {
                reachable: false,
                tools: vec![],
                error: Some("探活失败".into()),
            })
    }
}

fn seal_map(
    key: &[u8; 32],
    map: &HashMap<String, String>,
    aad: &str,
) -> AppResult<(Vec<u8>, Vec<String>)> {
    let plain =
        serde_json::to_vec(map).map_err(|e| AppError::Internal(format!("env 序列化失败：{e}")))?;
    let sealed = util_crypto::envelope::seal(key, &plain, aad.as_bytes())?;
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
    let plain = util_crypto::envelope::open(key, &sealed, aad.as_bytes())?;
    serde_json::from_slice(&plain).map_err(|e| AppError::Internal(format!("env 反序列化失败：{e}")))
}

impl McpAdminService {
    pub fn new(
        db: db_core::Database,
        runtime: Option<Arc<dyn McpRuntime>>,
        event_bus: bus::EventBus,
        key: Arc<dyn util_crypto::KeyProvider>,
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
    pub async fn upsert(&self, tenant_id: Uuid, input: McpServerInput) -> AppResult<Uuid> {
        if !matches!(input.transport, TRANSPORT_STDIO | TRANSPORT_HTTP) {
            return Err(AppError::Invalid(
                "transport 必须为 1(stdio)/2(http)".into(),
            ));
        }
        if input.slug.is_empty() || input.slug.len() > 64 {
            return Err(AppError::Invalid("slug 长度 1..=64".into()));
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
        let (headers_enc, headers_mask) = seal_map(&key, &input.headers, &aad)?;
        let existing = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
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
            transport: Set(input.transport),
            command: Set(input.command),
            args: Set(Some(serde_json::json!(input.args))),
            env_enc: Set(Some(env_enc)),
            env_mask: Set(Some(serde_json::json!(env_mask))),
            base_url: Set(input.base_url),
            headers_enc: Set(Some(headers_enc)),
            headers_mask: Set(Some(serde_json::json!(headers_mask))),
            enabled: Set(input.enabled),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        self.invalidate(tenant_id).await?;
        Ok(id)
    }

    pub async fn list(&self, tenant_id: Uuid) -> AppResult<Vec<wire::dto::McpServerDto>> {
        let rows = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|m| wire::dto::McpServerDto {
                id: m.id.to_string(),
                slug: m.slug,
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
            })
            .collect())
    }

    /// 解密配置（`mcp::build_toolset` 装配输入 / probe 前置）。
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

    pub async fn delete(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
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
    /// 挂载失败的行由调用方忽略 + 告警（§1.3 连带行为矩阵）。
    pub async fn load_enabled_configs(
        &self,
        tenant_id: Uuid,
    ) -> AppResult<Vec<mcp::McpServerConfig>> {
        let rows = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .filter(db_entities::mcp_servers::Column::Enabled.eq(true))
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            if let Ok(c) = self.get_config(tenant_id, &r.slug).await {
                out.push(c.to_kernel_config());
            }
        }
        Ok(out)
    }
}

impl ResolvedMcpConfig {
    /// L3 解密配置 → L2 装配输入（`mcp::McpServerConfig`，契约 F）。
    /// Authorization 头折叠为 Bearer；其余头经 ApiKey 通道带出（V1 单头语义）。
    pub fn to_kernel_config(&self) -> mcp::McpServerConfig {
        let transport = if self.transport == TRANSPORT_STDIO {
            mcp::McpTransport::Stdio {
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
                Some(t) => mcp::McpAuth::Bearer { token: t.clone() },
                None => self
                    .headers
                    .iter()
                    .next()
                    .map_or(mcp::McpAuth::None, |(h, v)| mcp::McpAuth::ApiKey {
                        header: h.clone(),
                        value: v.clone(),
                    }),
            };
            mcp::McpTransport::Http {
                endpoint: self.base_url.clone().unwrap_or_default(),
                auth,
            }
        };
        mcp::McpServerConfig {
            slug: self.slug.clone(),
            transport,
            tool_allowlist: vec![],
            tool_list_cache_secs: 300,
        }
    }
}

/// ReadonlyContext 最小桩（mcp::probe 只消费 `tools(ctx)`；必填 7 方法镜像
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
