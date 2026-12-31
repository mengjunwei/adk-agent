//! 原生多节点内核的 server 装配（L3 层桥接 `bus::EventBus` 与模型解析器到 `agent` 内核）。
//!
//! - solo 走 `Sqlite*` 原生 store、cluster 走 `Postgres*` 原生 store（同一份
//!   `NativeExecutor` / `DurableWorker` 代码路径），迁移在启动阶段由 `NativeStores` 串行 +
//!   PG advisory lock 完成，worker 队列固定 `attended-native`、`.with_retain_finished(None)` 硬编码、
//!   所有 worker 访问都经 `SliceRunStore` 装饰器。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use adk_core::DurableRunStore;
use agent::AgentDeps;
use agent::native_kernel::{
    NativeAdmissionGate, NativeControlPlane, NativeExecutor, NativeKernelConfig,
    NativeModelProvider, NativeRuntime, NativeStores, NativeWorker, ResolverModelProvider,
    SessionFrameBus, SliceRunStore, spawn_native_reconcile_loop,
};
use sea_orm::EntityTrait as _;
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};

/// 生产 `bus::EventBus` → `SessionFrameBus` 桥（发布到会话 topic，订阅共享 pubsub）。
pub struct EventBusFrameBridge(pub bus::EventBus);

impl std::fmt::Debug for EventBusFrameBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBusFrameBridge").finish()
    }
}

impl SessionFrameBus for EventBusFrameBridge {
    fn publish_frame<'a>(
        &'a self,
        session_id: uuid::Uuid,
        event: wire::SseEvent,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move { self.0.publish_session_event(session_id, event).await })
    }

    fn subscribe_session<'a>(
        &'a self,
        session_id: uuid::Uuid,
    ) -> futures::future::BoxFuture<'a, AppResult<tokio::sync::mpsc::Receiver<wire::SseEvent>>>
    {
        Box::pin(async move { self.0.subscribe_session(session_id).await })
    }
}

/// attended 产物桥材料（G1-attended 收口）：`None` artifacts = 桥旁路（能力缺席
/// 既有行为）；root_resolver 缺席回落 `tool_workspace_root()` 固定根（forwarder
/// 同款）。
pub struct ArtifactBridgeMaterials {
    pub artifacts: Option<Arc<attachments::artifact::ArtifactService>>,
    pub transcript: Arc<transcript::TranscriptStore>,
    pub db: db_core::Database,
    pub root_resolver: Option<Arc<dyn tools::SessionRootResolver>>,
}

impl std::fmt::Debug for ArtifactBridgeMaterials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactBridgeMaterials")
            .field("artifacts", &self.artifacts.is_some())
            .field("root_resolver", &self.root_resolver.is_some())
            .finish()
    }
}

/// 产物桥执行体（attended 帧装饰器与 goal 无人值守 forwarder **共享单源**——
/// 防第三处旁路实现漂移）：bridge_tool_response → transcript ARTIFACT 行 →
/// ArtifactCreated 发布。旁路语义：三步各自失败仅 warn 不上抛（抄送是旁路，
/// 不阻塞主事件流）；行先于事件（回放兜底行先落，订阅方随到随收）。
pub(crate) async fn run_artifact_bridge<P, Fut>(
    artifacts: &attachments::artifact::ArtifactService,
    transcript: &transcript::TranscriptStore,
    tool_ctx: &attachments::artifact::ToolArtifactCtx,
    tool: &str,
    is_error: bool,
    response: &serde_json::Value,
    publish: P,
) where
    P: FnOnce(wire::SseEvent) -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    // 会话寻址随 ctx（两侧装配点恒 Some——None = 契约外旁路）
    let Some(session_id) = tool_ctx.session_id else {
        return;
    };
    if let Some((artifact_ev, row)) = artifacts
        .bridge_tool_response(tool_ctx, tool, is_error, response)
        .await
    {
        let mut rows = vec![row];
        if let Err(error) = transcript.append(session_id, &mut rows).await {
            tracing::warn!(error = %error, "产物落库行写入失败（回放兜底缺席）");
        }
        if let Err(error) = publish(artifact_ev).await {
            tracing::warn!(error = %error, "ArtifactCreated 发布失败（旁路）");
        }
    }
}

