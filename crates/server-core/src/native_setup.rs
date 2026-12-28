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
/// 装 cross guard 而分两步调用）。
pub async fn build_native_runtime_from_stores(
    cfg: &config::AppConfig,
    bus: &bus::EventBus,
    agent_deps: Arc<AgentDeps>,
    stores: Arc<NativeStores>,
    shutdown: CancellationToken,
) -> Arc<NativeRuntime> {
    // 反思注入段（`[retry_reflect]`）：From<&HaSection> 看不到顶层段，装配处覆盖赋值
    //（kill switch 默认关——executor 构建面按段值决定是否注册插件）
    let mut kcfg = NativeKernelConfig::from(&cfg.ha);
    kcfg.retry_reflect = cfg.retry_reflect;
    let frames: Arc<dyn SessionFrameBus> = Arc::new(EventBusFrameBridge(bus.clone()));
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
    let worker = Arc::new(NativeWorker::spawn(&executor));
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
/// 残留清零退役）。`sqlite_url_override` 仅测试指向临时库用，生产传 `None`。
pub async fn assemble_native_kernel(
    cfg: &config::AppConfig,
    bus: &bus::EventBus,
    agent_deps: Arc<AgentDeps>,
    sqlite_url_override: Option<&str>,
    shutdown: CancellationToken,
) -> AppResult<Option<Arc<NativeRuntime>>> {
    let stores = connect_native_stores_for_profile(cfg, sqlite_url_override).await?;
    Ok(Some(
        build_native_runtime_from_stores(cfg, bus, agent_deps, stores, shutdown).await,
    ))
}
