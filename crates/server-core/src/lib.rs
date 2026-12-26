//! server-core：DI 装配 + profile + 生命周期（§5.1 启动顺序 / §5.2 优雅关停六步）。
//! 能力域 feature 在此汇聚（agent/auth 恒开；mcp/attachments/audit/approval/sandbox/
//! skill 可关、oidc/cluster 可选），域服务经 http-api 的 AppState 注入——主装配零 cfg 散布
//! （§1.3）。
use sea_orm::EntityTrait;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;
use util::AppResult;

pub struct ServerHandle {
    pub addr: std::net::SocketAddr,
    pub shutdown: CancellationToken,
}

/// serve 后台任务注册表（守住 ServerHandle{addr,shutdown} 两字段契约的唯一途径；
/// 单进程一键一 serve，桌面/服务器形态各自独立进程）。
static TASKS: OnceLock<
    std::sync::Mutex<HashMap<std::net::SocketAddr, tokio::task::JoinHandle<()>>>,
> = OnceLock::new();

fn tasks() -> &'static std::sync::Mutex<HashMap<std::net::SocketAddr, tokio::task::JoinHandle<()>>>
{
    TASKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// 等待某 addr 的服务任务退出（优雅关停完成后返回）；无该 addr 的任务（未 serve /
/// 已 join 过）立即返回。
pub async fn join(addr: std::net::SocketAddr) -> AppResult<()> {
    let handle = tasks().lock().ok().and_then(|mut m| m.remove(&addr));
    if let Some(h) = handle {
        h.await
            .map_err(|e| util::AppError::Internal(format!("服务任务 join 失败：{e}")))?;
    }
    Ok(())
}

/// 装配并启动服务（§5.1：config → telemetry → db(迁移) → kv → storage → lease → 域
/// 服务 → http）。返回 handle 后立即生效；shutdown 触发 §5.2 优雅关停。
/// Task 11（集群装配）：serve 按 profile 分派——solo 为 main 现状装配流程原样移入
/// serve_solo（域装配段与 cluster 分支共用，防两份装配代码漂移）；cluster 分支仅在
/// feature "cluster" 开启时编译、未编译时报明确装配错误。
pub async fn serve(cfg: config::AppConfig, shutdown: CancellationToken) -> AppResult<ServerHandle> {
    match cfg.profile {
        config::Profile::Solo => serve_solo(cfg, shutdown).await,
        #[cfg(feature = "cluster")]
        config::Profile::Cluster => cluster_setup::serve_cluster(cfg, shutdown).await,
        #[cfg(not(feature = "cluster"))]
        config::Profile::Cluster => Err(util::AppError::Invalid(
            "配置为 cluster 但本二进制未编译 cluster feature（cargo build --features cluster）"
                .into(),
        )),
    }
}

pub(crate) mod attended_recovery;
pub mod board_dispatch;
#[cfg(feature = "cluster")]
pub mod cluster_setup;
pub mod native_setup;
pub mod tool_hooks;
pub mod web_fetch;

/// solo profile 装配（main 现状 serve 装配流程原样移入，含计划 5 已合并的审批/
/// 关停修复：shell Ask 事件流确认、取消前置于排空窗口、排空超时兜底；§5.1 顺序
/// 与 ServerHandle 返回不动。域装配段（⑥⑦⑧）抽为公共函数供两分支共用）。
async fn serve_solo(
    cfg: config::AppConfig,
    shutdown: CancellationToken,
) -> AppResult<ServerHandle> {
    // ① config 校验（profile × 段交叉校验，§5.5；编译期 feature 校验由 serve 分派承担）
    cfg.validate()?;
    // ② telemetry（重复初始化安全忽略——同进程测试多次 serve）
    let tele_cfg = telemetry::TelemetryConfig {
        otlp_endpoint: cfg.telemetry.otlp_endpoint.clone(),
        log_level: cfg.telemetry.log_level.clone(),
    };
    drop(telemetry::init(&tele_cfg));
    // ③ db + 迁移（恒建全表，§1.3 连带行为矩阵）
    let db_section = cfg
        .database
        .clone()
        .ok_or_else(|| util::AppError::Invalid("配置缺 [database] 段".into()))?;
    let db = Arc::new(db_core::Database::connect(&db_section).await?);
    db_migration::migrate(db.as_ref()).await?;
    // 池健康哨兵（db-core §连接工厂）：每 60s 双池探针计时——池慢获取告警无池
    // 标识，哨兵在饥饿发生时直接指认 write/read 哪个池在饿（持有者定位仪器）
    db.spawn_pool_sentinels();
    // ④ kv（solo=memory；cluster=redis——fail-open 降级语义在 kv 层，§5.6）
    let (cache, pubsub): (
        Arc<dyn kv_core::Cache<String, String>>,
        Arc<dyn kv_core::PubSub>,
    ) = if cfg.kv.as_ref().map(|k| k.backend.as_str()) == Some("redis") {
        // solo 形态零外部依赖（内存 kv）；redis 后端属 cluster profile 装配面
        //（kv-redis 已随第 6 份计划接线，由 serve 的 cluster 分支消费）
        return Err(util::AppError::Invalid(
            "配置 kv.backend=redis 但 profile=solo——solo 形态使用内存 kv，redis 后端请改用 profile=cluster".into(),
        ));
    } else {
        let mem = Arc::new(kv_memory_shim::MemoryKv::new());
        let cache: Arc<dyn kv_core::Cache<String, String>> = mem.clone();
        let pubsub: Arc<dyn kv_core::PubSub> = mem;
        (cache, pubsub)
    };
    // ⑤ storage（solo=LocalFileSystem fsync=true；cluster=S3）
    let storage = storage::ObjectStorage::new(&cfg.storage.clone().unwrap_or_default())?;
    // ⑥ lease（全系统互斥唯一出口；框架 SqliteLeaseStore 直替——主库同文件独立
    //    sqlx 池双池并发（sea_orm 主池 + sqlx lease 池），SQLite 单写者串行化互斥；
    //    adk_leases 表由 store.migrate() 自建，瞬态数据无存量迁移诉求）
    //    run 租约 owner 口径（Task 11 硬要求②）：solo 单进程无集群身份，owner 仍为
    //    发起用户 UUID（agent::StoreSessionLease 原样）；cluster 分支注入
    //    NodeScopedSessionLease（owner 统一为节点 UUID，见 cluster_setup.rs）
    let lease_store = match adk_session::SqliteLeaseStore::new(&db_section.dsn).await {
        Ok(s) => s,
        // AppError::Internal 的 Display 不带细节（防透出面），落地前显式记录细节供排障
        Err(e) => {
            tracing::error!(dsn = %db_section.dsn, detail = %e.message, "lease store 连接失败");
            return Err(util::AppError::Internal(format!(
                "lease store 连接失败：{}",
                e.message
            )));
        }
    };
    if let Err(e) = lease_store.migrate().await {
        tracing::error!(detail = %e.message, "lease store 迁移失败");
        return Err(util::AppError::Internal(format!(
            "lease store 迁移失败：{}",
            e.message
        )));
    }
    let leases: Arc<dyn agent::SessionLease> =
        Arc::new(agent::StoreSessionLease::new(Arc::new(lease_store)));
    // ⑦⑧ 域服务装配段（两分支共用，Task 11 防漂移）
    let mut ds = build_domain_services(
        &cfg,
        Arc::clone(&db),
        cache.clone(),
        pubsub,
        storage,
        leases,
        shutdown.clone(),
    )
    .await?;
    // 子代理装配段（Task 5；两分支同构调用 assemble_subagent_for_serve 防漂移）
    // ——先于 goal 装配（runs 共享连接 + hook/sink 经 wiring 注入）与 http state
    // 构造（Inner.subagents 挂点 + capabilities 能力位直填）
    let subagent_assembly = assemble_subagent_for_serve(&cfg, &db, &ds, shutdown.clone()).await?;
    // goal 无人值守装配段（Task 9；两分支同构调用 assemble_goal_for_serve 防漂移）
    // ——在 http state 构造前产出 Inner.goal 挂点与 capabilities 能力位
    let goal_assembly =
        assemble_goal_for_serve(&cfg, &db, &ds, subagent_assembly.as_ref(), shutdown.clone())
            .await?;
    // 原生审批服务兜底组装（审批链原生化对齐）：goal 未启用时 REST 决策主路径
    // 仍需收件箱/原生 decide（无 durable run 可唤醒——传 None）。goal 装配段已
    // 注入带 run store 版时本调用被幂等忽略（首个注入胜出）。
    if let Err(e) = ds.approval_gate.init_approval_service(None) {
        tracing::warn!(error = %e, "原生审批服务兜底组装失败（REST 决策回落窄面路径）");
    }
    // scheduler 驱动接线（流程测试 #6）：fire 生产者与 goal worker 同源 runs/
    // 队列，enabled 才挂（kill switch 三断面一致性）
    spawn_scheduler_driver(
        &cfg,
        ds.schedules.clone(),
        goal_assembly.as_ref().map(|a| a.runs.clone()),
        shutdown.clone(),
    );
    // 审批等待项无超时（`docs/approval-timeout-semantics.md`）：不再挂 TTL 终态
    // 扫描——等待项一直存活到用户决定被消费或生命周期清理，不因时长自动拒绝。
    let state = assemble_http_state(
        &cfg,
        Arc::clone(&db),
        cache,
        &ds,
        goal_assembly.as_ref().map(|a| a.runtime.clone()),
        subagent_assembly.as_ref().map(|a| a.runtime()),
    );

    // attended 恢复 worker spawn（HA H2）：backlog 交接 + 空闲轮询双源 claim
    // `attended` 队列——节点宕机残留 run 在本节点 checkpoint 续跑（solo 同形态：
    // 同进程崩溃重启后自愈）。session_router=None（solo 无 sticky 路由面）。
    // leases 与 run 侧同一桥接实例（DomainServices 携出——防重入门闩单实例约束，
    // 评审 M-1）。
    if let Some((durable, backlog)) = ds.attended.take() {
        attended_recovery::spawn(
            attended_recovery::RecoveryDeps {
                agent: Arc::clone(&ds.agent),
                durable,
                leases: Arc::clone(&ds.leases),
                // guard 残留等待上限基数（B-1 持有等待：wait_cap = 本值 + 60s）
                guard_ttl: std::time::Duration::from_secs(cfg.ha.session_lease_ttl_secs),
                poll_interval: std::time::Duration::from_millis(cfg.ha.attended_poll_interval_ms),
                registry: Arc::clone(&state.runs),
                bus: ds.bus.clone(),
                db: Arc::clone(&db),
                // R3 EXHAUST sweep 补终态行写面（与在线 run 同一实例）
                transcript: state.transcript.clone(),
                // solo 无 sticky 路由面（字段随 cluster feature 门控）
                #[cfg(feature = "cluster")]
                session_router: None,
            },
            backlog,
            shutdown.clone(),
        );
    }

    let app = http_api::build_router(state.clone());
    // ⑨ 监听（127.0.0.1:0 = 随机端口，桌面内嵌模式）
    let listener = tokio::net::TcpListener::bind(&cfg.server.listen)
        .await
        .map_err(|e| util::AppError::Internal(format!("监听失败 {}: {e}", cfg.server.listen)))?;
    let addr = listener
        .local_addr()
        .map_err(|e| util::AppError::Internal(format!("获取监听地址失败：{e}")))?;
    tracing::info!(%addr, profile = ?cfg.profile, "服务启动");
    // ⑩ 服务循环 + §5.2 优雅关停（solo 语境的四步；cluster 专属步在第 6 份计划挂载）
    let run_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        // §5.2 第 1 步前置于 shutdown future 内（审查 I-1）：信号到达 → 先向全部活跃
        // 会话发取消（此刻 RunRegistry 仍持有活跃 run）→ shutdown future 完成，axum
        // 才开始排空存量连接。原实现把取消排在 serve_task.await 之后——axum graceful
        // 等全部连接关闭（SSE 长连接只能等自然结束），彼时注册表已随 run 收尾清空，
        // 遍历恒空集，取消不可达（死代码）
        let state_for_cancel = state.clone();
        let run_shutdown_select = run_shutdown.clone();
        // serve 进独立任务（JoinHandle: Unpin——axum 0.8 的 WithGracefulShutdown 只实现
        // IntoFuture 不满足 select/timeout 的 Future 约束，spawn 壳统一成 Future 面）
        let mut serve_handle = tokio::spawn(async move {
            axum::serve(listener, app.into_make_service())
                .with_graceful_shutdown(async move {
                    run_shutdown.cancelled().await;
                    cancel_active_sessions(&state_for_cancel.runs, |sid: uuid::Uuid| {
                        let agent = state_for_cancel.agent.clone();
                        Box::pin(async move {
                            if let Some(agent) = agent {
                                // tenant/owner 以 nil 占位：契约 A 的 cancel 寻址仅消费
                                // session_id（runtime 表键），tenant/owner 形参 V1 未参与
                                // 取消判定；未完成 run 由 agent 写 run_interrupted 中断标记
                                let _ = agent
                                    .cancel(uuid::Uuid::nil(), uuid::Uuid::nil(), sid)
                                    .await;
                            }
                        })
                    })
                    .await;
                })
                .await
        });
        // 排空超时兜底（审查 I-1 修正版，流程测试实测修正）：超时窗口必须只在
        // 关停信号之后约束"排空阶段"，不得包住常驻运行——原实现把 timeout 无条件
        // 套在 serve_task 外，服务启动 30s 后被强制排空（健康探针实测 t+30.017s
        // 强退，无信号路径触发）。正确结构：select 先等 cancel（常驻期无限运行），
        // cancel 命中后才用 DRAIN_TIMEOUT 约束 axum graceful 排空（SSE 长连接不
        // 受 graceful 强制约束，超时弃置——监听已关、存留连接随进程退出终止）
        let join_err = |e: tokio::task::JoinError| std::io::Error::other(e.to_string());
        let result = tokio::select! {
            joined = &mut serve_handle => joined.map_err(join_err).and_then(|r| r),
            _ = run_shutdown_select.cancelled() => {
                match tokio::time::timeout(DRAIN_TIMEOUT, &mut serve_handle).await {
                    Ok(joined) => joined.map_err(join_err).and_then(|r| r),
                    Err(_) => {
                        tracing::warn!(
                            timeout_secs = DRAIN_TIMEOUT.as_secs(),
                            "优雅排空超时，存留连接强制终止"
                        );
                        Ok(())
                    }
                }
            }
        };
        // —— §5.2 其余步（第 1 步取消已前置于排空窗口完成）——
        // 2. SSE 连接已随 http graceful 排空（或超时强退）
        // 3. 释放租约：LeaseGuard Drop 主动让渡（§5.2 第 3 步；租约凭据随 runtime
        //    条目持有，cancel 收尾即释放；此处的 store 引用仅保链接面）
        // 4. kv 退订（PubSub 订阅任务随 bus drop 终止）+ storage/db 连接收尾（Arc 归零）
        if let Err(e) = result {
            tracing::error!(error = %e, "服务循环异常退出");
        }
        // goal worker 收割（Task 9 关停协作）：run_loop 已随 shutdown 自退
        // （放弃执行中 run 不 finish——租约过期由他人接管，无需 drain），此处
        // 限时 join 防悬挂
        if let Some(assembly) = goal_assembly {
            join_goal_workers(assembly.workers).await;
        }
        // 孤儿 sweeper 收割（Task 5 关停协作）：select shutdown 随取消自退，限时
        // join 防悬挂（超时弃置随进程终止——清理是幂等周期任务，中断无副作用）
        if let Some(assembly) = subagent_assembly
            && tokio::time::timeout(std::time::Duration::from_secs(5), assembly.sweeper)
                .await
                .is_err()
        {
            tracing::warn!("subagent 孤儿 sweeper join 超时（进程退出兜底）");
        }
    });
    if let Ok(mut m) = tasks().lock() {
        m.insert(addr, task);
    }
    Ok(ServerHandle { addr, shutdown })
}

// ---------------------------------------------------------------------------
// 公共域装配段（Task 11 防漂移）：solo/cluster 两分支共用的 ⑥⑦⑧ 段抽取。
// cluster 分支差异仅 kv 段（cache/pubsub 经 KvRedis 派生）与 run 租约 owner
// （NodeScopedSessionLease 经 leases 参数注入）+ 集群组件挂载，域服务构造与本
// 函数同源不增删。
// ---------------------------------------------------------------------------

/// 公共域装配段产出句柄集：serve_solo / cluster_setup 共用的 ⑦ 段（域服务）与
/// capabilities/static_dir（⑧ 段前半）。暴露面只含 cluster 分支复用所需最小集。
pub(crate) struct DomainServices {
    pub bus: bus::EventBus,
    pub auth: Arc<authn::AuthService>,
    pub authz: Arc<authz::GrantsBook>,
    /// 组织管理服务（租户 / 团队 / 成员 / 角色）：http-api 解析归属团队、管理面写入经此。
    pub tenant_team: Arc<authz::TenantTeamService>,
    pub sessions: Arc<session::SessionService>,
    pub agent: Arc<agent::AgentService>,
    pub approval_gate: Arc<approval::ApprovalGateImpl>,
    /// scheduler 触发层（二期 P2）：cfg.scheduler.enabled 时装配（独立文件
    /// adk-runs.db——与 runs 表同库，migrate 表名空间独立）
    pub schedules: Option<Arc<dyn adk_core::ScheduleStore>>,
    pub key: Arc<dyn util_crypto::KeyProvider>,
    pub storage: storage::ObjectStorage,
    pub capabilities: Vec<String>,
    pub static_dir: Option<std::path::PathBuf>,
    // —— goal 无人值守装配消费面（Task 9；goal.enabled 时经 assemble_goal 取用）——
    /// 工具集源（与 AgentDeps.tools 同一实例——无人值守轮与在线轮同解析面；
    /// 组织基座 Task 3.2/3.3：TeamToolsetSource 按团队惰性装配 MCP/skill）
    pub tools: Arc<dyn agent::ToolsetSource>,
    /// 模型三级解析器（goal 生产 runner 工厂的模型解析出口）
    pub resolver: Arc<llm::ModelResolver>,
    /// 动态窗口槽（goal 生产 runner 工厂 resolve 后写入，best-practices §3.6）
    pub window_slot: agent::SharedWindowSlot,
    /// 子代理宿主装配槽（Task 5）：build_domain_services 构造空槽注入 AgentDeps
    /// （attended 链 run 装配段读槽），assemble_subagent_for_serve 在 run store
    /// 连接后一次性 set——kill switch（enabled=false）槽恒空 = 全链零注入。
    pub subagent_slot: Arc<agent::SubagentSlot>,
    /// attended 恢复面（HA H2）：镜像面 + backlog 交接通道（serve 两分支在 http
    /// state 构造后 spawn 恢复 worker；None = run store 构造失败 fail-open 降级，
    /// 恢复面关闭）。
    pub attended: Option<(Arc<agent::AttendedDurable>, agent::BacklogRx)>,
    /// 审计写入实现（登记项 1 装配面，audit feature）：域装配段构造一次，三个消费方
    /// 共享同一实例（http 中间件 audit / audit_query 检索 / shell standing 放行审计
    /// ——单实例多消费，审查 M-2 口径）。具体类型（非 dyn）持有以支持双 trait coerce
    /// （AuditRecorder / AuditQueryProvider）。
    #[cfg(feature = "audit")]
    pub audit: Arc<audit::AuditRecorderImpl>,
    /// 治理审计挂点（对账裁定项二，audit feature）：框架 AuditTrail（AdkAuditBridge
    /// 后端 = 上 audit 实例）——attended（AgentDeps）已直填，goal 装配经
    /// assemble_goal_for_serve 从此携出注入 GoalAssemblyInput。feature 关闭时无此
    /// 字段（AgentDeps.audit=None 旁路）。
    #[cfg(feature = "audit")]
    pub audit_trail: adk_core::audit_log::AuditTrail,
    #[cfg(feature = "mcp")]
    pub mcp_svc: Option<Arc<mcp_admin::McpAdminService>>,
    #[cfg(feature = "attachments")]
    pub artifacts: Option<Arc<artifact::ArtifactService>>,
    /// skill 管理面句柄（二期 skill P2 Task 5）：kill switch（cfg.skill.enabled）
    /// 且装配成功才 Some——assemble_http_state 经此直填 Inner.skill（None =
    /// 本节点未装配，管理端点统一 404 兜底）。
    #[cfg(feature = "skill")]
    pub skill_svc: Option<Arc<skill::SkillAdminService>>,
    /// 插件管理域服务（上传安装/启停/卸载级联；内部按 skill/mcp 装配挂点联动）。
    pub plugin_svc: Arc<plugin::PluginService>,
    /// 会话互斥租约桥（HA H2）：与 AgentDeps.leases 同一实例的共享句柄——attended
    /// 恢复 worker 的 is_held 预检与 resume acquire 复用同一互斥出口（防重入门闩
    /// 单实例约束，评审 M-1）。
    pub leases: Arc<dyn agent::SessionLease>,
    /// 原生多节点执行内核运行时（`[ha] native_kernel_enabled=false` 恒 None）。
    pub native: Option<Arc<agent::native_kernel::NativeRuntime>>,
}

/// ⑦ 域服务装配（agent/auth 恒开链；原 serve ⑦ 段原样移入）。`leases` 参数注入
/// run 互斥租约实现（lease_store 由调用方构造并自持——solo 传 StoreSessionLease
/// （owner=发起用户 UUID），cluster 传 NodeScopedSessionLease（owner=节点 UUID，
/// 硬要求② owner 口径统一）并复用同一实例给 SessionRouter：同 key 同互斥出口）。
pub(crate) async fn build_domain_services(
    cfg: &config::AppConfig,
    db: Arc<db_core::Database>,
    cache: Arc<dyn kv_core::Cache<String, String>>,
    pubsub: Arc<dyn kv_core::PubSub>,
    storage: storage::ObjectStorage,
    leases: Arc<dyn agent::SessionLease>,
    shutdown: CancellationToken,
) -> AppResult<DomainServices> {
    let key: Arc<dyn util_crypto::KeyProvider> = Arc::new(util_crypto::EnvKeyProvider);
    let bus = bus::EventBus::new(pubsub);
    let auth = Arc::new(authn::AuthService::new(
        db.as_ref().clone(),
        util_crypto::jwt::JwtIssuer::new(&key.master_key()?),
    ));
    let authz = Arc::new(authz::GrantsBook::new(db.as_ref().clone(), cache.clone()));
    let tenant_team = Arc::new(authz::TenantTeamService::new(
        db.as_ref().clone(),
        authz.clone(),
    ));
    // TranscriptStore 不可 Clone（测试夹具同款惯例：各消费方独立构造，local 后端同
    // 根目录语义等价）
    let sessions = Arc::new(session::SessionService::new(
        db.as_ref().clone(),
        transcript::TranscriptStore::new(db.as_ref().clone(), storage.clone()),
    ));
    // 审批门（Task 9）：恒构造（等待表被 http-api approve/ask-answer 端点依赖）；
    // `approval` feature 仅控能力清单标记（设计 §1.3 审批域不可裁出编译面）。
    // 单实例构造（组织基座 Task 2.1 去固化租户：规则裁决/常驻规则按会话租户参数化）
    let approval_gate = Arc::new(approval::ApprovalGateImpl::new(db.as_ref().clone()));
    // 沙箱调度 gate（ledger ⑥：第三层管线的白名单直判桥——复合命令先验 + 白名单 +
    // 真沙箱探测三重判定在 SandboxExecutor::allows_direct；探测即真沙箱性，探测失败
    // fail-closed 不直放）
    #[cfg(feature = "sandbox")]
    approval::set_sandbox_gate(Arc::new(SandboxGateBridge::new()))
        .map_err(|e| util::AppError::Internal(e.to_string()))?;

    // LLM 三级解析装配（契约 E，ledger ⑨）：DB 三级解析 → 解析器（provider 构造
    // ProviderFactory 内聚在 agent run 装配段消费）
    let model_source: Arc<dyn llm::ModelSource> =
        Arc::new(llm::DbModelSource::new(db.as_ref().clone(), key.clone()));
    let resolver = Arc::new(llm::ModelResolver::new(model_source));
    // 子代理宿主装配槽（Task 5）：空槽即构造（AgentDeps 注入——attended 链 run
    // 装配段读槽）；真宿主由 assemble_subagent_for_serve 在 run store 连接后 set
    //（host 依赖 runs，构造晚于 AgentService——一次性注入通道）
    let subagent_slot = Arc::new(agent::SubagentSlot::empty());
    // 工具聚合（ledger ⑨）：builtin 注册表（shell 执行经沙箱桥）+ mcp toolsets，
    // 外层包审批过滤视图（只有 shell 类工具走三层裁决，ledger ①）
    // 动态窗口槽（best-practices §3.6）：assemble 写、get_context_remaining 读
    let window_slot = agent::new_window_slot();
    // 会话级大工具结果落盘共享 store（③b）：落 `{workspace}/.tool-results/{session_id}/`
    //（workspace 在运行时 `{data}/workspace` 下，gitignore，非仓库源码树；read_file 与
    // 沙箱 shell 均可直接读回 saved_path）。shell 在工具出口经此 store 治理，MCP 在
    // TeamToolsetSource 经 ToolResultsToolset 统一包装——两链同一 store/回执契约。
    let tool_results_store = {
        let ws0 = tool_workspace_root();
        let _ = std::fs::create_dir_all(&ws0);
        let ws = std::fs::canonicalize(&ws0).unwrap_or(ws0);
        let gov = Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util_redact::Redactor::new(),
        ));
        tools::ToolResultStore::new(ws, gov)
    };
    // 审计实现单实例构造（登记项 1 装配面上提）：原 ⑧ 段 assemble_http_state 本地
    // 构造移入域装配段——DomainServices.audit 携出，http state 双填（audit/
    // audit_query）与框架治理审计（AuditTrail 适配器）共享同一实例（审查 M-2 口径）。
    #[cfg(feature = "audit")]
    let audit_impl: Arc<audit::AuditRecorderImpl> =
        Arc::new(audit::AuditRecorderImpl::new(db.as_ref().clone()));
    // 治理审计接线（对账裁定项二）：框架 adk_core::AuditTrail 挂点——AdkAuditBridge
    // 以同一 AuditRecorderImpl 实例为后端（写路径复用：脱敏 + trace_id 并入），
    // attended（AgentDeps.audit）与 goal worker（GoalWorkerConfig.audit）两路径
    // RunConfig.audit 注入后，governed path 自动记录工具/审批决定落 audit_logs 表
    // （standing 手工直写随之退役——ApprovalShellTool 改走本 trail）。
    // feature 关闭时 None（审计旁路，行为不降级）。
    #[cfg(feature = "audit")]
    let adk_audit_trail = adk_core::audit_log::AuditTrail::new(std::sync::Arc::new(
        // 组织基座 Task 4.5：租户归属随请求上下文走（审计行按 actor 租户/会话
        // 反查落，见 audit::AdkAuditBridge），桥级默认租户（V1 单租户遗留）移除
        audit::AdkAuditBridge::new(audit_impl.clone()),
    ))
    // 旁路语义（评审 I1 收口）：审计写失败只 Warn 不拒已裁决的动作——与注释群
    // "审计是旁路，不得挡已裁决的放行/拒绝"一致；框架默认 Block 的 fail-closed
    // 治理语义如需切换另行裁决
    .with_failure_mode(adk_core::audit_log::AuditFailureMode::Warn);
    let mut members: Vec<Arc<dyn adk_core::Toolset>> = Vec::new();
    // web_fetch 桥（联网抓取域，[web_fetch] enabled 开关）：服务端进程直抓公网
    // URL——rustls TLS 与沙箱受限令牌的 Schannel 缺陷无关；SSRF 三层门 + 审批
    // 包装（ApprovalWebFetchTool）在工具面，模型解析按调用惰性走租户默认
    let web_fetch: Option<Arc<dyn builtin_tools::WebFetcher>> = if cfg.web_fetch.enabled {
        Some(Arc::new(web_fetch::WebFetchBridge::new(resolver.clone())?))
    } else {
        None
    };
    let builtin_registry = build_builtin_toolset(
        storage.clone(),
        approval_gate.clone(),
        Some(Arc::clone(&window_slot)),
        web_fetch,
        tool_results_store.clone(),
    );
    // skill allowed-tools 解析快照（skill feature，二期 P2 Task 5）：平台静态工具面
    // 装配期同实例枚举（零重建——code 工具 FileLocks 锁表与主工具面同源）；采集
    // 边界见 skill 装配段模块注释与 [`builtin_tool_snapshot`]。
    #[cfg(feature = "skill")]
    let builtin_snapshot = builtin_tool_snapshot(&builtin_registry).await;
    members.push(Arc::new(ApprovalFilterToolset {
        name: "builtin",
        inner: Arc::new(builtin_registry),
        gate: approval_gate.clone(),
    }));
    // browser 工具集装配（[browser] 域，adk-browser WebDriver 真浏览器——
    // thirtyfour 驱动 Chrome/Edge/Firefox）：全档工具面（导航/提取/等待/截图/
    // PDF/交互/Cookie/窗口/frames）——web_fetch 空内容护栏的升级通道（JS 壳/
    // SPA/UA 反爬页），含登录态（Cookie 注入）与表单交互能力。治理三层：
    // navigate 走 URL 裁决（ApprovalUrlTool）、动作类 20 工具走动作审批
    // （ApprovalActionTool，harness External 口径）、读取/提取/截图/PDF 直通；
    // 危险面（evaluate_js/file_upload）上游结构锁死永不挂载。会话惰性启动
    // （首次工具调用才连 WebDriver）；端点不可达时工具面报连接错误，fail-open
    // 不挡服务启动。
    if cfg.browser.enabled {
        let engine = match cfg.browser.browser_type.as_str() {
            "edge" => adk_browser::BrowserType::Edge,
            "firefox" => adk_browser::BrowserType::Firefox,
            _ => adk_browser::BrowserType::Chrome, // config::validate 已收口，此处兜底
        };
        let mut bcfg = adk_browser::BrowserConfig::new()
            .browser(engine)
            .headless(cfg.browser.headless)
            .webdriver_url(cfg.browser.webdriver_url.clone());
        if let Some(ua) = &cfg.browser.user_agent {
            bcfg = bcfg.user_agent(ua.clone());
        }
        let session = Arc::new(adk_browser::BrowserSession::new(bcfg));
        let ts =
            adk_browser::BrowserToolset::with_profile(session, adk_browser::BrowserProfile::Full);
        // 二进制落盘 + 字符串预算装饰（PDF/截图 base64 不进上下文、文本输出
        // 过 64K 治理管线，见输出预算装饰段注）——套在审批过滤之内：读取类
        // 直通到装饰
        let ts = Arc::new(ArtifactSaveToolset {
            inner: Arc::new(ts),
            workspace_root: tool_workspace_root(),
            governor: Arc::new(tools::OutputGovernor::new(
                64 * 1024,
                util_redact::Redactor::new(),
            )),
        });
        members.push(Arc::new(ApprovalFilterToolset {
            name: "browser",
            inner: ts,
            gate: approval_gate.clone(),
        }));
        tracing::info!(
            url = %cfg.browser.webdriver_url,
            "browser 工具集装载完成（全档：交互/Cookie/窗口走动作审批，navigate 走 URL 审批，读取直通；evaluate_js/file_upload 永不挂载）"
        );
    }
    // MCP 管理域装配（mcp feature）：管理服务构造（写穿/管理面）；**工具面装载
    // 移交 TeamToolsetSource 惰性按团队装配**（组织基座 Task 3.2——MCP 配置
    // 按团队 load_enabled_configs，首次请求该团队时挂载并缓存；bus 失效通道
    // 清缓存重装，见下方 team_toolsets 段）。
    #[cfg(feature = "mcp")]
    let mcp_svc = {
        let svc = Arc::new(mcp_admin::McpAdminService::new(
            db.as_ref().clone(),
            Some(Arc::new(mcp_admin::KernelMcpRuntime)),
            bus.clone(),
            key.clone(),
        ));
        Some(svc)
    };
    // skill 管理域装配（skill feature，二期 skill P2 Task 5 + 组织基座 Task 3.2）：
    // kill switch（cfg.skill.enabled）单点——admin 服务（[`assemble_skill`]，含
    // 启动对账）与 capabilities 能力位同源判定；enabled=false 全零。**工具面装载
    // 移交 TeamToolsetSource 惰性按团队装配**（{root}/{team_id}/{slug}.md 物化
    // 布局 `{team_dir}/{skill_uuid}/SKILL.md`；bus 失效通道清缓存重装，见下方 team_toolsets 段）。
    #[cfg(feature = "skill")]
    let (skill_svc, skill_caps_ready, skill_assembly) =
        match assemble_skill(&cfg.skill, &db, Some(bus.clone())).await {
            Ok(Some(assembly)) => (Some(assembly.admin.clone()), true, Some(assembly)),
            // kill switch 关——三断面全零
            Ok(None) => (None, false, None),
            // 模块门兜底（非死分支断言）：配置级故障在 assemble_skill 内已 panic，
            // 本臂属防御形态——装配失败零装配零上报不带病运行（签名对齐
            // goal/subagent 装配函数族所需，语义见 assemble_skill # Errors）
            Err(e) => {
                tracing::warn!(error = %e, "skill 装配失败，零装配零上报");
                (None, false, None)
            }
        };
    #[cfg(not(feature = "skill"))]
    let skill_assembly: Option<SkillAssembly> = None;
    let combined: Arc<dyn adk_core::Toolset> = Arc::new(CombinedToolset { members });
    // 工具生命周期钩子（[hooks] 域，借鉴 harness §7.22）：enabled 且规则非空时把
    // 全工具面包进 HookedToolset——pre/post 命令按名册预筛、fail_closed 护栏阻断
    let tools_set: Arc<dyn adk_core::Toolset> = if cfg.hooks.enabled && !cfg.hooks.rules.is_empty()
    {
        tracing::info!(
            rules = cfg.hooks.rules.len(),
            "工具生命周期钩子已启用（[[hooks.rules]]）"
        );
        Arc::new(tool_hooks::HookedToolset::new(
            combined,
            cfg.hooks.rules.clone(),
        ))
    } else {
        combined
    };
    // 团队工具集源（组织基座 Task 3.2）：全局共享面（内置 + browser，含 hooks
    // 包裹）+ 按团队惰性装配的 MCP/skill——AgentDeps.tools 消费（run 按
    // (team_id, tenant_id) 解析）；bus 失效订阅（mcp_servers/skills 变更面）随
    // serve shutdown 取消、总线关闭即止。
    #[cfg(feature = "mcp")]
    let team_mcp: Option<Arc<mcp_admin::McpAdminService>> = mcp_svc.clone();
    #[cfg(not(feature = "mcp"))]
    let team_mcp: Option<Arc<mcp_admin::McpAdminService>> = None;
    #[cfg(feature = "skill")]
    let team_skill: Option<SkillTeamAssembly> = skill_assembly.map(|a| SkillTeamAssembly {
        admin: a.admin,
        materialize_root: a.materialize_root,
        section: a.section,
        registry: Arc::new(skill::PlatformToolRegistry::new(builtin_snapshot)),
    });
    #[cfg(not(feature = "skill"))]
    let team_skill: Option<SkillTeamAssembly> = None;
    // 插件管理域服务装配：复用同一 DB / bus / skill 管理面 / mcp 管理面与压缩包上限，
    // 确保插件启停与卸载直接联动 skills 表、物化目录与 mcp_servers 表。
    #[cfg(feature = "skill")]
    let plugin_skill_admin = skill_svc.clone();
    #[cfg(not(feature = "skill"))]
    let plugin_skill_admin = None;
    #[cfg(feature = "mcp")]
    let plugin_mcp_admin = mcp_svc.clone();
    #[cfg(not(feature = "mcp"))]
    let plugin_mcp_admin = None;
    let plugin_svc = Arc::new(
        plugin::PluginService::new(db.as_ref().clone(), resolve_plugins_dir())
            .with_skill_admin(plugin_skill_admin)
            .with_mcp_admin(plugin_mcp_admin)
            .with_bus(Some(bus.clone()))
            .with_archive_sizes(
                cfg.skill.max_archive_bytes,
                cfg.skill.max_unpacked_bytes,
                cfg.skill.max_archive_files,
            ),
    );
    let team_toolsets = Arc::new(
        TeamToolsetSource::new(
            tools_set.clone(),
            team_mcp,
            team_skill,
            approval_gate.clone(),
        )
        .with_tool_results(tool_results_store),
    );
    team_toolsets.start_invalidation_subscription(bus.clone(), shutdown.clone());
    #[cfg(feature = "attachments")]
    let artifacts = Some(Arc::new(artifact::ArtifactService::new(
        storage.clone(),
        db.as_ref().clone(),
    )));
    // 记忆后端构造（`[memory]` 域，agent::memory 装配模块唯一入口）：装配处校验
    // （cluster+sqlite 启动即拒「集群态须 PG」）→ enabled=false 返回 None（零泄漏
    // 缺省）；enabled=true 按 backend 构造 Sqlite/Postgres 记忆服务并推送 schema
    // （V1 纯关键词零 EmbeddingProvider——PG 侧 tsvector 回落，建表需 pgvector 扩展）
    let memory_backend = agent::build_memory_service(cfg.profile, &cfg.memory).await?;
    // attended durable 镜像面（HA H2）：与 goal 域共用 run-store profile 分派
    //（solo 独立文件 adk-runs.db / cluster 共享库——两域队列命名空间隔离：
    // attended 走 `attended` 队列，goal/无人值守走 `tasks`）。构造失败 fail-open
    // 降级 None（warn 不阻断 serve——持久化缺席 = run 行为退化为纯内存簿记）；
    // backlog 交接通道经 DomainServices 携出（恢复 worker spawn 消费）。
    let (attended_durable, attended_backlog) = match connect_run_store_for_profile(cfg).await {
        Ok(store) => {
            let (durable, rx) = agent::AttendedDurable::new(
                store,
                format!("attended-{}", uuid::Uuid::now_v7()),
                std::time::Duration::from_secs(cfg.ha.attended_lease_ttl_secs),
            );
            (Some(std::sync::Arc::new(durable)), Some(rx))
        }
        Err(e) => {
            tracing::warn!(error = %e, "attended run store 连接失败（降级内存簿记，恢复面关闭）");
            (None, None)
        }
    };
    // 会话互斥租约桥共享句柄（HA H2）：DomainServices 携出——恢复 worker 复用
    // 同一实例（AgentDeps 持有的另一 Arc 同源，评审 M-1 单实例约束）
    let leases_shared = Arc::clone(&leases);
    // agent 能力（恒开）：完整 AgentDeps（契约 B 十字段）
    // 原生内核（P1）：仅在 `[ha] native_kernel_enabled` 为真时连接并迁移原生 stores（关时零迁移零连接）。
    // 与 legacy `AgentService::run` 共用同一把会话 guard 锁域：legacy 侧反向 cross guard 在此先注入。
    let native_stores_opt: Option<Arc<agent::native_kernel::NativeStores>> =
        if cfg.ha.native_kernel_enabled {
            Some(crate::native_setup::connect_native_stores_for_profile(cfg, None).await?)
        } else {
            None
        };
    let native_cross_guard_opt: Option<Arc<dyn agent::deps::SessionStartCrossGuard>> =
        native_stores_opt.as_ref().map(|st| {
            let q = agent::native_kernel::NativeKernelConfig::from(&cfg.ha).queue;
            Arc::new(agent::native_kernel::NativeLegacyCrossGuard::new(
                st.inner_runs.clone(),
                q,
            )) as Arc<dyn agent::deps::SessionStartCrossGuard>
        });
    let agent = Arc::new(agent::AgentService::new(agent::AgentDeps {
        db: db.as_ref().clone(),
        transcript: Arc::new(transcript::TranscriptStore::new(
            db.as_ref().clone(),
            storage.clone(),
        )),
        sessions: Arc::new(session_store::DbSessionService::new(
            db.as_ref().clone(),
            transcript::TranscriptStore::new(db.as_ref().clone(), storage.clone()),
        )),
        resolver: resolver.clone(),
        // 团队工具集源（组织基座 Task 3.2/3.1 接线）：run 按 (team_id, tenant_id)
        // 惰性解析当轮工具集（全局面 + 按团队 MCP/skill；缓存 + bus 失效）
        tools: team_toolsets.clone(),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util_redact::Redactor::new(),
        )),
        approvals: Some(approval_gate.clone() as Arc<dyn tools::ApprovalStore>),
        leases,
        native_cross_guard: native_cross_guard_opt,
        approval_timeout: std::time::Duration::from_secs(120), // 会话互斥租约 TTL（HA H1-b）：[ha].session_lease_ttl_secs 注入（缺省 600s
        // = 历史行为；集群部署可调快缩短接管检测窗口）
        lease_ttl: std::time::Duration::from_secs(cfg.ha.session_lease_ttl_secs),
        // 动态窗口槽 clone 共享（goal 生产 runner 工厂经 DomainServices 同槽写入）
        window_slot: Some(window_slot.clone()),
        // board 域（二期 P4）：cfg.board.enabled 总开关——开则板工具/run 前注入全启
        //（pending 通道随 BoardStore 存在），关则整体缺席（deviations 登记）
        board: cfg
            .board
            .enabled
            .then(|| Arc::new(board::BoardStore::new(db.as_ref().clone()))),
        // 子代理宿主装配槽（subagent P3 Task 5）：装配槽注入——run 装配段读槽；
        // kill switch（enabled=false）槽恒空 = 两链零注入
        subagent: subagent_slot.clone(),
        // 无人值守 run store（goal P1 Task 5）：装配挂点就位，Task 9 接线
        // run_store_factory 传真值（solo 独立文件 adk-runs.db / cluster 共享库 URL）
        durable_runs: None,
        // 记忆后端（[memory] 域）：装配段构造（enabled=false=None 零泄漏缺省）——
        // assemble 段每 run 经 MemoryServiceAdapter 绑定租户/属主身份挂入 Runner
        memory: memory_backend,
        // attended durable 镜像面（HA H2）：装配段构造（构造失败 None fail-open
        // 降级）——在线 run 经 begin/claim/heartbeat/finish 镜像活跃状态，节点宕机
        // 由恢复 worker checkpoint 续跑
        attended_runs: attended_durable.clone(),
        // 治理审计挂点（对账裁定项二）：attended 每轮 RunConfig.audit 接入框架
        // AuditTrail——governed path 自动记录工具/审批决定落 audit_logs 表；
        // feature 关闭时 None（审计旁路）
        #[cfg(feature = "audit")]
        audit: Some(adk_audit_trail.clone()),
        #[cfg(not(feature = "audit"))]
        audit: None,
    }));
    // board pending 清理（二期 P4）：每小时清 7 天前已消费通知。幂等无害，
    // 多实例并发安全（各实例独立跑，DELETE 幂等），不进 Leader singleton 清单
    if cfg.board.enabled {
        let purge_db = db.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let store = board::BoardStore::new(purge_db.as_ref().clone());
                let purged = store
                    .purge_consumed_pending_before(
                        chrono::Utc::now() - chrono::Duration::hours(24 * 7),
                    )
                    .await;
                if purged > 0 {
                    tracing::info!(purged, "board pending 已消费通知清理完成");
                }
            }
        });
    }
    // 能力清单（⑧ 段前半，随 feature 收敛；agent/auth 恒在）
    let mut capabilities = vec!["agent".to_string(), "auth".to_string()];
    #[cfg(feature = "mcp")]
    capabilities.push("mcp".into());
    #[cfg(feature = "attachments")]
    capabilities.push("attachments".into());
    #[cfg(feature = "audit")]
    capabilities.push("audit".into());
    #[cfg(feature = "approval")]
    capabilities.push("approval".into());
    #[cfg(feature = "sandbox")]
    capabilities.push("sandbox".into());
    // board 域能力位（协议 v3）：板工具面在即上报（实时分派是增强——goal 未
    // 装配时 hook 缺席降级纯落板，能力位不因此收缩）
    if cfg.board.enabled {
        capabilities.push(wire::CAPABILITY_BOARD.into());
    }
    // browser 能力位：[browser] enabled 即上报（WebDriver 端点可达性不在
    // 能力面——会话惰性启动，首次工具调用才连；挂载失败不挡启动）
    if cfg.browser.enabled {
        capabilities.push("browser".into());
    }
    // skill 域能力位（二期 skill P2 Task 5）：enabled 且装配成功才上报（装配成功
    // = admin 就绪 + 对账通过）。**空租户零 skill 也上报**——能力位表态"域开启"
    // 非"有 skill"（管理面可用与工具面独立，简报裁定）；工具集装载失败仅收
    // member 面、能力位不收缩（与 board 同款：health 是能力探针，上报的是域开关）
    #[cfg(feature = "skill")]
    if skill_caps_ready {
        capabilities.push(wire::CAPABILITY_SKILL.into());
    }
    // scheduler 触层存储（profile 分派装配，见 build_schedule_store；连接/迁移
    // 失败 fail-fast 上抛——不再 panic 带崩进程）
    let schedules = build_schedule_store(cfg).await?;
    let native_rt = match native_stores_opt {
        Some(stores) => Some(
            crate::native_setup::build_native_runtime_from_stores(
                cfg,
                &bus,
                agent.deps().clone(),
                stores,
                shutdown.clone(),
            )
            .await,
        ),
        None => None,
    };
    // High-1：原生内核开启时给会话硬删挂原生清理钩子（取消 native 非终态 run + 清派生行/防循环标记）；
    // 开关关闭时保持 None，`purge` 与 main 行为完全一致。
    match &native_rt {
        Some(rt) => sessions.set_purge_listener(Some(Arc::new(
            crate::native_setup::NativePurgeBridge(Arc::clone(&rt.control)),
        ))),
        None => sessions.set_purge_listener(None),
    }
    // A2：批删路径（`delete_tenant` / `delete_account` 的 raw SQL 批量 `DELETE FROM sessions`，
    // 绕过 `SessionService::purge`）同一座桥——批删前取消 native 非终态 run、批删提交后
    // 物理清 native 派生行。开关关闭时两处置 None，批删行为与 main 完全一致。
    match &native_rt {
        Some(rt) => {
            let bridge: Arc<dyn db_core::SessionBatchPurgeListener> = Arc::new(
                crate::native_setup::NativePurgeBridge(Arc::clone(&rt.control)),
            );
            tenant_team.set_session_batch_purge_listener(Some(Arc::clone(&bridge)));
            auth.set_session_batch_purge_listener(Some(bridge));
        }
        None => {
            tenant_team.set_session_batch_purge_listener(None);
            auth.set_session_batch_purge_listener(None);
        }
    }
    Ok(DomainServices {
        bus,
        auth,
        authz,
        tenant_team,
        sessions,
        agent,
        approval_gate,
        schedules,
        key,
        storage,
        capabilities,
        static_dir: resolve_static_dir(),
        // goal 装配消费面（Task 9）：与 attended 同源的工具面/解析器/窗口槽/
        // 缺省租户——无人值守轮与在线轮的运行时口径一致
        tools: team_toolsets.clone(),
        resolver,
        window_slot,
        // 子代理宿主装配槽（Task 5）：assemble_subagent_for_serve 一次性 set
        subagent_slot,
        // attended 恢复面（HA H2）：镜像面 + backlog 交接（serve 分支 spawn 消费）
        attended: match (attended_durable, attended_backlog) {
            (Some(durable), Some(backlog)) => Some((durable, backlog)),
            _ => None,
        },
        // 会话互斥租约桥共享句柄（HA H2）：恢复 worker 复用同一互斥出口
        leases: leases_shared,
        native: native_rt,
        #[cfg(feature = "mcp")]
        mcp_svc,
        #[cfg(feature = "attachments")]
        artifacts,
        #[cfg(feature = "skill")]
        skill_svc,
        plugin_svc,
        #[cfg(feature = "audit")]
        audit: audit_impl,
        #[cfg(feature = "audit")]
        audit_trail: adk_audit_trail,
    })
}

/// scheduler 触发层存储装配（cfg.scheduler.enabled 门控；profile 分派——与
/// `connect_run_store_for_profile` 同级方案，集群审查 M3 修复）：
/// - solo：独立 SQLite 文件 cfg.scheduler.dsn（数据目录 adk-schedules.db，migrate 自理）；
/// - cluster：共享 PG（[database] dsn）——多节点共用同一 store，advance revision
///   CAS 保多副本恰一 fire（框架该论证的前提是「同一共享 store」；节点本地 store
///   使 schedule 行不接替、幂等键失效、管理面分裂——M3 三断面）。加载期 validate
///   已强制 cluster+scheduler → postgres（config::validate）；装配点防御性复读。
///
/// infra 缺口 fail-fast（连接/迁移失败透传 Err——不再 panic 带崩进程，serve 链
/// 统一错误出口）。
async fn build_schedule_store(
    cfg: &config::AppConfig,
) -> AppResult<Option<Arc<dyn adk_core::ScheduleStore>>> {
    if !cfg.scheduler.enabled {
        return Ok(None);
    }
    match cfg.profile {
        config::Profile::Solo => {
            let store = adk_session::SqliteScheduleStore::new(&cfg.scheduler.dsn)
                .await
                .map_err(|e| {
                    util::AppError::Database(format!(
                        "schedule store 连接失败（{}）：{}",
                        cfg.scheduler.dsn, e.message
                    ))
                })?;
            store.migrate().await.map_err(|e| {
                util::AppError::Database(format!("schedule store migrate 失败：{}", e.message))
            })?;
            Ok(Some(Arc::new(store) as Arc<dyn adk_core::ScheduleStore>))
        }
        config::Profile::Cluster => {
            #[cfg(feature = "cluster")]
            {
                let db_cfg = cfg.database.as_ref().ok_or_else(|| {
                    util::AppError::Invalid(
                        "cluster 必须配置 [database]（validate 已拦，装配点复读）".into(),
                    )
                })?;
                if db_cfg.backend != "postgres" {
                    return Err(util::AppError::Invalid(format!(
                        "cluster 态 scheduler 落共享库且仅支持 postgres（[database] backend），实际 {}",
                        db_cfg.backend
                    )));
                }
                let store = adk_session::PostgresScheduleStore::new(&db_cfg.dsn)
                    .await
                    .map_err(|e| {
                        util::AppError::Database(format!(
                            "schedule store 连接失败（{}）：{}",
                            db_cfg.dsn, e.message
                        ))
                    })?;
                store.migrate().await.map_err(|e| {
                    util::AppError::Database(format!("schedule store migrate 失败：{}", e.message))
                })?;
                Ok(Some(Arc::new(store) as Arc<dyn adk_core::ScheduleStore>))
            }
            #[cfg(not(feature = "cluster"))]
            {
                Err(util::AppError::Invalid(
                    "cluster 态 scheduler 落共享库且仅支持 postgres——需 cluster feature\
                     （PostgresScheduleStore 随 server-core/cluster 链编译）"
                        .into(),
                ))
            }
        }
    }
}

/// ⑧ http state 构造（原 serve ⑧ 段原样移入）：Inner 全字段 + 审计直填。
/// `goal` 参数为 goal 无人值守运行时挂点（Task 9；None = 未启用/装配降级）——
/// Inner.goal 直填 + capabilities 追加 `wire::CAPABILITY_GOAL`（协议 v2 能力位，
/// enabled 且装配成功才上报；装配降级不上报，health 是能力探针）。
pub(crate) fn assemble_http_state(
    cfg: &config::AppConfig,
    db: Arc<db_core::Database>,
    cache: Arc<dyn kv_core::Cache<String, String>>,
    ds: &DomainServices,
    goal: Option<http_api::routes::goals::GoalRuntime>,
    subagents: Option<http_api::routes::subagents::SubagentRuntime>,
) -> http_api::AppState {
    // 审计装配直填（ledger ⑤）：实现于域装配段构造（登记项 1 上提——shell standing
    // 放行审计共享同一实例），此处取句柄双填——inventory 注册链是死路（trait 归属
    // 例外 + gc-sections 丢弃面），直填即直接链接；单实例双填（审查 M-2）：写入
    // （audit）与检索（audit_query）指向同一份实现
    #[cfg(feature = "audit")]
    let audit_impl = ds.audit.clone();
    let inner = http_api::state::Inner {
        cfg: cfg.clone(),
        db: db.as_ref().clone(),
        cache,
        bus: ds.bus.clone(),
        auth: ds.auth.clone(),
        authz: ds.authz.clone(),
        tenant_team: ds.tenant_team.clone(),
        sessions: ds.sessions.clone(),
        // Inner.transcript 独立构造（TranscriptStore 不可 Clone，同上惯例）
        transcript: transcript::TranscriptStore::new(db.as_ref().clone(), ds.storage.clone()),
        key: ds.key.clone(),
        agent: Some(ds.agent.clone()),
        native_kernel: ds.native.clone(),
        approval: Some(ds.approval_gate.clone()),
        #[cfg(feature = "mcp")]
        mcp: ds.mcp_svc.clone(),
        // skill 管理面挂点（二期 skill P2 Task 5 直填；None = kill switch 关或
        // 装配降级——端点统一 404 兜底，能力位经 skill_caps_ready 见域装配段）
        #[cfg(feature = "skill")]
        skill: ds.skill_svc.clone(),
        plugin: Some(ds.plugin_svc.clone()),
        #[cfg(feature = "attachments")]
        artifacts: ds.artifacts.clone(),
        // 工具工作区根（后端联动批 4：产物抄送桥读文件锚——tool_workspace_root
        // 同源调用，attended 链 BusSink 产物桥与无人值守 forwarder 同锚防漂移）
        tool_workspace_root: Some(tool_workspace_root()),
        #[cfg(feature = "audit")]
        audit_query: Some(audit_impl.clone() as _),
        audit: Some(audit_impl as _),
        schedules: ds.schedules.clone(),
        // oidc 注入链未接线（feature 门仅保字段编译；挂点预留恒 None——
        // 生产装配不注入实现方，None = 未配置。state.rs 同步口径）
        #[cfg(feature = "oidc")]
        oidc: None,
        // 测试支撑存储恒 None（生产装配；夹具形态见 http-api test_support，Task 13）
        test_storage: None,
        // capabilities 先于 goal/subagents move 求值（挂点在 → 能力位追加；
        // subagent 能力位 goal 同款裁决：enabled **且装配成功**才上报——
        // kill switch/降级零上报，health 是能力探针）
        capabilities: {
            let mut caps = ds.capabilities.clone();
            if goal.is_some() {
                caps.push(wire::CAPABILITY_GOAL.to_string());
            }
            if subagents.is_some() {
                caps.push(wire::CAPABILITY_SUBAGENT.to_string());
            }
            caps
        },
        // goal 无人值守运行时（Task 9 装配直填；None = enabled=false 或降级）
        goal,
        // 子代理域运行时（Task 5 装配直填；None = enabled=false 或降级）
        subagents,
        static_dir: ds.static_dir.clone(),
        // 返工对照（WSL 集成测试发现 #6 embedded 误判）：listen 前缀匹配把环回异 IP
        // 多节点形态（127.0.0.11:8100 等）误判为桌面 embedded → 环回白名单只认
        // 127.0.0.1/localhost/[::1] 字面量 Host → 该节点全部 /api 落 403/3001，
        // 307 跟随流断裂。改 host 全等匹配（与 is_loopback_host 同一字面量集）——
        // solo/desktop 的 127.0.0.1/localhost 监听语义不变，环回异 IP 节点落
        // server 模式（Origin 白名单 + ADK_ALLOWED_ORIGINS 同一信任级）。
        embedded: listen_host_exact(&cfg.server.listen)
            .is_some_and(|h| matches!(h, "127.0.0.1" | "localhost" | "[::1]")),
        allowed_origins: resolve_allowed_origins(),
        // Arc 共享（HA H2）：attended 恢复 worker 复用同一登记面（run_status/
        // 关停取消面感知接管续跑中的 run）
        runs: std::sync::Arc::new(http_api::routes::RunRegistry::default()),
    };
    http_api::AppState::from_inner(inner)
}

/// listen 地址 `host:port` 的 host 段全等解析（不含端口；空串 = 无分隔符）。
/// 返工对照（发现 #6）：前缀 starts_with("127.0.0.1") 会把 127.0.0.11 一类环回
/// 异 IP 误判，host 段须全等比较。
fn listen_host_exact(listen: &str) -> Option<&str> {
    listen.rsplit_once(':').map(|(host, _)| host)
}

/// §5.2 排空超时兜底（审查 I-1）：SSE 长连接只能等自然结束，超时即放弃排空强退。
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// §5.2 第 1 步排空截止窗口（审查 I-1 提取）：遍历 run 注册表的活跃会话逐一执行取消
/// 动作，返回触达会话数。取消执行端参数化——生产装配传 AgentService::cancel 桥（serve
/// ⑩ 段），测试注入观测面直调断言取消可达。cluster 分支经同款转发（cancel_cluster_
/// active_sessions）保持单一实现。
pub(crate) async fn cancel_active_sessions(
    runs: &http_api::routes::RunRegistry,
    cancel: impl Fn(uuid::Uuid) -> futures::future::BoxFuture<'static, ()>,
) -> usize {
    let mut n = 0usize;
    for sid in runs.active_sessions() {
        cancel(sid).await;
        n += 1;
    }
    n
}

// ---------------------------------------------------------------------------
// goal 无人值守装配段（Task 9）：run store 工厂 + GoalLifecycle + worker spawn +
// GoalEventSink bus 实现 + REST 回读挂点。serve_solo / serve_cluster 同构调用
// [`assemble_goal_for_serve`]（防漂移），差异仅在 run store 后端选择。
// ---------------------------------------------------------------------------

/// bus 实现的 [`goal::GoalEventSink`]（装配段唯一 sink 实现）：`GoalUpdated` 单一
/// 变体经既有 session 通道转发（publish_session_event），**不落 session_events**——
/// goals 表是唯一事实源，前端重进经 GET 回读（goal 事件不进 session_events 的
/// 计划裁决；SSE 只走 GoalUpdated 变体，协议 v2）。
/// 同步 trait 契约 × bus 异步发布：spawn fire-and-forget（推送是旁路，失败仅 warn
/// 不中断编排；跨帧顺序不保证，最终一致以 goals 表 GET 回读为准）。
struct BusGoalSink {
    bus: bus::EventBus,
}

impl goal::GoalEventSink for BusGoalSink {
    fn on_goal_updated(&self, goal: &wire::dto::GoalSnapshot) -> AppResult<()> {
        let Ok(session_id) = uuid::Uuid::parse_str(&goal.session_id) else {
            return Err(util::AppError::Invalid(format!(
                "goal.session_id 非法 UUID：{}",
                goal.session_id
            )));
        };
        let bus = self.bus.clone();
        let event = wire::SseEvent::GoalUpdated { goal: goal.clone() };
        tokio::spawn(async move {
            if let Err(error) = bus.publish_session_event(session_id, event).await {
                tracing::warn!(error = %error, "GoalUpdated 发布失败（旁路推送不中断编排）");
            }
        });
        Ok(())
    }
}

/// 子 run 运行期快照节流推送面（评审 I-5）：goal worker pump 的工具事件（含
/// FunctionCall/FunctionResponse parts 的内核事件）挂 `SubagentRunning` 变体
/// 推送——claim 时点的 running 快照里子会话尚无工具事件（currentTool 必 None），
/// 整个运行期原无任何后续推送，卡片「当前: xxx」/「N 工具」/diffStats 静止到
/// waiting/finished 或 GET 回读。同子代理节流窗内只推一次（codec 行一轮多 parts
/// 折叠为一次快照）；统计面（toolCount/currentTool/diffStats）由 BusSubagentSink
/// 统一派生（与 REST 回读同源，I-2 全量循环拉全生效）。
struct SubagentProgressPush {
    launches: Arc<subagent::LaunchStore>,
    runs: Arc<dyn adk_core::DurableRunStore>,
    sink: Arc<dyn subagent::SubagentEventSink>,
    /// 同子代理两次推送最小间隔（工具事件粒度本身不高——1s 折叠足够 live 感）。
    min_interval: std::time::Duration,
    /// 每子代理上次推送时刻（进程内节流态——重启归零无害，推送面尽力而为）。
    last_push: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

impl SubagentProgressPush {
    /// 子会话轮工具事件 → 运行期快照节流推送（fire-and-forget——旁路推送不中断
    /// pump，BusSubagentSink 同款纪律）。
    fn push_if_due(&self, ctx: &goal::RunContext, event: &adk_core::Event) {
        // 子会话轮判别：session_id 带 `subagent-` 前缀（goal/notice 轮零命中）
        let Some(id) = ctx
            .session_id
            .as_deref()
            .and_then(|s| s.strip_prefix("subagent-"))
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        // 工具事件判别：FunctionCall/FunctionResponse parts 任一存在（文本/思考
        // /用量类事件不触发——推送面只挂工具链）
        let is_tool_event = event.llm_response.content.as_ref().is_some_and(|c| {
            c.parts.iter().any(|p| {
                matches!(
                    p,
                    adk_core::Part::FunctionCall { .. } | adk_core::Part::FunctionResponse { .. }
                )
            })
        });
        if !is_tool_event {
            return;
        }
        // 节流：窗内直接跳过（spawn 前判定——不发无效任务）
        {
            let mut last = self.last_push.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            if let Some(t) = last.get(id)
                && now.duration_since(*t) < self.min_interval
            {
                return;
            }
            last.insert(id.to_string(), now);
        }
        // 派生 record（launches+runs 事实源——BusSubagentSink::push 同款前置）再
        // 推 running 变体；快照统计在 sink 实现内统一派生
        let launches = self.launches.clone();
        let runs = self.runs.clone();
        let sink = self.sink.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let Some(row) = launches.get(&id).await.ok().flatten() else {
                tracing::warn!(subagent = %id, "launch 登记行缺失，运行期快照推送跳过");
                return;
            };
            let Ok(launch) = subagent::row_to_launch(&row) else {
                tracing::warn!(subagent = %id, "launch 行重建失败，运行期快照推送跳过");
                return;
            };
            let runs_list = runs
                .list(adk_core::RunFilter::default().session_id(launch.session_id()))
                .await
                .unwrap_or_default();
            let Some(record) = adk_core::SubagentRecord::from_runs(&launch, &runs_list) else {
                return;
            };
            sink.on_running(&record);
        });
    }
}

/// 无人值守轮事件转发 adapter（登记项 5）：goal worker pump 的原始内核事件 →
/// [`agent::translate::plan`] 翻译 → 只取工具过程/审批三类 SSE 变体
/// （ToolCallStarted/ToolCallFinished/ApprovalRequested）→ bus session 通道发布
/// ——与 attended 链 BusSink 同通道同事件形态，前端零改动。文本/用量/压缩类
/// 变体不转发（无人值守轮正文可视化以 goal 卡为主；文本增量转发需 per-run
/// 增量状态管理，后续按需扩展——登记 deviations）。plan 按事件独立调用（临时
/// deltas）：工具/审批类是终态事件，增量 push 语义对其无影响，临时状态零泄漏。
/// 转发失败错误上抛，由 goal worker notify 兜底（warn 不中断 run 生命周期）。
struct BusRunEventForwarder {
    bus: bus::EventBus,
    /// 子 run 运行期快照推送面（评审 I-5）——None = subagent 未装配零行为变化。
    progress: Option<SubagentProgressPush>,
    /// 产物抄送桥（F3 无人值守轮产物桥，登记项 F3）：Some 时 write/edit_file 成功
    /// 响应经 `bridge_tool_response` 抄送对象存储 → transcript 落 artifact 行 +
    /// `ArtifactCreated` 发布同通道（attended 链 BusSink 同款单一逻辑，同源防漂移）；
    /// None = 桥旁路（能力缺席不降级主事件流）。
    artifacts: Option<Arc<artifact::ArtifactService>>,
    /// 产物落库行写入面（抄送成功后 transcript `artifact` 行——回放侧产物卡同源）。
    transcript: transcript::TranscriptStore,
    /// 工具工作区根（抄送读文件锚——与 attended 链装配同源 [`tool_workspace_root`]）。
    workspace_root: std::path::PathBuf,
}

#[async_trait::async_trait]
impl goal::RunEventForwarder for BusRunEventForwarder {
    async fn on_event(&self, ctx: &goal::RunContext, event: &adk_core::Event) -> AppResult<()> {
        // 子 run 运行期快照节流推送（评审 I-5）——先于既有转发
        if let Some(progress) = &self.progress {
            progress.push_if_due(ctx, event);
        }
        // 会话定位（F2 分屏增流）：两类形态——
        // · 普通无人值守轮：session_id 为业务 UUID，三类变体发布到本会话频道；
        // · 子会话轮（`subagent-{uuid}` 前缀）：工具事件（ToolCallStarted/
        //   ToolCallFinished）发布到剥前缀后的**子会话频道**——分屏面板
        //   events/stream 订阅源（协议零扩展：变体族复用，寻址换频道）。文本/
        //   审批类不转发（无人值守轮正文可视化以 goal 卡为主、子会话审批经父
        //   频道 SubagentWaitingApproval 卡承载——面板只读不挂交互）。
        // · 两者皆非（缺/非法）：静默跳过（不可达路径防御）。
        let raw_session = ctx.session_id.as_deref().unwrap_or_default();
        let session_id = uuid::Uuid::parse_str(raw_session).ok();
        // 业务 UUID 解析失败才试子会话前缀形态（两类互斥——`subagent-{uuid}`）
        let Some(session_id) = session_id else {
            let Some(child) = raw_session
                .strip_prefix("subagent-")
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
            else {
                return Ok(());
            };
            return self.forward_child_tools(child, ctx, event).await;
        };
        let mut deltas = adk_core::EventTextDeltas::default();
        for outbound in agent::translate::plan(event, &ctx.run_id, &mut deltas, 0, None) {
            let Some(sse) = outbound.sse else {
                continue;
            };
            if !matches!(
                sse,
                wire::SseEvent::ToolCallStarted { .. }
                    | wire::SseEvent::ToolCallFinished { .. }
                    | wire::SseEvent::ApprovalRequested { .. }
            ) {
                continue;
            }
            // 产物桥摘取（F3）：write/edit_file 的成功响应（与 attended 链 BusSink
            // 同款判定——主事件先发布，抄送 spawn 在后；ArtifactCreated 经抄送完成
            // 后追加发布，总线序天然在工具完成事件之后——产物卡时序正确）
            let bridge_input = match (&self.artifacts, &sse) {
                (
                    Some(_),
                    wire::SseEvent::ToolCallFinished {
                        tool,
                        is_error,
                        response,
                        ..
                    },
                ) if matches!(tool.as_str(), "write_file" | "edit_file") => {
                    Some((tool.clone(), *is_error, response.clone()))
                }
                _ => None,
            };
            self.bus.publish_session_event(session_id, sse).await?;
            if let (Some(artifacts), Some((tool, is_error, response))) =
                (self.artifacts.as_ref(), bridge_input)
            {
                // 抄送归属（无人值守轮 input 恒带 tenant_id/owner——enqueue 侧
                // 写入；解析失败 = 契约外 run，桥旁路跳过）
                let Ok(tenant_id) =
                    uuid::Uuid::parse_str(ctx.tenant_id.as_deref().unwrap_or_default())
                else {
                    continue;
                };
                let Ok(owner_user_id) = uuid::Uuid::parse_str(&ctx.user_id) else {
                    continue;
                };
                let tool_ctx = artifact::ToolArtifactCtx {
                    tenant_id,
                    owner_user_id,
                    session_id: Some(session_id),
                    workspace_root: self.workspace_root.clone(),
                };
                let artifacts = artifacts.clone();
                let transcript = self.transcript.clone();
                let bus = self.bus.clone();
                // 抄送 fire-and-forget（产物是旁路——失败仅 warn 不影响 pump 与
                // 主事件流；阻塞等待会让事件泵串行吃文件读+对象写的时延）
                tokio::spawn(async move {
                    if let Some((artifact_ev, row)) = artifacts
                        .bridge_tool_response(&tool_ctx, &tool, is_error, &response)
                        .await
                    {
                        let mut rows = vec![row];
                        if let Err(error) = transcript.append(session_id, &mut rows).await {
                            tracing::warn!(error = %error, "产物落库行写入失败（回放兜底缺席）");
                        }
                        if let Err(error) = bus.publish_session_event(session_id, artifact_ev).await
                        {
                            tracing::warn!(error = %error, "ArtifactCreated 发布失败（旁路）");
                        }
                    }
                });
            }
        }
        Ok(())
    }
}

impl BusRunEventForwarder {
    /// 子会话轮工具事件转发（F2 分屏增流）：翻译后只取 ToolCallStarted/
    /// ToolCallFinished，发布到子会话频道（child）——分屏面板经 events/stream
    /// 订阅增量 upsert。与普通轮同款翻译调用（plan 按事件独立，临时状态零
    /// 泄漏）；发布失败上抛由 goal worker notify 兜底（warn 不中断 run）。
    async fn forward_child_tools(
        &self,
        child: uuid::Uuid,
        ctx: &goal::RunContext,
        event: &adk_core::Event,
    ) -> AppResult<()> {
        let mut deltas = adk_core::EventTextDeltas::default();
        for outbound in agent::translate::plan(event, &ctx.run_id, &mut deltas, 0, None) {
            let Some(sse) = outbound.sse else {
                continue;
            };
            if !matches!(
                sse,
                wire::SseEvent::ToolCallStarted { .. } | wire::SseEvent::ToolCallFinished { .. }
            ) {
                continue;
            }
            self.bus.publish_session_event(child, sse).await?;
        }
        Ok(())
    }
}

/// 子代理事件变体（BusSubagentSink 四回调共用发布路径的判别面）。
enum SubagentVariant {
    Started,
    Running,
    Waiting,
    Finished,
}

/// bus 实现的 [`subagent::SubagentEventSink`]（Task 5 装配段唯一 sink 实现）：
/// 四回调 → 快照映射（1024B clip）→ `publish_session_event`（**父会话**频道——
/// record.parent.session_id）fire-and-forget，**不落 session_events**——launches+
/// adk_runs 事实源，前端重进经 GET 回读（BusGoalSink 同款裁决；SSE 只走协议
/// v4/v6 变体族）。trait 同步契约 × launches 查询异步：spawn 内补 launch 行
/// （notify_parent/parent_session_id 快照源——SubagentRecord 无此二源）再发布
/// （失败仅 warn——旁路推送不中断编排）。
struct BusSubagentSink {
    bus: bus::EventBus,
    launches: Arc<subagent::LaunchStore>,
    /// 子会话事件读取面（后端联动批 5：快照 toolCount/currentTool/diffStats
    /// 统计派生——Arc 化共享跨 spawn）
    transcript: Arc<transcript::TranscriptStore>,
}

impl BusSubagentSink {
    /// 统一发布路径：spawn → launch 行补源 → 快照映射 → 变体构造 → 父会话频道。
    fn push(&self, record: &adk_core::SubagentRecord, variant: SubagentVariant) {
        let bus = self.bus.clone();
        let launches = self.launches.clone();
        let transcript = self.transcript.clone();
        let record = record.clone();
        tokio::spawn(async move {
            let Ok(session) = uuid::Uuid::parse_str(&record.parent.session_id) else {
                tracing::warn!(
                    subagent = %record.id,
                    parent = %record.parent.session_id,
                    "子代理事件父会话 id 非业务 UUID，推送跳过"
                );
                return;
            };
            let Some(row) = launches.get(&record.id).await.ok().flatten() else {
                tracing::warn!(subagent = %record.id, "launch 登记行缺失，子代理事件推送跳过");
                return;
            };
            let Ok(launch) = subagent::row_to_launch(&row) else {
                tracing::warn!(subagent = %record.id, "launch 行重建失败，子代理事件推送跳过");
                return;
            };
            // 子会话工具统计（后端联动批 5）：查询失败降级 None（快照其余字段
            // 不受影响——与 REST 回读同一派生函数）
            let stats =
                http_api::routes::subagents::subagent_tool_stats(&transcript, &record).await;
            let snapshot = http_api::routes::subagents::subagent_snapshot(&record, &launch, stats);
            let event = match variant {
                SubagentVariant::Started => wire::SseEvent::SubagentStarted { subagent: snapshot },
                SubagentVariant::Running => wire::SseEvent::SubagentRunning { subagent: snapshot },
                SubagentVariant::Waiting => {
                    wire::SseEvent::SubagentWaitingApproval { subagent: snapshot }
                }
                SubagentVariant::Finished => {
                    wire::SseEvent::SubagentFinished { subagent: snapshot }
                }
            };
            if let Err(error) = bus.publish_session_event(session, event).await {
                tracing::warn!(
                    error = %error,
                    subagent = %record.id,
                    "子代理事件发布失败（旁路推送不中断编排）"
                );
            }
        });
    }
}

impl subagent::SubagentEventSink for BusSubagentSink {
    fn on_started(&self, record: &adk_core::SubagentRecord) {
        self.push(record, SubagentVariant::Started);
    }

    fn on_running(&self, record: &adk_core::SubagentRecord) {
        self.push(record, SubagentVariant::Running);
    }

    fn on_waiting(&self, record: &adk_core::SubagentRecord) {
        self.push(record, SubagentVariant::Waiting);
    }

    fn on_finished(&self, record: &adk_core::SubagentRecord) {
        self.push(record, SubagentVariant::Finished);
    }
}

/// steering 聚合实现（Task 5，[`subagent::SessionSteerer`] 的装配面）：臂 1 无人
/// 值守活跃桥（[`subagent::SteerRegistry`]——goal worker RAII 注册的 Runner 直注）
/// → 臂 2 attended 活跃轮（`AgentService::steer`；`RunNotActive`（4101）视为
/// NoActiveRun）→ 均 miss 返回 NoActiveRun（host/notice 侧统一 Queued 兜底，
/// deviations ⑦）。两臂作用域互斥（无人值守轮不占 attended runtime、反之亦然），
/// 臂序仅影响可观测路径。身份三元组透传（launch.parent——app=租户 UUID 串）。
pub struct CompositeSteerer {
    registry: Arc<subagent::SteerRegistry>,
    agent: Arc<agent::AgentService>,
}

impl CompositeSteerer {
    /// 装配构造（registry 与 goal worker 活跃钩子共用同一实例——写读同桥）。
    pub fn new(registry: Arc<subagent::SteerRegistry>, agent: Arc<agent::AgentService>) -> Self {
        Self { registry, agent }
    }
}

#[async_trait::async_trait]
impl subagent::SessionSteerer for CompositeSteerer {
    async fn steer_if_active(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: &str,
        message: &str,
    ) -> subagent::SteerAttempt {
        // 臂 1：无人值守活跃桥（Delivered/Rejected 透传——仅 NoActiveRun 落臂 2）
        let bridged = self
            .registry
            .steer(app_name, user_id, session_id, message)
            .await;
        if !matches!(bridged, subagent::SteerAttempt::NoActiveRun) {
            return bridged;
        }
        // 臂 2：attended 活跃轮（AgentService::steer——身份须为业务库 UUID 三元组，
        // 非法串按 Rejected 留痕；RunNotActive 即无活跃 attended 轮）
        let (Ok(tenant), Ok(owner), Ok(session)) = (
            uuid::Uuid::parse_str(app_name),
            uuid::Uuid::parse_str(user_id),
            uuid::Uuid::parse_str(session_id),
        ) else {
            return subagent::SteerAttempt::Rejected(format!(
                "steer 身份非业务 UUID 三元组：{app_name}/{user_id}/{session_id}"
            ));
        };
        match self
            .agent
            .steer(tenant, owner, session, message.to_string())
            .await
        {
            Ok(steer_id) => subagent::SteerAttempt::Delivered { steer_id },
            Err(util::AppError::RunNotActive(_)) => subagent::SteerAttempt::NoActiveRun,
            Err(error) => subagent::SteerAttempt::Rejected(error.to_string()),
        }
    }
}

/// goal worker 活跃钩子组合（Task 5 装配产物）：`on_run_active` 先注册
/// [`subagent::SteerRegistry`]（Steered 桥——全部 run 注册，子轮/notice 轮/无人
/// 值守 goal 轮同桥），再委派标注钩子（notice run 的 agent_path 一次性窗口——
/// [`subagent::SubagentActivityHook`] 内部自判 source）；`on_run_inactive` 注销 +
/// clear 对称收尾（RAII Drop 全路径零遗漏）。
pub struct CompositeActivityHook {
    registry: Arc<subagent::SteerRegistry>,
    inner: Arc<subagent::SubagentActivityHook>,
}

impl CompositeActivityHook {
    /// 装配构造（registry 与 CompositeSteerer 共用同一实例——写读同桥）。
    pub fn new(
        registry: Arc<subagent::SteerRegistry>,
        inner: Arc<subagent::SubagentActivityHook>,
    ) -> Self {
        Self { registry, inner }
    }
}

impl goal::RunActivityHook for CompositeActivityHook {
    fn on_run_active(
        &self,
        session_id: &str,
        source: Option<&str>,
        runner: Arc<adk_runner::Runner>,
    ) {
        self.registry.register(session_id, runner.clone());
        self.inner.on_run_active(session_id, source, runner);
    }

    fn on_run_inactive(&self, session_id: &str) {
        self.registry.deregister(session_id);
        self.inner.on_run_inactive(session_id);
    }
}

/// 子代理装配产出句柄集（serve 填 http Inner.subagents 与 goal wiring；测试消费面）。
pub struct SubagentAssembly {
    /// 五方法宿主（attended/goal 双链 SubagentTools 与 REST 回读同源）。
    pub host: Arc<subagent::PlatformSubagentHost>,
    /// goal worker 活跃注册桥（CompositeActivityHook 写、CompositeSteerer 读）。
    pub registry: Arc<subagent::SteerRegistry>,
    /// launch 登记存储（REST 回读/装饰器派生/宿主 scope 查询共用）。
    pub launches: Arc<subagent::LaunchStore>,
    /// steering 聚合实现（host send 与 notice 投递共用）。
    pub steerer: Arc<dyn subagent::SessionSteerer>,
    /// 事件旁路 sink（BusSubagentSink——父会话频道 fire-and-forget）。
    pub sink: Arc<dyn subagent::SubagentEventSink>,
    /// 子会话事件读取面（后端联动批 5：快照工具统计派生——Arc 共享跨消费方）。
    pub transcript: Arc<transcript::TranscriptStore>,
    /// goal worker 注入的活跃钩子（registry 注册 + notice 标注组合）。
    pub activity_hook: Arc<dyn goal::RunActivityHook>,
    /// 子 run 本体存储（goal 装配共享传入——assemble_goal_for_serve 复用同一实例，
    /// 双池裁决防两套 adk_runs 连接）。
    pub runs: Arc<dyn adk_core::DurableRunStore>,
    /// notice report 截断上限（wiring 透传）。
    pub notice_max_chars: usize,
    /// 孤儿清理任务句柄（select shutdown 退——serve 排空后限时收割）。
    pub sweeper: tokio::task::JoinHandle<()>,
}

impl SubagentAssembly {
    /// goal 装配接线切片（`GoalAssemblyInput.subagent`——worker hook + sink 装饰器
    /// 注入面）。
    #[must_use]
    pub fn wiring(&self) -> SubagentWiring {
        SubagentWiring {
            activity_hook: self.activity_hook.clone(),
            launches: self.launches.clone(),
            runs: self.runs.clone(),
            steerer: self.steerer.clone(),
            sink: self.sink.clone(),
            notice_max_chars: self.notice_max_chars,
        }
    }

    /// http Inner.subagents 运行时挂点（REST 回读）。
    pub fn runtime(&self) -> http_api::routes::subagents::SubagentRuntime {
        http_api::routes::subagents::SubagentRuntime {
            host: self.host.clone(),
            launches: self.launches.clone(),
            // 快照统计面（后端联动批 5：REST 回读与 SSE 推送同一派生函数）
            transcript: Some(self.transcript.clone()),
        }
    }
}

/// [`assemble_goal`] 的子代理接线切片（装配产物 → goal worker 注入面）：Some 时
/// worker 构造带 activity hook 且 outcome sink 换 `SubagentOutcomeSink` 装饰器
/// （Task 3 产物接线上场）；None = kill switch/未装配（goal 行为零变化）。
#[derive(Clone)]
pub struct SubagentWiring {
    /// worker 活跃钩子（registry 注册 + notice 标注组合）。
    pub activity_hook: Arc<dyn goal::RunActivityHook>,
    /// launch 登记存储（装饰器派生 record）。
    pub launches: Arc<subagent::LaunchStore>,
    /// 子 run 本体存储（运行期快照推送的 record 派生源——评审 I-5）。
    pub runs: Arc<dyn adk_core::DurableRunStore>,
    /// steering 聚合（notice 投递 Steered 臂）。
    pub steerer: Arc<dyn subagent::SessionSteerer>,
    /// 事件旁路 sink（装饰器 on_finished/on_approval_held 后置臂）。
    pub sink: Arc<dyn subagent::SubagentEventSink>,
    /// notice report 段截断上限。
    pub notice_max_chars: usize,
}

/// [`assemble_subagent`] 输入（字段全为 pub 类型：serve 两分支与测试同构消费）。
pub struct SubagentAssemblyInput<'a> {
    /// kill switch 总开关（`cfg.subagent`——false 全链零装配）。
    pub section: &'a config::SubagentSection,
    pub db: Arc<db_core::Database>,
    /// 子 run 本体存储（与 goal 装配共享同一实例——调用方经
    /// [`connect_run_store_for_profile`] 或测试自备构造）。
    pub runs: Arc<dyn adk_core::DurableRunStore>,
    /// 事件旁路总线（BusSubagentSink 消费——父会话频道 fire-and-forget）。
    pub bus: bus::EventBus,
    /// 子会话 get-or-create + 标注通道（DbSessionService 具体类型——标注钩子消费）。
    pub sessions: Arc<session_store::DbSessionService>,
    /// 对象存储（fork 复制臂 transcript 构造源——TranscriptStore 不可 Clone，
    /// host 持独立实例，与 sessions 内部实例分离）。
    pub storage: storage::ObjectStorage,
    /// goal worker 活跃注册桥（CompositeActivityHook 写、CompositeSteerer 读）。
    pub registry: Arc<subagent::SteerRegistry>,
    /// steering 聚合实现（生产 = CompositeSteerer(registry, agent)；测试可注假件）。
    pub steerer: Arc<dyn subagent::SessionSteerer>,
}

/// 子代理装配（SubagentSection.enabled 才启用；disabled 时全链零装配返回 None、
/// capabilities 不带 subagent——kill switch 三断面：host 不建/槽空零工具注入/
/// capabilities 不上报，sweeper 不 spawn）。
///
/// 装配链：validate（配置死路 fail-fast）→ LaunchStore → BusSubagentSink →
/// PlatformSubagentHost → CompositeActivityHook（registry 注册 + notice 标注）→
/// 孤儿清理 sweeper spawn。
///
/// # Errors
///
/// SubagentSection 校验失败（`max_depth > 1` 配置死路）透传。
pub async fn assemble_subagent(
    input: SubagentAssemblyInput<'_>,
    shutdown: CancellationToken,
) -> AppResult<Option<SubagentAssembly>> {
    if !input.section.enabled {
        tracing::info!(
            "subagent 未启用（SubagentSection.enabled=false），全链零装配（kill switch）"
        );
        return Ok(None);
    }
    input.section.validate()?;
    let launches = Arc::new(subagent::LaunchStore::new(input.db.as_ref().clone()));
    // 快照统计面 transcript（后端联动批 5：独立实例惯例——同 db/storage 句柄
    // 数据互见）
    let stats_transcript = Arc::new(transcript::TranscriptStore::new(
        input.db.as_ref().clone(),
        input.storage.clone(),
    ));
    let sink: Arc<dyn subagent::SubagentEventSink> = Arc::new(BusSubagentSink {
        bus: input.bus,
        launches: launches.clone(),
        transcript: stats_transcript.clone(),
    });
    // fork 复制臂 transcript（TranscriptStore 不可 Clone 惯例——host 独立实例，
    // 与 sessions 内部实例分离；同一 db 句柄 + 同后端数据互见）
    let transcript = Arc::new(transcript::TranscriptStore::new(
        input.db.as_ref().clone(),
        input.storage.clone(),
    ));
    let host = Arc::new(subagent::PlatformSubagentHost::new(
        input.runs.clone(),
        transcript,
        input.sessions.clone() as Arc<dyn adk_session::SessionService>,
        launches.clone(),
        input.section.clone(),
        input.steerer.clone(),
        sink.clone(),
    ));
    // goal worker 活跃钩子组合（registry 注册 + notice 标注——Task 3 hook 转发；
    // notice run 的子代理 id 经 run input source 内嵌串传递，无共享内存板）
    let activity_hook: Arc<dyn goal::RunActivityHook> = Arc::new(CompositeActivityHook {
        registry: input.registry.clone(),
        inner: Arc::new(subagent::SubagentActivityHook::new(input.sessions.clone())),
    });
    // 孤儿清理 sweeper（周期任务：select shutdown 退；失败 log 退避不崩循环）
    let sweeper = spawn_orphan_sweeper(
        launches.clone(),
        input.runs.clone(),
        input.section.orphan_ttl_secs,
        input.section.sweep_interval_secs,
        shutdown,
    );
    tracing::info!(
        queue = %input.section.queue,
        max_running = input.section.max_running,
        "subagent 装配完成"
    );
    Ok(Some(SubagentAssembly {
        host,
        registry: input.registry.clone(),
        launches,
        steerer: input.steerer.clone(),
        sink,
        transcript: stats_transcript.clone(),
        activity_hook,
        runs: input.runs.clone(),
        notice_max_chars: input.section.notice_max_chars,
        sweeper,
    }))
}

/// 孤儿清理单轮（Task 5）：created_at 超 `ttl_secs` 的登记行逐行复核——runs 空
/// （enqueue 前崩溃残条）→ delete 释放幂等键；runs 非空（含全终态）保留——runs 是
/// 历史审计面，派生视图天然一致无状态漂移可清理（注释留痕）。返回清理条数。
///
/// # Errors
///
/// store 查询/删除失败透传（sweeper 循环侧 log 退避）。
pub async fn sweep_orphan_launches(
    launches: &subagent::LaunchStore,
    runs: &dyn adk_core::DurableRunStore,
    ttl_secs: u64,
) -> AppResult<usize> {
    // ttl 防御回退不得越过 chrono Duration 自身界：原写法 u64→i64 失败回退
    // i64::MAX 秒，回退值本身触发 Duration::seconds 越界 panic（防御值炸防御）。
    // 钳到远超任何现实 ttl 的大值（≈2.9 万年，语义=永不清理）
    let secs = i64::try_from(ttl_secs).unwrap_or(i64::MAX / 10_000);
    let cutoff = chrono::Utc::now() - chrono::Duration::seconds(secs);
    let rows = launches.list_older_than(cutoff).await?;
    let mut swept = 0usize;
    for row in rows {
        let Ok(launch) = subagent::row_to_launch(&row) else {
            tracing::warn!(id = %row.id, "launch 行重建失败，sweeper 跳过（不删——防误清）");
            continue;
        };
        let child_runs = runs
            .list(adk_core::RunFilter::default().session_id(launch.session_id()))
            .await
            .map_err(|error| util::AppError::Upstream(format!("sweeper runs 查询失败：{error}")))?;
        if child_runs.is_empty() {
            launches.delete(&row.id).await?;
            swept += 1;
        }
    }
    Ok(swept)
}

/// 孤儿清理周期任务（`sweep_interval_secs` 周期 + select shutdown 退；失败 log
/// 退避不崩循环——清理是幂等任务，下轮重试）。
fn spawn_orphan_sweeper(
    launches: Arc<subagent::LaunchStore>,
    runs: Arc<dyn adk_core::DurableRunStore>,
    orphan_ttl_secs: u64,
    sweep_interval_secs: u64,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(sweep_interval_secs.max(1)));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => match sweep_orphan_launches(
                    &launches,
                    runs.as_ref(),
                    orphan_ttl_secs,
                )
                .await
                {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(swept = n, "孤儿 launch 登记清理完成"),
                    Err(error) => {
                        tracing::warn!(error = %error, "孤儿清理轮失败（退避重试不崩循环）");
                    }
                },
            }
        }
    })
}

/// goal 装配产出句柄集（serve 填充 http Inner.goal 与后台收割；测试消费面）。
pub struct GoalAssembly {
    /// 生命周期编排门面（start_goal/resume_goal 入口 + RunOutcomeSink 分派落点）。
    pub lifecycle: Arc<goal::GoalLifecycle>,
    /// goals 表读写门面（REST 回读 + 测试断言）。
    pub store: Arc<goal::GoalStore>,
    /// http Inner.goal 运行时挂点（store+lifecycle 组合）。
    pub runtime: http_api::routes::goals::GoalRuntime,
    /// worker 任务句柄（`workers` 个；关停协作——run_loop 全路径 select shutdown
    /// 随 token 取消退出自退，serve 排空后经 [`join_goal_workers`] 限时收割）。
    pub workers: Vec<tokio::task::JoinHandle<()>>,
    /// runs 事实源（scheduler 驱动 fire 生产者同实例——驱动接线消费，流程测试
    /// 发现 #6 配套暴露）。
    pub runs: Arc<dyn adk_core::DurableRunStore>,
}

/// [`assemble_goal`] 输入（字段全为 pub 类型：serve 两分支与测试同构消费）。
pub struct GoalAssemblyInput<'a> {
    pub cfg: &'a config::AppConfig,
    pub db: Arc<db_core::Database>,
    pub storage: storage::ObjectStorage,
    pub bus: bus::EventBus,
    /// DurableRunStore（solo 独立文件 / cluster 共享库——调用方经
    /// [`connect_run_store_for_profile`] 或测试自备构造）
    pub runs: Arc<dyn adk_core::DurableRunStore>,
    /// Runner 解析源（组织基座 Task 3.3）：按 run 身份解析当轮 Runner；生产面
    /// [`TeamRunnerProvider`]（租户默认模型 + 团队工具集），测试注入
    /// FactoryRunnerProvider 包 ScriptedLlm 替身
    pub runner_provider: Arc<dyn goal::RunnerProvider>,
    /// 原生审批服务（审批链原生化对齐）：Some 时 worker 每轮 RunConfig 接入
    /// （`with_approval_service`）。装配侧从 approval gate 取（init 后视图）；
    /// None = 测试直构等未装配形态（worker 走 runner 级 store 单轨）。
    pub approval_service: Option<Arc<dyn adk_core::ApprovalService>>,
    /// 治理审计挂点（对账裁定项二）：Some 时 worker 每轮 RunConfig.audit 接入
    /// （`with_audit`）——无人值守轮 governed path 自动记录工具/审批决定落
    /// audit_logs 表。None = 测试直构等未装配形态（审计旁路）。
    pub audit: Option<adk_core::audit_log::AuditTrail>,
    /// 子代理装配接线（Task 5）：Some 时 worker 构造带 activity hook（registry
    /// 注册 + notice 标注）且 outcome sink 换 `SubagentOutcomeSink` 装饰器（Task 3
    /// 产物接线上场）；None = kill switch/未装配（goal 行为零变化）。
    pub subagent: Option<SubagentWiring>,
    /// 产物抄送桥材料（F3 无人值守轮产物桥）：Some 时 forwarder 对 write/edit_file
    /// 成功响应抄送对象存储并下发 `ArtifactCreated`（与 attended 链 BusSink 同款
    /// `bridge_tool_response` 单一逻辑）；None = 桥旁路（既有行为——能力缺席不
    /// 降级主事件流）。
    pub artifacts: Option<Arc<artifact::ArtifactService>>,
}

/// goal 装配（GoalSection.enabled 才启用；disabled 时全链零装配返回 None、
/// capabilities 不带 goal）。
///
/// 装配链：from_section 换算（配置非法 fail-fast——人为错误显式失败）→
/// GoalStore/DbSessionService → BusGoalSink → GoalLifecycle → workers 个
/// GoalWorker spawn。**硬要求③（Task 8 备查防漂移）**：worker 与 lifecycle 从
/// 同一 `GoalWorkerConfig` 实例 clone 分发——两侧 cfg 永不分叉。
///
/// 【cluster 节点归属语义（goal P2 Task 6；D9 双租约划界）】两分支（serve_solo /
/// serve_cluster）经 [`assemble_goal_for_serve`] 同构调用本函数，goal 装配面与
/// profile 无关——差异只在 run store 后端（solo 独立 SQLite 文件 / cluster 共享
/// 库 PG，见 [`connect_run_store_for_profile`]）。集群形态下 goal worker 的节点
/// 归属：
/// - goal 无人值守轮不走 AgentService、不 acquire 会话租约（`AgentDeps.leases` /
///   `NodeScopedSessionLease` 只服务 attended run，划界注释见 cluster_setup.rs）；
///   执行权由 `adk_runs` 行内 lease 管跨节点 claim（单赢家 + epoch fencing）。
/// - 任意节点的 goal worker 都可认领任意会话的无人值守轮，与会话 assignment
///   无关；同会话 attended run（持会话租约）与无人值守轮可并存——不同租约域
///   互不阻塞（`concurrency_key` 串行只约束 run 层不并发双跑）。
/// - goals 表不带任何租约列；goal worker 与会话租约域零交集。
///
/// 回归锁：cluster_setup_test::goal_unattended_run_does_not_acquire_session_lease
/// （cluster feature 面）。
///
/// # Errors
///
/// GoalSection 非法（from_section 硬校验）或 worker 构造失败透传。
pub async fn assemble_goal(
    input: GoalAssemblyInput<'_>,
    shutdown: CancellationToken,
) -> AppResult<Option<GoalAssembly>> {
    let Some(section) = input.cfg.goal.as_ref().filter(|g| g.enabled) else {
        tracing::info!("goal 未启用（GoalSection.enabled=false），全链零装配");
        return Ok(None);
    };
    let worker_cfg = goal::GoalWorkerConfig::from_section(section)?;
    // 原生审批服务注入（审批链原生化对齐）：worker 每轮 RunConfig 接入——
    // governed 停靠自动入箱 + 恢复扫描命中原生决策面
    let worker_cfg = match input.approval_service.clone() {
        Some(service) => worker_cfg.with_approval_service(service),
        None => worker_cfg,
    };
    // 治理审计注入（对账裁定项二）：worker 每轮 RunConfig.audit 接入——无人值守
    // 轮工具/审批决定自动落 audit_logs 表
    let worker_cfg = match input.audit.clone() {
        Some(trail) => worker_cfg.with_audit(trail),
        None => worker_cfg,
    };
    // 子代理接线（Task 5）：worker 构造带活跃钩子（registry 注册 + notice 标注
    // ——装饰器/宿主 Steered 臂依赖此注册桥）；None = 零挂钩（既有行为不变）
    let worker_cfg = match input.subagent.as_ref() {
        Some(w) => worker_cfg.with_activity_hook(w.activity_hook.clone()),
        None => worker_cfg,
    };
    let store = Arc::new(goal::GoalStore::new(input.db.as_ref().clone()));
    let sessions = Arc::new(session_store::DbSessionService::new(
        input.db.as_ref().clone(),
        transcript::TranscriptStore::new(input.db.as_ref().clone(), input.storage.clone()),
    ));
    let sink: Arc<dyn goal::GoalEventSink> = Arc::new(BusGoalSink {
        bus: input.bus.clone(),
    });
    let lifecycle = Arc::new(goal::GoalLifecycle::new(
        store.clone(),
        input.runs.clone(),
        sessions.clone(),
        sink,
        worker_cfg.clone(),
    ));
    // outcome sink：子代理接线时换 Task 3 装饰器上线（五回调先委派 lifecycle——
    // goal 记账/连击语义零变化；on_finished/on_approval_held 后置 subagent 臂：
    // SSE 三变体推送 + notice 投递）；None = 裸 lifecycle（既有形态）
    let outcome_sink: Arc<dyn goal::RunOutcomeSink> = match input.subagent.as_ref() {
        Some(w) => Arc::new(subagent::SubagentOutcomeSink::new(
            lifecycle.clone(),
            w.launches.clone(),
            input.runs.clone(),
            w.steerer.clone(),
            w.sink.clone(),
            sessions.clone(),
            w.notice_max_chars,
            worker_cfg.queue.clone(),
        )),
        None => lifecycle.clone(),
    };
    // 登记项 5：无人值守轮 SSE 转发通道注入（bus adapter——工具过程/审批三类变体
    // 经 translate 翻译后推 session 通道，前端在同一 SSE 流看到无人值守轮执行过程；
    // lifecycle 侧 cfg 不带 forwarder——pump 只在 worker，运行参数不分派两份）。
    // 评审 I-5：subagent 已装配时挂运行期快照节流推送面（子会话轮工具事件 →
    // SubagentRunning 快照——currentTool 运行期 live 更新）
    // F3：产物抄送桥挂无人值守轮 forwarder（artifacts 装配面带——attended 链
    // BusSink 同款 bridge_tool_response 单一逻辑；缺席 None = 桥旁路）
    let forwarder: Arc<dyn goal::RunEventForwarder> = Arc::new(BusRunEventForwarder {
        bus: input.bus.clone(),
        progress: input.subagent.as_ref().map(|w| SubagentProgressPush {
            launches: w.launches.clone(),
            runs: w.runs.clone(),
            sink: w.sink.clone(),
            min_interval: std::time::Duration::from_secs(1),
            last_push: std::sync::Mutex::new(std::collections::HashMap::new()),
        }),
        artifacts: input.artifacts.clone(),
        transcript: transcript::TranscriptStore::new(
            input.db.as_ref().clone(),
            input.storage.clone(),
        ),
        workspace_root: tool_workspace_root(),
    });
    let worker_cfg = worker_cfg.with_event_forwarder(forwarder);
    let mut workers = Vec::with_capacity(usize::try_from(section.workers).unwrap_or(1));
    for i in 0..section.workers {
        // 多 worker 区分租约持有者（单 worker 保留 from_section 自动生成标识）
        let cfg = if section.workers > 1 {
            worker_cfg
                .clone()
                .with_worker_id(format!("{}-{i}", worker_cfg.worker_id))
        } else {
            worker_cfg.clone()
        };
        let worker = goal::GoalWorker::new(
            input.runs.clone(),
            sessions.clone() as Arc<dyn adk_session::SessionService>,
            input.runner_provider.clone(),
            outcome_sink.clone(),
            cfg,
        )?;
        let token = shutdown.clone();
        workers.push(tokio::spawn(async move {
            if let Err(error) = worker.run_loop(token).await {
                tracing::warn!(error = %error, "goal worker 循环异常退出");
            }
        }));
    }
    tracing::info!(
        workers = workers.len(),
        queue = %worker_cfg.queue,
        "goal 无人值守装配完成"
    );
    Ok(Some(GoalAssembly {
        lifecycle: lifecycle.clone(),
        store: store.clone(),
        runtime: http_api::routes::goals::GoalRuntime { store, lifecycle },
        workers,
        runs: input.runs.clone(),
    }))
}

/// scheduler 触发层驱动接线（流程测试发现 #6）：SchedulerDriver 实现完整但
/// serve 从未 spawn——schedules 建得进、永不触发。goal/scheduler 共享中性队列
/// "tasks"（同 worker 消费），driver 是该队列的 fire 生产者，runs 取 goal 装配
/// 同实例（同源防漂移）。关停协作：run_loop select token 自退（sweeper 同款，
/// 不设 join 句柄——tick 幂等 advance CAS，中断无副作用）。
fn spawn_scheduler_driver(
    cfg: &config::AppConfig,
    schedules: Option<Arc<dyn adk_core::ScheduleStore>>,
    runs: Option<Arc<dyn adk_core::DurableRunStore>>,
    shutdown: CancellationToken,
) {
    let Some(schedules) = schedules.filter(|_| cfg.scheduler.enabled) else {
        // 静默 return 补 warn（终审 M1 登记）：store 缺席或 kill switch 关时
        // schedules 建得进但永不 fire——排障「为何不触发」有据可查
        tracing::warn!(
            enabled = cfg.scheduler.enabled,
            "scheduler driver 未 spawn：schedules store 缺席或 scheduler.enabled=false"
        );
        return;
    };
    let Some(runs) = runs else {
        // 静默 return 补 warn（终审 M1 登记）：goal 未启用/装配降级时 fire 进
        // 无人消费队列的静默死链面收口
        tracing::warn!("scheduler driver 未 spawn：goal runs 缺席（goal 未启用或装配降级）");
        return;
    };
    let driver = scheduler::SchedulerDriver::new(
        schedules,
        runs,
        scheduler::SchedulerDriverConfig::new(
            cfg.scheduler.queue.clone(),
            std::time::Duration::from_millis(cfg.scheduler.poll_interval_ms),
            cfg.scheduler.catch_up_limit,
        ),
    );
    tokio::spawn(async move {
        driver.run_loop(shutdown).await;
    });
    tracing::info!(
        queue = %cfg.scheduler.queue,
        poll_interval_ms = cfg.scheduler.poll_interval_ms,
        "scheduler 驱动循环已接线（fire 生产者）"
    );
}

/// 按 profile 选择 run store 后端（Task 5 双池裁决）：
/// - solo：数据目录独立 SQLite 文件 `adk-runs.db`（sea_orm 池与 sqlx 池物理隔离，
///   零共池串行化开销）；数据目录解析与 cluster_setup 同口径（ADK_DATA_DIR / ./data）。
/// - cluster：共享库 URL（PG，MVCC 多写并发；`goal/postgres` feature 由 cluster
///   链透传开启）。
///
/// infra 缺口 fail-fast（连接/迁移失败透传——run store 缺席则 goal 全链不可用，
/// 静默降级会造成 enqueue 成功但永无人认领的死链）。
async fn connect_run_store_for_profile(
    cfg: &config::AppConfig,
) -> AppResult<Arc<dyn adk_core::DurableRunStore>> {
    match cfg.profile {
        config::Profile::Solo => {
            let dir = std::env::var("ADK_DATA_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::path::PathBuf::from("./data"));
            std::fs::create_dir_all(&dir)
                .map_err(|e| util::AppError::Internal(format!("数据目录创建失败：{e}")))?;
            let url = format!(
                "sqlite://{}/adk-runs.db?mode=rwc",
                dir.display().to_string().replace('\\', "/")
            );
            goal::run_store_factory::connect_run_store(
                &url,
                goal::run_store_factory::RunStoreKind::Sqlite,
            )
            .await
        }
        config::Profile::Cluster => {
            let dsn = cfg
                .database
                .as_ref()
                .map(|d| d.dsn.clone())
                .ok_or_else(|| {
                    util::AppError::Invalid(
                        "cluster 配置缺 [database]，run store 无共享库 URL".into(),
                    )
                })?;
            goal::run_store_factory::connect_run_store(
                &dsn,
                goal::run_store_factory::RunStoreKind::Postgres,
            )
            .await
        }
    }
}

/// 生产 goal Runner 解析源（组织基座 Task 3.3——替代固定工厂）：按 run 身份
/// 解析当轮 Runner。模型按租户+会话三级解析（request None → 会话设置 → 租户
/// 全局默认），工具集走 TeamToolsetSource 按 run 团队惰性装配（缓存归 worker
/// ——身份缓存命中不重入；miss 一次全量构建，语义对齐原"每 worker 独建"）。
/// app_name 即租户（平台身份约定 `app_name = tenant_id`，lifecycle enqueue
/// NewRun.app_name 同源）。
///
/// 对齐点（与 agent::builder 的 attended 装配同构；原工厂闭包体逐段平移）：
/// - LlmAgent：agent_name "root" / instruction 与 AgentService 同款 / 团队工具面 /
///   max_iterations 8 / tool_timeout 60s / FC-FR 归一化回调 / SoftFinishAgent 软收尾；
/// - Runner：app_name = run 身份租户 / PlatformHooks / intra+context 压缩档 /
///   durable_run_store（Runner::interrupt 直通 request_cancel 的前提）/
///   approval_store（无人值守轮审批 hold 通道）/
///   **action_ledger（恢复轮回填悬空工具调用的数据源——ledger 缺失恢复轮不回填，
///   生产 InMemory 起步，重启丢失回填能力降级为 outcome_unknown 摘要，登记 deviations）**。
struct TeamRunnerProvider {
    resolver: Arc<llm::ModelResolver>,
    tools: Arc<dyn agent::ToolsetSource>,
    db: db_core::Database,
    runs: Arc<dyn adk_core::DurableRunStore>,
    ledger: Arc<dyn adk_core::ActionLedger>,
    approval_gate: Arc<dyn adk_core::ApprovalStore>,
    window_slot: agent::SharedWindowSlot,
    sessions: Arc<session_store::DbSessionService>,
    /// 统一提示词框架预组装成品（装配期 compose 一次——含 env 探测 await）
    goal_base_instruction: String,
    approval_hint: Option<&'static str>,
    subagent: Option<Arc<dyn adk_core::SubagentHost>>,
    /// 子代理四工具策略审批门（G2 goal 链）：与 attended 链同一 `GatedTool`（Subagent 域）。
    subagent_policy_gate: Arc<approval::ApprovalGateImpl>,
}

#[async_trait::async_trait]
impl goal::RunnerProvider for TeamRunnerProvider {
    async fn runner_for(&self, run: &goal::RunIdentity<'_>) -> AppResult<Arc<adk_runner::Runner>> {
        // 身份解析（平台身份约定）：app_name → 租户；session_id → 会话行（团队
        // 归属 + 模型三级解析的会话档入参）。非法身份按 Invalid 拒（run 放弃轮）
        let tenant = uuid::Uuid::parse_str(run.app_name).map_err(|error| {
            util::AppError::Invalid(format!("goal run app_name 非租户 UUID：{error}"))
        })?;
        let session_uuid = uuid::Uuid::parse_str(run.session_id).map_err(|error| {
            util::AppError::Invalid(format!("goal run session_id 非法：{error}"))
        })?;
        // 团队归属：sessions 行 team_id（enqueue 侧预建——缺行按 Invalid 拒）
        let session_row = db_entities::sessions::Entity::find_by_id(session_uuid)
            .one(self.db.conn())
            .await
            .map_err(|e| util::AppError::Database(e.to_string()))?
            .ok_or_else(|| {
                util::AppError::Invalid(format!(
                    "goal run 会话行缺失：{session_uuid}（无人值守 run 必绑既有会话）"
                ))
            })?;
        let team_id = session_row.team_id;
        // 会话 settings.thinkingLevel 接通无人值守 goal/scheduler 链（④）：typed
        // effort 预置 client 默认并经 before_model_callback 每次模型请求下发
        let thinking_plan =
            agent::thinking::thinking_plan_from_settings(session_row.settings.as_ref());
        let thinking_effort = thinking_plan.request_effort();
        // 模型三级解析（会话设置优先、租户默认兜底）——模型缺口 run 时透出
        let resolved = self
            .resolver
            .resolve(tenant, None, session_uuid)
            .await
            .map_err(|error| {
                util::AppError::Invalid(format!(
                    "goal 生产 runner 模型解析失败（run 租户需先配置默认模型）：{error}"
                ))
            })?;
        let model = llm::ProviderFactory::build_with_thinking_plan(&resolved, thinking_plan)
            .map_err(|_| util::AppError::Invalid("goal 模型 provider 构造失败".into()))?;
        let window = resolved.context_window;
        // 团队工具集（Task 3.2 源——全局面 + 该团队 MCP/skill 惰性装配产物）
        let team_tools = self.tools.tools_for(team_id, tenant).await?;
        // 动态窗口槽写入（best-practices §3.6，与 AgentService::assemble 同款）
        agent::write_window_slot(
            &self.window_slot,
            agent::WindowSeed {
                context_window: window,
                model_id: resolved.model_id,
            },
        );
        // instruction 组装（无人值守语义段）：基础指令 + 审批双档语义 + 子代理
        // 委托纪律（与原生产工厂同源——模型可见文本英文，fff7bf5 用户拍板）
        let mut instruction = self.goal_base_instruction.clone();
        if let Some(hint) = self.approval_hint {
            instruction.push_str("\n\n");
            instruction.push_str(hint);
        }
        if self.subagent.is_some() {
            instruction.push_str("\n\n");
            instruction.push_str(agent::prompts::SUBAGENT_HINTS);
        }
        let mut builder = adk_agent::LlmAgentBuilder::new("root")
            .model(model.clone() as Arc<dyn adk_core::Llm>)
            .instruction(instruction)
            .toolset(team_tools.toolset.clone())
            .max_iterations(8)
            .tool_timeout(std::time::Duration::from_secs(60));
        // 子代理四工具注入（subagent P3 Task 4，goal 链）：与 attended 链同一
        // SubagentTools 源，并包同一 `GatedTool`（Subagent 域）接三档策略门——
        // Ask 经 hold_or_take_decision 挂 tool_confirmation → 本 worker 记
        // AwaitingApproval checkpoint 并 parked 停靠（goal worker 事件消费既有链）
        if let Some(host) = &self.subagent {
            let raw = adk_agent::subagents::SubagentTools::new(host.clone()).tools();
            let gated = tools::gating::wrap_tools(
                raw,
                Some(self.subagent_policy_gate.clone() as Arc<dyn tools::gating::PolicyGate>),
                tools::gating::GatingDomain::Subagent,
            );
            for t in gated {
                builder = builder.tool(t);
            }
        }
        if let Some(effort) = thinking_effort {
            builder = builder
                .before_model_callback(agent::thinking::effort_before_model_callback(effort));
        }
        let agent = builder
            // 请求级 FC/FR 配对归一化（best-practices §2.4，与 attended 同款）
            .before_model_callback(Box::new(|_ctx, mut request| {
                Box::pin(async move {
                    agent::normalize_function_pairs(&mut request.contents);
                    Ok(adk_core::callbacks::BeforeModelResult::Continue(request))
                })
            }))
            // 审批拒绝原因回灌模型（与 attended 同一回调口径）
            .on_tool_error(agent::hooks::approval_tool_error_callback())
            .build()
            .map_err(|e| {
                util::AppError::Internal(format!("LlmAgent 构造失败：{} {}", e.code, e.message))
            })?;
        // 软收尾 wrapper（best-practices §2.2）：超限/空轮体面终答保上下文价值
        let agent: Arc<dyn adk_core::Agent> =
            agent::SoftFinishAgent::wrap(Arc::new(agent), model.clone() as Arc<dyn adk_core::Llm>)?;
        let run_config = adk_core::RunConfig {
            invocation_hooks: vec![Arc::new(agent::PlatformHooks::new())],
            ..adk_core::RunConfig::default()
        };
        Ok(Arc::new(
            adk_runner::Runner::builder()
                .app_name(run.app_name)
                .agent(agent)
                .session_service(self.sessions.clone() as Arc<dyn adk_session::SessionService>)
                .run_config(run_config)
                .intra_compaction_config(agent::compaction::build_intra(10, 3))
                .context_compaction(agent::compaction::build_context(
                    usize::try_from(window.saturating_mul(9) / 10).unwrap_or(usize::MAX),
                    3,
                ))
                .durable_run_store(self.runs.clone())
                .approval_store(self.approval_gate.clone())
                .action_ledger(self.ledger.clone())
                .build()
                .map_err(|e| {
                    util::AppError::Internal(format!("Runner 构造失败：{} {}", e.code, e.message))
                })?,
        ))
    }
}

/// 子代理 serve 装配入口（serve_solo / serve_cluster 同构调用，防漂移）：
/// enabled 判定（kill switch——false 零装配连 run store 都不连）→ run store 连接
/// （SubagentAssembly.runs 携出，goal 装配共享传入）→ CompositeSteerer（registry
/// 与 agent attended 臂聚合）→ [`assemble_subagent`] → 宿主槽回填（attended 链
/// run 装配段读槽——首次 run 前生效）。
///
pub(crate) async fn assemble_subagent_for_serve(
    cfg: &config::AppConfig,
    db: &Arc<db_core::Database>,
    ds: &DomainServices,
    shutdown: CancellationToken,
) -> AppResult<Option<SubagentAssembly>> {
    if !cfg.subagent.enabled {
        return Ok(None);
    }
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.as_ref().clone(),
        transcript::TranscriptStore::new(db.as_ref().clone(), ds.storage.clone()),
    ));
    let registry = Arc::new(subagent::SteerRegistry::new());
    let steerer: Arc<dyn subagent::SessionSteerer> =
        Arc::new(CompositeSteerer::new(registry.clone(), ds.agent.clone()));
    // run store：infra 缺口 fail-fast（缺口则子 run enqueue 死链——与 goal 装配
    // 同口径；SubagentAssembly.runs 携出供 goal 装配共享）
    let runs = connect_run_store_for_profile(cfg).await?;
    let assembly = assemble_subagent(
        SubagentAssemblyInput {
            section: &cfg.subagent,
            db: Arc::clone(db),
            runs,
            bus: ds.bus.clone(),
            sessions,
            storage: ds.storage.clone(),
            registry,
            steerer,
        },
        shutdown,
    )
    .await?;
    let Some(assembly) = assembly else {
        // enabled 已在上游判定——防御性兜底（validate 拒绝等不可达路径）
        return Ok(None);
    };
    // 宿主槽回填（attended 链）：装配序列错误（重复注入）显式失败不带病运行
    ds.subagent_slot
        .set(assembly.host.clone())
        .map_err(|_| util::AppError::Internal("子代理宿主重复注入（装配序列错误）".into()))?;
    Ok(Some(assembly))
}

/// serve 装配入口（serve_solo / serve_cluster 同构调用，防漂移）：enabled 判定 →
/// from_section（配置非法 fail-fast）→ run store 连接（infra 缺口 fail-fast）→
/// 生产工厂（模型缺口降级：warn + 零装配——health 是能力探针，主服务不因能力域
/// 模型缺口不可用；与静态目录缺失/mcp 配置解密失败的降级惯例一致）→
/// [`assemble_goal`]。
pub(crate) async fn assemble_goal_for_serve(
    cfg: &config::AppConfig,
    db: &Arc<db_core::Database>,
    ds: &DomainServices,
    subagent_assembly: Option<&SubagentAssembly>,
    shutdown: CancellationToken,
) -> AppResult<Option<GoalAssembly>> {
    let Some(section) = cfg.goal.as_ref().filter(|g| g.enabled) else {
        return Ok(None);
    };
    // 配置非法 fail-fast（写错参数是人为错误，不带病运行）
    goal::GoalWorkerConfig::from_section(section)?;
    // run store：infra 缺口 fail-fast（缺口则 enqueue 死链，见上）。子代理装配已连
    // （Task 5 共享同一实例——双池裁决防两套 adk_runs 连接）则复用；goal 单开自连
    let runs = match subagent_assembly {
        Some(sa) => sa.runs.clone(),
        None => connect_run_store_for_profile(cfg).await?,
    };
    // 原生审批服务组装（审批链原生化对齐）：runs 在手即注入——REST decide 原生
    // 决策路径的 apply 自动唤醒停靠轮（请求挂名 run + 同会话 Waiting 且 checkpoint
    // AwaitingApproval 指纹命中），goal 停靠轮恢复由此覆盖（wake_session_parked
    // 钩子退役）。装配幂等：首个注入胜出（serve 尾部 None 兜底被忽略）。
    if let Err(e) = ds.approval_gate.init_approval_service(Some(runs.clone())) {
        tracing::warn!(error = %e, "原生审批服务组装失败（REST 决策回落窄面路径）");
    }
    let approval_service = ds.approval_gate.approval_service();
    // 会话持久路径（worker ensure_session 与 lifecycle start_goal 共用同一实例）
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.as_ref().clone(),
        transcript::TranscriptStore::new(db.as_ref().clone(), ds.storage.clone()),
    ));
    // 两段式记账回填数据源：InMemoryActionLedger 起步（生产 ActionLedger 暂无持久
    // 实现，登记 deviations；共享单实例——多 worker 的恢复轮回填互见）
    let ledger = Arc::new(adk_core::InMemoryActionLedger::new());
    // 子代理宿主传真值（Task 5）：goal 链四工具注入（无人值守父轮可发起子代理）；
    // kill switch（装配 None）传 None 零注入
    let subagent_host: Option<Arc<dyn adk_core::SubagentHost>> =
        subagent_assembly.map(|sa| Arc::clone(&sa.host) as Arc<dyn adk_core::SubagentHost>);
    // 审批双档语义段（提示词 permissions 轻量版）：approval_mode → 档位告知段
    //（pause 默认档 / wait 可配档——goal P1 定稿语义，不发明新档位）
    let approval_hint = cfg.goal.as_ref().map(|g| match g.approval_mode {
        config::GoalApprovalMode::Pause => agent::prompts::APPROVAL_PAUSE_HINT,
        config::GoalApprovalMode::Wait => agent::prompts::APPROVAL_WAIT_HINT,
    });
    // 生产 Runner 解析源（组织基座 Task 3.3）：构造轻量恒成功（模型/工具集
    // 解析惰性到 run 身份——原"装配期模型缺口降级"语义随按租户解析取消，模型
    // 缺口在 run 轮次透出）。
    // 统一提示词框架预组装（异步区一次成型——compose 含 env 探测 await；进程级
    // stable 一次组装全体 Runner 复用，原工厂同源）
    let goal_base_instruction =
        agent::prompts::compose_instruction(agent::prompts::BASE_INSTRUCTION).await;
    let runner_provider: Arc<dyn goal::RunnerProvider> = Arc::new(TeamRunnerProvider {
        resolver: ds.resolver.clone(),
        tools: ds.tools.clone(),
        db: db.as_ref().clone(),
        runs: runs.clone(),
        ledger: ledger.clone(),
        approval_gate: ds.approval_gate.clone(),
        window_slot: ds.window_slot.clone(),
        sessions,
        goal_base_instruction,
        approval_hint,
        subagent: subagent_host,
        subagent_policy_gate: ds.approval_gate.clone(),
    });
    // B4-b 装配接线：goal lifecycle 在手 → board 投递接三态分派（board.enabled
    // 且装配成功才接——hook 缺席 = 纯落板兜底形态，投递路径不受影响；goal 未
    // 启用时无无人值守停靠轮，分派退化无副作用）。runs 在 move 进 assemble_goal
    // 前 clone 一份供分派器判定源使用（同 store 双句柄——判定与消费同库一致）。
    let assembly = assemble_goal(
        GoalAssemblyInput {
            cfg,
            db: Arc::clone(db),
            storage: ds.storage.clone(),
            bus: ds.bus.clone(),
            runs: runs.clone(),
            runner_provider,
            // 原生审批服务（审批链原生化对齐——worker 每轮 RunConfig 接入）
            approval_service,
            // 治理审计挂点（对账裁定项二——worker 每轮 RunConfig.audit 接入）；
            // feature 关闭时 None（审计旁路）
            #[cfg(feature = "audit")]
            audit: Some(ds.audit_trail.clone()),
            #[cfg(not(feature = "audit"))]
            audit: None,
            // 子代理接线（Task 5）：worker hook + outcome sink 装饰器注入面
            subagent: subagent_assembly.map(|sa| sa.wiring()),
            // F3：产物抄送桥材料（DomainServices.artifacts 装配面直取——与
            // attended 链 http state 同一实例；None = 桥旁路既有行为）
            artifacts: ds.artifacts.clone(),
        },
        shutdown,
    )
    .await?;
    if let (Some(assembly), Some(board_store)) = (assembly.as_ref(), ds.agent.deps().board.as_ref())
    {
        let dispatcher = Arc::new(board_dispatch::BoardDispatcher::new(
            runs,
            ds.bus.clone(),
            assembly.lifecycle.clone() as Arc<dyn board_dispatch::ParkedRunWaker>,
            cfg.board.auto_consume,
            // 队列名取 goal 装配同源（assembly 成功蕴含 goal.enabled 且
            // from_section 已在上游 fail-fast 校验——此处兜底 "tasks" 仅防
            // 不可达路径，不 panic）
            cfg.goal
                .as_ref()
                .filter(|g| g.enabled)
                .and_then(|s| goal::GoalWorkerConfig::from_section(s).ok())
                .map(|c| c.queue)
                .unwrap_or_else(|| "tasks".to_string()),
            Some(db.as_ref().clone()),
        ));
        board_store.set_dispatch_hook(Arc::new(board_dispatch::DispatcherHook::new(dispatcher)));
        tracing::info!("board 实时分派已接线（wake 原语复用 goal lifecycle）");
    }
    Ok(assembly)
}

/// serve 排空后收割 goal worker 任务（关停协作收尾：run_loop 已随 shutdown 自退
/// ——全路径 select；此处仅限时 join 防悬挂，超时弃置随进程终止）。
pub(crate) async fn join_goal_workers(workers: Vec<tokio::task::JoinHandle<()>>) {
    for handle in workers {
        if tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .is_err()
        {
            tracing::warn!("goal worker join 超时（进程退出兜底）");
        }
    }
}

// ---------------------------------------------------------------------------
// skill 域装配段（二期 skill P2 Task 5）：kill switch 三断面 + 启动对账 + 工具集
// member + capabilities。serve_solo / serve_cluster 经 build_domain_services 公共
// 域装配段同点调用 [`assemble_skill`]（Task 11 防漂移——两分支零独立装配代码）。
//
// ============ kill switch 三断面图（cfg.skill.enabled 总开关，默认关） ============
//
// enabled=false → 三断面全零：
//   ① admin 服务不建（Inner.skill = None——管理 API 统一 404 兜底）；
//   ② 工具集不进 CombinedToolset（零 member）；
//   ③ capabilities 不带 "skill"。
// enabled=true → ① admin 就绪 + 启动对账（reconcile，失败 panic——配置级故障，
//   build_schedule_store 同款纪律：kill switch 开启而对账失败是不一致配置，
//   静默降级会"管理面可用而运行时供给缺失"带病运行）；② 空租户零 member
//   （build_skill_toolset Ok(None)——不空挂三工具）；③ capabilities 上报
//   （域开启表态——空租户也上报，见 build_domain_services push 区裁定）。
//
// ============ 默认租户裁定（V1） ============
//
// 工具集按"默认租户"装配（tenants 首行——build_domain_services 的 default_tenant
// 同源）；多租户动态 per-request 工具集是框架 Toolset::tools(ctx) 能力范畴，V1
// 单默认租户即可用，多租户全租户工具面留后续批次（deviations ⑤）。
//
// ============ 快照边界 ============
//
// PlatformToolRegistry 快照采集自 builtin 注册表（平台静态工具面，装配期同实例
// 枚举）；board/subagent 的 runtime 工具与 mcp 动态工具**不进快照**（同步
// resolve vs 异步 tools(ctx) 错位——skill crate registry.rs 头注边界裁定；
// validation_mode Permissive 兜底：声明快照外工具的 skill 可激活、未知工具
// 静默省略 + tracing 留痕）。install 后工具集重建函数已就位
//（skill::build_skill_toolset——"下一次 agent 装配周期生效"），热重建触发挂
// goal/model 变更链属后续接线（deviations ⑥）。
// ---------------------------------------------------------------------------

/// skill 域装配产出：admin 管理服务 + 解析后的物化根 + 配置段（组织基座
/// Task 3.2——SkillTeamAssembly 材料；工具集装配/重建共用入口
/// ——build_skill_toolset 入参同源，零二次解析漂移面）。
pub struct SkillAssembly {
    pub admin: Arc<skill::SkillAdminService>,
    pub materialize_root: std::path::PathBuf,
    pub section: config::SkillSection,
}

/// skill 域装配单入口：enabled=false → `Ok(None)`（零装配）；true → 物化根解析
///（目录不存在创建）→ `SkillAdminService::new` → reconcile 启动对账（失败
/// panic——见上模块注释三断面图）。db migrate 后调用（skills 表已就绪）。
///
/// # Errors
///
/// 配置级故障（物化根不可创建/对账失败）直接 panic 不走 `Err`（kill switch
/// 开启而不带病运行，build_schedule_store 同款）——`Err` 臂仅供签名形态对齐
/// goal/subagent 装配函数族，调用方 `Err` 分支为不可达兜底。
pub async fn assemble_skill(
    section: &config::SkillSection,
    db: &Arc<db_core::Database>,
    bus: Option<bus::EventBus>,
) -> AppResult<Option<SkillAssembly>> {
    if !section.enabled {
        return Ok(None);
    }
    let materialize_root = resolve_materialize_root(section);
    if let Err(e) = std::fs::create_dir_all(&materialize_root) {
        panic!(
            "skill 物化根创建失败（{}）：{e}——kill switch 开启而物化目录不可用是配置级故障",
            materialize_root.display()
        );
    }
    let admin = Arc::new(skill::SkillAdminService::new(
        db.as_ref().clone(),
        section.clone(),
        materialize_root.clone(),
        bus,
    ));
    // 启动对账（DB 权威：启用行补物化/孤儿清除）——失败即配置级故障 panic
    if let Err(e) = admin.reconcile().await {
        panic!("skill 启动对账失败：{e}——kill switch 开启而对账失败是配置级故障");
    }
    Ok(Some(SkillAssembly {
        admin,
        materialize_root,
        section: section.clone(),
    }))
}

/// 团队 skill 装配材料（TeamToolsetSource 消费）：admin + 物化根 + 配置段 +
/// 平台静态工具面快照（build_skill_toolset 四参——AdminService 只管 DB/物化
/// 写穿，工具集装载需要配置段 max_active_skills 与 allowed-tools 解析快照，
/// 语义同原按租户装配段）。
pub struct SkillTeamAssembly {
    pub admin: Arc<skill::SkillAdminService>,
    pub materialize_root: std::path::PathBuf,
    pub section: config::SkillSection,
    /// 平台静态工具面快照（allowed-tools 解析基准——builtin 注册表装配期枚举）。
    pub registry: Arc<skill::PlatformToolRegistry>,
}

/// 团队工具集惰性装配源（组织基座 Task 3.2）：内置 + 浏览器等**全局共享**
/// member 与按团队的 MCP/skill 装配产物组合——首次请求某团队时装配其
/// MCP 配置与 skill 索引并缓存（tools_for 幂等快路径），bus 失效
///（mcp_servers/skills 通道）后清空该租户缓存项，下一轮 tools_for 重装。
pub struct TeamToolsetSource {
    /// 全局共享聚合工具集（内置工具 + 浏览器档——不随团队变化的部分）。
    global: Arc<dyn adk_core::Toolset>,
    /// MCP 管理域（按团队 load_enabled_configs → 内核 build_toolset）；None =
    /// mcp feature 未装配（该层缺席）。
    mcp: Option<Arc<mcp_admin::McpAdminService>>,
    /// skill 装配材料；None = skill 域关闭（该层缺席）。
    skill: Option<SkillTeamAssembly>,
    /// 已装配团队缓存：(tenant_id, team_id) → 产物（Arc 共享给失效订阅任务）。
    cache: CacheHandle,
    /// 审批策略门（G1 MCP 全接）：按团队装配的每个 MCP toolset 一律经 `GatedToolset`
    /// 全量包装后才进聚合成员（含插件/外部注册的一切 MCP server，零透传）。
    policy_gate: Arc<approval::ApprovalGateImpl>,
    /// 会话级大工具结果落盘 store（Some 时按团队装配的 MCP toolset 外包
    /// `ToolResultsToolset` 统一截断保真；None=不挂落盘包装，行为不变）。
    tool_results: Option<tools::ToolResultStore>,
}

/// 缓存句柄（源与失效订阅任务共享）。
type CacheHandle = std::sync::Arc<
    std::sync::RwLock<std::collections::HashMap<(uuid::Uuid, uuid::Uuid), Arc<agent::TeamTools>>>,
>;

impl TeamToolsetSource {
    pub fn new(
        global: Arc<dyn adk_core::Toolset>,
        mcp: Option<Arc<mcp_admin::McpAdminService>>,
        skill: Option<SkillTeamAssembly>,
        policy_gate: Arc<approval::ApprovalGateImpl>,
    ) -> Self {
        Self {
            global,
            mcp,
            skill,
            cache: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
            policy_gate,
            tool_results: None,
        }
    }

    /// 挂会话级 tool-results 落盘 store（MCP toolset 统一包装层消费）。
    pub fn with_tool_results(mut self, store: tools::ToolResultStore) -> Self {
        self.tool_results = Some(store);
        self
    }

    /// G1 装配唯一入口：`tools_for` 对每个 `mcp::build_toolset` 产物调本方法包装——
    /// 抽出独立方法供装配断言测试直接验证生产包装函数本身零透传。
    fn wrap_mcp_member(&self, ts: Arc<dyn adk_core::Toolset>) -> Arc<dyn adk_core::Toolset> {
        Arc::new(tools::gating::GatedToolset::mcp(
            ts,
            self.policy_gate.clone() as Arc<dyn tools::gating::PolicyGate>,
        ))
    }

    /// bus 失效订阅（装配期一次性启动）：`org:team_toolsets` 通道任一事件（skill/
    /// mcp 变更面发布）→ 清空缓存（粗粒度全量失效——精确团队需反查行，安全侧
    /// 偏差仅一次重装成本）。后台任务随 shutdown 取消退出、总线关闭即止。
    pub fn start_invalidation_subscription(&self, bus: bus::EventBus, shutdown: CancellationToken) {
        let cache = std::sync::Arc::clone(&self.cache);
        tokio::spawn(async move {
            let mut sub = match bus.subscribe_toolset_invalidation().await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(error = ?e, "团队工具集失效订阅建立失败（缓存常驻至重启）");
                    return;
                }
            };
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    ev = sub.recv() => {
                        if ev.is_none() {
                            return; // 总线关闭（进程收尾）
                        }
                        tracing::info!("团队工具集缓存全量失效（skill/mcp 变更面）");
                        if let Ok(mut c) = cache.write() {
                            c.clear();
                        }
                    }
                }
            }
        });
    }
}

#[async_trait::async_trait]
impl agent::ToolsetSource for TeamToolsetSource {
    async fn tools_for(
        &self,
        team_id: uuid::Uuid,
        tenant_id: uuid::Uuid,
    ) -> util::AppResult<Arc<agent::TeamTools>> {
        // 快路径：缓存命中（读锁）
        if let Ok(c) = self.cache.read()
            && let Some(hit) = c.get(&(tenant_id, team_id))
        {
            return Ok(Arc::clone(hit));
        }
        // 慢路径：锁外装配（MCP 配置装载 + skill 索引装载均 await），完成后写回。
        let mut members: Vec<Arc<dyn adk_core::Toolset>> = vec![self.global.clone()];
        let mut skill_prompt_chars = 0u64;
        if let Some(mcp_svc) = &self.mcp {
            let (configs, failed) = mcp_svc
                .load_enabled_configs(team_id)
                .await
                .unwrap_or_default();
            for slug in &failed {
                tracing::warn!(slug = %slug, "团队 mcp 配置解密失败，已忽略挂载");
            }
            for cfg_m in &configs {
                match mcp::build_toolset(cfg_m).await {
                    Ok(ts) => {
                        // 顺序（与 main 的 tool_results 合并）：内层先包 ToolResultsToolset
                        //（大 output 截断前原子落盘 + 回执指针），外层再包 GatedToolset
                        // 审批门——审批放行后才执行内层并落盘大结果；审批包装器为最外层，
                        // 其转发 declaration/origin 与 ToolOrigin 跨 run 恢复摘要一致。
                        let with_results: Arc<dyn adk_core::Toolset> = match &self.tool_results {
                            Some(store) => {
                                Arc::new(tools::ToolResultsToolset::new(ts, store.clone()))
                            }
                            None => ts,
                        };
                        members.push(self.wrap_mcp_member(with_results));
                    }
                    Err(e) => tracing::warn!(
                        slug = %cfg_m.slug,
                        error = %e,
                        "团队 mcp toolset 挂载失败，已忽略"
                    ),
                }
            }
        }
        if let Some(skill_asm) = &self.skill {
            // DB 启用行 UUID 白名单 + 精确 SKILL.md canonical 路径白名单双过滤：
            // 孤儿/残留目录、.tmp/.old、assets/*.md 均不进索引，list_skills 与 DB 启用一致
            let toolset_res = match skill_asm.admin.enabled_skill_ids(team_id).await {
                Ok(ids) => {
                    skill::build_skill_toolset_with_enabled(
                        &skill_asm.materialize_root,
                        team_id,
                        &ids,
                        skill_asm.registry.clone(),
                        &skill_asm.section,
                    )
                    .await
                }
                Err(e) => Err(e),
            };
            match toolset_res {
                Ok(Some(toolset)) => {
                    skill_prompt_chars = skill::build_skill_system_instruction(
                        None,
                        Some(&["list_skills", "load_skill", "load_skill_resource"]),
                        None,
                        false,
                    )
                    .len() as u64;
                    members.push(toolset);
                }
                // 空团队零 skill——零 member 不空挂三工具（fail-open 同全局面）
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "团队 skill 工具集装载失败，已忽略挂载");
                }
            }
        }
        let toolset: Arc<dyn adk_core::Toolset> = Arc::new(CombinedToolset { members });
        let produced = Arc::new(agent::TeamTools {
            toolset,
            skill_prompt_chars,
        });
        if let Ok(mut c) = self.cache.write() {
            c.insert((tenant_id, team_id), Arc::clone(&produced));
        }
        Ok(produced)
    }
}

/// 物化根解析：显式 `materialize_dir` 优先；默认 `{data}/skills`——data 基准与
/// run store（connect_run_store_for_profile solo 分支）/ cluster_setup::data_dir
/// 同口径（`ADK_DATA_DIR` env / `./data`；cluster 多节点各自本地物化，DB 单源 +
/// 启动对账收敛）。
/// 插件独占存储根解析：`ADK_DATA_DIR`/`./data` 下的 `plugins/`（与运行时 data 根同基准）。
fn resolve_plugins_dir() -> std::path::PathBuf {
    let base = std::env::var("ADK_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("./data"));
    base.join("plugins")
}

fn resolve_materialize_root(section: &config::SkillSection) -> std::path::PathBuf {
    section
        .materialize_dir
        .as_ref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let dir = std::env::var("ADK_DATA_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::path::PathBuf::from("./data"));
            dir.join("skills")
        })
}

/// 装配期静态工具面枚举桩：`tools::ToolRegistry` 的枚举面仅带 ctx 的异步
/// `tools(ctx)`（其实现忽略 ctx 返回全量克隆——crates/tools registry.rs），同步
/// 快照语义经一次性枚举达成；最小 `ReadonlyContext` 桩仅供 trait 签名满足，
/// 零状态零分支（装配期一次即弃）。
#[cfg(feature = "skill")]
struct SnapshotCtx;

#[cfg(feature = "skill")]
static SNAPSHOT_USER_CONTENT: OnceLock<adk_core::Content> = OnceLock::new();

#[cfg(feature = "skill")]
#[async_trait::async_trait]
impl adk_core::ReadonlyContext for SnapshotCtx {
    fn invocation_id(&self) -> &str {
        "assembly-snapshot"
    }
    fn agent_name(&self) -> &str {
        "assembly"
    }
    fn user_id(&self) -> &str {
        "assembly"
    }
    fn app_name(&self) -> &str {
        "assembly"
    }
    fn session_id(&self) -> &str {
        "assembly"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &adk_core::Content {
        SNAPSHOT_USER_CONTENT.get_or_init(|| adk_core::Content::new("user").with_text("装配期枚举"))
    }
}

/// builtin 注册表快照采集（装配期一次性；工具名 → 同实例 `Arc`——零重建，code
/// 工具 FileLocks 锁表与主工具面同源）。枚举失败（本实现恒 Ok）按空快照兜底：
/// allowed-tools 解析面收窄，不阻塞装配。
#[cfg(feature = "skill")]
async fn builtin_tool_snapshot(
    registry: &tools::ToolRegistry,
) -> HashMap<String, Arc<dyn adk_core::Tool>> {
    let ctx: Arc<dyn adk_core::ReadonlyContext> = Arc::new(SnapshotCtx);
    let list = <tools::ToolRegistry as adk_core::Toolset>::tools(registry, ctx)
        .await
        .unwrap_or_default();
    list.into_iter()
        .map(|t| (t.name().to_string(), t))
        .collect()
}

/// 静态目录解析：环境变量 ADK_WEB_DIST 覆盖，默认 apps/web/dist（相对 cwd）；
/// 不存在时告警不报错（设计 §1.2 bins/server 行为）。
fn resolve_static_dir() -> Option<std::path::PathBuf> {
    let dir = std::env::var("ADK_WEB_DIST")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("apps/web/dist"));
    if dir.is_dir() {
        Some(dir)
    } else {
        tracing::warn!(path = %dir.display(), "前端 dist 不存在，跳过静态托管（仅 API 服务）");
        None
    }
}

/// 服务器模式 Origin 白名单：ADK_ALLOWED_ORIGINS（逗号分隔）注入；内嵌模式不设 CORS
/// （http-api cors_layer 按 embedded/空表收敛），本解析只服务 B/S 部署形态。
fn resolve_allowed_origins() -> Vec<String> {
    std::env::var("ADK_ALLOWED_ORIGINS")
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 工具聚合（ledger ①⑨）：builtin 注册表（shell 执行经沙箱桥）+ mcp toolsets 的
// 组合视图；shell 类工具经审批过滤视图包装
// ---------------------------------------------------------------------------

/// 工具工作区根（审查 I-2 登记）：V1 桌面单用户形态，全部会话的工具共享同一临时
/// 目录 root——B/S 多用户部署下这是已知的跨用户共享面。分域 root 须按会话/属主隔离
/// 工作目录，而工具执行层当前无会话上下文，需要 AgentDeps → 工具层的会话贯通改造
/// （第 6 份/集群计划的前置债务）；本轮只登记，不改结构。
fn tool_workspace_root() -> std::path::PathBuf {
    // 数据目录而非 %TEMP%（真机流程测试根因修复）：沙箱 exec_confined 的授权
    // 路径会以受限令牌 ACL 重写 %TEMP% 授权树（实测 RESTRICTED/CodexSandboxUsers
    // 授权集替换原 DACL，工具进程 os error 5 拒绝访问）——文件工作区必须位于
    // 沙箱授权树之外。数据目录与 schedules/skills 同口径（ADK_DATA_DIR / ./data），
    // 兼得服务生命周期对齐与 TEMP 清扫免疫
    let data = std::env::var("ADK_DATA_DIR").unwrap_or_else(|_| "./data".into());
    let root = std::path::Path::new(&data).join("workspace");
    // 绝对化（O-2 次生缺陷根治，glob 相对 root 复现测试锁定）：相对形态（./ 前缀）
    // 在 Windows 下 Path::components 带 CurDir 组件，glob crate 返回的遍历路径不带
    // ——strip_prefix 逐组件比对失配，glob_files/grep_files 全部命中被静默丢弃
    // （真机复现 glob_count=2 stripped=0，模型误判「工作区是空的」）。canonicalize
    // 需目录已存在——装配期 create_dir_all 先行；失败回落原值（文件工具逐调用
    // 报错的既有兜底不变）。
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// 内置工具装配：builtin build_registry（code 五件套/shell/ask_user/env_probe），
/// shell 执行层接 SandboxShellExecutor（feature sandbox）——执行器缺席即无执行层，
/// 不注册无执行层的裸命令工具。ask_user 经审批门登记等待表（C2：挂起生命周期
/// 修复——工具自行登记 + resume 消费决定）。
#[cfg(feature = "sandbox")]
fn build_builtin_toolset(
    storage: storage::ObjectStorage,
    gate: Arc<approval::ApprovalGateImpl>,
    window_slot: Option<agent::SharedWindowSlot>,
    web_fetch: Option<Arc<dyn builtin_tools::WebFetcher>>,
    tool_results: tools::ToolResultStore,
) -> tools::ToolRegistry {
    let governor = Arc::new(tools::OutputGovernor::new(
        64 * 1024,
        util_redact::Redactor::new(),
    ));
    let approvals: Arc<dyn tools::ApprovalStore> = gate.clone();
    // 工作区根目录实体化（真机流程测试根因修复）：builtin-tools 的 resolve()
    // 首行 root.canonicalize()——根目录不存在时每个文件工具调用直接报
    // "系统找不到指定的文件 (os error 2)"（write_file 的 create_dir_all(parent)
    // 在 resolve 之后永远走不到）。装配期建目录；失败仅 warn（文件工具逐调用
    // 自带清晰报错，不因临时目录问题拒启服务）
    let workspace_root = tool_workspace_root();
    if let Err(e) = std::fs::create_dir_all(&workspace_root) {
        tracing::warn!(root = %workspace_root.display(), error = %e, "工具工作区目录创建失败（文件类工具将逐调用报错）");
    }
    let workspace_root = std::fs::canonicalize(&workspace_root).unwrap_or(workspace_root);
    // env_probe 工作区根锚点（O-2 真机误判根治）：提示词 environment 层 Working
    // directory 行数据源——canonicalize 绝对路径（相对路径会被模型按服务 cwd 二次
    // 解读）。OnceLock 幂等，两条装配路径（sandbox/not）各自调用安全
    agent::env_probe::set_workspace_root(workspace_root.display().to_string());
    let registry = builtin_tools::build_registry(builtin_tools::BuiltinConfig {
        root: workspace_root.clone(),
        governor,
        // 动态窗口接线（best-practices §3.6）：闭包读共享槽（assemble 每次解析刷新）
        context_window_of: window_slot.map(|slot| {
            Arc::new(move || agent::read_window_slot(&slot).map(|w| w.context_window))
                as builtin_tools::WindowProvider
        }),
        // usage 种子键（get_context_remaining measured 口径）——agent window.rs 单一事实源
        usage_seed_key: agent::USAGE_SEED_KEY,
        // 沙箱 shell 执行器绑定同一工具工作区根：cwd=None 落工作区根，显式 cwd 必须
        // canonicalize 后在该根内（或声明允许根内），否则执行前 InvalidInput 拒绝
        shell: Some(Arc::new(
            sandbox::SandboxShellExecutor::with_workspace_root(workspace_root),
        )),
        web_fetch,
        approvals: Some(approvals),
        tool_results: Some(tool_results),
    });
    let _ = storage; // 附件/产物域工具（V1 上传走 http 代理读，执行层不消费 storage）
    registry
}

/// 无沙箱 feature：shell 工具缺席（无执行层即不暴露裸命令工具），其余内置工具照常。
#[cfg(not(feature = "sandbox"))]
fn build_builtin_toolset(
    storage: storage::ObjectStorage,
    gate: Arc<approval::ApprovalGateImpl>,
    window_slot: Option<agent::SharedWindowSlot>,
    web_fetch: Option<Arc<dyn builtin_tools::WebFetcher>>,
    _tool_results: tools::ToolResultStore,
) -> tools::ToolRegistry {
    let governor = Arc::new(tools::OutputGovernor::new(
        64 * 1024,
        util_redact::Redactor::new(),
    ));
    let approvals: Arc<dyn tools::ApprovalStore> = gate.clone();
    // env_probe 工作区根锚点（O-2）——无沙箱装配路径同接线（OnceLock 幂等）
    let ws = tool_workspace_root();
    if let Ok(abs) = std::fs::canonicalize(&ws) {
        agent::env_probe::set_workspace_root(abs.display().to_string());
    }
    let registry = builtin_tools::build_registry(builtin_tools::BuiltinConfig {
        root: ws,
        governor,
        // 动态窗口接线（best-practices §3.6）：闭包读共享槽（assemble 每次解析刷新）
        context_window_of: window_slot.map(|slot| {
            Arc::new(move || agent::read_window_slot(&slot).map(|w| w.context_window))
                as builtin_tools::WindowProvider
        }),
        // usage 种子键（get_context_remaining measured 口径）——agent window.rs 单一事实源
        usage_seed_key: agent::USAGE_SEED_KEY,
        shell: None,
        web_fetch,
        approvals: Some(approvals),
        tool_results: None,
    });
    let _ = storage;
    registry
}

/// 审批过滤视图（ledger ① + 最严门控 G3）：shell/URL/动作类按各自包装裁决；
/// `write_file`/`edit_file` 走 [`tools::gating::GatedTool`]（FileWrite 域，与 shell
/// 规则/指纹隔离）；其余内置只读/浏览器读取类工具原样透传（MCP 工具集不经本视图
/// 放行——`TeamToolsetSource` 对 MCP 工具集用 `GatedToolset` 全量包装，零透传）。
struct ApprovalFilterToolset {
    name: &'static str,
    inner: Arc<dyn adk_core::Toolset>,
    gate: Arc<approval::ApprovalGateImpl>,
}

#[async_trait::async_trait]
impl adk_core::Toolset for ApprovalFilterToolset {
    fn name(&self) -> &str {
        self.name
    }

    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        let tools = self.inner.tools(ctx).await?;
        Ok(tools
            .into_iter()
            .map(|t| {
                let name = t.name().to_string();
                match name.as_str() {
                    "shell" => Arc::new(ApprovalShellTool {
                        inner: t,
                        gate: self.gate.clone(),
                    }) as Arc<dyn adk_core::Tool>,
                    "write_file" | "edit_file" => Arc::new(tools::gating::GatedTool::new(
                        t,
                        self.gate.clone() as Arc<dyn tools::gating::PolicyGate>,
                        tools::gating::GatingDomain::FileWrite,
                    )) as Arc<dyn adk_core::Tool>,
                    "web_fetch" => Arc::new(ApprovalUrlTool {
                        inner: t,
                        gate: self.gate.clone(),
                        label: "web_fetch",
                        err_code: "tool.web_fetch.denied",
                    }) as Arc<dyn adk_core::Tool>,
                    "browser_navigate" => Arc::new(ApprovalUrlTool {
                        inner: t,
                        gate: self.gate.clone(),
                        label: "browser_navigate",
                        err_code: "tool.browser_navigate.denied",
                    }) as Arc<dyn adk_core::Tool>,
                    other => match BROWSER_ACTION_TOOLS.iter().find(|n| **n == other) {
                        Some(&label) => Arc::new(ApprovalActionTool {
                            inner: t,
                            gate: self.gate.clone(),
                            label,
                        }) as Arc<dyn adk_core::Tool>,
                        None => t,
                    },
                }
            })
            .collect())
    }
}

/// 本地工具聚合器（L4 装配层薄类型）：builtin 注册表 + mcp toolsets 的 Toolset
/// 组合视图。只转发 tools(ctx)（成员各自消费 ctx），不复制工具实例。
struct CombinedToolset {
    members: Vec<Arc<dyn adk_core::Toolset>>,
}

#[async_trait::async_trait]
impl adk_core::Toolset for CombinedToolset {
    fn name(&self) -> &str {
        "combined"
    }

    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        let mut out = Vec::new();
        for m in &self.members {
            if let Ok(mut t) = m.tools(ctx.clone()).await {
                out.append(&mut t);
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// shell 工具审批包装（ledger ①）：装配层只对 shell 类工具调三层裁决
// ---------------------------------------------------------------------------

/// 审批包装器的声明面全量转发（真机回归锁根因）：`adk_core::Tool` 的默认实现
/// 会让不转发的包装器把 schema/行为标注整面吞掉——模型收到**无 parameters**
/// 的工具声明后发空参 `{}`，内层 FunctionTool 严格校验卡死在 "required
/// property"（实录：web_fetch `"args":{}` ×3，shell 同病，旧会话能跑纯属模型
/// 从描述猜中了 `command`）。两个包装器共用本宏，新增包装器必须展开它。
/// 变体 `forward_tool_surface!(no_declaration)` 供需要改写声明面描述的装饰层
/// （BudgetedBrowserTool 手写 declaration 勘误）。
macro_rules! forward_tool_surface {
    () => {
        forward_tool_surface!(@declaration);
        forward_tool_surface!(@rest);
    };
    (no_declaration) => {
        forward_tool_surface!(@rest);
    };
    (@declaration) => {
        fn declaration(&self) -> serde_json::Value {
            self.inner.declaration()
        }
        fn enhanced_description(&self) -> String {
            self.inner.enhanced_description()
        }
    };
    (@rest) => {
        fn is_long_running(&self) -> bool {
            self.inner.is_long_running()
        }
        fn is_builtin(&self) -> bool {
            self.inner.is_builtin()
        }
        fn parameters_schema(&self) -> Option<serde_json::Value> {
            self.inner.parameters_schema()
        }
        fn response_schema(&self) -> Option<serde_json::Value> {
            self.inner.response_schema()
        }
        fn annotations(&self) -> Option<&serde_json::Value> {
            self.inner.annotations()
        }
        fn origin(&self) -> &str {
            self.inner.origin()
        }
        fn required_scopes(&self) -> &[&str] {
            self.inner.required_scopes()
        }
        fn is_read_only(&self) -> bool {
            self.inner.is_read_only()
        }
        fn effect(&self) -> adk_core::ToolEffect {
            self.inner.effect()
        }
        fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
            self.inner.timeout_override()
        }
        fn is_concurrency_safe(&self) -> bool {
            self.inner.is_concurrency_safe()
        }
        fn batch_group(&self) -> Option<adk_core::BatchGroup> {
            self.inner.batch_group()
        }
        fn is_agent_delegation(&self) -> bool {
            self.inner.is_agent_delegation()
        }
        fn egress(&self, args: &serde_json::Value) -> adk_core::egress::ToolEgress {
            self.inner.egress(args)
        }
        fn approval_evidence(&self, args: &serde_json::Value) -> Vec<adk_core::Evidence> {
            self.inner.approval_evidence(args)
        }
    };
}

// 路径化导出（Rust 2018）：tool_hooks 等晚声明模块可 `use crate::forward_tool_surface`
pub(crate) use forward_tool_surface;

/// shell 工具的三层裁决包装：执行前经 approval::adjudicate_for（绑定 session/user
/// 的入口形态）——
/// · `Allow`（规则/沙箱白名单直判）→ 放行执行；
/// · `Deny`（deny 规则）→ 短路工具错误；
/// · `Ask` → 走事件流确认（C1 修复）：经 `tools::hold_or_take_decision` 先取等待表
///   已回填决定（resume 重入/早到回填），无决定则登记等待表 + `set_actions` 挂
///   `tool_confirmation` 确认事件 actions 后以 pending 响应返回——框架把调用置
///   Held、发确认事件并以挂起结束 run（翻译层产生 SSE `approval_requested`），
///   决定由 REST approve 回填等待表、新一轮 run 的 RESUME HELD CALLS 段重新
///   dispatch 本工具消费。工具内不再内联调用桥 `decide` 阻塞轮询（原实现阻塞
///   120s 且全程无确认事件 → SSE 审批卡不产生 → 超时 Deny，复审 C1）。
struct ApprovalShellTool {
    inner: Arc<dyn adk_core::Tool>,
    gate: Arc<approval::ApprovalGateImpl>,
}

/// 三层裁决事实的审计记录（对账裁定项二——standing 手工直写退役后的接替形态）：
/// standing 命中放行、deny 规则拒绝、审批决定应用都是我方工具内部语义（框架
/// governed path 只见"工具被允许执行/执行报错"——我方审批链不经框架确认流程，
/// 审批决定框架不可见），经本轮 RunConfig.audit（框架 AuditTrail → audit crate
/// 适配器）落 audit_logs 表——非手工直写（不走 http 中间件通道），trail 缺席
/// （audit feature 关闭/测试）跳过不阻断裁决放行。shell/web_fetch 包装共用；
/// `command` 参数为裁决主体（shell=命令串，web_fetch=URL），脱敏后落 ext。
/// 诊断态（W-NEW-07 元老偶发取证面）：最近一次工具裁决审计的结局——
/// 0=未调用 1=trail 缺席 2=落库成功 3=落库失败（尾错误进 AUDIT_DIAG_ERR）。
pub(crate) static AUDIT_VERDICT_DIAG: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
pub(crate) static AUDIT_DIAG_ERR: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[allow(clippy::too_many_arguments)] // 显式 trail 注入契约（含拒绝 reason 共 9 参）
async fn audit_tool_verdict(
    ctx: &dyn adk_core::ToolContext,
    // W-NEW-07 形态①根治：trail 由调用方**一次解析后显式注入**——verdict 内部
    // 不再二次解析 ctx.run_config()（偶发场景曾读到 None 而测试侧同字段恒 Some
    // ——二次解析窗口的状态漂移通路就此封死）。None = 旁路语义（不阻断裁决）。
    trail: Option<adk_core::audit_log::AuditTrail>,
    kind: adk_core::audit_log::AuditRecordKind,
    action: &str,
    decision: adk_core::audit_log::AuditDecision,
    policy_ref: &'static str,
    tool: &str,
    command: &str,
    reason: Option<&str>,
) {
    let Some(trail) = trail else {
        use std::sync::atomic::Ordering::Relaxed;
        AUDIT_VERDICT_DIAG.store(1, Relaxed);
        return;
    };
    let mut draft = adk_core::audit_log::AuditRecordDraft::new(kind, action)
        .actor(adk_core::audit_log::AuditActor::for_context(ctx))
        .args_digest(trail.digest(&serde_json::json!({ "command": command })))
        .decision(decision)
        .policy_ref(policy_ref)
        .ext("tool", serde_json::Value::String(tool.to_string()))
        .ext("command", serde_json::Value::String(command.to_string()))
        .ext(
            "functionCallId",
            serde_json::Value::String(ctx.function_call_id().to_string()),
        )
        // 框架 gate 对每条记录追加 sessionId——本 helper 自补同键（resource_id 检索口径）
        .ext(
            "sessionId",
            serde_json::Value::String(ctx.session_id().to_string()),
        );
    // 拒绝原因独立落 detail.ext.reason（复用 JSON 字段不改表），command 恒为原命令/URL/动作串
    //（①-D6：旧实现 operator deny 把 command 写成 "denied by operator: ..." 导致原文与摘要双失真）
    if let Some(r) = reason {
        draft = draft.ext("reason", serde_json::Value::String(r.to_string()));
    }
    // 落库失败仅 log（审计是旁路，不得挡已裁决的放行/拒绝）
    use std::sync::atomic::Ordering::Relaxed;
    match trail.record(draft).await {
        Ok(()) => AUDIT_VERDICT_DIAG.store(2, Relaxed),
        Err(e) => {
            AUDIT_VERDICT_DIAG.store(3, Relaxed);
            let _ = AUDIT_DIAG_ERR.set(e.to_string());
            tracing::warn!(error = %e, action, "shell 裁决审计记录失败（不阻断裁决）");
        }
    }
}

/// P2 D-P2-1：审批确认通道在场判据（与 `tools::gating` 的 Ask 契约对齐）。
///
/// 旧实现以 `tool_confirmation_handler.is_some()` 作「审批已启用」唯一信号——那是
/// legacy attended 装配（`AdkConfirmationBridge` 注入 handler）的形状；native 内核
/// RunConfig 装的是 `approval_store`（框架 SQL ApprovalStore，handler 恒 None）→
/// shell/url/action 的 Ask 直接被判「Approval not enabled」denied，审批闭环不可达。
/// 工具内确认（`hold_or_take_decision`：窄表 pending + `actions.tool_confirmation`）
/// 只依赖审批 store 与事件流挂起，不从 handler 内联取决定；故判据放宽为「任一确认
/// 通道在场」（approval_store 或 handler），legacy/native 双形态均照常挂起。
fn confirmation_channel_wired(ctx: &dyn adk_core::ToolContext) -> bool {
    ctx.run_config()
        .is_some_and(|c| c.approval_store.is_some() || c.tool_confirmation_handler.is_some())
}

#[async_trait::async_trait]
impl adk_core::Tool for ApprovalShellTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    forward_tool_surface!();

    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        // W-NEW-07 形态①根治：trail 本轮一次解析（此前每个 verdict 臂各自二次
        // 解析 ctx.run_config()，偶发场景曾读到 None 而测试侧同字段恒 Some）；
        // None=旁路合法跳过，不阻断裁决
        let audit_trail = ctx.run_config().and_then(|c| c.audit.clone());
        let cmd = args
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let cwd_arg = args.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
        // 空命令早拦（真机回归同款）：参数缺失直接 invalid_arguments，不进裁决
        // 不弹空预览审批卡（旧空参卡曾诱导误点拒绝）
        if cmd.trim().is_empty() {
            return Err(adk_input_error("shell 命令为空（模型侧参数缺失）"));
        }
        // adk 身份（identity_of 装配口径）：app_name=tenant、user_id=会话属主、
        // session_id=会话 UUID 字符串——回解析失败按非法请求拒绝（不进裁决）。
        // 审批门去固化租户（组织基座 Task 2.1）：裁决租户取自 app_name。
        let (tenant_id, session_id, user_id) = match (
            uuid::Uuid::parse_str(ctx.app_name()),
            uuid::Uuid::parse_str(ctx.session_id()),
            uuid::Uuid::parse_str(ctx.user_id()),
        ) {
            (Ok(t), Ok(s), Ok(u)) => (t, s, u),
            _ => {
                return Err(adk_tool_error(
                    // 模型可见文案（经错误回填进模型上下文）——英文简洁祈使句口径，
                    // 与 tools::identity_from_ctx 同款（登记项 4：移交清单漏项补齐）
                    "Invalid tenant, session or user identity; shell approval adjudication unavailable",
                ));
            }
        };
        // 会话审批策略本轮读一次：同时供裁决（always_confirm 压制显式 Allow 规则）与
        // Ask 分流消费，保证同轮裁决与分流策略同源。
        let policy = self.gate.session_approval_policy(session_id).await;
        match self
            .gate
            .adjudicate_for_with_policy_and_cwd(
                tenant_id,
                session_id,
                user_id,
                self.inner.name(),
                &cmd,
                &policy,
                cwd_arg.as_deref(),
            )
            .await
        {
            Ok(approval::Verdict::Allow) => {
                // 规则级 Allow 事实审计（W-NEW-07 收口补全：放行/拒绝两臂全覆盖——
                // 原 Allow 臂无审计调用，gate 层直接放行时裁决痕迹缺失）
                audit_tool_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    adk_core::audit_log::AuditRecordKind::ToolCall,
                    "shell.allowed",
                    adk_core::audit_log::AuditDecision::Allowed,
                    "rule",
                    self.inner.name(),
                    &cmd,
                    None,
                )
                .await;
                self.inner.execute(ctx, args).await
            }
            Ok(approval::Verdict::Deny(reason)) => {
                // 规则级拒绝事实审计（对账裁定项二：拒绝有记录——框架 governed path
                // 只见工具报错，deny 规则事实经本轮 trail 落 audit_logs 表）
                audit_tool_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    adk_core::audit_log::AuditRecordKind::ToolCall,
                    "shell.denied",
                    adk_core::audit_log::AuditDecision::Denied,
                    "rule",
                    self.inner.name(),
                    &cmd,
                    Some(&reason),
                )
                .await;
                // 模型可见拒绝文案英文化（登记项 4）
                Err(adk_tool_error(&format!(
                    "Shell command rejected by rule: {reason}"
                )))
            }
            Ok(approval::Verdict::Ask) => {
                // 审批策略消费（W-NEW-12 批 B 档运行时链）：auto_approve 仅对未被规则
                // 拦截的 Ask 免审批直放（sandbox gate 仍生效，审计 shell.auto_approved）；
                // always_confirm：显式 Allow 规则在裁决层已降级 Ask 到此，此处再压制
                // standing 短路——每次都要确认挂审批卡，唯显式 Deny 仍在上游拒绝；
                // 缺省 ask_when_needed = 现行为不变（standing 命中直放，其余挂卡）。
                if policy == "auto_approve" {
                    audit_tool_verdict(
                        ctx.as_ref(),
                        audit_trail.clone(),
                        adk_core::audit_log::AuditRecordKind::ToolCall,
                        "shell.auto_approved",
                        adk_core::audit_log::AuditDecision::Allowed,
                        "policy:auto_approve",
                        self.inner.name(),
                        &cmd,
                        None,
                    )
                    .await;
                    return self.inner.execute(ctx, args).await;
                }
                // standing 规则短路（P2-4，best-practices §8）：'总是允许此类命令'
                // 命中 → 直接执行（不产生 tool_confirmation actions → 不弹卡、不进
                // Held、不登记 pending；命中审计以 tracing 为准，audit 面透传登记
                // deviations）。Deny 已先行返回，standing 永不覆盖显式拒绝。
                if policy != "always_confirm"
                    && let Ok(Some(approval::Verdict::Allow)) = self
                        .gate
                        .standing_allow(tenant_id, session_id, user_id, self.inner.name(), &cmd)
                        .await
                {
                    tracing::info!(
                        session_id = %session_id,
                        user_id = %user_id,
                        tool = %self.inner.name(),
                        "standing 规则命中，shell 命令直接放行（不经审批卡）"
                    );
                    // standing 命中审计（对账裁定项二——手工直写退役）：原 http
                    // 中间件通道直写（operation=shell.standing_allowed 的 AuditEntry）
                    // 改走本轮 RunConfig.audit 框架 AuditTrail——事件语义（放行 +
                    // policy_ref=standing + command 经适配器脱敏落表）不弱化，通道
                    // 原生化（trail 缺席跳过不阻断放行）
                    audit_tool_verdict(
                        ctx.as_ref(),
                        audit_trail.clone(),
                        adk_core::audit_log::AuditRecordKind::ToolCall,
                        "shell.standing_allowed",
                        adk_core::audit_log::AuditDecision::Allowed,
                        "standing",
                        self.inner.name(),
                        &cmd,
                        None,
                    )
                    .await;
                    return self.inner.execute(ctx, args).await;
                }
                // 审批通道存在性检查（P2 D-P2-1：任一确认通道在场即可挂起——legacy 装
                // handler，native 装 approval_store；通道缺席 = 审批未启用，人工确认不可达）。
                // 桥/handler 对象本身不被工具内联调用——决定轮询由框架 resume 重入承担
                // （confirmation_decision_available：approval_store 在场以 has_decision 判）。
                if !confirmation_channel_wired(ctx.as_ref()) {
                    // 模型可见文案英文化（登记项 4）
                    return Err(adk_tool_error(
                        "Approval not enabled: shell command needs manual confirmation but no confirmation channel is wired",
                    ));
                }
                let call_id = ctx.function_call_id().to_string();
                let request = adk_core::ToolConfirmationRequest {
                    tool_name: self.inner.name().to_string(),
                    function_call_id: Some(call_id.clone()),
                    args: args.clone(),
                    // resume 校验（镜像 governance.rs resume_mismatch）要求 hold 记录
                    // 发起 agent 与工具声明摘要——缺任一框架拒绝恢复 held call
                    acting: Some(Box::new(ctx.acting_context().clone())),
                    // 本包装的声明转发 inner（name/description），跨 run 确定性
                    origin: Some(adk_core::ToolOrigin::of(self)),
                    evidence: Vec::new(),
                };
                // 等待项身份三元组（app_name=tenant/user/session，identity_of 装配口径；
                // 回解析失败按非法请求拒绝，不进裁决不登记）
                let (tenant, owner, session) = tools::identity_from_ctx(ctx.as_ref())?;
                let pending = tools::ApprovalRequest {
                    request_id: uuid::Uuid::now_v7(),
                    tenant_id: tenant,
                    owner_user_id: owner,
                    session_id: session,
                    run_id: ctx.invocation_id().to_string(),
                    function_call_id: call_id.clone(),
                    tool: self.inner.name().to_string(),
                    preview: serde_json::to_string(&args).unwrap_or_default(),
                    created_at: chrono::Utc::now(),
                };
                let store: Arc<dyn tools::ApprovalStore> = self.gate.clone();
                match tools::hold_or_take_decision(store, ctx.as_ref(), pending, request, |a| {
                    ctx.set_actions(a)
                })
                .await?
                {
                    // shell 忽略 answer 文本（answer=None 纯批准与 Some 等效——文本
                    // 载体只服务 ask_user，goal P2 Task 1 决定面扩形态的编译同步点）
                    Some(tools::ApprovalDecision::Approve { .. }) => {
                        // 审批决定应用审计（对账裁定项二：审批决定有记录——决定在
                        // 我方工具内消费、不经框架确认流程，框架 approval kind 记不到；
                        // Approval kind + decision=approved 对齐框架决定语义）
                        audit_tool_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            adk_core::audit_log::AuditRecordKind::Approval,
                            "shell",
                            adk_core::audit_log::AuditDecision::Approved,
                            "confirmation",
                            self.inner.name(),
                            &cmd,
                            None,
                        )
                        .await;
                        self.inner.execute(ctx, args).await
                    }
                    Some(tools::ApprovalDecision::Deny { reason }) => {
                        // 审批拒绝决定审计（同上——决定语义对齐框架 Rejected 口径；
                        // reason 为人工自由文本，经适配器脱敏落 detail.ext）
                        audit_tool_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            adk_core::audit_log::AuditRecordKind::Approval,
                            "shell",
                            adk_core::audit_log::AuditDecision::Rejected,
                            "confirmation",
                            self.inner.name(),
                            &cmd,
                            Some(&reason),
                        )
                        .await;
                        // 模型可见拒绝文案英文化（登记项 4）
                        Err(adk_tool_error(&format!(
                            "Shell command denied by operator: {reason}"
                        )))
                    }
                    // 已挂起：确认事件 actions 已挂，框架置 Held 并以确认事件收尾 run
                    None => Ok(adk_core::confirmation_pending_response(format!(
                        // 模型可见挂起文案英文化（登记项 4）
                        "Tool 'shell' awaiting approval: {cmd}"
                    ))),
                }
            }
            Err(e) => Err(adk_tool_error(&format!(
                "Shell approval adjudication failed: {e}"
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// URL 类工具审批包装（web_fetch / browser_navigate）：同三层裁决骨架，裁决
// 主体为 URL；文档域名预白名单命中直接放行（ZCode preapproved 口径——域名
// 审批记忆的静态层）。label 参数化审计 action 前缀与文案主体，新 URL 类工具
// 在 ApprovalFilterToolset 注册 label/err_code 即可接入。
// ---------------------------------------------------------------------------

/// URL 类工具的三层裁决包装（骨架同 [`ApprovalShellTool`]，差异点：
/// 裁决主体取 `url` 参数；预白名单 URL 先于裁决放行——免审批直取）。
/// Ask 分支经 `tools::hold_or_take_decision` 挂确认事件 → 框架 Held → REST
/// approve 回填 → resume 重入消费（与 shell 同链路）；standing_allow 前缀
/// 规则天然支持「按域名记住放行」（URL 前缀匹配）。web_fetch 与
/// browser_navigate 共用。
struct ApprovalUrlTool {
    inner: Arc<dyn adk_core::Tool>,
    gate: Arc<approval::ApprovalGateImpl>,
    /// 工具标签（审计 action 前缀与文案主体：web_fetch / browser_navigate）
    label: &'static str,
    /// 拒绝类错误码（tool.{label}.denied 同义）
    err_code: &'static str,
}

#[async_trait::async_trait]
impl adk_core::Tool for ApprovalUrlTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    forward_tool_surface!();

    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        // trail 本轮一次解析（显式注入 verdict 臂——同 ApprovalShellTool 口径；
        // None=旁路合法跳过，不阻断裁决）
        let audit_trail = ctx.run_config().and_then(|c| c.audit.clone());
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        // 空 URL 早拦（真机回归）：参数缺失直接 invalid_arguments，不进裁决不弹
        // 空预览审批卡（"awaiting approval: " 无主体的卡会诱导误点拒绝）
        if url.trim().is_empty() {
            return Err(adk_input_error(&format!(
                "{} url 为空（模型侧参数缺失）",
                self.label
            )));
        }
        // 预白名单直放（ZCode isPreapprovedWebFetchRequest 口径）：工具自身
        // SSRF 门仍生效——预审批只免人工卡，不免安全检查
        if web_fetch::is_preapproved_web_fetch_url(&url) {
            audit_tool_verdict(
                ctx.as_ref(),
                audit_trail.clone(),
                adk_core::audit_log::AuditRecordKind::ToolCall,
                &format!("{}.preapproved", self.label),
                adk_core::audit_log::AuditDecision::Allowed,
                "preapproved",
                self.inner.name(),
                &url,
                None,
            )
            .await;
            return self.inner.execute(ctx, args).await;
        }
        // 审批门去固化租户（组织基座 Task 2.1）：裁决租户取自 app_name，回解析
        // 失败按非法请求拒绝（不进裁决）
        let (tenant_id, session_id, user_id) = match (
            uuid::Uuid::parse_str(ctx.app_name()),
            uuid::Uuid::parse_str(ctx.session_id()),
            uuid::Uuid::parse_str(ctx.user_id()),
        ) {
            (Ok(t), Ok(s), Ok(u)) => (t, s, u),
            _ => {
                return Err(adk_tool_error_code(
                    self.err_code,
                    &format!(
                        "Invalid tenant, session or user identity; {} approval adjudication unavailable",
                        self.label
                    ),
                ));
            }
        };
        let policy = self.gate.session_approval_policy(session_id).await;
        match self
            .gate
            .adjudicate_for_with_policy(
                tenant_id,
                session_id,
                user_id,
                self.inner.name(),
                &url,
                &policy,
            )
            .await
        {
            Ok(approval::Verdict::Allow) => {
                // 规则级 Allow 事实审计（W-NEW-07 收口补全：放行/拒绝两臂全覆盖——
                // 原 Allow 臂无审计调用，gate 层直接放行时裁决痕迹缺失）
                audit_tool_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    adk_core::audit_log::AuditRecordKind::ToolCall,
                    "web_fetch.allowed",
                    adk_core::audit_log::AuditDecision::Allowed,
                    "rule",
                    self.inner.name(),
                    &url,
                    None,
                )
                .await;
                self.inner.execute(ctx, args).await
            }
            Ok(approval::Verdict::Deny(reason)) => {
                audit_tool_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    adk_core::audit_log::AuditRecordKind::ToolCall,
                    &format!("{}.denied", self.label),
                    adk_core::audit_log::AuditDecision::Denied,
                    "rule",
                    self.inner.name(),
                    &url,
                    Some(&reason),
                )
                .await;
                Err(adk_tool_error_code(
                    self.err_code,
                    &format!("URL rejected by rule: {reason}"),
                ))
            }
            Ok(approval::Verdict::Ask) => {
                // 会话审批策略同 shell 口径接入 URL 工具（①-D5）：auto_approve 免卡直放；
                // always_confirm 压制 standing（显式 Allow 规则已在裁决层降级 Ask）；缺省不变。
                if policy == "auto_approve" {
                    audit_tool_verdict(
                        ctx.as_ref(),
                        audit_trail.clone(),
                        adk_core::audit_log::AuditRecordKind::ToolCall,
                        &format!("{}.auto_approved", self.label),
                        adk_core::audit_log::AuditDecision::Allowed,
                        "policy:auto_approve",
                        self.inner.name(),
                        &url,
                        None,
                    )
                    .await;
                    return self.inner.execute(ctx, args).await;
                }
                // standing 规则短路：'总是允许此域名' 命中 → 直接执行（URL 前缀
                // 匹配 = 域名级记忆；命中不弹卡不进 Held；always_confirm 下被压制）
                if policy != "always_confirm"
                    && let Ok(Some(approval::Verdict::Allow)) = self
                        .gate
                        .standing_allow(tenant_id, session_id, user_id, self.inner.name(), &url)
                        .await
                {
                    tracing::info!(
                        session_id = %session_id,
                        user_id = %user_id,
                        tool = %self.inner.name(),
                        "standing 规则命中，URL 直接放行（不经审批卡）"
                    );
                    audit_tool_verdict(
                        ctx.as_ref(),
                        audit_trail.clone(),
                        adk_core::audit_log::AuditRecordKind::ToolCall,
                        &format!("{}.standing_allowed", self.label),
                        adk_core::audit_log::AuditDecision::Allowed,
                        "standing",
                        self.inner.name(),
                        &url,
                        None,
                    )
                    .await;
                    return self.inner.execute(ctx, args).await;
                }
                // P2 D-P2-1：任一确认通道在场（approval_store / handler）即可挂起。
                if !confirmation_channel_wired(ctx.as_ref()) {
                    return Err(adk_tool_error_code(
                        self.err_code,
                        &format!(
                            "Approval not enabled: {} needs manual confirmation but no confirmation channel is wired",
                            self.label
                        ),
                    ));
                }
                let call_id = ctx.function_call_id().to_string();
                let request = adk_core::ToolConfirmationRequest {
                    tool_name: self.inner.name().to_string(),
                    function_call_id: Some(call_id.clone()),
                    args: args.clone(),
                    acting: Some(Box::new(ctx.acting_context().clone())),
                    origin: Some(adk_core::ToolOrigin::of(self)),
                    evidence: Vec::new(),
                };
                let (tenant, owner, session) = tools::identity_from_ctx(ctx.as_ref())?;
                let pending = tools::ApprovalRequest {
                    request_id: uuid::Uuid::now_v7(),
                    tenant_id: tenant,
                    owner_user_id: owner,
                    session_id: session,
                    run_id: ctx.invocation_id().to_string(),
                    function_call_id: call_id.clone(),
                    tool: self.inner.name().to_string(),
                    preview: serde_json::to_string(&args).unwrap_or_default(),
                    created_at: chrono::Utc::now(),
                };
                let store: Arc<dyn tools::ApprovalStore> = self.gate.clone();
                match tools::hold_or_take_decision(store, ctx.as_ref(), pending, request, |a| {
                    ctx.set_actions(a)
                })
                .await?
                {
                    Some(tools::ApprovalDecision::Approve { .. }) => {
                        audit_tool_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            adk_core::audit_log::AuditRecordKind::Approval,
                            self.label,
                            adk_core::audit_log::AuditDecision::Approved,
                            "confirmation",
                            self.inner.name(),
                            &url,
                            None,
                        )
                        .await;
                        self.inner.execute(ctx, args).await
                    }
                    Some(tools::ApprovalDecision::Deny { reason }) => {
                        audit_tool_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            adk_core::audit_log::AuditRecordKind::Approval,
                            self.label,
                            adk_core::audit_log::AuditDecision::Rejected,
                            "confirmation",
                            self.inner.name(),
                            &url,
                            Some(&reason),
                        )
                        .await;
                        Err(adk_tool_error_code(
                            self.err_code,
                            &format!("URL denied by operator: {reason}"),
                        ))
                    }
                    None => Ok(adk_core::confirmation_pending_response(format!(
                        "Tool '{}' awaiting approval: {url}",
                        self.label
                    ))),
                }
            }
            Err(e) => Err(adk_tool_error_code(
                self.err_code,
                &format!("{} approval adjudication failed: {e}", self.label),
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// 动作类工具审批包装（browser 交互/Cookie/窗口变更）：harness External 口径
// ——凡改变页面/浏览器状态者入 [`BROWSER_ACTION_TOOLS`] 名册走三层裁决；读取/
// 提取/等待/截图/PDF/iframe 切换/窗口浏览直通，navigate 走 URL 裁决
// （ApprovalUrlTool）。上游工具无 read-only/effect 声明，判别只能按名册。
// ---------------------------------------------------------------------------

/// browser 动作类工具名册（20 个）：命中即包 [`ApprovalActionTool`]。
/// 裁决主体 = 工具名（rules 按 tool 匹配）+ 参数串（前缀规则/审计辨动作对象）。
const BROWSER_ACTION_TOOLS: &[&str] = &[
    "browser_click",
    "browser_double_click",
    "browser_right_click",
    "browser_hover",
    "browser_drag_and_drop",
    "browser_focus",
    "browser_type",
    "browser_clear",
    "browser_select",
    "browser_press_key",
    "browser_handle_alert",
    "browser_add_cookie",
    "browser_delete_cookie",
    "browser_delete_all_cookies",
    "browser_new_tab",
    "browser_new_window",
    "browser_close_window",
    "browser_maximize_window",
    "browser_minimize_window",
    "browser_set_window_size",
];

/// browser 动作类工具的三层裁决包装（骨架同 [`ApprovalShellTool`]）：Ask 分支
/// 经 `tools::hold_or_take_decision` 挂确认事件 → Held → REST approve 回填 →
/// resume 重入消费；standing_allow 按 tool+参数串前缀记住「总是允许此动作」。
struct ApprovalActionTool {
    inner: Arc<dyn adk_core::Tool>,
    gate: Arc<approval::ApprovalGateImpl>,
    /// 工具名即标签（审计 action 前缀与文案主体）
    label: &'static str,
}

#[async_trait::async_trait]
impl adk_core::Tool for ApprovalActionTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    forward_tool_surface!();

    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        // trail 本轮一次解析（显式注入 verdict 臂——同 ApprovalShellTool 口径；
        // None=旁路合法跳过，不阻断裁决）
        let audit_trail = ctx.run_config().and_then(|c| c.audit.clone());
        let subject = serde_json::to_string(&args).unwrap_or_default();
        // 审批门去固化租户（组织基座 Task 2.1）：裁决租户取自 app_name，回解析
        // 失败按非法请求拒绝（不进裁决）
        let (tenant_id, session_id, user_id) = match (
            uuid::Uuid::parse_str(ctx.app_name()),
            uuid::Uuid::parse_str(ctx.session_id()),
            uuid::Uuid::parse_str(ctx.user_id()),
        ) {
            (Ok(t), Ok(s), Ok(u)) => (t, s, u),
            _ => {
                return Err(adk_tool_error_code(
                    "tool.browser_action.denied",
                    &format!(
                        "Invalid tenant, session or user identity; {} approval adjudication unavailable",
                        self.label
                    ),
                ));
            }
        };
        let policy = self.gate.session_approval_policy(session_id).await;
        match self
            .gate
            .adjudicate_for_with_policy(
                tenant_id,
                session_id,
                user_id,
                self.inner.name(),
                &subject,
                &policy,
            )
            .await
        {
            Ok(approval::Verdict::Allow) => {
                // 规则级 Allow 事实审计（W-NEW-07 收口补全：放行/拒绝两臂全覆盖——
                // 原 Allow 臂无审计调用，gate 层直接放行时裁决痕迹缺失）
                audit_tool_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    adk_core::audit_log::AuditRecordKind::ToolCall,
                    "browser.allowed",
                    adk_core::audit_log::AuditDecision::Allowed,
                    "rule",
                    self.inner.name(),
                    &subject,
                    None,
                )
                .await;
                self.inner.execute(ctx, args).await
            }
            Ok(approval::Verdict::Deny(reason)) => {
                audit_tool_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    adk_core::audit_log::AuditRecordKind::ToolCall,
                    &format!("{}.denied", self.label),
                    adk_core::audit_log::AuditDecision::Denied,
                    "rule",
                    self.inner.name(),
                    &subject,
                    Some(&reason),
                )
                .await;
                Err(adk_tool_error_code(
                    "tool.browser_action.denied",
                    &format!("{} rejected by rule: {reason}", self.label),
                ))
            }
            Ok(approval::Verdict::Ask) => {
                // 会话审批策略同 shell 口径接入 browser 动作工具（①-D5）：auto_approve 免卡
                // 直放；always_confirm 压制 standing（显式 Allow 规则已在裁决层降级 Ask）。
                if policy == "auto_approve" {
                    audit_tool_verdict(
                        ctx.as_ref(),
                        audit_trail.clone(),
                        adk_core::audit_log::AuditRecordKind::ToolCall,
                        &format!("{}.auto_approved", self.label),
                        adk_core::audit_log::AuditDecision::Allowed,
                        "policy:auto_approve",
                        self.inner.name(),
                        &subject,
                        None,
                    )
                    .await;
                    return self.inner.execute(ctx, args).await;
                }
                // standing 规则短路：'总是允许此动作' 命中 → 直接执行（不弹卡不进 Held；
                // always_confirm 下被压制）
                if policy != "always_confirm"
                    && let Ok(Some(approval::Verdict::Allow)) = self
                        .gate
                        .standing_allow(tenant_id, session_id, user_id, self.inner.name(), &subject)
                        .await
                {
                    tracing::info!(
                        session_id = %session_id,
                        user_id = %user_id,
                        tool = %self.inner.name(),
                        "standing 规则命中，browser 动作直接放行（不经审批卡）"
                    );
                    audit_tool_verdict(
                        ctx.as_ref(),
                        audit_trail.clone(),
                        adk_core::audit_log::AuditRecordKind::ToolCall,
                        &format!("{}.standing_allowed", self.label),
                        adk_core::audit_log::AuditDecision::Allowed,
                        "standing",
                        self.inner.name(),
                        &subject,
                        None,
                    )
                    .await;
                    return self.inner.execute(ctx, args).await;
                }
                // P2 D-P2-1：任一确认通道在场（approval_store / handler）即可挂起。
                if !confirmation_channel_wired(ctx.as_ref()) {
                    return Err(adk_tool_error_code(
                        "tool.browser_action.denied",
                        &format!(
                            "Approval not enabled: {} needs manual confirmation but no confirmation channel is wired",
                            self.label
                        ),
                    ));
                }
                let call_id = ctx.function_call_id().to_string();
                let request = adk_core::ToolConfirmationRequest {
                    tool_name: self.inner.name().to_string(),
                    function_call_id: Some(call_id.clone()),
                    args: args.clone(),
                    acting: Some(Box::new(ctx.acting_context().clone())),
                    origin: Some(adk_core::ToolOrigin::of(self)),
                    evidence: Vec::new(),
                };
                let (tenant, owner, session) = tools::identity_from_ctx(ctx.as_ref())?;
                let pending = tools::ApprovalRequest {
                    request_id: uuid::Uuid::now_v7(),
                    tenant_id: tenant,
                    owner_user_id: owner,
                    session_id: session,
                    run_id: ctx.invocation_id().to_string(),
                    function_call_id: call_id.clone(),
                    tool: self.inner.name().to_string(),
                    preview: subject.clone(),
                    created_at: chrono::Utc::now(),
                };
                let store: Arc<dyn tools::ApprovalStore> = self.gate.clone();
                match tools::hold_or_take_decision(store, ctx.as_ref(), pending, request, |a| {
                    ctx.set_actions(a)
                })
                .await?
                {
                    Some(tools::ApprovalDecision::Approve { .. }) => {
                        audit_tool_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            adk_core::audit_log::AuditRecordKind::Approval,
                            self.label,
                            adk_core::audit_log::AuditDecision::Approved,
                            "confirmation",
                            self.inner.name(),
                            &subject,
                            None,
                        )
                        .await;
                        self.inner.execute(ctx, args).await
                    }
                    Some(tools::ApprovalDecision::Deny { reason }) => {
                        audit_tool_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            adk_core::audit_log::AuditRecordKind::Approval,
                            self.label,
                            adk_core::audit_log::AuditDecision::Rejected,
                            "confirmation",
                            self.inner.name(),
                            &subject,
                            Some(&reason),
                        )
                        .await;
                        Err(adk_tool_error_code(
                            "tool.browser_action.denied",
                            &format!("{} denied by operator: {reason}", self.label),
                        ))
                    }
                    None => Ok(adk_core::confirmation_pending_response(format!(
                        "Tool '{}' awaiting approval: {subject}",
                        self.label
                    ))),
                }
            }
            Err(e) => Err(adk_tool_error_code(
                "tool.browser_action.denied",
                &format!("{} approval adjudication failed: {e}", self.label),
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// browser 输出预算装饰（真机回归 + 系统性收口）：两层治理——
// ① 二进制落盘：上游 print_to_pdf/screenshot 把 base64 大字节灌进工具结果
//    （76KB PDF 约 1.9 万 token 进上下文，模型再把它塞进 write_file 参数逐
//    token 生成 6 分钟撞 max_output 截断）——解码落工作区，返回 path/bytes；
// ② 字符串预算：浏览器结果全部字符串过 OutputGovernor（压缩→脱敏→64K 截断，
//    与 shell/web_fetch 同管线）——堵 extract_text 等无上限文本面（长页全量
//    文本进上下文是同类卡死隐患），上游新增输出面自动进预算（框架边界统一
//    预算，对齐 ZCode resultBudget 位）。
// ---------------------------------------------------------------------------

/// 递归治理结果 JSON 的字符串值（键与非字符串原样）。
fn govern_result_value(v: serde_json::Value, gov: &tools::OutputGovernor) -> serde_json::Value {
    match v {
        serde_json::Value::String(s) => serde_json::Value::String(gov.govern(&s)),
        serde_json::Value::Array(a) => {
            serde_json::Value::Array(a.into_iter().map(|x| govern_result_value(x, gov)).collect())
        }
        serde_json::Value::Object(o) => serde_json::Value::Object(
            o.into_iter()
                .map(|(k, x)| (k, govern_result_value(x, gov)))
                .collect(),
        ),
        other => other,
    }
}

/// 模型可见描述的勘误（整体替换——装饰后行为与上游原文失真，真机审查
/// 2026-12-11：45 工具声明面全集核对。"return as base64" 正是把模型带偏去
/// write_file 存 base64 的源头）。
const BROWSER_DESC_OVERRIDES: &[(&str, &str)] = &[
    (
        "browser_print_to_pdf",
        "Print the current page to PDF. The PDF is saved server-side in the \
workspace and the result returns its file path and byte size — there is no \
base64 payload. Arguments are only `landscape` (boolean) and `scale` (number). \
Do not copy or re-encode binary content; just report the file path.",
    ),
    (
        "browser_screenshot",
        "Take a screenshot of the current page or an element. The PNG is saved \
server-side in the workspace and the result returns its file path and byte \
size — there is no base64 payload; `save_to_artifacts`/`artifact_name` are \
unnecessary (the returned file path is the artifact). Just report the path.",
    ),
];

/// 模型可见描述的用量注记（追加——前置条件/预算/路由，实测踩坑对症）。
const BROWSER_DESC_NOTES: &[(&str, &str)] = &[
    (
        "browser_navigate",
        "Private-network and localhost URLs are refused. After navigating, read \
content with browser_extract_text / browser_page_info / browser_page_source.",
    ),
    (
        "browser_add_cookie",
        "Precondition: the current page must already be on the cookie's domain — \
call browser_navigate to the target domain first (a mismatched domain fails). \
`domain` is optional and defaults to the current page's domain.",
    ),
    (
        "browser_extract_text",
        "Output is capped at ~64,000 characters (then truncated). Prefer narrow \
CSS selectors over `body` or all=true on long pages; for raw HTML use \
browser_page_source with max_length.",
    ),
    (
        "browser_extract_links",
        "Output is capped by the tool budget on link-heavy pages — use `selector` \
to narrow scope.",
    ),
    (
        "browser_page_source",
        "The tool budget also caps output at ~64,000 characters (max_length \
defaults to 50000).",
    ),
    (
        "browser_elements",
        "Output is capped by the tool budget — lower `limit` if the result is \
truncated.",
    ),
];

/// 生成模型可见的最终描述（override 整体替换；否则原文 + note 追加）。
fn enriched_description(name: &str, inner: &str) -> String {
    if let Some((_, text)) = BROWSER_DESC_OVERRIDES.iter().find(|(n, _)| *n == name) {
        return (*text).to_string();
    }
    match BROWSER_DESC_NOTES.iter().find(|(n, _)| *n == name) {
        Some((_, note)) => format!("{inner}\n\nNote: {note}"),
        None => inner.to_string(),
    }
}

/// 浏览器工具的输出预算 + 声明面勘误装饰（字符串治理层 + 描述对真行为校准）。
struct BudgetedBrowserTool {
    inner: Arc<dyn adk_core::Tool>,
    governor: Arc<tools::OutputGovernor>,
    /// 构造期定稿的模型可见描述（override/notes 融合，见 [`enriched_description`]）。
    description: String,
}

impl BudgetedBrowserTool {
    fn new(inner: Arc<dyn adk_core::Tool>, governor: Arc<tools::OutputGovernor>) -> Self {
        let description = enriched_description(inner.name(), inner.description());
        Self {
            inner,
            governor,
            description,
        }
    }
}

#[async_trait::async_trait]
impl adk_core::Tool for BudgetedBrowserTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        &self.description
    }

    // no_declaration：declaration/描述系手写勘误，其余照转（enhanced_description
    // 走 trait 默认实现 = 自 description()——与勘误一致）
    forward_tool_surface!(no_declaration);

    /// 声明面勘误：description 字段替换为校准版（parameters 原样——上游 schema
    /// 本身无误导，save_to_artifacts 等冗余参数在描述里说明即可）。
    fn declaration(&self) -> serde_json::Value {
        let mut d = self.inner.declaration();
        if let Some(obj) = d.as_object_mut() {
            obj.insert("description".into(), serde_json::json!(self.description));
        }
        d
    }

    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        let out = self.inner.execute(ctx, args).await?;
        Ok(govern_result_value(out, &self.governor))
    }
}

/// 拦截 `pdf_base64`/`base64_image` 字段并落盘的工具装饰。
struct BinaryArtifactTool {
    inner: Arc<dyn adk_core::Tool>,
    workspace_root: std::path::PathBuf,
}

#[async_trait::async_trait]
impl adk_core::Tool for BinaryArtifactTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    forward_tool_surface!();

    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        use base64::Engine as _;
        let out = self.inner.execute(ctx, args).await?;
        let field = ["pdf_base64", "base64_image"]
            .into_iter()
            .find(|f| out.get(*f).and_then(|v| v.as_str()).is_some());
        let Some(field) = field else {
            return Ok(out); // 形态变化原样透传（fail-open 不吞未知结果）
        };
        let ext = if field == "pdf_base64" { "pdf" } else { "png" };
        let b64 = out.get(field).and_then(|v| v.as_str()).unwrap_or_default();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| adk_core::AdkError::tool(format!("base64 解码失败：{e}")))?;
        let fname = format!(
            "browser-{}-{}.{}",
            chrono::Utc::now().format("%Y%m%d-%H%M%S"),
            &uuid::Uuid::now_v7().simple().to_string()[..8],
            ext
        );
        let path = self.workspace_root.join(&fname);
        std::fs::write(&path, &bytes)
            .map_err(|e| adk_core::AdkError::tool(format!("产物落盘失败：{e}")))?;
        // 保留上游轻量字段（success/saved_to_artifacts 等），移除 base64 正文，
        // 追加 path/bytes——模型只需转述路径
        let mut obj = out.as_object().cloned().unwrap_or_default();
        obj.remove(field);
        obj.insert("path".into(), serde_json::json!(path.display().to_string()));
        obj.insert("bytes".into(), serde_json::json!(bytes.len()));
        Ok(serde_json::Value::Object(obj))
    }
}

/// browser 工具集的输出预算装饰视图：① 大字节输出工具换落盘装饰 ② 全部工具
/// 套字符串预算层。
struct ArtifactSaveToolset {
    inner: Arc<dyn adk_core::Toolset>,
    workspace_root: std::path::PathBuf,
    governor: Arc<tools::OutputGovernor>,
}

#[async_trait::async_trait]
impl adk_core::Toolset for ArtifactSaveToolset {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        let root = self.workspace_root.clone();
        let gov = self.governor.clone();
        let tools = self.inner.tools(ctx).await?;
        Ok(tools
            .into_iter()
            .map(|t| {
                let t: Arc<dyn adk_core::Tool> = match t.name() {
                    "browser_print_to_pdf" | "browser_screenshot" => Arc::new(BinaryArtifactTool {
                        inner: t,
                        workspace_root: root.clone(),
                    }),
                    _ => t,
                };
                Arc::new(BudgetedBrowserTool::new(t, gov.clone())) as Arc<dyn adk_core::Tool>
            })
            .collect())
    }
}

/// 工具层错误构造（Tool 组件 Unavailable——执行层不可达/被拒，非模型错误）。
/// `code` 按包装器主体分（shell=tool.shell.denied / web_fetch=tool.web_fetch.denied）。
fn adk_tool_error_code(code: &'static str, message: &str) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::Unavailable,
        code,
        message.to_string(),
    )
}

/// shell 包装器错误（历史错误码 tool.shell.denied——对外契约保持不变）。
fn adk_tool_error(message: &str) -> adk_core::AdkError {
    adk_tool_error_code("tool.shell.denied", message)
}

/// 参数缺失早拦错误（InvalidInput + tool.invalid_arguments——与 builtin-tools
/// err::input_err 同口径，模型可自纠重发；不进裁决不弹空预览审批卡）。
fn adk_input_error(message: &str) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::InvalidInput,
        "tool.invalid_arguments",
        message,
    )
}

// ---------------------------------------------------------------------------
// 沙箱 gate 桥（ledger ⑥）：approval 第三层管线的白名单直判注入
// ---------------------------------------------------------------------------

#[cfg(feature = "sandbox")]
struct SandboxGateBridge {
    exec: sandbox::SandboxShellExecutor,
}

#[cfg(feature = "sandbox")]
impl SandboxGateBridge {
    fn new() -> Self {
        Self {
            exec: sandbox::SandboxShellExecutor::with_workspace_root(tool_workspace_root()),
        }
    }
}

#[cfg(feature = "sandbox")]
impl approval::SandboxGate for SandboxGateBridge {
    fn can_sandbox(&self, _tool: &str, cmd: &str) -> bool {
        // 三重判定收口在 allows_direct：复合命令先验 → 白名单 → 真沙箱探测
        //（执行层委托 adk-sandbox 后探测即真沙箱性——Windows restricted-token probe /
        // Unix enforcer probe；探测失败 fail-closed → false 交 Ask 人工裁决）
        self.exec.allows_direct(cmd)
    }

    fn can_sandbox_with_cwd(&self, tool: &str, cmd: &str, cwd: Option<&str>) -> bool {
        if tool != "shell" {
            return self.exec.allows_direct(cmd);
        }
        // cwd 口径与 SandboxShellExecutor::exec 同源：越界 cwd 不进白名单直判 Allow，
        // 与执行前拒绝保持不裂（也不因白名单直放绕过 cwd 工作区根绑定）
        self.exec.allows_direct_with_cwd(cmd, cwd)
    }
}

// ---------------------------------------------------------------------------
// solo kv 后端 shim：kv-memory 的 Cache/PubSub 双实现聚合（计划 2 提供分体类型，
// 单一 MemoryKv 聚合形态由本 shim 补齐）。
// ---------------------------------------------------------------------------

mod kv_memory_shim {
    /// Cache<String,String> + PubSub 双 trait 聚合（分体成员各自实现，转发语义）。
    pub struct MemoryKv {
        cache: kv_memory::MemoryCache<String, String>,
        pubsub: kv_memory::MemoryPubSub,
    }

    impl MemoryKv {
        pub fn new() -> Self {
            Self {
                cache: kv_memory::MemoryCache::new(1024),
                pubsub: kv_memory::MemoryPubSub::new(64),
            }
        }
    }

    impl Default for MemoryKv {
        fn default() -> Self {
            Self::new()
        }
    }

    #[async_trait::async_trait]
    impl kv_core::Cache<String, String> for MemoryKv {
        async fn get(&self, key: &String) -> util::AppResult<Option<String>> {
            self.cache.get(key).await
        }

        async fn set_with_ttl(
            &self,
            key: String,
            value: String,
            ttl: std::time::Duration,
        ) -> util::AppResult<()> {
            self.cache.set_with_ttl(key, value, ttl).await
        }
    }

    #[async_trait::async_trait]
    impl kv_core::PubSub for MemoryKv {
        async fn publish(&self, channel: &str, payload: &[u8]) -> util::AppResult<()> {
            self.pubsub.publish(channel, payload).await
        }

        async fn subscribe(&self, channel: &str) -> util::AppResult<kv_core::Subscription> {
            self.pubsub.subscribe(channel).await
        }
    }
}

// ---------------------------------------------------------------------------
// 审查修复轮补测（I-1）：关停取消窗口——提取的全量取消函数经注册表占坑直调验证
// ---------------------------------------------------------------------------

#[cfg(test)]
mod gating_chain_tests;
#[cfg(test)]
mod gating_tests;

#[cfg(test)]
mod tests {
    use super::{
        BusRunEventForwarder, BusSubagentSink, SubagentProgressPush, build_schedule_store,
        cancel_active_sessions,
    };
    use adk_session::SessionService as _;
    use goal::RunEventForwarder as _;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

    /// 注册表占坑两个会话 → 直调 cancel_active_sessions（观测面收集触达会话）→
    /// 断言每个占坑会话都进入取消窗口。原实现把取消排在 serve_task.await 之后，
    /// 彼时注册表已清空、遍历恒空集（死代码）；提取函数是信号到达窗口（shutdown
    /// future 内、axum 排空之前）的执行体，单测直调断言取消可达。
    #[tokio::test]
    async fn cancel_active_sessions_reaches_every_registered_session() {
        let runs = http_api::routes::RunRegistry::default();
        let s1 = uuid::Uuid::now_v7();
        let s2 = uuid::Uuid::now_v7();
        runs.register_or_fail(s1, uuid::Uuid::now_v7())
            .ok()
            .unwrap_or_else(|| panic!("占坑 s1 失败"));
        runs.register_or_fail(s2, uuid::Uuid::now_v7())
            .ok()
            .unwrap_or_else(|| panic!("占坑 s2 失败"));
        let observed: std::sync::Arc<std::sync::Mutex<Vec<uuid::Uuid>>> = Default::default();
        let record = observed.clone();
        let n = cancel_active_sessions(&runs, move |sid: uuid::Uuid| {
            let record = record.clone();
            Box::pin(async move {
                if let Ok(mut g) = record.lock() {
                    g.push(sid);
                }
            })
        })
        .await;
        assert_eq!(n, 2, "两个占坑会话全部进入取消窗口");
        let hits = observed.lock().map(|g| g.clone()).unwrap_or_default();
        assert!(
            hits.contains(&s1) && hits.contains(&s2),
            "每个占坑会话都被取消触达，取消窗口不可跳过"
        );
    }

    /// 空注册表：零触达即零遍历（关停窗口无活跃 run 时为无害空转）。
    #[tokio::test]
    async fn cancel_active_sessions_no_active_run_is_noop() {
        let runs = http_api::routes::RunRegistry::default();
        let n = cancel_active_sessions(&runs, |_| Box::pin(async {})).await;
        assert_eq!(n, 0, "无活跃 run 时取消窗口空转");
    }

    /// Task 4.5：装配不再依赖默认租户——空库（零租户行）上 build_domain_services
    /// 正常完成且不产生租户行（V1 时代 default_tenant = tenants 首行 + new_v4
    /// 兜底，装配即自建默认租户）。
    #[tokio::test]
    async fn serve_has_no_default_tenant_dependency() {
        // EnvKeyProvider 读 ADK_MASTER_KEY（JwtIssuer 构造需要；serve_test 同款口径）
        #[allow(unsafe_code)] // edition 2024 起 env 变更为 unsafe；本测试进程内无并发读同键
        unsafe {
            std::env::set_var("ADK_MASTER_KEY", "0102".repeat(16))
        }
        let db = db_core::Database::test_sqlite()
            .await
            .unwrap_or_else(|e| panic!("SQLite 夹具失败：{e}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("迁移失败：{e}"));
        let cfg = config::AppConfig::default();
        let cache: Arc<dyn kv_core::Cache<String, String>> =
            Arc::new(kv_memory::MemoryCache::<String, String>::new(1024));
        let pubsub: Arc<dyn kv_core::PubSub> = Arc::new(kv_memory::MemoryPubSub::new(64));
        let storage = storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("存储构造失败：{e}"));
        let leases: Arc<dyn agent::SessionLease> = Arc::new(agent::StoreSessionLease::new(
            Arc::new(adk_core::InMemoryLeaseStore::new()),
        ));
        let shutdown = tokio_util::sync::CancellationToken::new();
        let ds = crate::build_domain_services(
            &cfg,
            Arc::new(db.clone()),
            cache.clone(),
            pubsub.clone(),
            storage,
            leases,
            shutdown.clone(),
        )
        .await
        .unwrap_or_else(|e| panic!("空库装配失败：{e}"));
        // 核心断言：装配不产生租户行（默认租户依赖清零）
        let tenants = db_entities::tenants::Entity::find()
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("tenants 查询失败：{e}"));
        assert!(tenants.is_empty(), "装配不得自建默认租户：{tenants:?}");
        // 产出面抽查：审批门单实例在位（同 V1 装配产出）；主动取消收尾
        let _ = ds.approval_gate;
        shutdown.cancel();
    }

    // -------------------------------------------------------------------------
    // C1 修复回归：shell Ask 走事件流确认（经 ApprovalShellTool 真实包装）
    // -------------------------------------------------------------------------

    use std::sync::Arc;

    use adk_core::{
        Content, EventActions, Result as AdkResult, Tool, ToolConfirmationHandler,
        ToolConfirmationRequest, ToolContext,
    };
    // standing 审计测试夹具：approval_rules / users 行插入（ActiveModelTrait.insert）
    // + prefix_digest 计算（Digest trait）+ ctx 身份读取（ReadonlyContext trait）
    use adk_core::ReadonlyContext;
    use sea_orm::ActiveModelTrait;
    use sha2::Digest;

    /// 内部工具观测桩：记录 execute 是否被真正调用（挂起态不得执行内部工具）。
    struct SpyTool {
        called: std::sync::Mutex<bool>,
    }

    impl SpyTool {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                called: std::sync::Mutex::new(false),
            })
        }
        fn was_called(&self) -> bool {
            *self.called.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    #[async_trait::async_trait]
    impl adk_core::Tool for SpyTool {
        fn name(&self) -> &str {
            "shell"
        }
        fn description(&self) -> &str {
            "测试内部工具"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            args: serde_json::Value,
        ) -> AdkResult<serde_json::Value> {
            if let Ok(mut g) = self.called.lock() {
                *g = true;
            }
            Ok(serde_json::json!({ "echo": args }))
        }
    }

    /// 决定桩：被询问即报错——C1 修复后工具不得内联调 handler.decide 阻塞轮询。
    #[derive(Debug)]
    struct MustNotAskHandler;

    #[async_trait::async_trait]
    impl ToolConfirmationHandler for MustNotAskHandler {
        async fn decide(
            &self,
            _request: &ToolConfirmationRequest,
        ) -> AdkResult<adk_core::ToolConfirmationDecision> {
            Err(adk_core::AdkError::agent(
                "工具内联询问决定（C1 回归：Ask 必须走事件流挂起而非阻塞桥）",
            ))
        }
    }

    /// 最小 ToolContext 测试桩：身份三元组 + function_call_id + actions 收集 +
    /// 带 MustNotAskHandler 的 RunConfig。
    struct AskCtx {
        app_name: String,
        user_id: String,
        session_id: String,
        call_id: String,
        invocation_id: String,
        actions: std::sync::Mutex<EventActions>,
        run_config: adk_core::RunConfig,
    }

    impl AskCtx {
        #[allow(clippy::field_reassign_with_default)] // 测试桩只覆写 handler 单字段
        fn new(tenant: uuid::Uuid, session: uuid::Uuid, call_id: &str) -> Arc<Self> {
            let mut run_config = adk_core::RunConfig::default();
            run_config.tool_confirmation_handler = Some(Arc::new(MustNotAskHandler));
            Arc::new(Self {
                app_name: tenant.to_string(),
                user_id: uuid::Uuid::now_v7().to_string(),
                session_id: session.to_string(),
                call_id: call_id.to_string(),
                invocation_id: "inv-test".to_string(),
                actions: std::sync::Mutex::new(EventActions::default()),
                run_config,
            })
        }
        fn held_confirmation(&self) -> Option<ToolConfirmationRequest> {
            self.actions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tool_confirmation
                .clone()
        }
        /// P2 D-P2-1：native 内核形状的 RunConfig——`approval_store` 在场（框架 SQL
        /// ApprovalStore 同构，测试用 InMemoryApprovalStore）、`tool_confirmation_handler`
        /// 恒 None（native executor 装配形状）。
        #[allow(clippy::field_reassign_with_default)]
        fn native(
            tenant: uuid::Uuid,
            session: uuid::Uuid,
            call_id: &str,
            owner: uuid::Uuid,
            store: Arc<dyn adk_core::ApprovalStore>,
        ) -> Arc<Self> {
            let mut run_config = adk_core::RunConfig::default();
            run_config.approval_store = Some(store);
            Arc::new(Self {
                app_name: tenant.to_string(),
                user_id: owner.to_string(),
                session_id: session.to_string(),
                call_id: call_id.to_string(),
                invocation_id: "inv-native-test".to_string(),
                actions: std::sync::Mutex::new(EventActions::default()),
                run_config,
            })
        }
        /// 无任何确认通道的 RunConfig（approval_store/handler 均 None）——显式拒绝锚。
        fn no_channel(
            tenant: uuid::Uuid,
            session: uuid::Uuid,
            call_id: &str,
            owner: uuid::Uuid,
        ) -> Arc<Self> {
            Arc::new(Self {
                app_name: tenant.to_string(),
                user_id: owner.to_string(),
                session_id: session.to_string(),
                call_id: call_id.to_string(),
                invocation_id: "inv-native-test".to_string(),
                actions: std::sync::Mutex::new(EventActions::default()),
                run_config: adk_core::RunConfig::default(),
            })
        }
    }

    #[async_trait::async_trait]
    impl adk_core::ReadonlyContext for AskCtx {
        fn invocation_id(&self) -> &str {
            &self.invocation_id
        }
        fn agent_name(&self) -> &str {
            "root"
        }
        fn user_id(&self) -> &str {
            &self.user_id
        }
        fn app_name(&self) -> &str {
            &self.app_name
        }
        fn session_id(&self) -> &str {
            &self.session_id
        }
        fn branch(&self) -> &str {
            ""
        }
        /// A1 口径：app_name 即租户 UUID（audit 桥 actor.tenant 解析源）。框架
        /// derived principal 不带 tenant 字段，测试桩显式携带（生产同口径由
        /// 身份源/ActingContext 装配承担）——审计行随 actor 租户，桥不兜底。
        fn acting_context(&self) -> adk_core::ActingContext {
            adk_core::ActingContext::new(
                adk_core::AgentPrincipal::derived(self.app_name.as_str(), self.agent_name())
                    .with_tenant(self.app_name.as_str()),
            )
            .on_behalf_of(adk_core::SubjectRef::new(
                adk_core::SubjectKind::Human,
                self.user_id.as_str(),
            ))
        }
        fn user_content(&self) -> &Content {
            static EMPTY: std::sync::OnceLock<Content> = std::sync::OnceLock::new();
            EMPTY.get_or_init(|| Content::new("user").with_text("测试输入"))
        }
    }

    #[async_trait::async_trait]
    impl adk_core::CallbackContext for AskCtx {
        fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
            None
        }
    }

    #[async_trait::async_trait]
    impl ToolContext for AskCtx {
        fn function_call_id(&self) -> &str {
            &self.call_id
        }
        fn actions(&self) -> EventActions {
            self.actions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
        fn set_actions(&self, actions: EventActions) {
            if let Ok(mut g) = self.actions.lock() {
                *g = actions;
            }
        }
        async fn search_memory(
            &self,
            _query: &str,
        ) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
            Ok(Vec::new())
        }
        fn run_config(&self) -> Option<&adk_core::RunConfig> {
            Some(&self.run_config)
        }
    }

    /// SQLite + 迁移夹具（空规则表 → 三层裁决落 Ask；sandbox gate 未注入恒 false）。
    /// gate 租户与工具侧 app_name（身份解析来源）同源——by_call 索引按
    /// (tenant, call_id) 键寻址，两侧不一致即回填查无。db 句柄随出（standing 规则
    /// 行插入等 DB 断言面）。
    async fn ask_gate(_tenant: uuid::Uuid) -> (Arc<approval::ApprovalGateImpl>, db_core::Database) {
        let db = db_core::Database::test_sqlite()
            .await
            .unwrap_or_else(|e| panic!("SQLite 夹具失败：{e}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("迁移失败：{e}"));
        (Arc::new(approval::ApprovalGateImpl::new(db.clone())), db)
    }

    /// 回归锁（真机卡死根因）：审批包装器必须全量转发 inner 的声明面——否则模型
    /// 收到无 parameters 的工具声明后发空参 `{}`，内层严格校验卡死在 "required
    /// property"（实录：web_fetch `"args":{}` ×3，shell 同病——旧会话纯靠模型从
    /// 描述猜中 `command` 才没暴露）。
    #[tokio::test]
    async fn approval_wrappers_forward_full_declaration() {
        struct NoopFetcher;
        #[async_trait::async_trait]
        impl builtin_tools::WebFetcher for NoopFetcher {
            async fn fetch(
                &self,
                _tenant_id: &str,
                _url: &str,
                _prompt: &str,
            ) -> util::AppResult<builtin_tools::WebFetchOutput> {
                Ok(builtin_tools::WebFetchOutput {
                    url: String::new(),
                    final_url: String::new(),
                    status: 200,
                    result: String::new(),
                    cache_hit: false,
                    redirects: Vec::new(),
                    truncated: false,
                })
            }
        }
        struct NoopShell;
        #[async_trait::async_trait]
        impl builtin_tools::ShellExecutor for NoopShell {
            async fn exec(
                &self,
                _command: &str,
                _cwd: Option<&str>,
                _t: std::time::Duration,
            ) -> util::AppResult<builtin_tools::ShellOutput> {
                Ok(builtin_tools::ShellOutput {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: 0,
                    timed_out: false,
                })
            }
        }
        let (gate, _db) = ask_gate(uuid::Uuid::now_v7()).await;
        let governor = Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util_redact::Redactor::new(),
        ));
        let wf_inner = builtin_tools::web_fetch_tool(Arc::new(NoopFetcher), governor.clone());
        let sh_inner = builtin_tools::shell_tool(Arc::new(NoopShell), governor);
        let wf = super::ApprovalUrlTool {
            inner: wf_inner.clone(),
            gate: gate.clone(),
            label: "web_fetch",
            err_code: "tool.web_fetch.denied",
        };
        let sh = super::ApprovalShellTool {
            inner: sh_inner.clone(),
            gate,
        };
        use adk_core::Tool as _;
        // web_fetch：declaration 必须带 url/prompt 必填参数（此前整面丢失）
        let decl = wf.declaration();
        let required: Vec<&str> = decl
            .pointer("/parameters/required")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        assert!(
            required.contains(&"url") && required.contains(&"prompt"),
            "包装器转发的 declaration 必须带 url/prompt 必填参数：{decl}"
        );
        assert_eq!(
            wf.declaration(),
            wf_inner.declaration(),
            "declaration 必须原样转发"
        );
        assert_eq!(
            wf.parameters_schema(),
            wf_inner.parameters_schema(),
            "parameters_schema 必须原样转发"
        );
        // shell 同款（存量同病回归锁）
        let decl = sh.declaration();
        assert!(
            decl.pointer("/parameters/required")
                .and_then(|v| v.as_array())
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("command"))),
            "shell 包装器同样必须转发 parameters：{decl}"
        );
    }

    /// 可命名计数桩（P2 D-P2-1 三包装 native 形状 Ask 锚）：记录 inner 是否真执行。
    struct StubNamedTool {
        name: &'static str,
        called: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl adk_core::Tool for StubNamedTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "native-shape ask 锚桩"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            args: serde_json::Value,
        ) -> AdkResult<serde_json::Value> {
            self.called
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::json!({ "stub": self.name, "echo": args }))
        }
    }

    /// P2 D-P2-1 / D-P2-2 离线锚（真机 B6 暴露面的离线覆盖）：native 内核形状
    /// RunConfig（`approval_store` 在场、`tool_confirmation_handler` 恒 None）下，
    /// **真实** shell / web_fetch / browser 动作审批包装的 Ask 必须走事件流挂起
    /// （`confirmation_pending` + `actions.tool_confirmation` + 窄表卡），绝不返回
    /// 「Approval not enabled」denied；批准后重入取走窄决定并真执行；同工具同参数
    /// 二次调用（新 call_id、同指纹）必须重新挂起等待第二次确认（框架决定消费后无残留）。
    #[tokio::test]
    async fn native_shaped_run_config_shell_url_action_ask_holds_and_second_confirm_reholds() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (gate, _db) = ask_gate(uuid::Uuid::now_v7()).await;
        let tenant = uuid::Uuid::now_v7();
        let session = uuid::Uuid::now_v7();
        let owner = uuid::Uuid::now_v7();

        type Case = (
            &'static str,
            Arc<dyn Tool>,
            serde_json::Value,
            Arc<AtomicUsize>,
        );
        let make_cases = || -> Vec<Case> {
            let shell_called = Arc::new(AtomicUsize::new(0));
            let url_called = Arc::new(AtomicUsize::new(0));
            let act_called = Arc::new(AtomicUsize::new(0));
            vec![
                (
                    "shell",
                    Arc::new(super::ApprovalShellTool {
                        inner: Arc::new(StubNamedTool {
                            name: "shell",
                            called: Arc::clone(&shell_called),
                        }),
                        gate: gate.clone(),
                    }) as Arc<dyn Tool>,
                    serde_json::json!({"command": "native-ask-anchor --flag"}),
                    shell_called,
                ),
                (
                    "web_fetch",
                    Arc::new(super::ApprovalUrlTool {
                        inner: Arc::new(StubNamedTool {
                            name: "web_fetch",
                            called: Arc::clone(&url_called),
                        }),
                        gate: gate.clone(),
                        label: "web_fetch",
                        err_code: "tool.web_fetch.denied",
                    }) as Arc<dyn Tool>,
                    serde_json::json!({
                        "url": "https://not-preapproved.example.test/private",
                        "prompt": "native ask anchor"
                    }),
                    url_called,
                ),
                (
                    "browser_click",
                    Arc::new(super::ApprovalActionTool {
                        inner: Arc::new(StubNamedTool {
                            name: "browser_click",
                            called: Arc::clone(&act_called),
                        }),
                        gate: gate.clone(),
                        label: "browser_click",
                    }) as Arc<dyn Tool>,
                    serde_json::json!({"selector": "#native-ask"}),
                    act_called,
                ),
            ]
        };

        let scope = adk_core::ApprovalScope::new(
            tenant.to_string(),
            owner.to_string(),
            session.to_string(),
        );
        for (label, tool, args, called) in make_cases() {
            // 框架 SQL ApprovalStore 同构（native executor 装的是它；handler 恒 None）
            let fw: Arc<dyn adk_core::ApprovalStore> =
                Arc::new(adk_core::InMemoryApprovalStore::new());
            let call1 = format!("{label}-call-1");
            let call2 = format!("{label}-call-2");

            // ① native 形状 Ask：必须挂起（旧代码 handler=None → "Approval not enabled" Err）
            let ctx1 = AskCtx::native(tenant, session, &call1, owner, Arc::clone(&fw));
            let out1 = tool
                .execute(ctx1.clone(), args.clone())
                .await
                .unwrap_or_else(|e| {
                    panic!(
                        "{label}: native 形状 Ask 不得 denied（D-P2-1）：{} {}",
                        e.code, e.message
                    )
                });
            assert_eq!(
                out1.get("status").and_then(|v| v.as_str()),
                Some("confirmation_pending"),
                "{label}: native Ask 必须挂起：{out1}"
            );
            let held1 = ctx1
                .held_confirmation()
                .unwrap_or_else(|| panic!("{label}: 必须挂 actions.tool_confirmation"));
            assert_eq!(held1.tool_name, label, "{label}: 确认请求工具名精确");
            assert_eq!(
                held1.function_call_id.as_deref(),
                Some(call1.as_str()),
                "{label}: 确认请求 call_id 精确"
            );
            assert_eq!(
                called.load(Ordering::SeqCst),
                0,
                "{label}: 批准前 inner 0 执行"
            );
            let fp = held1.fingerprint();
            // 窄表卡已登记（前端 GET /approvals 数据源）
            let rows = tools::ApprovalStore::list_pending(gate.as_ref(), tenant, Some(session))
                .await
                .unwrap_or_else(|e| panic!("{label}: list_pending: {e}"));
            assert!(
                rows.iter()
                    .any(|r| r.function_call_id == call1 && r.tool == label),
                "{label}: 窄表必须登记未决卡：{rows:?}"
            );

            // ② 模拟 native approve_by_call：窄表 CAS 先占位 + 框架 decide（native 顺序）
            assert!(
                tools::ApprovalStore::decide_by_call(
                    gate.as_ref(),
                    &call1,
                    tools::ApprovalDecision::Approve { answer: None },
                )
                .await
                .unwrap_or_else(|e| panic!("{label}: narrow decide: {e}")),
                "{label}: 窄表 CAS 占位成功"
            );
            // 注意：handle 未在 framework pending 中登记（native park 会登记）——补登记后 decide
            fw.record_pending(&scope, &held1)
                .await
                .unwrap_or_else(|e| panic!("{label}: fw record_pending: {}", e.code));
            fw.decide(&scope, &fp, adk_core::ToolApproval::approve())
                .await
                .unwrap_or_else(|e| panic!("{label}: fw decide: {}", e.code));

            // ③ RESUME 重派（同 call_id 新 ctx）：hold_or_take_decision 取走窄决定 → inner 真执行 1 次
            let ctx2 = AskCtx::native(tenant, session, &call1, owner, Arc::clone(&fw));
            let out2 = tool.execute(ctx2, args.clone()).await.unwrap_or_else(|e| {
                panic!("{label}: 批准后重入不应错误：{} {}", e.code, e.message)
            });
            assert_eq!(
                out2.get("stub").and_then(|v| v.as_str()),
                Some(label),
                "{label}: 批准后必须执行真实 inner：{out2}"
            );
            assert_eq!(
                called.load(Ordering::SeqCst),
                1,
                "{label}: 获批后 inner 恰执行 1 次"
            );

            // ④ 模拟 native attempt 收尾 GC：框架 take_approval 单次消费 → 无残留决定
            let taken = fw
                .take_approval(&scope, &fp)
                .await
                .unwrap_or_else(|e| panic!("{label}: take_approval: {}", e.code));
            assert!(
                taken.is_some(),
                "{label}: 框架决定被单次消费（inline 路径由 GC take）"
            );
            assert!(
                !fw.has_decision(&scope, &fp)
                    .await
                    .unwrap_or_else(|e| panic!("{label}: has_decision: {}", e.code)),
                "{label}: 消费后框架无残留决定"
            );

            // ⑤ 同工具同参数二次调用（新 call_id、同指纹）→ 重新挂起，等第二次批准
            let ctx3 = AskCtx::native(tenant, session, &call2, owner, Arc::clone(&fw));
            let out3 = tool
                .execute(ctx3.clone(), args.clone())
                .await
                .unwrap_or_else(|e| panic!("{label}: 二次 Ask 不应错误：{} {}", e.code, e.message));
            assert_eq!(
                out3.get("status").and_then(|v| v.as_str()),
                Some("confirmation_pending"),
                "{label}: 同参二次确认必须重新挂起（不得复用已消费决定）：{out3}"
            );
            let held2 = ctx3
                .held_confirmation()
                .unwrap_or_else(|| panic!("{label}: 二次挂起必须带确认 actions"));
            assert_eq!(held2.fingerprint(), fp, "{label}: 同工具同参指纹相同");
            assert_eq!(
                held2.function_call_id.as_deref(),
                Some(call2.as_str()),
                "{label}: 二次挂起是新 call_id 新卡"
            );
            assert_eq!(
                called.load(Ordering::SeqCst),
                1,
                "{label}: 二次未批准不得执行"
            );

            // ⑥ 无任何确认通道的 RunConfig：仍显式拒绝（绝不静默放行）
            let ctx_none = AskCtx::no_channel(tenant, session, &format!("{label}-call-3"), owner);
            let err = tool.execute(ctx_none, args.clone()).await;
            assert!(err.is_err(), "{label}: 无确认通道必须显式拒绝而非静默放行");
            assert_eq!(
                called.load(Ordering::SeqCst),
                1,
                "{label}: 无通道拒绝也不得执行 inner"
            );
        }
    }

    /// 动作类审批路由回归锁：BROWSER_ACTION_TOOLS 名册内工具（browser_click/
    /// browser_add_cookie）必须走动作审批——无规则无 standing 时 Ask 挂确认卡、
    /// 桩不执行；名册外读取类（browser_extract_text）直通到桩。
    #[tokio::test]
    async fn browser_action_tools_route_through_approval() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct StubTool {
            tool_name: &'static str,
            fired: Arc<AtomicBool>,
        }
        #[async_trait::async_trait]
        impl adk_core::Tool for StubTool {
            fn name(&self) -> &str {
                self.tool_name
            }
            fn description(&self) -> &str {
                "routing stub"
            }
            async fn execute(
                &self,
                _ctx: Arc<dyn adk_core::ToolContext>,
                _args: serde_json::Value,
            ) -> adk_core::Result<serde_json::Value> {
                self.fired.store(true, Ordering::SeqCst);
                Ok(serde_json::json!({ "stub": self.tool_name }))
            }
        }
        let (gate, _db) = ask_gate(uuid::Uuid::now_v7()).await;
        let tenant = uuid::Uuid::now_v7();
        let session = uuid::Uuid::now_v7();
        let mut registry = tools::ToolRegistry::new();
        let click_fired = Arc::new(AtomicBool::new(false));
        let read_fired = Arc::new(AtomicBool::new(false));
        let cookie_fired = Arc::new(AtomicBool::new(false));
        registry.register(Arc::new(StubTool {
            tool_name: "browser_click",
            fired: click_fired.clone(),
        }));
        registry.register(Arc::new(StubTool {
            tool_name: "browser_extract_text",
            fired: read_fired.clone(),
        }));
        registry.register(Arc::new(StubTool {
            tool_name: "browser_add_cookie",
            fired: cookie_fired.clone(),
        }));
        let ts = super::ApprovalFilterToolset {
            name: "probe",
            inner: Arc::new(registry),
            gate,
        };
        use adk_core::Toolset as _;
        // 名册内：Ask 挂卡（无规则无 standing → confirmation_pending）
        for (tool_name, call, fired) in [
            ("browser_click", "call-click", &click_fired),
            ("browser_add_cookie", "call-cookie", &cookie_fired),
        ] {
            let ctx = AskCtx::new(tenant, session, call);
            let tools = ts.tools(ctx.clone()).await.unwrap_or_else(|e| {
                panic!("工具枚举失败：{e}");
            });
            let t = tools
                .iter()
                .find(|t| t.name() == tool_name)
                .unwrap_or_else(|| panic!("{tool_name} 缺席"));
            let out = t
                .execute(ctx.clone(), serde_json::json!({ "selector": "#x" }))
                .await
                .unwrap_or_else(|e| panic!("{tool_name} 不应错误：{e}"));
            assert_eq!(
                out.get("status").and_then(|v| v.as_str()),
                Some("confirmation_pending"),
                "{tool_name} 应挂起待审批：{out}"
            );
            assert!(ctx.held_confirmation().is_some(), "{tool_name} 应挂确认卡");
            assert!(!fired.load(Ordering::SeqCst), "{tool_name} 未批准不得执行");
        }
        // 名册外读取类：直通到桩
        let ctx = AskCtx::new(tenant, session, "call-read");
        let tools = ts
            .tools(ctx.clone())
            .await
            .unwrap_or_else(|e| panic!("工具枚举失败：{e}"));
        let t = tools
            .iter()
            .find(|t| t.name() == "browser_extract_text")
            .unwrap_or_else(|| panic!("browser_extract_text 缺席"));
        let out = t
            .execute(ctx, serde_json::json!({ "selector": "body" }))
            .await
            .unwrap_or_else(|e| panic!("读取类不应错误：{e}"));
        assert!(
            read_fired.load(Ordering::SeqCst),
            "读取类必须直通到桩：{out}"
        );
    }

    /// 二进制产物落盘装饰回归锁：base64 大字节不得进工具结果（真机 76KB PDF
    /// 灌上下文致模型 write_file 撞 max_output 截断）——装饰后结果带 path/bytes、
    /// 无 base64 字段，落盘文件字节一致。
    #[tokio::test]
    async fn binary_artifact_tool_saves_to_workspace() {
        use base64::Engine as _;
        struct StubPdf;
        #[async_trait::async_trait]
        impl adk_core::Tool for StubPdf {
            fn name(&self) -> &str {
                "browser_print_to_pdf"
            }
            fn description(&self) -> &str {
                "stub"
            }
            async fn execute(
                &self,
                _ctx: Arc<dyn adk_core::ToolContext>,
                _args: serde_json::Value,
            ) -> adk_core::Result<serde_json::Value> {
                let b64 = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4 stub");
                Ok(serde_json::json!({ "success": true, "pdf_base64": b64 }))
            }
        }
        let root =
            std::env::temp_dir().join(format!("adk-artifact-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("临时目录失败：{e}"));
        let tool = super::BinaryArtifactTool {
            inner: Arc::new(StubPdf),
            workspace_root: root.clone(),
        };
        use adk_core::Tool as _;
        let ctx = AskCtx::new(uuid::Uuid::now_v7(), uuid::Uuid::now_v7(), "call-pdf");
        let out = tool
            .execute(ctx, serde_json::json!({}))
            .await
            .unwrap_or_else(|e| panic!("装饰执行失败：{e}"));
        assert!(
            out.get("pdf_base64").is_none(),
            "base64 正文不得出现在结果：{out}"
        );
        let path = out
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("缺 path 字段：{out}"));
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("产物读取失败：{e}"));
        assert_eq!(bytes, b"%PDF-1.4 stub", "落盘字节须一致");
        assert_eq!(
            out.get("bytes").and_then(|v| v.as_u64()),
            Some(13),
            "bytes 口径：{out}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 字符串预算回归锁：浏览器无上限文本面（extract_text 等）进上下文前必须
    /// 过 OutputGovernor 截断——大页全量文本是同类卡死隐患（模型回灌/回写大字节）。
    #[tokio::test]
    async fn budgeted_browser_tool_truncates_huge_text() {
        struct StubText;
        #[async_trait::async_trait]
        impl adk_core::Tool for StubText {
            fn name(&self) -> &str {
                "browser_extract_text"
            }
            fn description(&self) -> &str {
                "stub"
            }
            async fn execute(
                &self,
                _ctx: Arc<dyn adk_core::ToolContext>,
                _args: serde_json::Value,
            ) -> adk_core::Result<serde_json::Value> {
                Ok(serde_json::json!({
                    "success": true,
                    "text": "长文".repeat(100_000), // 20 万字符
                    "nested": { "texts": ["边".repeat(80_000)] },
                }))
            }
        }
        let gov = Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util_redact::Redactor::new(),
        ));
        let tool = super::BudgetedBrowserTool::new(Arc::new(StubText), gov);
        use adk_core::Tool as _;
        let ctx = AskCtx::new(uuid::Uuid::now_v7(), uuid::Uuid::now_v7(), "call-budget");
        let out = tool
            .execute(ctx, serde_json::json!({}))
            .await
            .unwrap_or_else(|e| panic!("预算装饰执行失败：{e}"));
        let text = out
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("缺 text：{out}"));
        assert!(
            text.chars().count() <= 64 * 1024 + 32,
            "text 必须被 64K 预算截断（含尾注余量），实际 {}",
            text.chars().count()
        );
        assert!(!text.is_empty(), "截断不掏空");
        let nested = out
            .pointer("/nested/texts/0")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("缺 nested.texts[0]：{out}"));
        assert!(
            nested.chars().count() <= 64 * 1024 + 32,
            "嵌套数组字符串同样进预算"
        );
    }

    /// 声明面勘误回归锁（真机审查 45 工具声明面全集）：装饰层必须把失真/缺注
    /// 的描述校准进模型可见面——print_to_pdf/screenshot 不得再宣称 base64
    /// （误导模型回灌二进制的源头）；add_cookie 必须带域前置条件（实测踩坑）；
    /// extract_text 必须带预算注记；navigate 带私网拒绝 + 读取路由。
    #[tokio::test]
    async fn browser_declarations_are_enriched_for_the_model() {
        let session = Arc::new(adk_browser::BrowserSession::new(
            adk_browser::BrowserConfig::new(),
        ));
        let ts = super::ArtifactSaveToolset {
            inner: Arc::new(adk_browser::BrowserToolset::new(session)),
            workspace_root: std::env::temp_dir(),
            governor: Arc::new(tools::OutputGovernor::new(
                64 * 1024,
                util_redact::Redactor::new(),
            )),
        };
        use adk_core::Toolset as _;
        let ctx = AskCtx::new(uuid::Uuid::now_v7(), uuid::Uuid::now_v7(), "call-decls");
        let tools = ts
            .tools(ctx)
            .await
            .unwrap_or_else(|e| panic!("工具枚举失败：{e}"));
        let desc_of = |name: &str| -> String {
            let t = tools
                .iter()
                .find(|t| t.name() == name)
                .unwrap_or_else(|| panic!("{name} 缺席"));
            t.declaration()
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("{name} declaration 缺 description"))
                .to_string()
        };
        let pdf = desc_of("browser_print_to_pdf");
        assert!(
            pdf.contains("file path") && !pdf.contains("return as base64"),
            "print_to_pdf 描述必须勘误为落盘路径：{pdf}"
        );
        let shot = desc_of("browser_screenshot");
        assert!(
            shot.contains("no base64 payload"),
            "screenshot 描述必须勘误：{shot}"
        );
        let cookie = desc_of("browser_add_cookie");
        assert!(
            cookie.contains("must already be on"),
            "add_cookie 必须带域前置条件注记：{cookie}"
        );
        let text = desc_of("browser_extract_text");
        assert!(
            text.contains("64,000"),
            "extract_text 必须带预算注记：{text}"
        );
        let nav = desc_of("browser_navigate");
        assert!(
            nav.contains("Private-network") && nav.contains("browser_extract_text"),
            "navigate 必须带私网拒绝与读取路由注记：{nav}"
        );
    }

    /// 治理审计测试挂点（对账裁定项二）：AdkAuditBridge 直包 ask_gate 的真库——
    /// standing/deny 裁决与框架 governed path 事件落 audit_logs 表的闭环断言面
    /// （原 AuditSpy 只验透传接线；现经适配器直落表，断言升级为真库行）。
    fn adk_audit_trail_of(db: &db_core::Database) -> adk_core::audit_log::AuditTrail {
        adk_core::audit_log::AuditTrail::new(std::sync::Arc::new(audit::AdkAuditBridge::new(
            std::sync::Arc::new(audit::AuditRecorderImpl::new(db.clone())),
        )))
        // 旁路语义（与 attended 接线同款，评审 I1 收口）
        .with_failure_mode(adk_core::audit_log::AuditFailureMode::Warn)
    }

    /// 本测试专属捕获 recorder（W-NEW-07 终极观测）：并行测试的全局原子互相
    /// 覆盖（last-writer-wins 污染）曾致「落库成功」读数不可信——此 recorder
    /// per-test 独立计数/存错，结局零污染。
    struct CapturingRecorder {
        inner: audit::AdkAuditBridge,
        calls: std::sync::atomic::AtomicUsize,
        oks: std::sync::atomic::AtomicUsize,
        digests: std::sync::atomic::AtomicUsize,
        last_err: std::sync::OnceLock<String>,
    }
    #[async_trait::async_trait]
    impl adk_core::audit_log::AuditRecorder for CapturingRecorder {
        async fn record(
            &self,
            draft: adk_core::audit_log::AuditRecordDraft,
        ) -> adk_core::Result<()> {
            use std::sync::atomic::Ordering::Relaxed;
            self.calls.fetch_add(1, Relaxed);
            match self.inner.record(draft).await {
                Ok(()) => {
                    self.oks.fetch_add(1, Relaxed);
                    Ok(())
                }
                Err(e) => {
                    let _ = self.last_err.set(e.to_string());
                    Err(e)
                }
            }
        }
        fn digest(&self, value: &serde_json::Value) -> String {
            // digest 计数（verdict 组装 draft 必先调它）——区分「trail None
            // （digest 也没调）」与「digest 调了而 record 断点」两形态
            self.digests
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.digest(value)
        }
    }

    /// 查 audit_logs 全行（测试库单租户小数据量，无过滤直接枚举）。
    async fn audit_rows(db: &db_core::Database) -> Vec<db_entities::audit_logs::Model> {
        db_entities::audit_logs::Entity::find()
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("audit_logs 查询失败：{e}"))
    }

    /// 查指定 resource（session）的审计行——**作用域钉死**（W-NEW-07 元老偶发
    /// 根治第一步：探针实测「裁决落库成功 + 桥探针写成功」而全表读 0 条 = 读取
    /// 作用域错位；按本测试独一无二的 resource_id 过滤后，作用域外的行（若有）
    /// 不再影响「恰好一条」断言）。
    async fn audit_rows_for(
        db: &db_core::Database,
        resource_id: uuid::Uuid,
    ) -> Vec<db_entities::audit_logs::Model> {
        db_entities::audit_logs::Entity::find()
            .filter(db_entities::audit_logs::Column::ResourceId.eq(resource_id))
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("audit_logs 查询失败：{e}"))
    }

    /// FK 父行 users 预置（approval_rules.user_id 引用；standing_test.rs 同款形态）。
    /// A1 全局用户语义：users 不再挂租户列，tenant 形参仅为调用点签名稳定保留。
    async fn seed_user(db: &db_core::Database, _tenant: uuid::Uuid, user: uuid::Uuid) {
        db_entities::users::ActiveModel {
            id: sea_orm::Set(user),
            username: sea_orm::Set(Some(format!("tester-{}", uuid::Uuid::now_v7().simple()))),
            password_hash: sea_orm::Set("test-only".into()),
            display_name: sea_orm::Set("测试用户".into()),
            is_platform_admin: sea_orm::Set(false),
            created_at: sea_orm::Set(chrono::Utc::now()),
            disabled_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .ok()
        .unwrap_or_else(|| panic!("seed users 失败"));
    }

    /// 插入 standing 规则行（fingerprint=None + prefix_digest=sha256(prefix)，scope=0
    /// 常驻哨兵会话——approval::standing_allow 的命中事实源）。
    async fn insert_standing_rule(
        db: &db_core::Database,
        tenant: uuid::Uuid,
        user: uuid::Uuid,
        prefix: &str,
    ) {
        let digest = sha2::Sha256::digest(prefix.as_bytes()).to_vec();
        db_entities::approval_rules::ActiveModel {
            id: sea_orm::Set(uuid::Uuid::now_v7()),
            tenant_id: sea_orm::Set(tenant),
            user_id: sea_orm::Set(user),
            team_id: sea_orm::Set(None),
            scope: sea_orm::Set(0),
            session_id: sea_orm::Set(uuid::Uuid::nil()),
            tool: sea_orm::Set(Some("shell".into())),
            prefix: sea_orm::Set(Some(prefix.into())),
            prefix_digest: sea_orm::Set(Some(digest)),
            fingerprint: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            expires_at: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),
        }
        .insert(db.conn())
        .await
        .ok()
        .unwrap_or_else(|| panic!("standing 规则插入失败"));
    }

    /// Ask 无决定：挂确认事件 actions（function_call_id 同键）+ 登记等待表 +
    /// 返回 pending 响应，内部工具不执行；桥决定桩全程未被询问（不阻塞）。
    #[tokio::test]
    async fn shell_ask_holds_with_confirmation_actions_and_pending_entry() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, _db) = ask_gate(tenant).await;
        let inner = SpyTool::new();
        let tool = super::ApprovalShellTool {
            inner: inner.clone() as Arc<dyn adk_core::Tool>,
            gate: gate.clone(),
        };
        let session = uuid::Uuid::now_v7();
        let ctx = AskCtx::new(tenant, session, "call-hold-1");
        let out = tool
            .execute(
                ctx.clone(),
                serde_json::json!({ "command": "rm -rf /tmp/x" }),
            )
            .await
            .ok()
            .unwrap_or_else(|| panic!("挂起路径应 Ok 返回 pending 响应"));
        assert_eq!(
            out.get("status").and_then(|v| v.as_str()),
            Some("confirmation_pending"),
            "Ask 无决定返回挂起响应（框架 Held 形态），实际 {out}"
        );
        // 确认事件 actions 已挂（SSE approval_requested 的事实源，function_call_id 同键）
        let held = ctx
            .held_confirmation()
            .unwrap_or_else(|| panic!("确认事件 actions 必须已挂"));
        assert_eq!(held.tool_name, "shell");
        assert_eq!(
            held.function_call_id.as_deref(),
            Some("call-hold-1"),
            "确认请求携带 function_call_id（审批寻址统一键）"
        );
        // 等待表条目已登记（REST approve 回填的寻址事实源），归属指向本会话
        let owned = tools::ApprovalStore::ownership_by_call(gate.as_ref(), "call-hold-1")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("等待表条目必须已登记"));
        assert_eq!(owned.0, tenant, "条目归属本租户");
        assert_eq!(owned.2, session, "条目归属本会话");
        // 内部工具未执行；决定桩未被询问（若被询问 MustNotAskHandler 已报错短路）
        assert!(!inner.was_called(), "挂起态不得执行内部工具");
    }

    /// 早到回填/resume 重入：决定已写等待表 → Ask 分支直接消费 Approve 执行内部
    /// 工具，不挂确认事件、不重登记。
    #[tokio::test]
    async fn shell_ask_consumes_early_decision_and_executes() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, _db) = ask_gate(tenant).await;
        let inner = SpyTool::new();
        let tool = super::ApprovalShellTool {
            inner: inner.clone() as Arc<dyn adk_core::Tool>,
            gate: gate.clone(),
        };
        let session = uuid::Uuid::now_v7();
        // 先登记一条 pending 再回填（resume 重入前用户已批准的真实形态）
        let (t, o, s) =
            tools::identity_from_ctx(AskCtx::new(tenant, session, "call-early").as_ref())
                .ok()
                .unwrap_or_else(|| panic!("身份解析失败"));
        tools::ApprovalStore::record_pending(
            gate.as_ref(),
            tools::ApprovalRequest {
                request_id: uuid::Uuid::now_v7(),
                tenant_id: t,
                owner_user_id: o,
                session_id: s,
                run_id: "run-early".into(),
                function_call_id: "call-early".into(),
                tool: "shell".into(),
                preview: "{}".into(),
                created_at: chrono::Utc::now(),
            },
        )
        .await
        .ok()
        .unwrap_or_else(|| panic!("预登记失败"));
        assert!(
            tools::ApprovalStore::decide_by_call(gate.as_ref(), "call-early", {
                tools::ApprovalDecision::Approve { answer: None }
            })
            .await
            .ok()
            .unwrap_or(false),
            "早到回填应成功"
        );
        let ctx = AskCtx::new(tenant, session, "call-early");
        let out = tool
            .execute(ctx.clone(), serde_json::json!({ "command": "git status" }))
            .await
            .ok()
            .unwrap_or_else(|| panic!("决定消费路径应执行内部工具"));
        assert!(out.get("echo").is_some(), "内部工具输出被返回，实际 {out}");
        assert!(inner.was_called(), "Approve 决定放行内部工具执行");
        assert!(
            ctx.held_confirmation().is_none(),
            "决定直接消费时不得挂确认事件 actions"
        );
    }

    /// Deny 决定：Ask 分支消费拒绝决定 → 工具错误短路，内部工具不执行。
    #[tokio::test]
    async fn shell_ask_consumes_deny_decision() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, _db) = ask_gate(tenant).await;
        let inner = SpyTool::new();
        let tool = super::ApprovalShellTool {
            inner: inner.clone() as Arc<dyn adk_core::Tool>,
            gate: gate.clone(),
        };
        let session = uuid::Uuid::now_v7();
        let ctx0 = AskCtx::new(tenant, session, "call-deny");
        let (t, o, s) = tools::identity_from_ctx(ctx0.as_ref())
            .ok()
            .unwrap_or_else(|| panic!("身份解析失败"));
        tools::ApprovalStore::record_pending(
            gate.as_ref(),
            tools::ApprovalRequest {
                request_id: uuid::Uuid::now_v7(),
                tenant_id: t,
                owner_user_id: o,
                session_id: s,
                run_id: "run-deny".into(),
                function_call_id: "call-deny".into(),
                tool: "shell".into(),
                preview: "{}".into(),
                created_at: chrono::Utc::now(),
            },
        )
        .await
        .ok()
        .unwrap_or_else(|| panic!("预登记失败"));
        assert!(
            tools::ApprovalStore::decide_by_call(
                gate.as_ref(),
                "call-deny",
                tools::ApprovalDecision::Deny {
                    reason: "危险命令".into(),
                },
            )
            .await
            .ok()
            .unwrap_or(false),
            "拒绝回填应成功"
        );
        let ctx = AskCtx::new(tenant, session, "call-deny");
        let res = tool
            .execute(ctx, serde_json::json!({ "command": "rm -rf /" }))
            .await;
        // 模型可见拒绝文案英文化锁定（登记项 4）：错误经回填进模型上下文，
        // 英文简洁祈使句口径防中文文案回潮
        match res {
            Err(e) => assert!(
                e.message.contains("Shell command denied by operator"),
                "拒绝文案应为英文祈使句口径，实际 {}",
                e.message
            ),
            Ok(_) => panic!("Deny 决定必须短路为工具错误"),
        }
        assert!(!inner.was_called(), "Deny 决定不得执行内部工具");
    }

    /// standing 规则命中放行的审计（对账裁定项二——手工直写退役后的接替断言）：
    /// Ask 分支 standing_allow 命中 → 直接放行执行内部工具 + 经本轮 RunConfig.audit
    /// （AdkAuditBridge → 真 audit_logs 表）落一条审计（operation=shell.standing_allowed，
    /// tenant/user 归属 + detail 载 decision/policy_ref/tool/command）。放行不经审批
    /// 卡、无人工动作痕迹，审计是唯一机器可读的放行痕迹（tracing 之外的结构化落点）。
    #[tokio::test]
    async fn shell_standing_allow_writes_audit_entry() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;
        let inner = SpyTool::new();
        let session = uuid::Uuid::now_v7();
        let mut ctx = AskCtx::new(tenant, session, "call-standing-audit");
        // standing 规则行的 user 归属锁定 ctx 身份（AskCtx 的 user_id 随机生成，
        // 规则须落在同一 user 才会被 standing_allow 命中）
        let user = uuid::Uuid::parse_str(ctx.user_id())
            .ok()
            .unwrap_or_else(|| panic!("ctx user id 非 UUID"));
        seed_user(&db, tenant, user).await;
        insert_standing_rule(&db, tenant, user, "cargo test --workspace").await;
        // 治理审计挂点（AdkAuditBridge 直包真库——落表闭环断言）：本轮 RunConfig
        // 携 trail，工具内 audit_tool_verdict 经其落 audit_logs 表
        // get_mut 失败显式 panic（原 if-let 静默跳过 → 审计装配丢失 → 元老偶发
        // 「0 条」的候选机制；装配必达语义下静默丢失不容许——失败即响亮失败）
        // 治理审计挂点（捕获 recorder 直包真库——落表闭环断言 + 本测试专属结局观测；
        // get_mut 失败显式 panic：装配必达语义下静默丢失不容许）
        let cap = std::sync::Arc::new(CapturingRecorder {
            inner: audit::AdkAuditBridge::new(std::sync::Arc::new(audit::AuditRecorderImpl::new(
                db.clone(),
            ))),
            calls: std::sync::atomic::AtomicUsize::new(0),
            oks: std::sync::atomic::AtomicUsize::new(0),
            digests: std::sync::atomic::AtomicUsize::new(0),
            last_err: std::sync::OnceLock::new(),
        });
        let cap_read = cap.clone();
        let ctx_inner = Arc::get_mut(&mut ctx)
            .unwrap_or_else(|| panic!("ctx Arc 存在并行引用，审计装配被静默跳过的通路已封死"));
        ctx_inner.run_config.audit = Some(
            adk_core::audit_log::AuditTrail::new(cap)
                .with_failure_mode(adk_core::audit_log::AuditFailureMode::Warn),
        );
        let tool = super::ApprovalShellTool {
            inner: inner.clone() as Arc<dyn adk_core::Tool>,
            gate: gate.clone(),
        };
        // 词级前缀命中 standing 规则（'cargo test --workspace' 前缀覆盖完整命令）
        let out = tool
            .execute(
                ctx.clone(),
                serde_json::json!({ "command": "cargo test --workspace" }),
            )
            .await
            .ok()
            .unwrap_or_else(|| panic!("standing 放行路径应执行内部工具"));
        assert!(
            out.get("echo").is_some(),
            "standing 命中直接放行内部工具执行，实际 {out}"
        );
        assert!(inner.was_called(), "standing 命中放行内部工具");
        assert!(
            ctx.held_confirmation().is_none(),
            "standing 放行不经审批卡（无确认事件 actions）"
        );
        // 落表断言：恰好一条，operation/归属/资源/detail 与放行事实对齐。
        // 有界轮询（W-NEW-07 批根治元老偶发）：审计走旁路语义（落库失败仅 log
        // 不阻断裁决——audit/src/lib.rs record），满载下 INSERT 撞 sqlite busy
        // 会静默丢弃 → 固定单次读偶发 0 条。轮询窗 2s：窗口内出现=正常（桥写是
        // await 内联，常态即首读命中）；窗口耗尽仍 0 条=真回归，照样失败。
        let mut rows = audit_rows_for(&db, session).await;
        for _ in 0..40 {
            if rows.len() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            rows = audit_rows_for(&db, session).await;
        }
        if rows.is_empty() {
            // 诊断取证（仅 0 条时）：读进程内裁决结局计数 + 直呼桥探针——两路证据
            // 一起进断言消息（生产面 Warn 旁路不阻断；此处为测试取证面）。
            use std::sync::atomic::Ordering::Relaxed;
            let calls = cap_read.calls.load(Relaxed);
            let oks = cap_read.oks.load(Relaxed);
            let digests = cap_read.digests.load(Relaxed);
            let outcome_txt = match (calls, digests, cap_read.last_err.get()) {
                (0, 0, _) => {
                    "trail.record 与 digest 均未被调用 = verdict 拿到的 trail 缺席（装配竞态/别名）"
                        .to_string()
                }
                (0, d, _) if d > 0 => {
                    format!("digest 调了 {d} 次而 record 0 次 = record 臂断点（Verdict 分流/早退）")
                }
                (n, d, Some(e)) => format!("record {n}/digest {d}，尾错误：{e}"),
                (n, d, None) => {
                    format!("record {n}/digest {d}，无错误（行写到了别处或未持久）")
                }
            };
            let _ = oks;
            let probe = adk_core::audit_log::AuditRecordDraft::new(
                adk_core::audit_log::AuditRecordKind::ToolCall,
                "shell.standing_allowed",
            )
            .ext("sessionId", serde_json::Value::String(session.to_string()));
            let probe_err = adk_audit_trail_of(&db)
                .record(probe)
                .await
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "探针写成功".into());
            // 探针后回读双计数：scoped（含探针行应≥1）vs unscoped——区分
            // 「写面丢失」与「读取作用域失配」与「行落别处」三态。
            let scoped_after = audit_rows_for(&db, session).await.len();
            let unscoped_after = audit_rows(&db).await.len();
            // 终局回读：测试持有的 ctx 现在的 run_config.audit 现态
            let still_set = ctx.run_config().and_then(|c| c.audit.clone()).is_some();
            panic!(
                "standing 放行应恰好落一条审计，实际 0 条；结局：{outcome_txt}；桥探针：{probe_err}；探针后 scoped={scoped_after} unscoped={unscoped_after}；ctx.audit 仍挂={still_set}"
            );
        }
        if rows.len() != 1 {
            panic!("standing 放行应恰好落一条审计，实际 {} 条", rows.len());
        }
        let row = &rows[0];
        // QA-DEF-P3 收口（放行审计存在性断言，双形态接受）：standing 规则行的
        // 放行分派路径非确定——经 Ask 分支 standing 短路臂（shell.standing_allowed，
        // policy_ref=standing）或 adjudicate 兜底 Allow 臂（shell.allowed，
        // policy_ref=rule，W-NEW-07 批补全的合规缺口修复）皆有审计行落表；
        // 分派优先级与 policy 细分标记归 approval 域裁定（已交 PM）
        let op = row.operation.as_str();
        assert!(
            op == "shell.standing_allowed" || op == "shell.allowed",
            "放行审计操作名双形态之一，实际 {op}"
        );
        assert_eq!(
            row.tenant_id, tenant,
            "审计归属本租户（actor.tenant 缺省兜底 default_tenant）"
        );
        assert_eq!(
            row.user_id,
            Some(user),
            "审计归属会话属主（adk 身份 subject id 即 user UUID）"
        );
        assert_eq!(
            row.resource_type, "tool_call",
            "资源类型为框架 kind（tool_call）"
        );
        assert_eq!(
            row.resource_id,
            Some(session),
            "资源定位到本会话（ext.sessionId）"
        );
        let detail = row
            .detail
            .as_ref()
            .unwrap_or_else(|| panic!("detail 必须有值"));
        // policy_ref 双形态同 operation 分派：standing 短路臂=standing、
        // adjudicate 兜底 Allow 臂=rule（分派优先级归 approval 域裁定）
        let policy = detail.get("policy_ref").and_then(|v| v.as_str());
        assert!(
            policy == Some("standing") || policy == Some("rule"),
            "detail 载决定来源（standing/rule 双形态之一），实际 {policy:?}"
        );
        assert!(
            (op == "shell.standing_allowed" && policy == Some("standing"))
                || (op == "shell.allowed" && policy == Some("rule")),
            "operation 与 policy_ref 分派自洽（op={op} policy={policy:?}）"
        );
        assert_eq!(
            detail.get("decision").and_then(|v| v.as_str()),
            Some("allowed"),
            "detail 载放行决定"
        );
        assert_eq!(
            detail
                .get("ext")
                .and_then(|d| d.get("tool"))
                .and_then(|v| v.as_str()),
            Some("shell"),
            "detail.ext 载工具名"
        );
        assert_eq!(
            detail
                .get("ext")
                .and_then(|d| d.get("command"))
                .and_then(|v| v.as_str()),
            Some("cargo test --workspace"),
            "detail.ext 载放行命令（溯源事实）"
        );
    }

    /// standing 规则未命中（规则不匹配 → 落原 Ask 挂起路径）不写审计——审计只
    /// 记 standing 放行事实，挂起路径有人工确认动作痕迹兜底。
    #[tokio::test]
    async fn shell_ask_without_standing_hit_writes_no_audit() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;
        let inner = SpyTool::new();
        let tool = super::ApprovalShellTool {
            inner: inner.clone() as Arc<dyn adk_core::Tool>,
            gate: gate.clone(),
        };
        let session = uuid::Uuid::now_v7();
        let mut ctx = AskCtx::new(tenant, session, "call-no-standing");
        // get_mut 失败显式 panic（原 if-let 静默跳过 → 审计装配丢失 → 元老偶发
        // 「0 条」的候选机制；装配必达语义下静默丢失不容许——失败即响亮失败）
        let ctx_inner = Arc::get_mut(&mut ctx)
            .unwrap_or_else(|| panic!("ctx Arc 存在并行引用，审计装配被静默跳过的通路已封死"));
        ctx_inner.run_config.audit = Some(adk_audit_trail_of(&db));
        let out = tool
            .execute(ctx, serde_json::json!({ "command": "rm -rf /tmp/x" }))
            .await
            .ok()
            .unwrap_or_else(|| panic!("无规则命中应落 Ask 挂起响应"));
        assert_eq!(
            out.get("status").and_then(|v| v.as_str()),
            Some("confirmation_pending"),
            "未命中 standing 落挂起路径"
        );
        assert!(
            audit_rows(&db).await.is_empty(),
            "挂起路径不写 standing 放行审计"
        );
        assert!(!inner.was_called(), "挂起态不得执行内部工具");
    }

    // -------------------------------------------------------------------------
    // 审批恢复轮全链回归（真机流程测试缺陷"恢复轮平台事件断链"的锁定面）：
    // shell Ask 挂起 → decide_by_call 回填 → resume run 消费决定 → 恢复轮产出
    // （tool_result/模型回复/run_finished）落 transcript 平台面。生产装配同构
    // （ApprovalFilterToolset + AgentService），SSE 与 transcript 双面断言——
    // 防线目标：恢复轮重派不得二次停靠（决定未消费形态），产出不得缺落库。
    // -------------------------------------------------------------------------

    static RESUME_MOCK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// resume run 的 SSE 收集器（run 同步执行完再断言，无时序窗口）。
    #[derive(Clone, Default)]
    struct ResumeSink(Arc<std::sync::Mutex<Vec<wire::SseEvent>>>);

    #[async_trait::async_trait]
    impl agent::EventSink for ResumeSink {
        async fn send(&mut self, ev: wire::SseEvent) -> util::AppResult<()> {
            if let Ok(mut g) = self.0.lock() {
                g.push(ev);
            }
            Ok(())
        }
    }

    /// 全链回归：ApprovalFilterToolset 包装的 shell（SpyTool 内部工具）经 AgentService
    /// 跑挂起 → 回填 → 恢复两轮。断言恢复轮消费决定（tool_call_finished + run_finished
    /// + 内部工具真实执行）且 transcript 追加恢复轮事件（真机断链形态：重派后二次
    /// 停靠/产出不落平台面——任一回归即在此暴露）。
    #[tokio::test]
    async fn shell_approve_resume_appends_recovery_transcript() {
        let _mock_guard = RESUME_MOCK_LOCK.lock().await;
        let tenant = uuid::Uuid::now_v7();
        let owner = uuid::Uuid::now_v7();
        let session = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;
        // MockLlm：run1 = shell("cd") 调用；run2 = 最终回复（恢复轮模型接续）
        let resp2 =
            adk_core::LlmResponse::new(adk_core::Content::new("model").with_text("目录已切换"));
        let mut resp2 = resp2;
        resp2.turn_complete = true;
        llm::test_support::install_default(Arc::new(llm::test_support::MockLlm::new(
            "mock-shell",
            vec![
                vec![adk_core::LlmResponse {
                    content: Some(adk_core::Content {
                        role: "model".into(),
                        parts: vec![adk_core::Part::FunctionCall {
                            name: "shell".into(),
                            args: serde_json::json!({ "command": "cd" }),
                            id: Some("call-resume-1".into()),
                            thought_signature: None,
                        }],
                    }),
                    turn_complete: false,
                    ..adk_core::LlmResponse::default()
                }],
                vec![resp2],
            ],
        )));

        // seed：transcript.append 与 runner 身份定位依赖租户/用户/会话/模型行
        db_entities::tenants::ActiveModel {
            id: sea_orm::Set(tenant),
            created_by: sea_orm::Set(None),
            name: sea_orm::Set("探针租户".into()),
            brand_ref: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),

            status: sea_orm::Set(1),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed tenants 失败：{e}"));
        db_entities::users::ActiveModel {
            id: sea_orm::Set(owner),
            username: sea_orm::Set(Some("probe".into())),
            password_hash: sea_orm::Set("test-only".into()),
            display_name: sea_orm::Set("探针".into()),
            is_platform_admin: sea_orm::Set(true),
            created_at: sea_orm::Set(chrono::Utc::now()),
            disabled_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed users 失败：{e}"));

        let root =
            std::env::temp_dir().join(format!("adk-resume-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("临时目录失败：{e}"));
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: root.display().to_string(),
            bucket: String::new(),
        };
        let mk_store = || {
            storage::ObjectStorage::new(&storage_cfg)
                .unwrap_or_else(|e| panic!("对象存储失败：{e}"))
        };
        let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), mk_store()));
        let sessions = Arc::new(session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), mk_store()),
        ));
        // 会话自组织基座迁移起归属团队：sessions.create 的 fallback_team 需要
        // 租户已有 teams 行——先补默认团队。
        let team = uuid::Uuid::now_v7();
        db_entities::teams::ActiveModel {
            id: sea_orm::Set(team),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("默认团队".into()),
            created_by: sea_orm::Set(owner),
            created_at: sea_orm::Set(chrono::Utc::now()),
            archived_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed teams 失败：{e}"));
        // 供应商行（providerId 必选语义——子会话链 state 必带绑定键）
        let provider = uuid::Uuid::now_v7();
        db_entities::llm_providers::ActiveModel {
            id: sea_orm::Set(provider),
            tenant_id: sea_orm::Set(tenant),
            team_id: sea_orm::Set(team),
            name: sea_orm::Set("resume-provider".into()),
            protocol: sea_orm::Set(1),
            base_url: sea_orm::Set("https://example.invalid/v1".into()),
            api_key_enc: sea_orm::Set(None),
            key_suffix: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            owner_user_id: sea_orm::Set(owner),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed provider 失败：{e}"));
        sessions
            .create(adk_session::CreateRequest {
                app_name: tenant.to_string(),
                user_id: owner.to_string(),
                session_id: Some(session.to_string()),
                state: std::collections::HashMap::from([(
                    session_store::PROVIDER_STATE_KEY.to_string(),
                    serde_json::json!(provider.to_string()),
                )]),
            })
            .await
            .unwrap_or_else(|e| panic!("session 创建失败：{e}"));

        // 模型解析面：test-support 覆盖点优先返回已装 MockLlm——Resolver 需要一条
        // 可解析的模型行（DbModelSource 全租户三级解析，seed 默认模型即可）
        let provider_id = uuid::Uuid::now_v7();
        let model_id = uuid::Uuid::now_v7();
        // 供应商行自组织基座迁移起挂团队（team_id/owner_user_id NOT NULL FK）——
        // 复用上方默认团队，可见性团队共享。
        let sealed = util_crypto::envelope::seal(
            &[7u8; 32],
            b"sk-probe",
            &llm::api_key_aad(tenant, provider_id),
        )
        .unwrap_or_else(|e| panic!("api_key 信封加密失败：{e}"));
        db_entities::llm_providers::ActiveModel {
            id: sea_orm::Set(provider_id),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("probe-provider".into()),
            protocol: sea_orm::Set(1),
            base_url: sea_orm::Set("http://127.0.0.1:1".into()),
            api_key_enc: sea_orm::Set(Some(sealed)),
            key_suffix: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            team_id: sea_orm::Set(team),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
            owner_user_id: sea_orm::Set(owner),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed llm_providers 失败：{e}"));
        db_entities::llm_models::ActiveModel {
            id: sea_orm::Set(model_id),
            tenant_id: sea_orm::Set(tenant),
            provider_id: sea_orm::Set(provider_id),
            model_key: sea_orm::Set("probe-model".into()),
            display_name: sea_orm::Set("探针模型".into()),
            capabilities: sea_orm::Set(Some(serde_json::json!({
                "context_window": 128_000u64,
                "thinking": false,
                "vision": false,
                "max_output": 4096u64,
            }))),
            default_chat_model_id: sea_orm::Set(Some(model_id)),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed llm_models 失败：{e}"));

        // 工具集：SpyTool(name=shell) 经 ApprovalFilterToolset 包装（生产装配同构）
        let inner = SpyTool::new();
        let mut registry = tools::ToolRegistry::new();
        registry.register(inner.clone() as Arc<dyn adk_core::Tool>);
        let approvals: Arc<dyn tools::ApprovalStore> = gate.clone();
        let approvals_for_ask = approvals.clone();
        // SpyTool 响应形态无 ask_user 语义，本探针只走 shell；等待表桥接面由
        // AgentDeps.approvals 装配（生产同构）
        let _ = approvals_for_ask;
        let toolset = super::ApprovalFilterToolset {
            name: "probe-builtin",
            inner: Arc::new(registry),
            gate: gate.clone(),
        };

        let deps = agent::AgentDeps {
            db: db.clone(),
            transcript,
            sessions,
            resolver: Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
                db.clone(),
                Arc::new(FixedProbeKey),
            )))),
            tools: Arc::new(agent::StaticToolset::new(
                Arc::new(toolset) as Arc<dyn adk_core::Toolset>
            )),
            attachments: Arc::new(attachments::AttachmentNormalizer::new(
                attachments::NormalizeConfig::default(),
            )),
            governor: Arc::new(tools::OutputGovernor::new(
                64 * 1024,
                util_redact::Redactor::new(),
            )),
            approvals: Some(approvals.clone()),
            leases: Arc::new(agent::StoreSessionLease::new(Arc::new(
                adk_core::InMemoryLeaseStore::new(),
            ))),
            native_cross_guard: None,
            approval_timeout: std::time::Duration::from_secs(30),
            lease_ttl: std::time::Duration::from_secs(600), // 测试缺省档（= [ha] 缺省）
            window_slot: None,
            board: None,
            durable_runs: None,
            memory: None, // 记忆后端（[memory] 域）：本测试不装配，恒 None
            subagent: Arc::new(agent::SubagentSlot::empty()),
            // 治理审计挂点（对账裁定项二）：AdkAuditBridge 直包真库——attend 两轮
            // 的框架 governed path 事件（工具/审批决定）落 audit_logs 表的端到端面
            audit: Some(adk_audit_trail_of(&db)),
            // attended durable 镜像面（HA H2）：测试形态不装配，恒 None
            attended_runs: None,
        };
        let svc = Arc::new(agent::AgentService::new(deps));

        let run_input = |run_id: &str, text: &str| agent::RunInput {
            run_id: run_id.into(),
            trace_id: format!("trace-{run_id}"),
            messages: vec![wire::dto::RunMessage {
                role: "user".into(),
                text: text.into(),
            }],
            attachments: vec![],
            model_override: None,
            thinking: false,
        };

        // —— run1：shell("cd") → Ask 挂起 ——
        let mut sink1 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            session,
            run_input("run-hold", "执行 cd"),
            &mut sink1,
        )
        .await
        .unwrap_or_else(|e| panic!("挂起 run 应正常收尾：{e}"));
        let evs1 = sink1.0.lock().map(|g| g.clone()).unwrap_or_default();
        assert!(
            evs1.iter().any(|ev| matches!(
                ev,
                wire::SseEvent::ApprovalRequested { function_call_id, .. }
                    if function_call_id == "call-resume-1"
            )),
            "run1 必须发 approval_requested，实际 {evs1:?}"
        );
        assert!(
            evs1.iter().any(|ev| matches!(
                ev,
                wire::SseEvent::RunInterrupted { reason, .. } if reason == wire::RUN_HELD_REASON
            )),
            "run1 以挂起终态收尾，实际 {evs1:?}"
        );
        assert!(!inner.was_called(), "挂起态不得执行内部工具");

        // —— REST approve 同款回填 ——
        let wrote = tools::ApprovalStore::decide_by_call(
            approvals.as_ref(),
            "call-resume-1",
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 失败：{e}"));
        assert!(wrote, "按 call_id 回填决定应命中");

        // —— run2：空文本 resume ——
        let mut sink2 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            session,
            run_input("run-resume", ""),
            &mut sink2,
        )
        .await
        .unwrap_or_else(|e| panic!("resume run 应正常收尾：{e}"));
        let evs2 = sink2.0.lock().map(|g| g.clone()).unwrap_or_default();
        let resumed = evs2.iter().any(|ev| {
            matches!(
                ev,
                wire::SseEvent::ToolCallFinished { call_id, is_error, .. }
                    if call_id == "call-resume-1" && !*is_error
            )
        }) && evs2
            .iter()
            .any(|ev| matches!(ev, wire::SseEvent::RunFinished { .. }));
        if !resumed {
            panic!("恢复轮未消费决定（真机断链形态：重派后二次停靠）——SSE 序列 {evs2:?}");
        }
        assert!(inner.was_called(), "恢复轮应真正执行内部工具");

        // —— transcript 平台面：恢复轮产出必须追加落库（真机断链的对账面）——
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(session))
            .order_by_asc(db_entities::session_events::Column::Ordinal)
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("transcript 查询失败：{e}"));
        // 挂起轮终态行（ordinal 锚点）：其后的行全部属于恢复轮
        let held_end = rows
            .iter()
            .position(|r| r.kind == transcript::EventKind::RUN_INTERRUPTED)
            .unwrap_or_else(|| panic!("挂起轮必须以 RUN_INTERRUPTED 行收尾"));
        let recovery = &rows[held_end + 1..];
        let kinds: Vec<i16> = recovery.iter().map(|r| r.kind).collect();
        assert!(
            recovery
                .iter()
                .any(|r| r.kind == transcript::EventKind::RUN_STARTED)
                && recovery
                    .iter()
                    .any(|r| r.kind == transcript::EventKind::TOOL_RESULT)
                && recovery
                    .iter()
                    .any(|r| r.kind == transcript::EventKind::MESSAGE)
                && recovery
                    .iter()
                    .any(|r| r.kind == transcript::EventKind::RUN_FINISHED),
            "恢复轮 transcript 必须含 run_started/tool_result/message/run_finished 行，实际 {kinds:?}"
        );
        assert!(
            !recovery
                .iter()
                .any(|r| r.kind == transcript::EventKind::APPROVAL_REQUESTED),
            "恢复轮消费决定后不得再次停靠（二次 approval_requested = 决定未消费回归），实际 {kinds:?}"
        );

        // —— 治理审计端到端（对账裁定项二）：attend 两轮的框架 governed path 事件
        // 落 audit_logs 表——工具调用决定（tool_call/allowed）与审批决定
        // （approval/approved）至少各一条，归属/资源与本次会话对齐。
        let audits = audit_rows(&db).await;
        let tool_decision = audits.iter().find(|r| {
            r.resource_type == "tool_call"
                && r.operation == "shell"
                && r.detail
                    .as_ref()
                    .and_then(|d| d.get("decision"))
                    .and_then(|v| v.as_str())
                    == Some("allowed")
        });
        assert!(
            tool_decision.is_some(),
            "attend 轮必须落工具调用决定审计（tool_call/allowed），实际 {}",
            audits.len()
        );
        let approval_decision = audits.iter().find(|r| {
            r.resource_type == "approval"
                && r.detail
                    .as_ref()
                    .and_then(|d| d.get("decision"))
                    .and_then(|v| v.as_str())
                    == Some("approved")
        });
        if approval_decision.is_none() {
            let dump: Vec<String> = audits
                .iter()
                .map(|r| {
                    format!(
                        "{}/{} detail={}",
                        r.operation,
                        r.resource_type,
                        r.detail.as_ref().map(|d| d.to_string()).unwrap_or_default()
                    )
                })
                .collect();
            panic!(
                "恢复轮必须落审批决定审计（approval/approved），实际 {}\n{}",
                audits.len(),
                dump.join("\n")
            );
        }
        for r in &audits {
            assert_eq!(r.tenant_id, tenant, "治理审计归属本租户");
            assert_eq!(
                r.resource_id,
                Some(session),
                "治理审计资源定位到本会话（ext.sessionId）"
            );
        }
        llm::test_support::reset_default();
    }

    /// 全链回归·deny 面（返工对照 WSL 集成测试发现 #12 审批停靠轮 deny 后不恢复）：
    /// shell Ask 挂起 → decide_by_call 回填 **Deny** → resume run 消费决定——恢复轮
    /// 必须把拒绝作为工具错误结果回模型（tool_call_finished is_error=true）、模型
    /// 续轮产出最终回复、run 正常收尾（RunFinished），**不得二次停靠/静默终局**。
    /// 与 approve 面对称的行为锁（WSL 实证 approve 恢复走通、deny 静默断链）。
    /// `native`：true = 原生收件箱主路径（init_approval_service 注入后的生产
    /// REST deny 形态，decide_native + 窄联动）；false = 窄路径单轨。
    async fn deny_resume_scenario(native: bool) {
        let _mock_guard = RESUME_MOCK_LOCK.lock().await;
        let tenant = uuid::Uuid::now_v7();
        let owner = uuid::Uuid::now_v7();
        let session = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;
        if native {
            // 原生收件箱装配（serve 流程同款注入——None = 无 durable run 可唤醒）
            gate.init_approval_service(None)
                .unwrap_or_else(|e| panic!("init_approval_service 失败：{e}"));
        }
        // MockLlm：run1 = shell("cd") 调用；run2 = 拒绝告知后的最终回复（恢复轮模型接续）
        let resp2 = adk_core::LlmResponse::new(
            adk_core::Content::new("model").with_text("已拒绝，操作未执行"),
        );
        let mut resp2 = resp2;
        resp2.turn_complete = true;
        llm::test_support::install_default(Arc::new(llm::test_support::MockLlm::new(
            "mock-shell",
            vec![
                vec![adk_core::LlmResponse {
                    content: Some(adk_core::Content {
                        role: "model".into(),
                        parts: vec![adk_core::Part::FunctionCall {
                            name: "shell".into(),
                            args: serde_json::json!({ "command": "cd" }),
                            id: Some("call-deny-1".into()),
                            thought_signature: None,
                        }],
                    }),
                    turn_complete: false,
                    ..adk_core::LlmResponse::default()
                }],
                vec![resp2],
            ],
        )));

        // seed：transcript.append 与 runner 身份定位依赖租户/用户/会话/模型行
        db_entities::tenants::ActiveModel {
            id: sea_orm::Set(tenant),
            created_by: sea_orm::Set(None),
            name: sea_orm::Set("探针租户".into()),
            brand_ref: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),

            status: sea_orm::Set(1),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed tenants 失败：{e}"));
        db_entities::users::ActiveModel {
            id: sea_orm::Set(owner),
            username: sea_orm::Set(Some("probe".into())),
            password_hash: sea_orm::Set("test-only".into()),
            display_name: sea_orm::Set("探针".into()),
            is_platform_admin: sea_orm::Set(true),
            created_at: sea_orm::Set(chrono::Utc::now()),
            disabled_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed users 失败：{e}"));

        let root = std::env::temp_dir().join(format!("adk-deny-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("临时目录失败：{e}"));
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: root.display().to_string(),
            bucket: String::new(),
        };
        let mk_store = || {
            storage::ObjectStorage::new(&storage_cfg)
                .unwrap_or_else(|e| panic!("对象存储失败：{e}"))
        };
        let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), mk_store()));
        let sessions = Arc::new(session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), mk_store()),
        ));
        let team = uuid::Uuid::now_v7();
        db_entities::teams::ActiveModel {
            id: sea_orm::Set(team),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("默认团队".into()),
            created_by: sea_orm::Set(owner),
            created_at: sea_orm::Set(chrono::Utc::now()),
            archived_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed teams 失败：{e}"));
        let provider = uuid::Uuid::now_v7();
        let model_id = uuid::Uuid::now_v7();
        let sealed = util_crypto::envelope::seal(
            &[7u8; 32],
            b"sk-probe",
            &llm::api_key_aad(tenant, provider),
        )
        .unwrap_or_else(|e| panic!("api_key 信封加密失败：{e}"));
        db_entities::llm_providers::ActiveModel {
            id: sea_orm::Set(provider),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("probe-provider".into()),
            protocol: sea_orm::Set(1),
            base_url: sea_orm::Set("http://127.0.0.1:1".into()),
            api_key_enc: sea_orm::Set(Some(sealed)),
            key_suffix: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            team_id: sea_orm::Set(team),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
            owner_user_id: sea_orm::Set(owner),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed llm_providers 失败：{e}"));
        db_entities::llm_models::ActiveModel {
            id: sea_orm::Set(model_id),
            tenant_id: sea_orm::Set(tenant),
            provider_id: sea_orm::Set(provider),
            model_key: sea_orm::Set("probe-model".into()),
            display_name: sea_orm::Set("探针模型".into()),
            capabilities: sea_orm::Set(Some(serde_json::json!({
                "context_window": 128_000u64,
                "thinking": false,
                "vision": false,
                "max_output": 4096u64,
            }))),
            default_chat_model_id: sea_orm::Set(Some(model_id)),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed llm_models 失败：{e}"));

        // 会话行经 DbSessionService 创建（provider 绑定入 state——run 装配的
        // 绑定供应商寻址事实源；approve 面 resume 测试同款）
        sessions
            .create(adk_session::CreateRequest {
                app_name: tenant.to_string(),
                user_id: owner.to_string(),
                session_id: Some(session.to_string()),
                state: std::collections::HashMap::from([(
                    session_store::PROVIDER_STATE_KEY.to_string(),
                    serde_json::json!(provider.to_string()),
                )]),
            })
            .await
            .unwrap_or_else(|e| panic!("session 创建失败：{e}"));

        // 工具集：SpyTool(name=shell) 经 ApprovalFilterToolset 包装（生产装配同构）
        let inner = SpyTool::new();
        let mut registry = tools::ToolRegistry::new();
        registry.register(inner.clone() as Arc<dyn adk_core::Tool>);
        let approvals: Arc<dyn tools::ApprovalStore> = gate.clone();
        let toolset = super::ApprovalFilterToolset {
            name: "probe-builtin",
            inner: Arc::new(registry),
            gate: gate.clone(),
        };

        let deps = agent::AgentDeps {
            db: db.clone(),
            transcript,
            sessions,
            resolver: Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
                db.clone(),
                Arc::new(FixedProbeKey),
            )))),
            tools: Arc::new(agent::StaticToolset::new(
                Arc::new(toolset) as Arc<dyn adk_core::Toolset>
            )),
            attachments: Arc::new(attachments::AttachmentNormalizer::new(
                attachments::NormalizeConfig::default(),
            )),
            governor: Arc::new(tools::OutputGovernor::new(
                64 * 1024,
                util_redact::Redactor::new(),
            )),
            approvals: Some(approvals.clone()),
            leases: Arc::new(agent::StoreSessionLease::new(Arc::new(
                adk_core::InMemoryLeaseStore::new(),
            ))),
            native_cross_guard: None,
            approval_timeout: std::time::Duration::from_secs(30),
            lease_ttl: std::time::Duration::from_secs(600), // 测试缺省档（= [ha] 缺省）
            window_slot: None,
            board: None,
            durable_runs: None,
            memory: None,
            subagent: Arc::new(agent::SubagentSlot::empty()),
            audit: Some(adk_audit_trail_of(&db)),
            // attended durable 镜像面（HA H2）：测试形态不装配，恒 None
            attended_runs: None,
        };
        let svc = Arc::new(agent::AgentService::new(deps));

        let run_input = |run_id: &str, text: &str| agent::RunInput {
            run_id: run_id.into(),
            trace_id: format!("trace-{run_id}"),
            messages: vec![wire::dto::RunMessage {
                role: "user".into(),
                text: text.into(),
            }],
            attachments: vec![],
            model_override: None,
            thinking: false,
        };

        // —— run1：shell("cd") → Ask 挂起 ——
        let mut sink1 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            session,
            run_input("deny-hold", "执行 cd"),
            &mut sink1,
        )
        .await
        .unwrap_or_else(|e| panic!("挂起 run 应正常收尾：{e:?}"));
        let evs1 = sink1.0.lock().map(|g| g.clone()).unwrap_or_default();
        assert!(
            evs1.iter().any(|ev| matches!(
                ev,
                wire::SseEvent::ApprovalRequested { function_call_id, .. }
                    if function_call_id == "call-deny-1"
            )),
            "run1 必须发 approval_requested，实际 {evs1:?}"
        );
        assert!(
            evs1.iter().any(|ev| matches!(
                ev,
                wire::SseEvent::RunInterrupted { reason, .. } if reason == wire::RUN_HELD_REASON
            )),
            "run1 以挂起终态收尾，实际 {evs1:?}"
        );
        assert!(!inner.was_called(), "挂起态不得执行内部工具");

        // —— REST deny 同款回填（apply_one_decision 等价分派）——
        let decision = tools::ApprovalDecision::Deny {
            reason: "用户拒绝".into(),
        };
        if native {
            // 原生主路径（生产 REST deny 形态）：decide_native 命中 + 窄联动
            // （handler 侧为 `let _ =` 旁路——测试面显式取回写值，暴露原生决策
            // 对窄行的扰动 = 发现 #12 根因面）
            let native_hit = gate
                .decide_native(
                    "call-deny-1",
                    approval::NativeAction::Reject {
                        reason: "用户拒绝".into(),
                    },
                )
                .await;
            match &native_hit {
                Ok(Some(_)) => {}
                other => {
                    panic!("原生收件箱路径应命中：{other:?}（Ok(None) = 窄面，与本变体前提矛盾）")
                }
            }
            let narrow = tools::ApprovalStore::decide_by_call(
                approvals.as_ref(),
                "call-deny-1",
                decision.clone(),
            )
            .await
            .unwrap_or_else(|e| panic!("decide_by_call 失败：{e}"));
            assert!(
                narrow,
                "原生决策后窄行回写必须命中（false = 决定断链，恢复轮将无决定可消费——发现 #12 根因）"
            );
        } else {
            let wrote =
                tools::ApprovalStore::decide_by_call(approvals.as_ref(), "call-deny-1", decision)
                    .await
                    .unwrap_or_else(|e| panic!("decide_by_call 失败：{e}"));
            assert!(wrote, "按 call_id 回填 deny 决定应命中");
        }

        // —— run2：空文本 resume（前端回填后的恢复 run 同款）——
        let mut sink2 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            session,
            run_input("deny-resume", ""),
            &mut sink2,
        )
        .await
        .unwrap_or_else(|e| panic!("resume run 应正常收尾：{e}"));
        let evs2 = sink2.0.lock().map(|g| g.clone()).unwrap_or_default();
        let denied_then_finished = evs2.iter().any(|ev| {
            matches!(
                ev,
                wire::SseEvent::ToolCallFinished { call_id, is_error, .. }
                    if call_id == "call-deny-1" && *is_error
            )
        }) && evs2
            .iter()
            .any(|ev| matches!(ev, wire::SseEvent::RunFinished { .. }));
        assert!(
            denied_then_finished,
            "deny 恢复轮必须以错误工具结果回模型并正常收尾（静默终局 = 发现 #12 回归）——SSE 序列 {evs2:?}"
        );
        assert!(
            !evs2.iter().any(|ev| matches!(
                ev,
                wire::SseEvent::ApprovalRequested { function_call_id, .. }
                    if function_call_id == "call-deny-1"
            )),
            "恢复轮消费 deny 后不得二次停靠，实际 {evs2:?}"
        );
        assert!(!inner.was_called(), "deny 恢复轮不得执行内部工具");

        // —— transcript 平台面：恢复轮产出落库（断链的对账面，与 approve 面同口径）——
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(session))
            .order_by_asc(db_entities::session_events::Column::Ordinal)
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("transcript 查询失败：{e}"));
        let held_end = rows
            .iter()
            .position(|r| r.kind == transcript::EventKind::RUN_INTERRUPTED)
            .unwrap_or_else(|| panic!("挂起轮必须以 RUN_INTERRUPTED 行收尾"));
        let recovery = &rows[held_end + 1..];
        assert!(
            recovery
                .iter()
                .any(|r| r.kind == transcript::EventKind::RUN_STARTED)
                && recovery
                    .iter()
                    .any(|r| r.kind == transcript::EventKind::TOOL_RESULT)
                && recovery
                    .iter()
                    .any(|r| r.kind == transcript::EventKind::MESSAGE)
                && recovery
                    .iter()
                    .any(|r| r.kind == transcript::EventKind::RUN_FINISHED),
            "deny 恢复轮 transcript 必须含 run_started/tool_result/message/run_finished 行"
        );
        assert!(
            !recovery
                .iter()
                .any(|r| r.kind == transcript::EventKind::APPROVAL_REQUESTED),
            "deny 恢复轮不得再次落 approval_requested 行（二次停靠回归）"
        );

        // —— 治理审计：deny 决定落行（decision=denied），归属本会话 ——
        let audits = audit_rows(&db).await;
        let denied_audit = audits.iter().find(|r| {
            r.resource_type == "approval"
                && r.detail
                    .as_ref()
                    .and_then(|d| d.get("decision"))
                    .and_then(|v| v.as_str())
                    == Some("rejected")
        });
        let dump: Vec<String> = audits
            .iter()
            .map(|r| {
                format!(
                    "{}/{} detail={}",
                    r.operation,
                    r.resource_type,
                    r.detail.as_ref().map(|d| d.to_string()).unwrap_or_default()
                )
            })
            .collect();
        assert!(
            denied_audit.is_some(),
            "deny 决定必须落治理审计行（approval/rejected——框架裁决词表），实际 {}\n{}",
            audits.len(),
            dump.join("\n")
        );
        llm::test_support::reset_default();
    }

    /// 窄路径单轨（无原生服务装配——降级/测试形态）。
    #[tokio::test]
    async fn shell_deny_resume_consumes_decision() {
        deny_resume_scenario(false).await;
    }

    /// 原生收件箱主路径（生产 REST deny 形态）：同链行为锁——原生决策后窄行
    /// 回写必须仍命中，恢复轮消费 deny 正常收尾（WSL #12 原生面复现/回归锁）。
    #[tokio::test]
    async fn shell_deny_native_path_resume_consumes_decision() {
        deny_resume_scenario(true).await;
    }

    /// 回归夹具的固定主密钥桩（信封加密 api_key 行）。
    struct FixedProbeKey;

    impl util_crypto::KeyProvider for FixedProbeKey {
        fn master_key(&self) -> util::AppResult<[u8; 32]> {
            Ok([7u8; 32])
        }
    }

    // -------------------------------------------------------------------------
    // 运行期快照节流推送（评审 I-5）：子会话轮工具事件挂 SubagentRunning 快照
    // ——claim 后整个运行期原零推送（四变体时点间隙），卡片 currentTool/工具
    // 计数静止。BusSubagentSink 真实现消费（统计面同源派生——toolCount/
    // currentTool 帧内断言），节流窗 + 负例（文本事件/非子会话轮）同锁
    // -------------------------------------------------------------------------

    /// 夹具：业务库（launches/transcript）+ 独立 runs 库 + 父行造数；launch
    /// 单实例共享（登记与推送同源）。
    async fn progress_push_rig() -> (
        SubagentProgressPush,
        bus::EventBus,
        std::sync::Arc<subagent::LaunchStore>,
        std::sync::Arc<dyn adk_core::DurableRunStore>,
        transcript::TranscriptStore,
        db_core::Database,
        uuid::Uuid,
        uuid::Uuid,
    ) {
        let db = db_core::Database::test_sqlite()
            .await
            .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("业务库迁移失败：{e:?}"));
        let tenant = uuid::Uuid::now_v7();
        let owner = uuid::Uuid::now_v7();
        use sea_orm::ConnectionTrait;
        for (sql, values) in [
            (
                "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::String(Some("progress-push-tenant".into())),
                    sea_orm::Value::String(Some("2026-12-09T00:00:00Z".into())),
                ],
            ),
            (
                // users 全局化（Task 4.1）：无 tenant_id 列，disabled_at 可空
                "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, created_at) \
                 VALUES (?, ?, ?, ?, 0, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some("progress-push-tester".into())),
                    sea_orm::Value::String(Some("hash".into())),
                    sea_orm::Value::String(Some("运行期推送测试用户".into())),
                    sea_orm::Value::String(Some("2026-12-09T00:00:00Z".into())),
                ],
            ),
        ] {
            db.conn()
                .execute_raw(sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    sql,
                    values,
                ))
                .await
                .unwrap_or_else(|e| panic!("租户/属主父行造数失败：{e}"));
        }
        let storage = storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("测试存储构造失败：{e}"));
        let transcript = transcript::TranscriptStore::new(db.clone(), storage);
        let launches = std::sync::Arc::new(subagent::LaunchStore::new(db.clone()));
        // 独立文件 runs 库（双池裁决）
        let file = std::env::temp_dir().join(format!(
            "progress-push-runs-{}.db",
            uuid::Uuid::now_v7().simple()
        ));
        let url = format!(
            "sqlite://{}?mode=rwc",
            file.to_string_lossy().replace('\\', "/")
        );
        let runs = adk_session::SqliteRunStore::new(&url)
            .await
            .unwrap_or_else(|e| panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message));
        runs.migrate()
            .await
            .unwrap_or_else(|e| panic!("adk_runs 迁移失败：{} {}", e.code, e.message));
        let runs: std::sync::Arc<dyn adk_core::DurableRunStore> = std::sync::Arc::new(runs);
        let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
        let sink: std::sync::Arc<dyn subagent::SubagentEventSink> =
            std::sync::Arc::new(BusSubagentSink {
                bus: bus.clone(),
                launches: launches.clone(),
                transcript: std::sync::Arc::new(transcript.clone()),
            });
        let push = SubagentProgressPush {
            launches: launches.clone(),
            runs: runs.clone(),
            sink,
            min_interval: std::time::Duration::from_millis(200),
            last_push: std::sync::Mutex::new(std::collections::HashMap::new()),
        };
        (push, bus, launches, runs, transcript, db, tenant, owner)
    }

    /// 子 run 入队（running 态 record 派生源——from_runs 需非空 runs）。
    async fn enqueue_child_run(
        runs: &std::sync::Arc<dyn adk_core::DurableRunStore>,
        tenant: uuid::Uuid,
        owner: uuid::Uuid,
        session_id: &str,
    ) {
        runs.enqueue(
            adk_core::NewRun::new(
                "tasks",
                tenant.to_string(),
                owner.to_string(),
                "root",
                serde_json::json!({ "text": "运行期推送任务" }),
            )
            .with_session_id(session_id.to_string()),
        )
        .await
        .ok()
        .unwrap_or_else(|| panic!("子 run 入队失败"));
    }

    /// 工具调用内核事件（FunctionCall part——pump 侧工具链事件形态）。
    fn tool_call_event() -> adk_core::Event {
        let mut ev = adk_core::Event::new("child-run-progress");
        let mut content = adk_core::Content::new("model");
        content.parts.push(adk_core::Part::FunctionCall {
            name: "shell".into(),
            args: serde_json::json!({ "command": "cargo test -j 2" }),
            id: Some("call-progress-1".into()),
            thought_signature: None,
        });
        ev.llm_response = adk_core::LlmResponse::new(content);
        ev
    }

    /// 限时等待 bus 帧到达（双层 spawn fire-and-forget——轮询收敛）。
    async fn wait_frame(
        rx: &mut tokio::sync::mpsc::Receiver<wire::SseEvent>,
        secs: u64,
    ) -> wire::SseEvent {
        tokio::time::timeout(std::time::Duration::from_secs(secs), rx.recv())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("限内未收到 SSE 帧"))
    }

    #[tokio::test]
    async fn progress_push_pushes_running_snapshot_on_tool_event() {
        let (push, bus, launches, runs, transcript, db, tenant, owner) = progress_push_rig().await;
        let launch_uuid = uuid::Uuid::now_v7();
        let launch = adk_core::SubagentLaunch::new(
            launch_uuid.to_string(),
            "tri",
            "root",
            adk_core::SubagentParent::new(
                tenant.to_string(),
                owner.to_string(),
                uuid::Uuid::now_v7().to_string(),
                "root",
            ),
            "运行期推送任务",
        );
        let parent = uuid::Uuid::parse_str(&launch.parent.session_id)
            .unwrap_or_else(|e| panic!("父会话 UUID 失败：{e}"));
        let row = subagent::launch_to_row(&launch, tenant)
            .unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
        launches
            .insert(&row)
            .await
            .unwrap_or_else(|e| panic!("launch 入库失败：{e}"));
        enqueue_child_run(&runs, tenant, owner, launch.session_id().as_ref()).await;
        // 子会话行（transcript.append FK——业务会话 = launch id 同一 UUID）。
        // 会话自组织基座迁移起归属团队：先补 teams 父行，子会话行挂团队、私有
        use sea_orm::ConnectionTrait;
        let now = "2026-12-09T00:00:00Z".to_string();
        let progress_team = uuid::Uuid::now_v7();
        for (sql, values) in [
            (
                "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
                 VALUES (?, ?, ?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(progress_team)),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::String(Some("默认团队".into())),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some(now.clone())),
                ],
            ),
            (
                // 默认项目行（必选语义 FK 父行——NOT EXISTS 幂等）
                "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
                 created_at, updated_at) \
                 SELECT ?, ?, ?, '默认项目', NULL, ?, ?, ? WHERE NOT EXISTS \
                 (SELECT 1 FROM projects WHERE team_id = ? AND name = '默认项目')",
                vec![
                    sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(progress_team)),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::Uuid(Some(progress_team)),
                ],
            ),
            (
                // 默认项目行（必选语义 FK 父行——NOT EXISTS 幂等）
                "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
                 created_at, updated_at) \
                 SELECT ?, ?, ?, '默认项目', NULL, ?, ?, ? WHERE NOT EXISTS \
                 (SELECT 1 FROM projects WHERE team_id = ? AND name = '默认项目')",
                vec![
                    sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(progress_team)),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::Uuid(Some(progress_team)),
                ],
            ),
            (
                // 供应商行（provider_id FK 父行）
                "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
                 api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
                 VALUES (?, ?, ?, '进度供应商', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
                vec![
                    sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(progress_team)),
                    sea_orm::Value::Uuid(Some(owner)),
                ],
            ),
            (
                "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, title, \
                 model_id, settings, source, fork_session_id, fork_ordinal, last_active_at, \
                 created_at, updated_at, project_id, provider_id) \
                 VALUES (?, ?, ?, ?, 2, NULL, NULL, NULL, 1, NULL, NULL, ?, ?, ?, \
                 (SELECT p.id FROM projects p WHERE p.team_id = ? AND p.name = '默认项目'), \
                 (SELECT lp.id FROM llm_providers lp WHERE lp.team_id = ? AND lp.name = '进度供应商'))",
                vec![
                    sea_orm::Value::Uuid(Some(launch_uuid)),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::Uuid(Some(progress_team)),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now)),
                    sea_orm::Value::Uuid(Some(progress_team)),
                    sea_orm::Value::Uuid(Some(progress_team)),
                ],
            ),
        ] {
            db.conn()
                .execute_raw(sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    sql,
                    values,
                ))
                .await
                .unwrap_or_else(|e| panic!("子会话行造数失败：{e}"));
        }
        // 子会话 transcript 已有工具行（事件落库先于 pump——快照统计的计数源）
        let mut events = vec![transcript::NewSessionEvent {
            kind: transcript::EventKind::TOOL_CALL,
            role: Some(transcript::EventRole::TOOL),
            agent_path: String::new(),
            text: Some("shell".into()),
            content_ref: None,
            content_digest: None,
            meta: Some(serde_json::json!({
                "callId": "call-progress-1",
                "args": { "command": "cargo test -j 2" }
            })),
            input_tokens: None,
            output_tokens: None,
        }];
        transcript
            .append(launch_uuid, &mut events)
            .await
            .unwrap_or_else(|e| panic!("子会话工具行造数失败：{e}"));

        let mut rx = bus
            .subscribe_session(parent)
            .await
            .unwrap_or_else(|e| panic!("订阅失败：{e}"));
        // 子会话轮 + 工具事件 → 运行期快照推送（SubagentRunning 变体）
        let ctx = goal::RunContext {
            run_id: "child-run-progress".into(),
            goal_id: None,
            tenant_id: None,
            user_id: owner.to_string(),
            session_id: Some(launch.session_id().to_string()),
            source: None,
        };
        push.push_if_due(&ctx, &tool_call_event());
        let frame = wait_frame(&mut rx, 5).await;
        let wire::SseEvent::SubagentRunning { subagent } = frame else {
            panic!("应推送 SubagentRunning 帧，实际 {frame:?}");
        };
        assert_eq!(subagent.id, launch.id, "快照归属本子代理");
        assert_eq!(
            subagent.tool_count,
            Some(1),
            "统计面联动：transcript 工具行计数（BusSubagentSink 同源派生）"
        );
        assert!(
            subagent
                .current_tool
                .as_deref()
                .is_some_and(|t| t.contains("cargo test")),
            "currentTool 运行期可达（非恒 None）：{:?}",
            subagent.current_tool
        );
    }

    #[tokio::test]
    async fn progress_push_throttles_within_window_and_skips_non_tool() {
        let (push, bus, launches, runs, _transcript, _db, tenant, owner) =
            progress_push_rig().await;
        let launch_uuid = uuid::Uuid::now_v7();
        let launch = adk_core::SubagentLaunch::new(
            launch_uuid.to_string(),
            "tri",
            "root",
            adk_core::SubagentParent::new(
                tenant.to_string(),
                owner.to_string(),
                uuid::Uuid::now_v7().to_string(),
                "root",
            ),
            "节流任务",
        );
        let parent = uuid::Uuid::parse_str(&launch.parent.session_id)
            .unwrap_or_else(|e| panic!("父会话 UUID 失败：{e}"));
        let row = subagent::launch_to_row(&launch, tenant)
            .unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
        launches
            .insert(&row)
            .await
            .unwrap_or_else(|e| panic!("launch 入库失败：{e}"));
        enqueue_child_run(&runs, tenant, owner, launch.session_id().as_ref()).await;
        let mut rx = bus
            .subscribe_session(parent)
            .await
            .unwrap_or_else(|e| panic!("订阅失败：{e}"));

        let ctx = goal::RunContext {
            run_id: "child-run-throttle".into(),
            goal_id: None,
            tenant_id: None,
            user_id: owner.to_string(),
            session_id: Some(launch.session_id().to_string()),
            source: None,
        };
        // 负例 1：纯文本事件不触发（推送面只挂工具链）
        let mut text_ev = adk_core::Event::new("child-run-throttle");
        text_ev.llm_response = adk_core::LlmResponse::new(
            adk_core::Content::new("model").with_text("正文增量——非工具事件"),
        );
        push.push_if_due(&ctx, &text_ev);
        // 负例 2：goal 轮（session_id 无 subagent- 前缀）不触发
        let mut goal_ctx = ctx.clone();
        goal_ctx.session_id = Some(uuid::Uuid::now_v7().to_string());
        push.push_if_due(&goal_ctx, &tool_call_event());
        // 首个工具事件触发推送（节流窗起点）
        push.push_if_due(&ctx, &tool_call_event());
        let frame = wait_frame(&mut rx, 5).await;
        assert!(
            matches!(frame, wire::SseEvent::SubagentRunning { .. }),
            "首个工具事件应推送，实际 {frame:?}"
        );
        // 节流窗内第二个工具事件：静默跳过（限短观察窗零新帧）
        push.push_if_due(&ctx, &tool_call_event());
        let drained = tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await;
        assert!(
            drained.is_err(),
            "节流窗内重复工具事件不应再推送，实际收到 {:?}",
            drained.ok().flatten()
        );
    }

    // -------------------------------------------------------------------------
    // 无人值守轮产物桥（F3）：forwarder 对 write/edit_file 成功响应抄送对象存储
    // → ArtifactCreated 发布 + transcript artifact 行（attended 链 BusSink 同款
    // bridge_tool_response 单一逻辑）。正例（抄送三面齐）+ 负例（shell 不触发）
    // 同锁
    // -------------------------------------------------------------------------

    /// 产物桥夹具：业务库（transcript/sessions 父行）+ artifacts + 临时工作区
    /// （out.txt 预置——抄送读文件锚）。会话行在夹具内插好（transcript.append FK）。
    async fn artifact_bridge_rig() -> (
        BusRunEventForwarder,
        bus::EventBus,
        transcript::TranscriptStore,
        uuid::Uuid,
        uuid::Uuid,
        uuid::Uuid,
    ) {
        let db = db_core::Database::test_sqlite()
            .await
            .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("业务库迁移失败：{e:?}"));
        let tenant = uuid::Uuid::now_v7();
        let owner = uuid::Uuid::now_v7();
        let session = uuid::Uuid::now_v7();
        use sea_orm::ConnectionTrait;
        let now = "2026-12-09T00:00:00Z".to_string();
        // 会话自组织基座迁移起归属团队：预置默认团队行，sessions 行挂团队、私有
        let bridge_team = uuid::Uuid::now_v7();
        for (sql, values) in [
            (
                "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::String(Some("artifact-bridge-tenant".into())),
                    sea_orm::Value::String(Some(now.clone())),
                ],
            ),
            (
                // users 全局化（Task 4.1）：无 tenant_id 列，disabled_at 可空
                "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, created_at) \
                 VALUES (?, ?, ?, ?, 0, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some("artifact-bridge-tester".into())),
                    sea_orm::Value::String(Some("hash".into())),
                    sea_orm::Value::String(Some("产物桥测试用户".into())),
                    sea_orm::Value::String(Some(now.clone())),
                ],
            ),
            (
                // 会话自组织基座迁移起归属团队：先补 teams 父行（created_by
                // FK→users，置于 users 后），sessions 行挂默认团队、私有
                "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
                 VALUES (?, ?, ?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(bridge_team)),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::String(Some("默认团队".into())),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some(now.clone())),
                ],
            ),
            (
                // 默认项目行（必选语义 FK 父行——NOT EXISTS 幂等）
                "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
                 created_at, updated_at) \
                 SELECT ?, ?, ?, '默认项目', NULL, ?, ?, ? WHERE NOT EXISTS \
                 (SELECT 1 FROM projects WHERE team_id = ? AND name = '默认项目')",
                vec![
                    sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(bridge_team)),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::Uuid(Some(bridge_team)),
                ],
            ),
            (
                // 供应商行（sessions.provider_id FK 父行——解析链守卫校验 enabled）
                "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
                 api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
                 VALUES (?, ?, ?, '桥供应商', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
                vec![
                    sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(bridge_team)),
                    sea_orm::Value::Uuid(Some(owner)),
                ],
            ),
            (
                "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, title, \
                 model_id, settings, source, fork_session_id, fork_ordinal, last_active_at, \
                 created_at, updated_at, project_id, provider_id) \
                 VALUES (?, ?, ?, ?, 2, NULL, NULL, NULL, 1, NULL, NULL, ?, ?, ?, \
                 (SELECT p.id FROM projects p WHERE p.team_id = ? AND p.name = '默认项目'), \
                 (SELECT lp.id FROM llm_providers lp WHERE lp.team_id = ? AND lp.name = '桥供应商'))",
                vec![
                    sea_orm::Value::Uuid(Some(session)),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::Uuid(Some(bridge_team)),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now)),
                    sea_orm::Value::Uuid(Some(bridge_team)),
                    sea_orm::Value::Uuid(Some(bridge_team)),
                ],
            ),
        ] {
            db.conn()
                .execute_raw(sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    sql,
                    values,
                ))
                .await
                .unwrap_or_else(|e| panic!("父行造数失败：{e}"));
        }
        let storage = storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("测试存储构造失败：{e}"));
        let artifacts =
            std::sync::Arc::new(artifact::ArtifactService::new(storage.clone(), db.clone()));
        let transcript = transcript::TranscriptStore::new(db.clone(), storage);
        // 临时工作区 + 产物文件预置（抄送读文件锚——workspace_root.join(rel_path)）
        let workspace =
            std::env::temp_dir().join(format!("adk-goal-bridge-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&workspace).unwrap_or_else(|e| panic!("工作区创建失败：{e}"));
        std::fs::write(workspace.join("out.txt"), "goal worker 写文件产物")
            .unwrap_or_else(|e| panic!("产物文件预置失败：{e}"));
        let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
        let forwarder = BusRunEventForwarder {
            bus: bus.clone(),
            progress: None,
            artifacts: Some(artifacts),
            transcript: transcript.clone(),
            workspace_root: workspace,
        };
        (forwarder, bus, transcript, tenant, owner, session)
    }

    /// write_file 成功响应的内核事件（FunctionResponse part——translate 产
    /// ToolCallFinished 的触发形态）。
    fn write_file_event(call_id: &str) -> adk_core::Event {
        let mut ev = adk_core::Event::new("goal-round-write");
        let mut content = adk_core::Content::new("function");
        content.parts.push(adk_core::Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(
                "write_file",
                serde_json::json!({ "path": "out.txt", "ok": true }),
            ),
            id: Some(call_id.into()),
            annotations: None,
        });
        ev.llm_response = adk_core::LlmResponse::new(content);
        ev
    }

    #[tokio::test]
    async fn forwarder_bridges_write_file_to_artifact_created() {
        let (forwarder, bus, transcript, tenant, owner, session) = artifact_bridge_rig().await;
        let mut rx = bus
            .subscribe_session(session)
            .await
            .unwrap_or_else(|e| panic!("订阅失败：{e}"));
        let ctx = goal::RunContext {
            run_id: "goal-round-write".into(),
            goal_id: None,
            tenant_id: Some(tenant.to_string()),
            user_id: owner.to_string(),
            session_id: Some(session.to_string()),
            source: None,
        };
        forwarder
            .on_event(&ctx, &write_file_event("call-w1"))
            .await
            .unwrap_or_else(|e| panic!("on_event 失败：{e}"));
        // 帧序：ToolCallFinished（主事件）先于 ArtifactCreated（抄送完成后追加发布）
        let frame = wait_frame(&mut rx, 5).await;
        let wire::SseEvent::ToolCallFinished { tool, is_error, .. } = frame else {
            panic!("首帧应为 ToolCallFinished，实际 {frame:?}");
        };
        assert_eq!(tool, "write_file");
        assert!(!is_error);
        let frame = wait_frame(&mut rx, 5).await;
        let wire::SseEvent::ArtifactCreated {
            filename, file_id, ..
        } = frame
        else {
            panic!("次帧应为 ArtifactCreated，实际 {frame:?}");
        };
        assert_eq!(filename, "out.txt", "文件名取路径末段");
        assert!(!file_id.is_empty(), "fileId 是 attachments 行 UUID");
        // transcript artifact 行（回放侧产物卡同源）
        let rows = transcript
            .read(session, 0, i64::MAX as u64)
            .await
            .unwrap_or_else(|e| panic!("transcript 读失败：{e}"));
        assert!(
            rows.iter()
                .any(|r| r.kind == transcript::EventKind::ARTIFACT),
            "抄送成功须落 artifact 行，实际 kinds：{:?}",
            rows.iter().map(|r| r.kind).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn forwarder_skips_non_file_tools_and_error_responses() {
        let (forwarder, bus, _transcript, tenant, owner, session) = artifact_bridge_rig().await;
        let mut rx = bus
            .subscribe_session(session)
            .await
            .unwrap_or_else(|e| panic!("订阅失败：{e}"));
        let ctx = goal::RunContext {
            run_id: "goal-round-shell".into(),
            goal_id: None,
            tenant_id: Some(tenant.to_string()),
            user_id: owner.to_string(),
            session_id: Some(session.to_string()),
            source: None,
        };
        // 负例 1：shell 工具响应（非 write/edit_file）——只发 ToolCallFinished，
        // 不产 ArtifactCreated
        let mut ev = adk_core::Event::new("goal-round-shell");
        let mut content = adk_core::Content::new("function");
        content.parts.push(adk_core::Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(
                "shell",
                serde_json::json!({ "output": "done", "exit": 0 }),
            ),
            id: Some("call-s1".into()),
            annotations: None,
        });
        ev.llm_response = adk_core::LlmResponse::new(content);
        forwarder
            .on_event(&ctx, &ev)
            .await
            .unwrap_or_else(|e| panic!("on_event 失败：{e}"));
        let frame = wait_frame(&mut rx, 5).await;
        assert!(
            matches!(frame, wire::SseEvent::ToolCallFinished { .. }),
            "shell 响应仍发 ToolCallFinished，实际 {frame:?}"
        );
        // 负例 2：write_file 失败响应（带 error 键——is_error=true）不触发抄送
        //（观察窗内零新帧——主帧已被上一段消费，此后到达即违例）
        let mut ev = adk_core::Event::new("goal-round-write-fail");
        let mut content = adk_core::Content::new("function");
        content.parts.push(adk_core::Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(
                "write_file",
                serde_json::json!({ "error": "path escapes workspace" }),
            ),
            id: Some("call-w2".into()),
            annotations: None,
        });
        ev.llm_response = adk_core::LlmResponse::new(content);
        forwarder
            .on_event(&ctx, &ev)
            .await
            .unwrap_or_else(|e| panic!("on_event 失败：{e}"));
        // 失败响应的 ToolCallFinished 主帧照发
        let frame = wait_frame(&mut rx, 5).await;
        assert!(
            matches!(frame, wire::SseEvent::ToolCallFinished { .. }),
            "失败响应主帧照发，实际 {frame:?}"
        );
        // 无 ArtifactCreated（限短观察窗零新帧）
        let drained = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await;
        assert!(
            drained.is_err(),
            "失败响应不应产 ArtifactCreated，实际收到 {:?}",
            drained.ok().flatten()
        );
    }

    // -------------------------------------------------------------------------
    // 子会话轮工具事件转发（F2 分屏增流）：session_id 带 `subagent-` 前缀 →
    // 工具事件发布到剥前缀后的子会话频道（events/stream 订阅源）；普通轮行为
    // 不变（发布到本会话频道——产物桥测试已锁）
    // -------------------------------------------------------------------------

    #[tokio::test]
    async fn forwarder_publishes_child_tools_to_child_channel() {
        let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
        let child = uuid::Uuid::now_v7();
        let forwarder = BusRunEventForwarder {
            bus: bus.clone(),
            progress: None,
            artifacts: None, // 桥旁路——子会话轮产物不挂（F3 裁量，本测面只锁转发）
            transcript: transcript::TranscriptStore::new(
                db_core::Database::test_sqlite()
                    .await
                    .unwrap_or_else(|e| panic!("夹具失败：{e:?}")),
                storage::ObjectStorage::new(&config::StorageSection::default())
                    .unwrap_or_else(|e| panic!("存储构造失败：{e}")),
            ),
            workspace_root: std::env::temp_dir(),
        };
        // 子会话频道订阅（面板视角）+ 潜在父频道（负例观察——父 UUID 与 child 不同）
        let mut rx = bus
            .subscribe_session(child)
            .await
            .unwrap_or_else(|e| panic!("订阅失败：{e}"));
        let parent = uuid::Uuid::now_v7();
        let mut parent_rx = bus
            .subscribe_session(parent)
            .await
            .unwrap_or_else(|e| panic!("订阅失败：{e}"));
        let ctx = goal::RunContext {
            run_id: "child-run-f2".into(),
            goal_id: None,
            tenant_id: None,
            user_id: uuid::Uuid::now_v7().to_string(),
            session_id: Some(format!("subagent-{child}")),
            source: None,
        };
        // 两个工具事件（call + result 两 parts 各一事件）
        forwarder
            .on_event(&ctx, &tool_call_event())
            .await
            .unwrap_or_else(|e| panic!("on_event 失败：{e}"));
        let frame = wait_frame(&mut rx, 5).await;
        assert!(
            matches!(frame, wire::SseEvent::ToolCallStarted { .. }),
            "子会话频道应收 ToolCallStarted，实际 {frame:?}"
        );
        forwarder
            .on_event(&ctx, &write_file_event("call-f2"))
            .await
            .unwrap_or_else(|e| panic!("on_event 失败：{e}"));
        let frame = wait_frame(&mut rx, 5).await;
        assert!(
            matches!(frame, wire::SseEvent::ToolCallFinished { .. }),
            "子会话频道应收 ToolCallFinished，实际 {frame:?}"
        );
        // 文本事件不转发（面板只取工具链——无人值守轮正文可视化以 goal 卡为主）
        let mut text_ev = adk_core::Event::new("child-run-f2");
        text_ev.llm_response = adk_core::LlmResponse::new(
            adk_core::Content::new("model").with_text("子会话正文——不转发"),
        );
        forwarder
            .on_event(&ctx, &text_ev)
            .await
            .unwrap_or_else(|e| panic!("on_event 失败：{e}"));
        // 审批类不转发（子会话审批经父频道 SubagentWaitingApproval 卡承载）
        let drained = tokio::time::timeout(std::time::Duration::from_millis(400), rx.recv()).await;
        assert!(
            drained.is_err(),
            "文本/审批类不应转发子会话频道，实际收到 {:?}",
            drained.ok().flatten()
        );
        // 父频道零收（子会话轮不污染父频道——SubagentRunning 快照面另行承担）
        let drained =
            tokio::time::timeout(std::time::Duration::from_millis(400), parent_rx.recv()).await;
        assert!(
            drained.is_err(),
            "子会话轮工具事件不应发布父频道，实际收到 {:?}",
            drained.ok().flatten()
        );
    }

    /// M3 修复回归锁（solo 面）：scheduler.enabled + 独立 SQLite dsn → 装配成功
    /// （profile 分派后 solo 形态行为不变）。
    #[tokio::test]
    async fn schedule_store_solo_sqlite_still_assembles() {
        let file = std::env::temp_dir().join(format!(
            "adk-sched-test-{}.db",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = config::AppConfig {
            scheduler: config::SchedulerSection {
                enabled: true,
                dsn: format!(
                    "sqlite://{}?mode=rwc",
                    file.to_string_lossy().replace('\\', "/")
                ),
                ..config::SchedulerSection::default()
            },
            ..config::AppConfig::default()
        };
        let store = build_schedule_store(&cfg)
            .await
            .unwrap_or_else(|e| panic!("solo sqlite schedule store 必须装配成功：{e}"));
        assert!(store.is_some(), "enabled 时必须产出 store 挂点");
    }

    /// M3 修复回归锁（cluster 面）：scheduler.enabled + mysql 业务库 → 装配点防御
    /// 性拒绝（仅 postgres；config::validate 已在加载期拦，此处锁装配点不静默）。
    #[tokio::test]
    async fn schedule_store_cluster_mysql_rejected() {
        let cfg = config::AppConfig {
            profile: config::Profile::Cluster,
            database: Some(config::DatabaseSection {
                backend: "mysql".into(),
                dsn: "mysql://u:p@127.0.0.1:1/adk".into(),
            }),
            scheduler: config::SchedulerSection {
                enabled: true,
                ..config::SchedulerSection::default()
            },
            ..config::AppConfig::default()
        };
        let res = build_schedule_store(&cfg).await;
        match res {
            Err(util::AppError::Invalid(msg)) => {
                assert!(
                    msg.contains("postgres"),
                    "cluster+mysql+scheduler 必须显式拒绝且指明 postgres：{msg}"
                );
            }
            other => panic!(
                "cluster+mysql+scheduler 必须归 Invalid（实际：{}）",
                other
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "Ok".into())
            ),
        }
    }

    // -----------------------------------------------------------------------
    // B 档 approval 缺陷修复包回归锁（①-D3 / ①-D5 / ①-D6）
    // -----------------------------------------------------------------------

    struct CountingTool {
        tool_name: &'static str,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl adk_core::Tool for CountingTool {
        fn name(&self) -> &str {
            self.tool_name
        }
        fn description(&self) -> &str {
            "policy counting stub"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn adk_core::ToolContext>,
            args: serde_json::Value,
        ) -> adk_core::Result<serde_json::Value> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::json!({ "stdout": "STUB_STDOUT", "args": args }))
        }
    }

    /// 播种带 settings 的 session 行（补齐 FK 父行；可重复调用同 id 覆盖 settings）。
    async fn upsert_session_policy_row(
        db: &db_core::Database,
        tenant: uuid::Uuid,
        session: uuid::Uuid,
        settings: serde_json::Value,
    ) {
        use sea_orm::ConnectionTrait;
        let now = chrono::Utc::now().to_rfc3339();
        let owner = uuid::Uuid::now_v7();
        let team = uuid::Uuid::now_v7();
        let project = uuid::Uuid::now_v7();
        let provider = uuid::Uuid::now_v7();
        db_entities::tenants::ActiveModel {
            id: sea_orm::Set(tenant),
            created_by: sea_orm::Set(None),
            name: sea_orm::Set("pol-tenant".into()),
            brand_ref: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),
            status: sea_orm::Set(1),
        }
        .insert(db.conn())
        .await
        .ok();
        db_entities::teams::ActiveModel {
            id: sea_orm::Set(team),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("pol-team".into()),
            created_by: sea_orm::Set(owner),
            created_at: sea_orm::Set(chrono::Utc::now()),
            archived_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .ok();
        seed_user(db, tenant, owner).await;
        db.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, created_at, updated_at) VALUES (?, ?, ?, 'pol-proj', NULL, ?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(project)),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(team)),
                    sea_orm::Value::Uuid(Some(owner)),
                    sea_orm::Value::String(Some(now.clone())),
                    sea_orm::Value::String(Some(now.clone())),
                ],
            ))
            .await
            .unwrap_or_else(|e| panic!("projects 父行播种失败: {e}"));
        db_entities::llm_providers::ActiveModel {
            id: sea_orm::Set(provider),
            tenant_id: sea_orm::Set(tenant),
            team_id: sea_orm::Set(team),
            name: sea_orm::Set("pol-prov".into()),
            protocol: sea_orm::Set(1),
            base_url: sea_orm::Set("https://example.invalid/v1".into()),
            api_key_enc: sea_orm::Set(None),
            key_suffix: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            owner_user_id: sea_orm::Set(owner),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("provider 父行播种失败: {e}"));
        db_entities::sessions::ActiveModel {
            id: sea_orm::Set(session),
            tenant_id: sea_orm::Set(tenant),
            owner_user_id: sea_orm::Set(owner),
            title: sea_orm::Set(Some("pol-session".into())),
            model_id: sea_orm::Set(None),
            settings: sea_orm::Set(Some(settings)),
            source: sea_orm::Set(1),
            fork_session_id: sea_orm::Set(None),
            fork_ordinal: sea_orm::Set(None),
            last_active_at: sea_orm::Set(chrono::Utc::now()),
            created_at: sea_orm::Set(chrono::Utc::now()),
            updated_at: sea_orm::Set(chrono::Utc::now()),
            team_id: sea_orm::Set(team),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_PRIVATE),
            project_id: sea_orm::Set(project),
            provider_id: sea_orm::Set(provider),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("session 行播种失败: {e}"));
    }

    async fn set_session_policy(db: &db_core::Database, session: uuid::Uuid, policy: &str) {
        db_entities::sessions::Entity::update_many()
            .col_expr(
                db_entities::sessions::Column::Settings,
                sea_orm::sea_query::Expr::value(serde_json::json!({ "approvalPolicy": policy })),
            )
            .filter(db_entities::sessions::Column::Id.eq(session))
            .exec(db.conn())
            .await
            .unwrap_or_else(|e| panic!("settings 切换失败: {e}"));
    }

    async fn insert_shell_rule_row(
        db: &db_core::Database,
        tenant: uuid::Uuid,
        pattern: &str,
        action: i16,
    ) {
        db_entities::shell_rules::ActiveModel {
            id: sea_orm::Set(uuid::Uuid::now_v7()),
            tenant_id: sea_orm::Set(tenant),
            priority: sea_orm::Set(1),
            pattern: sea_orm::Set(pattern.into()),
            action: sea_orm::Set(action),
            team_id: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("shell_rules 插入失败: {e}"));
    }

    #[tokio::test]
    async fn always_confirm_suppresses_explicit_allow_and_standing_but_denies_explicit_deny() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;
        let session = uuid::Uuid::now_v7();
        upsert_session_policy_row(
            &db,
            tenant,
            session,
            serde_json::json!({"approvalPolicy":"always_confirm"}),
        )
        .await;

        // 显式 shell Allow 规则、指纹 Allow 规则、显式 Deny 规则、standing 规则
        insert_shell_rule_row(&db, tenant, "echo allow_rule_234", 2).await;
        insert_shell_rule_row(&db, tenant, "echo deny_rule_234", 0).await;
        let fp_cmd = "echo fingerprint_allow_234";
        let ctx0 = AskCtx::new(tenant, session, "call-seed-user");
        let user =
            uuid::Uuid::parse_str(ctx0.user_id()).unwrap_or_else(|e| panic!("user uuid: {e}"));
        seed_user(&db, tenant, user).await;
        db_entities::approval_rules::ActiveModel {
            id: sea_orm::Set(uuid::Uuid::now_v7()),
            tenant_id: sea_orm::Set(tenant),
            user_id: sea_orm::Set(user),
            team_id: sea_orm::Set(None),
            scope: sea_orm::Set(0),
            session_id: sea_orm::Set(uuid::Uuid::nil()),
            tool: sea_orm::Set(Some("shell".into())),
            prefix: sea_orm::Set(Some("echo fingerprint_allow_234".into())),
            prefix_digest: sea_orm::Set(None),
            fingerprint: sea_orm::Set(Some(approval::fingerprint_of(fp_cmd))),
            enabled: sea_orm::Set(true),
            expires_at: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("指纹规则插入失败: {e}"));
        insert_standing_rule(&db, tenant, user, "echo stand234").await;

        let inner = CountingTool {
            tool_name: "shell",
            calls: Default::default(),
        };
        let calls = inner.calls.clone();
        let tool = super::ApprovalShellTool {
            inner: Arc::new(inner) as Arc<dyn adk_core::Tool>,
            gate: gate.clone(),
        };

        for (call_id, cmd) in [
            ("call-ac-shell-allow", "echo allow_rule_234 ok"),
            ("call-ac-fp-allow", "echo fingerprint_allow_234 arg"),
            ("call-ac-standing", "echo stand234 arg1"),
        ] {
            let ctx = AskCtx::new(tenant, session, call_id);
            let out = tool
                .execute(ctx.clone(), serde_json::json!({ "command": cmd }))
                .await
                .unwrap_or_else(|e| panic!("always_confirm 应正常挂卡 {cmd}: {e}"));
            assert_eq!(
                out.get("status").and_then(|v| v.as_str()),
                Some("confirmation_pending"),
                "always_confirm 必须压制 Allow/standing 静默直放：{cmd}"
            );
            assert!(ctx.held_confirmation().is_some(), "{cmd} 必须挂确认卡");
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "未批准前内部工具不得执行"
        );

        // 显式 Deny 规则仍拒（永不进 always_confirm 策略臂）
        let deny_ctx = AskCtx::new(tenant, session, "call-ac-deny");
        let err = match tool
            .execute(
                deny_ctx.clone(),
                serde_json::json!({ "command": "echo deny_rule_234 xyz" }),
            )
            .await
        {
            Err(e) => e,
            Ok(v) => panic!("显式 Deny 必须 Err，实际 {v:?}"),
        };
        assert!(
            err.message.contains("Shell command rejected by rule"),
            "Deny 文案：{}",
            err.message
        );
        assert!(deny_ctx.held_confirmation().is_none(), "Deny 不挂确认卡");

        // 对照组：切回默认 ask_when_needed，显式 Allow 规则恢复直接放行（证明规则本身有效）
        set_session_policy(&db, session, "ask_when_needed").await;
        let ctrl_ctx = AskCtx::new(tenant, session, "call-ac-ctrl");
        let out = tool
            .execute(
                ctrl_ctx.clone(),
                serde_json::json!({ "command": "echo allow_rule_234 ok" }),
            )
            .await
            .unwrap_or_else(|e| panic!("对照组 Ask 应成功: {e}"));
        assert!(
            out.get("echo").is_none() || out.get("stdout").is_some(),
            "对照组返回内部执行结果：{out}"
        );
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "默认策略显式 Allow 规则直放执行一次"
        );
        assert!(
            ctrl_ctx.held_confirmation().is_none(),
            "默认策略显式 Allow 直放不挂卡"
        );
    }

    #[tokio::test]
    async fn session_policy_gates_web_fetch_and_browser_action_tools() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;
        let session = uuid::Uuid::now_v7();
        upsert_session_policy_row(
            &db,
            tenant,
            session,
            serde_json::json!({"approvalPolicy":"always_confirm"}),
        )
        .await;

        let url_tool = super::ApprovalUrlTool {
            inner: Arc::new(CountingTool {
                tool_name: "web_fetch",
                calls: Default::default(),
            }),
            gate: gate.clone(),
            label: "web_fetch",
            err_code: "tool.web_fetch.denied",
        };
        let ctx1 = AskCtx::new(tenant, session, "call-url-standing");
        let ctx1_user =
            uuid::Uuid::parse_str(ctx1.user_id()).unwrap_or_else(|e| panic!("user uuid: {e}"));
        seed_user(&db, tenant, ctx1_user).await;
        let target_url = "https://example.com/approval-d5-target";
        // standing 行 tool=web_fetch、prefix 精确等于目标 URL（词级单 token 相等命中）
        let digest = sha2::Sha256::digest(target_url.as_bytes()).to_vec();
        db_entities::approval_rules::ActiveModel {
            id: sea_orm::Set(uuid::Uuid::now_v7()),
            tenant_id: sea_orm::Set(tenant),
            user_id: sea_orm::Set(ctx1_user),
            team_id: sea_orm::Set(None),
            scope: sea_orm::Set(0),
            session_id: sea_orm::Set(uuid::Uuid::nil()),
            tool: sea_orm::Set(Some("web_fetch".into())),
            prefix: sea_orm::Set(Some(target_url.into())),
            prefix_digest: sea_orm::Set(Some(digest)),
            fingerprint: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            expires_at: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("URL standing 插入失败: {e}"));

        // always_confirm 压制 web_fetch standing → 挂卡不直放
        let out = url_tool
            .execute(ctx1.clone(), serde_json::json!({ "url": target_url }))
            .await
            .unwrap_or_else(|e| panic!("url 挂卡应 Ok: {e}"));
        assert_eq!(
            out.get("status").and_then(|v| v.as_str()),
            Some("confirmation_pending")
        );
        assert!(
            ctx1.held_confirmation().is_some(),
            "always_confirm 下 web_fetch standing 不得静默直放"
        );

        // 对照：ask_when_needed 下 standing 命中直放（清空前次 ctx1 挂卡 actions，复用同 user_id 保持 standing 命中）
        set_session_policy(&db, session, "ask_when_needed").await;
        ctx1.set_actions(adk_core::EventActions::default());
        let out = url_tool
            .execute(ctx1.clone(), serde_json::json!({ "url": target_url }))
            .await
            .unwrap_or_else(|e| panic!("url standing 放行应 Ok: {e}"));
        assert_eq!(
            out.get("stdout").and_then(|v| v.as_str()),
            Some("STUB_STDOUT"),
            "默认策略 standing 直放"
        );
        assert!(ctx1.held_confirmation().is_none());

        // auto_approve 下无 standing 的 URL 也免卡直放
        set_session_policy(&db, session, "auto_approve").await;
        let ctx3 = AskCtx::new(tenant, session, "call-url-auto");
        let out = url_tool
            .execute(
                ctx3.clone(),
                serde_json::json!({ "url": "https://example.com/approval-d5-other" }),
            )
            .await
            .unwrap_or_else(|e| panic!("url auto_approve 应 Ok: {e}"));
        assert_eq!(
            out.get("stdout").and_then(|v| v.as_str()),
            Some("STUB_STDOUT")
        );
        assert!(
            ctx3.held_confirmation().is_none(),
            "auto_approve 下 web_fetch 不挂卡"
        );

        // browser 动作工具同样接入策略：auto_approve 直放 Ask，不挂卡
        let act_tool = super::ApprovalActionTool {
            inner: Arc::new(CountingTool {
                tool_name: "browser_click",
                calls: Default::default(),
            }),
            gate: gate.clone(),
            label: "browser_click",
        };
        let ctx_act = AskCtx::new(tenant, session, "call-act-auto");
        let out = act_tool
            .execute(
                ctx_act.clone(),
                serde_json::json!({ "selector": "#btn-d5" }),
            )
            .await
            .unwrap_or_else(|e| panic!("browser 动作 auto_approve 应 Ok: {e}"));
        assert_eq!(
            out.get("stdout").and_then(|v| v.as_str()),
            Some("STUB_STDOUT"),
            "browser 动作 auto_approve 直放"
        );
        assert!(ctx_act.held_confirmation().is_none());
    }

    #[tokio::test]
    async fn operator_deny_audit_records_original_command_and_separate_reason() {
        let tenant = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;
        let session = uuid::Uuid::now_v7();
        let cmd = "echo ORIGINAL_CMD_FOR_DENY_234";
        let note = "operator reject note 234";
        let ctx = AskCtx::new(tenant, session, "call-audit-deny-1");
        let mut ctx = Arc::try_unwrap(ctx).unwrap_or_else(|_| panic!("独占 ctx 才可装配 audit"));
        ctx.run_config.audit = Some(adk_audit_trail_of(&db));
        let ctx = Arc::new(ctx);
        let (t, o, s) =
            tools::identity_from_ctx(ctx.as_ref()).unwrap_or_else(|e| panic!("身份解析: {e}"));
        tools::ApprovalStore::record_pending(
            gate.as_ref(),
            tools::ApprovalRequest {
                request_id: uuid::Uuid::now_v7(),
                tenant_id: t,
                owner_user_id: o,
                session_id: s,
                run_id: "run-audit-deny".into(),
                function_call_id: "call-audit-deny-1".into(),
                tool: "shell".into(),
                preview: "{}".into(),
                created_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("预登记失败: {e}"));
        tools::ApprovalStore::decide_by_call(
            gate.as_ref(),
            "call-audit-deny-1",
            tools::ApprovalDecision::Deny {
                reason: note.into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("拒绝回填失败: {e}"));

        let tool = super::ApprovalShellTool {
            inner: Arc::new(CountingTool {
                tool_name: "shell",
                calls: Default::default(),
            }),
            gate: gate.clone(),
        };
        let r = tool
            .execute(ctx, serde_json::json!({ "command": cmd }))
            .await;
        assert!(r.is_err(), "Deny 决定须返回工具错误");

        let mut found = None;
        for _ in 0..40 {
            let rows = audit_rows_for(&db, session).await;
            found = rows.into_iter().find(|r| {
                r.detail
                    .as_ref()
                    .and_then(|d| d.get("decision"))
                    .and_then(|v| v.as_str())
                    == Some("rejected")
            });
            if found.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let row = found.unwrap_or_else(|| panic!("应找到 rejected 审批审计行"));
        let ext = row
            .detail
            .as_ref()
            .and_then(|d| d.get("ext"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            ext.get("command").and_then(|v| v.as_str()),
            Some(cmd),
            "①-D6：command 必须是原命令原文，不能是 denied by operator 文案"
        );
        assert_eq!(
            ext.get("reason").and_then(|v| v.as_str()),
            Some(note),
            "①-D6：拒绝原因必须独立落在 detail.ext.reason"
        );
    }

    // -----------------------------------------------------------------------
    // ①-D1 P1 回归锁：经真实 adk-model OpenAICompatible HTTP 序列化抓包验证
    // 批准 resume 与拒绝 resume 都把工具结果 / 拒绝原因作为 role:"tool"（带匹配
    // tool_call_id）送进 /chat/completions 请求体，且第 3 轮历史无孤儿 tool_calls。
    // -----------------------------------------------------------------------

    struct HttpShellSpy {
        executed: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl adk_core::Tool for HttpShellSpy {
        fn name(&self) -> &str {
            "shell"
        }
        fn description(&self) -> &str {
            "http mock probe shell"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn adk_core::ToolContext>,
            args: serde_json::Value,
        ) -> adk_core::Result<serde_json::Value> {
            let cmd = args
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            self.executed.lock().map(|mut g| g.push(cmd.clone())).ok();
            Ok(serde_json::json!({ "stdout": format!("REAL_STDOUT_OF[{cmd}]"), "exitCode": 0 }))
        }
    }

    enum MockHttpReply {
        ToolCall {
            id: &'static str,
            name: &'static str,
            args: serde_json::Value,
        },
        Text(&'static str),
    }

    #[derive(Default)]
    struct HttpCaptureState {
        bodies: std::sync::Mutex<Vec<serde_json::Value>>,
        replies: std::sync::Mutex<std::collections::VecDeque<MockHttpReply>>,
    }

    async fn http_mock_chat(
        axum::extract::State(state): axum::extract::State<Arc<HttpCaptureState>>,
        axum::Json(body): axum::Json<serde_json::Value>,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        state.bodies.lock().map(|mut g| g.push(body.clone())).ok();
        let reply = state
            .replies
            .lock()
            .map(|mut g| g.pop_front())
            .unwrap_or(None)
            .unwrap_or_else(|| panic!("mock 收到计划外 LLM 请求：{body}"));
        let is_stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(true);
        if !is_stream {
            let (message, finish) = match &reply {
                MockHttpReply::ToolCall { id, name, args } => (
                    serde_json::json!({
                        "role": "assistant",
                        "content": serde_json::Value::Null,
                        "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]
                    }),
                    "tool_calls",
                ),
                MockHttpReply::Text(t) => {
                    (serde_json::json!({"role":"assistant","content":t}), "stop")
                }
            };
            return axum::Json(serde_json::json!({
                "id": "chatcmpl-http-probe",
                "object": "chat.completion",
                "created": 1700000000,
                "model": "probe-model",
                "choices": [{"index": 0, "message": message, "finish_reason": finish}]
            }))
            .into_response();
        }
        let sse = match &reply {
            MockHttpReply::ToolCall { id, name, args } => {
                let c1 = serde_json::json!({
                    "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1700000000, "model": "probe-model",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [{"index": 0, "id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]}, "finish_reason": null}]
                });
                let c2 = serde_json::json!({
                    "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1700000000, "model": "probe-model",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
                });
                format!("data: {c1}\n\ndata: {c2}\n\n")
            }
            MockHttpReply::Text(t) => {
                let c1 = serde_json::json!({
                    "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1700000000, "model": "probe-model",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": t}, "finish_reason": null}]
                });
                let c2 = serde_json::json!({
                    "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1700000000, "model": "probe-model",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
                });
                format!("data: {c1}\n\ndata: {c2}\n\n")
            }
        };
        (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            sse,
        )
            .into_response()
    }

    struct ResetDefaultMockGuard;
    impl Drop for ResetDefaultMockGuard {
        fn drop(&mut self) {
            llm::test_support::reset_default();
        }
    }

    /// 断言 `body.messages` 中所有 assistant tool_calls 均有配对 role:"tool" 响应（无孤儿）。
    fn assert_no_orphan_tool_calls(body: &serde_json::Value) -> Vec<String> {
        let messages = body
            .get("messages")
            .and_then(|m| m.as_array())
            .unwrap_or_else(|| panic!("抓包请求体必须含 messages 数组：{body}"));
        let mut fc_ids: Vec<String> = Vec::new();
        let mut tool_ids: Vec<String> = Vec::new();
        for m in messages {
            match m.get("role").and_then(|r| r.as_str()) {
                Some("assistant") => {
                    if let Some(tcs) = m.get("tool_calls").and_then(|t| t.as_array()) {
                        for tc in tcs {
                            if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                                fc_ids.push(id.to_string());
                            }
                        }
                    }
                }
                Some("tool") => {
                    if let Some(id) = m.get("tool_call_id").and_then(|v| v.as_str()) {
                        tool_ids.push(id.to_string());
                    }
                }
                _ => {}
            }
        }
        let orphans: Vec<String> = fc_ids
            .iter()
            .filter(|id| !tool_ids.contains(id))
            .cloned()
            .collect();
        assert!(
            orphans.is_empty(),
            "抓包请求存在孤儿 tool_calls：{orphans:?}\nmessages={messages:?}"
        );
        tool_ids
    }

    #[tokio::test]
    async fn approval_and_deny_resume_send_tool_messages_over_http() {
        let _mock_guard = RESUME_MOCK_LOCK.lock().await;
        llm::test_support::reset_default();
        let _reset_guard = ResetDefaultMockGuard;

        // 本地回环 HTTP mock（真实 adk-model OpenAICompatible 客户端发出 POST /v1/chat/completions）
        let state = Arc::new(HttpCaptureState::default());
        let app = axum::Router::new()
            .route("/v1/chat/completions", axum::routing::post(http_mock_chat))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("绑定回环端口失败: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("local_addr: {e}"));
        let srv_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        struct AbortOnDrop(tokio::task::JoinHandle<()>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _srv_guard = AbortOnDrop(srv_handle);
        let base_url = format!("http://127.0.0.1:{}/v1", addr.port());

        let tenant = uuid::Uuid::now_v7();
        let owner = uuid::Uuid::now_v7();
        let sess_appr = uuid::Uuid::now_v7();
        let sess_deny = uuid::Uuid::now_v7();
        let (gate, db) = ask_gate(tenant).await;

        let root =
            std::env::temp_dir().join(format!("adk-http-resume-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("临时目录失败: {e}"));
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: root.display().to_string(),
            bucket: String::new(),
        };
        let mk_store = || {
            storage::ObjectStorage::new(&storage_cfg)
                .unwrap_or_else(|e| panic!("对象存储失败: {e}"))
        };
        let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), mk_store()));
        let sessions = Arc::new(session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), mk_store()),
        ));

        // 组织父行
        db_entities::tenants::ActiveModel {
            id: sea_orm::Set(tenant),
            created_by: sea_orm::Set(None),
            name: sea_orm::Set("http-tenant".into()),
            brand_ref: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),
            status: sea_orm::Set(1),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("tenants seed: {e}"));
        db_entities::users::ActiveModel {
            id: sea_orm::Set(owner),
            username: sea_orm::Set(Some("http-owner".into())),
            password_hash: sea_orm::Set("test-only".into()),
            display_name: sea_orm::Set("owner".into()),
            is_platform_admin: sea_orm::Set(true),
            created_at: sea_orm::Set(chrono::Utc::now()),
            disabled_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("users seed: {e}"));
        let team = uuid::Uuid::now_v7();
        db_entities::teams::ActiveModel {
            id: sea_orm::Set(team),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("默认团队".into()),
            created_by: sea_orm::Set(owner),
            created_at: sea_orm::Set(chrono::Utc::now()),
            archived_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("teams seed: {e}"));

        // provider 行指向本地回环 mock（protocol=1 OpenAICompatible，密钥经 FixedProbeKey 解封）
        let provider_id = uuid::Uuid::now_v7();
        let model_id = uuid::Uuid::now_v7();
        let sealed = util_crypto::envelope::seal(
            &[7u8; 32],
            b"sk-probe",
            &llm::api_key_aad(tenant, provider_id),
        )
        .unwrap_or_else(|e| panic!("api_key 信封加密失败: {e}"));
        db_entities::llm_providers::ActiveModel {
            id: sea_orm::Set(provider_id),
            tenant_id: sea_orm::Set(tenant),
            team_id: sea_orm::Set(team),
            name: sea_orm::Set("http-mock-prov".into()),
            protocol: sea_orm::Set(1),
            base_url: sea_orm::Set(base_url.clone()),
            api_key_enc: sea_orm::Set(Some(sealed)),
            key_suffix: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            owner_user_id: sea_orm::Set(owner),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("llm_providers seed: {e}"));
        db_entities::llm_models::ActiveModel {
            id: sea_orm::Set(model_id),
            tenant_id: sea_orm::Set(tenant),
            provider_id: sea_orm::Set(provider_id),
            model_key: sea_orm::Set("probe-model".into()),
            display_name: sea_orm::Set("HTTP 探针模型".into()),
            capabilities: sea_orm::Set(Some(serde_json::json!({
                "context_window": 128_000u64,
                "thinking": false,
                "vision": false,
                "max_output": 4096u64,
            }))),
            default_chat_model_id: sea_orm::Set(Some(model_id)),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("llm_models seed: {e}"));

        for sid in [sess_appr, sess_deny] {
            sessions
                .create(adk_session::CreateRequest {
                    app_name: tenant.to_string(),
                    user_id: owner.to_string(),
                    session_id: Some(sid.to_string()),
                    state: std::collections::HashMap::from([
                        (
                            session_store::PROVIDER_STATE_KEY.to_string(),
                            serde_json::json!(provider_id.to_string()),
                        ),
                        (
                            session_store::TEAM_STATE_KEY.to_string(),
                            serde_json::json!(team.to_string()),
                        ),
                    ]),
                })
                .await
                .unwrap_or_else(|e| panic!("session 创建失败: {e}"));
        }

        let executed: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let mut registry = tools::ToolRegistry::new();
        registry.register(Arc::new(HttpShellSpy {
            executed: executed.clone(),
        }) as Arc<dyn adk_core::Tool>);
        let toolset = super::ApprovalFilterToolset {
            name: "http-probe-builtin",
            inner: Arc::new(registry),
            gate: gate.clone(),
        };
        let approvals: Arc<dyn tools::ApprovalStore> = gate.clone();
        let deps = agent::AgentDeps {
            db: db.clone(),
            transcript,
            sessions,
            resolver: Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
                db.clone(),
                Arc::new(FixedProbeKey),
            )))),
            tools: Arc::new(agent::StaticToolset::new(
                Arc::new(toolset) as Arc<dyn adk_core::Toolset>
            )),
            attachments: Arc::new(attachments::AttachmentNormalizer::new(
                attachments::NormalizeConfig::default(),
            )),
            governor: Arc::new(tools::OutputGovernor::new(
                64 * 1024,
                util_redact::Redactor::new(),
            )),
            approvals: Some(approvals.clone()),
            leases: Arc::new(agent::StoreSessionLease::new(Arc::new(
                adk_core::InMemoryLeaseStore::new(),
            ))),
            native_cross_guard: None,
            approval_timeout: std::time::Duration::from_secs(30),
            lease_ttl: std::time::Duration::from_secs(600),
            window_slot: None,
            board: None,
            durable_runs: None,
            memory: None,
            subagent: Arc::new(agent::SubagentSlot::empty()),
            audit: None,
            attended_runs: None,
        };
        let svc = agent::AgentService::new(deps);
        let run_input = |run_id: &str, text: &str| agent::RunInput {
            run_id: run_id.into(),
            trace_id: format!("trace-{run_id}"),
            messages: vec![wire::dto::RunMessage {
                role: "user".into(),
                text: text.into(),
            }],
            attachments: vec![],
            model_override: None,
            thinking: false,
        };
        let push_replies = |items: Vec<MockHttpReply>| {
            let mut q = state.replies.lock().unwrap_or_else(|p| p.into_inner());
            for item in items {
                q.push_back(item);
            }
        };

        // ================= 分支一：批准 resume =================
        push_replies(vec![
            MockHttpReply::ToolCall {
                id: "call_http_appr_1",
                name: "shell",
                args: serde_json::json!({"command": "echo HTTP_APPR_MARKER_234"}),
            },
            MockHttpReply::Text("MOCK_APPR_FINAL"),
            MockHttpReply::Text("MOCK_APPR_FOLLOWUP"),
        ]);
        let mut sink1 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            sess_appr,
            run_input("r-appr-1", "执行 echo HTTP_APPR_MARKER_234"),
            &mut sink1,
        )
        .await
        .unwrap_or_else(|e| panic!("批准支 run1 挂起失败: {e}"));
        assert!(
            sink1.0.lock().map(|g| g.iter().any(|ev| matches!(ev, wire::SseEvent::ApprovalRequested { function_call_id, .. } if function_call_id == "call_http_appr_1"))).unwrap_or(false),
            "run1 必须挂起发 approval_requested"
        );
        assert!(
            executed.lock().map(|g| g.is_empty()).unwrap_or(true),
            "批准前不得执行 shell"
        );
        let wrote = tools::ApprovalStore::decide_by_call(
            approvals.as_ref(),
            "call_http_appr_1",
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("decide approve 失败: {e}"));
        assert!(wrote, "批准回填命中");

        let mut sink2 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            sess_appr,
            run_input("r-appr-2", ""),
            &mut sink2,
        )
        .await
        .unwrap_or_else(|e| panic!("批准 resume run 失败: {e}"));
        assert!(
            sink2
                .0
                .lock()
                .map(|g| g
                    .iter()
                    .any(|ev| matches!(ev, wire::SseEvent::RunFinished { .. })))
                .unwrap_or(false),
            "批准 resume 必须 run_finished：{:?}",
            sink2.0.lock().map(|g| format!("{g:?}")).unwrap_or_default()
        );
        assert!(
            executed
                .lock()
                .map(|g| g.iter().any(|c| c == "echo HTTP_APPR_MARKER_234"))
                .unwrap_or(false),
            "批准恢复后 shell 真执行"
        );

        let bodies = state.bodies.lock().map(|g| g.clone()).unwrap_or_default();
        let resume_appr_body = bodies
            .iter()
            .find(|b| {
                b.get("messages").and_then(|m| m.as_array()).is_some_and(|ms| {
                    ms.iter().any(|m| {
                        m.get("role").and_then(|r| r.as_str()) == Some("tool")
                            && m.get("tool_call_id").and_then(|t| t.as_str()) == Some("call_http_appr_1")
                    })
                })
            })
            .unwrap_or_else(|| {
                panic!("①-D1 回归：批准 resume 的 HTTP 请求体缺少 role:tool+tool_call_id=call_http_appr_1，实际 bodies={}", serde_json::Value::Array(bodies.clone()))
            });
        {
            let ms = resume_appr_body
                .get("messages")
                .and_then(|m| m.as_array())
                .cloned()
                .unwrap_or_default();
            let tm = ms
                .iter()
                .find(|m| {
                    m.get("role").and_then(|r| r.as_str()) == Some("tool")
                        && m.get("tool_call_id").and_then(|t| t.as_str())
                            == Some("call_http_appr_1")
                })
                .unwrap_or_else(|| panic!("tool msg"));
            let content = tm.get("content").and_then(|c| c.as_str()).unwrap_or("");
            assert!(
                content.contains("REAL_STDOUT_OF[echo HTTP_APPR_MARKER_234]"),
                "工具 stdout 必须进 role:tool content，实际 {content}"
            );
        }
        assert_no_orphan_tool_calls(resume_appr_body);

        // 第 3 轮普通用户提问：持久历史重建后仍不得残留孤儿 tool_calls
        let bodies_before_turn3 = bodies.len();
        let mut sink3 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            sess_appr,
            run_input("r-appr-3", "继续普通提问"),
            &mut sink3,
        )
        .await
        .unwrap_or_else(|e| panic!("批准支第 3 轮失败: {e}"));
        {
            let all = state.bodies.lock().map(|g| g.clone()).unwrap_or_default();
            let t3 = all
                .get(bodies_before_turn3)
                .unwrap_or_else(|| panic!("第 3 轮应发出新 LLM 请求"));
            assert_no_orphan_tool_calls(t3);
            let tool_ids = assert_no_orphan_tool_calls(t3);
            assert!(
                tool_ids.iter().any(|id| id == "call_http_appr_1"),
                "第 3 轮历史中 call_http_appr_1 的 tool 配对仍在，tool_ids={tool_ids:?}"
            );
        }

        // ================= 分支二：拒绝 resume =================
        push_replies(vec![
            MockHttpReply::ToolCall {
                id: "call_http_deny_1",
                name: "shell",
                args: serde_json::json!({"command": "echo HTTP_DENY_MARKER_234"}),
            },
            MockHttpReply::Text("MOCK_DENY_FINAL"),
            MockHttpReply::Text("MOCK_DENY_FOLLOWUP"),
        ]);
        let mut dsink1 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            sess_deny,
            run_input("r-deny-1", "执行拒绝探针"),
            &mut dsink1,
        )
        .await
        .unwrap_or_else(|e| panic!("拒绝支 run1 挂起失败: {e}"));
        let wrote = tools::ApprovalStore::decide_by_call(
            approvals.as_ref(),
            "call_http_deny_1",
            tools::ApprovalDecision::Deny {
                reason: "deny reason from operator 234".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("decide deny 失败: {e}"));
        assert!(wrote, "拒绝回填命中");

        let mut dsink2 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            sess_deny,
            run_input("r-deny-2", ""),
            &mut dsink2,
        )
        .await
        .unwrap_or_else(|e| panic!("拒绝 resume run 失败: {e}"));
        assert!(
            dsink2.0.lock().map(|g| g.iter().any(|ev| matches!(ev, wire::SseEvent::ToolCallFinished { call_id, is_error, .. } if call_id == "call_http_deny_1" && *is_error))).unwrap_or(false),
            "拒绝 resume 必须下发 is_error=true 的 ToolCallFinished"
        );
        assert!(
            !executed
                .lock()
                .map(|g| g.iter().any(|c| c == "echo HTTP_DENY_MARKER_234"))
                .unwrap_or(true),
            "拒绝后 shell 不得执行"
        );

        let all_bodies = state.bodies.lock().map(|g| g.clone()).unwrap_or_default();
        let resume_deny_body = all_bodies
            .iter()
            .find(|b| {
                b.get("messages").and_then(|m| m.as_array()).is_some_and(|ms| {
                    ms.iter().any(|m| {
                        m.get("role").and_then(|r| r.as_str()) == Some("tool")
                            && m.get("tool_call_id").and_then(|t| t.as_str()) == Some("call_http_deny_1")
                    })
                })
            })
            .unwrap_or_else(|| {
                panic!("①-D1 回归：拒绝 resume 的 HTTP 请求体缺少 role:tool+tool_call_id=call_http_deny_1，实际 bodies={}", serde_json::Value::Array(all_bodies.clone()))
            });
        {
            let ms = resume_deny_body
                .get("messages")
                .and_then(|m| m.as_array())
                .cloned()
                .unwrap_or_default();
            let tm = ms
                .iter()
                .find(|m| {
                    m.get("role").and_then(|r| r.as_str()) == Some("tool")
                        && m.get("tool_call_id").and_then(|t| t.as_str())
                            == Some("call_http_deny_1")
                })
                .unwrap_or_else(|| panic!("tool msg"));
            let content = tm.get("content").and_then(|c| c.as_str()).unwrap_or("");
            assert!(
                content.contains("deny reason from operator 234"),
                "拒绝原因必须进入 role:tool content，实际 {content}"
            );
        }
        assert_no_orphan_tool_calls(resume_deny_body);

        // 拒绝支第 3 轮普通提问：无孤儿 tool_calls
        let before_deny_t3 = all_bodies.len();
        let mut dsink3 = ResumeSink::default();
        svc.run(
            tenant,
            team,
            owner,
            sess_deny,
            run_input("r-deny-3", "再问一个问题"),
            &mut dsink3,
        )
        .await
        .unwrap_or_else(|e| panic!("拒绝支第 3 轮失败: {e}"));
        {
            let all = state.bodies.lock().map(|g| g.clone()).unwrap_or_default();
            let t3 = all
                .get(before_deny_t3)
                .unwrap_or_else(|| panic!("拒绝支第 3 轮应发出新 LLM 请求"));
            assert_no_orphan_tool_calls(t3);
        }

        // DB codec 行核验：TOOL_RESULT 行持久 role 为 TOOL(4) 而非旧 ASSISTANT(2)
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(sess_appr))
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("session_events 查询失败: {e}"));
        let codec_tr_rows: Vec<_> = rows
            .iter()
            .filter(|r| r.kind == transcript::EventKind::TOOL_RESULT && r.role.is_some())
            .filter(|r| r.meta.as_ref().and_then(|m| m.get("parts")).is_some())
            .collect();
        assert!(!codec_tr_rows.is_empty(), "应存在 codec 工具结果行");
        for r in codec_tr_rows {
            assert_eq!(
                r.role,
                Some(transcript::EventRole::TOOL),
                "TOOL_RESULT codec 行 role 必须为 TOOL：ordinal={}",
                r.ordinal
            );
        }
    }
}

#[cfg(all(test, feature = "sandbox"))]
mod sandbox_gate_cwd_tests {
    use super::SandboxGateBridge;

    #[test]
    fn gate_bridge_cwd_scope_matches_executor_roots() {
        let ws_tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let out_tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let ws = ws_tmp
            .path()
            .canonicalize()
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(ws.join("sub")).unwrap_or_else(|e| panic!("{e}"));
        let bridge = SandboxGateBridge {
            exec: sandbox::SandboxShellExecutor::with_workspace_root(ws.clone()),
        };
        let gate: &dyn approval::SandboxGate = &bridge;
        let base_direct = gate.can_sandbox("shell", "git status");
        assert_eq!(
            gate.can_sandbox_with_cwd("shell", "git status", None),
            base_direct,
            "缺省 cwd 直判与无 cwd 口径一致（缺省即工作区根）"
        );
        assert_eq!(
            gate.can_sandbox_with_cwd("shell", "git status", Some("sub")),
            base_direct,
            "根内子目录 cwd 不削弱原有白名单直判"
        );
        assert!(
            !gate.can_sandbox_with_cwd(
                "shell",
                "git status",
                Some(out_tmp.path().to_string_lossy().as_ref()),
            ),
            "根外 cwd 一律不得命中沙箱白名单直判"
        );
        assert!(
            !gate.can_sandbox_with_cwd("shell", "git status", Some("..")),
            "`..` 逃逸 cwd 不得命中沙箱白名单直判"
        );
    }
}