/// attended 产物桥帧总线装饰器（G1-attended）：attended 轮经 executor frames
/// 通道发布（与 goal 无人值守 forwarder 的 bus 直发通道不相交——两链无双发
/// 面），拦截桥接工具（[`attachments::artifact::ArtifactService::is_artifact_bridge_tool`]
/// 单源判定：vision 编辑三工具 + write/edit parity）的 `ToolCallFinished`：
/// 主事件**先发布**（ArtifactCreated 恒在工具完成事件之后——forwarder 同款
/// 时序），随后 fire-and-forget 桥接——会话行反查身份（frames 无 run 身份
/// 载荷，session FK 单查；查不到 = 契约外会话旁路跳过）→ root_resolver 读锚
/// → 共享执行体 [`run_artifact_bridge`]。旁路语义同 forwarder：桥失败仅 warn，
/// 不阻塞主事件流。
pub struct ArtifactBridgeFrameBus {
    inner: Arc<dyn SessionFrameBus>,
    materials: ArtifactBridgeMaterials,
}

impl ArtifactBridgeFrameBus {
    pub fn new(inner: Arc<dyn SessionFrameBus>, materials: ArtifactBridgeMaterials) -> Self {
        Self { inner, materials }
    }
}

impl std::fmt::Debug for ArtifactBridgeFrameBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactBridgeFrameBus")
            .field("inner", &self.inner)
            .field("materials", &self.materials)
            .finish()
    }
}

impl SessionFrameBus for ArtifactBridgeFrameBus {
    fn publish_frame<'a>(
        &'a self,
        session_id: uuid::Uuid,
        event: wire::SseEvent,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            // 主事件先行（订阅方时序：ArtifactCreated 恒在工具完成之后）
            self.inner.publish_frame(session_id, event.clone()).await?;
            let wire::SseEvent::ToolCallFinished {
                tool,
                is_error,
                response,
                ..
            } = event
            else {
                return Ok(());
            };
            let Some(artifacts) = self.materials.artifacts.clone() else {
                return Ok(());
            };
            if is_error || !attachments::artifact::ArtifactService::is_artifact_bridge_tool(&tool) {
                return Ok(());
            }
            let transcript = self.materials.transcript.clone();
            let db = self.materials.db.clone();
            let root_resolver = self.materials.root_resolver.clone();
            let inner = self.inner.clone();
            tokio::spawn(async move {
                // 会话行反查身份（契约外会话旁路跳过——防御性静默）
                let Some(row) = db_entities::sessions::Entity::find_by_id(session_id)
                    .one(db.conn())
                    .await
                    .ok()
                    .flatten()
                else {
                    return;
                };
                let workspace_root = root_resolver
                    .as_ref()
                    .and_then(|r| r.root_for(&session_id.to_string()))
                    .unwrap_or_else(crate::tool_workspace_root);
                let tool_ctx = attachments::artifact::ToolArtifactCtx {
                    tenant_id: row.tenant_id,
                    owner_user_id: row.owner_user_id,
                    session_id: Some(session_id),
                    workspace_root,
                };
                let bus = inner.clone();
                run_artifact_bridge(
                    &artifacts,
                    &transcript,
                    &tool_ctx,
                    &tool,
                    is_error,
                    &response,
                    |ev| {
                        let bus = bus.clone();
                        async move { bus.publish_frame(session_id, ev).await }
                    },
                )
                .await;
            });
            Ok(())
        })
    }

    fn subscribe_session<'a>(
        &'a self,
        session_id: uuid::Uuid,
    ) -> futures::future::BoxFuture<'a, AppResult<tokio::sync::mpsc::Receiver<wire::SseEvent>>>
    {
        self.inner.subscribe_session(session_id)
    }
}

fn solo_run_store_url() -> String {
    let dir = std::env::var("ADK_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("./data"));
    format!(
        "sqlite://{}/adk-runs.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    )
}

/// High-1：`session::SessionPurgeListener` 原生实现桥（`server-core` 层桥接，避免 `session`
/// 反向依赖 `agent`）。`session::SessionService::purge` 在删 `sessions` 行前调 `before`、提交后
/// 调 `after`；两者均幂等可重入。
pub struct NativePurgeBridge(pub Arc<NativeControlPlane>);

impl session::SessionPurgeListener for NativePurgeBridge {
    fn before_session_purge<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> session::PurgeFuture<'a> {
        Box::pin(async move {
            self.0
                .hard_delete_session_cleanup(tenant_id, session_id)
                .await
        })
    }

    fn after_session_purge<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> session::PurgeFuture<'a> {
        Box::pin(async move {
            self.0
                .post_hard_delete_session_cleanup(tenant_id, session_id)
                .await
        })
    }
}

/// A2：批删路径（`delete_tenant` / `delete_account` 的 raw SQL 批量 `DELETE FROM sessions`）
/// 的同一座桥——复用单会话清理语义逐会话执行，保证「硬删目标下 native 派生表零孤儿行、
/// 迟到 `on_finish` 不写 transcript 不发业务帧」与单会话 `purge` 完全一致。
impl db_core::SessionBatchPurgeListener for NativePurgeBridge {
    fn before_batch_purge<'a>(
        &'a self,
        sessions: &'a [(uuid::Uuid, uuid::Uuid)],
    ) -> db_core::BatchPurgeFuture<'a> {
        Box::pin(async move { self.0.hard_delete_sessions_cleanup(sessions).await })
    }

    fn after_batch_purge<'a>(
        &'a self,
        sessions: &'a [(uuid::Uuid, uuid::Uuid)],
    ) -> db_core::BatchPurgeFuture<'a> {
        Box::pin(async move { self.0.post_hard_delete_sessions_cleanup(sessions).await })
    }
}

/// 按 profile 连接并迁移原生 SQL stores（只应在开关开启的启动阶段调用一次）。
/// 测试可经 `sqlite_url_override` 指向临时库，绝不碰 `data/`。
pub async fn connect_native_stores_for_profile(
    cfg: &config::AppConfig,
    sqlite_url_override: Option<&str>,
) -> AppResult<Arc<NativeStores>> {
    match cfg.profile {
        config::Profile::Solo => {
            let url = sqlite_url_override
                .map(str::to_string)
                .unwrap_or_else(solo_run_store_url);
            Ok(Arc::new(NativeStores::connect_sqlite(&url).await?))
        }
        config::Profile::Cluster => {
            let dsn = cfg
                .database
                .as_ref()
                .map(|d| d.dsn.clone())
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    AppError::Invalid("cluster profile 需要 [database] dsn（PG 原生 store）".into())
                })?;
            let _ = sqlite_url_override;
            Ok(Arc::new(NativeStores::connect_postgres(&dsn).await?))
        }
    }
}

/// 由已迁移的 `NativeStores` 组装 executor + 原生 DurableWorker + 统一准入 gate + 控制面 +
/// 后台对账/缓存失效/关停任务（`build_domain_services` 为在构造 `AgentDeps` 前先用 stores
/// 装 cross guard 而分两步调用）。`node_identity` = cluster 装配注入的节点 UUID
/// 字符串（solo/测试 None）：① executor P2-B1 亲和判定 + P2-B2 工作区租约 owner
/// 的身份源；② worker_id 嵌节点身份（设计 §2.1①——claim 写 `adk_runs.lease_owner`
/// 前缀即执行节点，跨节点运维观测面）。
pub async fn build_native_runtime_from_stores(
    cfg: &config::AppConfig,
    bus: &bus::EventBus,
    agent_deps: Arc<AgentDeps>,
    stores: Arc<NativeStores>,
    shutdown: CancellationToken,
    bridge: Option<ArtifactBridgeMaterials>,
    node_identity: Option<String>,
) -> Arc<NativeRuntime> {
    // 反思注入段（`[retry_reflect]`）：From<&HaSection> 看不到顶层段，装配处覆盖赋值
    //（kill switch 默认关——executor 构建面按段值决定是否注册插件）
    let mut kcfg = NativeKernelConfig::from(&cfg.ha);
    kcfg.retry_reflect = cfg.retry_reflect;
    kcfg.node_identity = node_identity.clone();
    // 帧总线（G1-attended）：桥材料在场时挂产物桥装饰器（attended 轮 vision/
    // write·edit 工具响应 → ArtifactCreated + ARTIFACT 行——与 goal 无人值守
    // forwarder 共享 bridge_tool_response 单源）；None = 裸桥（旁路既有行为）。
    let inner_frames: Arc<dyn SessionFrameBus> = Arc::new(EventBusFrameBridge(bus.clone()));
    let frames: Arc<dyn SessionFrameBus> = match bridge {
        Some(materials) => Arc::new(ArtifactBridgeFrameBus::new(inner_frames, materials)),
        None => inner_frames,
    };
    let slice_runs =
        Arc::new(SliceRunStore::new(stores.inner_runs.clone()).with_lease_ttl(kcfg.lease_ttl));
    // 视觉出站防线工厂（item 186 期C1）：编译面 feature `vision` + 装配开关
    // `[vision].enabled` 双层自洽——域关闭 = None（零回调零依赖）。
    let vision_guard: Option<Arc<dyn agent::VisionGuardFactory>> = if cfg.vision.enabled {
        #[cfg(feature = "vision")]
        {
            Some(Arc::new(crate::vision_guard::VisionGuardRailFactory::new(
                agent_deps.audit.clone(),
            )) as Arc<dyn agent::VisionGuardFactory>)
        }
        #[cfg(not(feature = "vision"))]
        {
            tracing::warn!(
                "[vision].enabled=true 但编译面 feature `vision` 未启用：视觉出站审计域零装配（双层开关不一致——请以 --features server-core/vision 启用）"
            );
            None
        }
    } else {
        None
    };
    let models: Arc<dyn NativeModelProvider> = Arc::new(ResolverModelProvider {
        resolver: agent_deps.resolver.clone(),
        db: agent_deps.db.clone(),
        vision_guard,
    });
    let stores_for_control = stores.clone();
    let executor = Arc::new(NativeExecutor::new(
        kcfg.clone(),
        agent_deps.clone(),
        models,
        stores,
        slice_runs.clone(),
        frames.clone(),
    ));
    // P2-B1：worker_id 嵌节点身份（设计 §2.1①）——claim 写 `adk_runs.lease_owner`
    // = `{node_uuid}-{rand}`，前缀即执行节点（跨节点运维观测面）；solo/测试保持
    // 随机标识（lease_owner 前缀判读仅 cluster 形态有意义）。
    let worker = Arc::new(match &kcfg.node_identity {
        Some(node) => NativeWorker::spawn_with_config(
            &executor,
            kcfg.worker_config(format!("{node}-{}", uuid::Uuid::now_v7().simple())),
        ),
        None => NativeWorker::spawn(&executor),
    });
    let gate = Arc::new(
        NativeAdmissionGate::new(
            &kcfg,
            agent_deps.db.clone(),
            slice_runs.clone() as Arc<dyn DurableRunStore>,
        )
        .with_steer_store(stores_for_control.steer.clone()),
    );
    let reconcile_interval = kcfg.reconcile_interval;
    let control = Arc::new(
        NativeControlPlane::new(
            kcfg,
            agent_deps,
            slice_runs.clone(),
            stores_for_control,
            frames,
        )
        .with_local_worker(&worker)
        .with_admission_gate(gate.clone()),
    );

    // 后台 EXHAUST 终态 sweep + H-2 approve wake 对账（默认 5s 周期，shutdown token 停止）。
    let _reconcile_task =
        spawn_native_reconcile_loop(control.clone(), reconcile_interval, shutdown.clone());

    // 团队工具集失效广播（skill/plugin/MCP 变更发 bus.publish_toolset_invalidation）→ 清 Agent 缓存。
    match bus.subscribe_toolset_invalidation().await {
        Ok(mut rx) => {
            let ex = executor.clone();
            let stop = shutdown.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        msg = rx.recv() => match msg {
                            Some(_) => ex.clear_agent_cache(),
                            None => break,
                        },
                    }
                }
            });
        }
        Err(e) => {
            tracing::warn!(error = %e, "订阅工具集失效广播失败（LRU/provider 指纹仍生效）");
        }
    }

    // 模型/provider 配置失效广播（EventBus::publish_invalidation 按租户 topic）→ 清 Agent 缓存；
    // 懒按已缓存租户订阅。另 provider_config_digest 本身每次 resolve 直查库即时失效双保险。
    {
        let ex = executor.clone();
        let bus_c = bus.clone();
        let stop = shutdown.clone();
        tokio::spawn(async move {
            let mut subscribed: HashSet<uuid::Uuid> = HashSet::new();
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {
                        for t in ex.cached_tenant_ids() {
                            if subscribed.contains(&t) {
                                continue;
                            }
                            match bus_c.subscribe_invalidations(t).await {
                                Ok(mut rx) => {
                                    subscribed.insert(t);
                                    let ex_t = ex.clone();
                                    let stop_t = stop.clone();
                                    tokio::spawn(async move {
                                        loop {
                                            tokio::select! {
                                                _ = stop_t.cancelled() => break,
                                                m = rx.recv() => match m {
                                                    Some(keys) if keys.iter().any(|k| {
                                                        let l = k.to_ascii_lowercase();
                                                        l.contains("provider") || l.contains("model") || l.contains("llm")
                                                    }) => ex_t.clear_agent_cache(),
                                                    Some(_) => {}
                                                    None => break,
                                                },
                                            }
                                        }
                                    });
                                }
                                Err(e) => {
                                    tracing::debug!(error = %e, "订阅 provider/model 失效频道暂败下轮重试");
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    // 优雅关停任务：server shutdown 触发有界 worker.shutdown（最坏等待受 grace 与 run_timeout 约束）。
    {
        let w = worker.clone();
        let stop = shutdown.clone();
        tokio::spawn(async move {
            stop.cancelled().await;
            w.shutdown(Duration::from_secs(30)).await;
        });
    }

    Arc::new(NativeRuntime {
        control,
        gate,
        worker: Some(worker),
        slice_runs,
    })
}

/// 便捷入口（测试与直接装配；P5 起无开关恒装配——返回 None 的形态已随 legacy
/// 残留清零退役）。`sqlite_url_override` 仅测试指向临时库用，生产传 `None`；
/// `bridge` 传 Some 时 attended 帧通道挂产物桥装饰器（G1-attended——vision/
/// write·edit 工具响应 → 产物卡事件+行），None = 桥旁路。
pub async fn assemble_native_kernel(
    cfg: &config::AppConfig,
    bus: &bus::EventBus,
    agent_deps: Arc<AgentDeps>,
    sqlite_url_override: Option<&str>,
    shutdown: CancellationToken,
    bridge: Option<ArtifactBridgeMaterials>,
) -> AppResult<Option<Arc<NativeRuntime>>> {
    let stores = connect_native_stores_for_profile(cfg, sqlite_url_override).await?;
    Ok(Some(
        build_native_runtime_from_stores(
            cfg, bus, agent_deps, stores, shutdown, bridge,
            // 便捷入口形态（测试/直连装配）无节点身份——亲和/工作区租约整域跳过
            //（设计 §2.2⑤）
            None,
        )
        .await,
    ))
}
