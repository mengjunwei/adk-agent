//! cluster profile 装配（设计 §5.1 启动顺序的集群分支 + §5.2 优雅关停逆序）。
//! 启动顺序：config 校验(§5.5 交叉校验) → 节点身份解析 → db(迁移) → kv-redis →
//! NodeSync 自注册心跳循环 → http 监听(执行面会话门中间件) → ready。
//! **P5 起 openraft consensus 与 chitchat Discovery 整体退役**（蓝图 §5 P5）：
//! - 成员/活性事实源 = 共享 DB `nodes` 表——节点启动即自注册心跳
//!   （crate::cluster::NodeSync 周期 upsert 本节点行 + 失联行置 gone），无 raft、无本地
//!   raft.db、无 gossip 端口（7946 不再监听）、无 leader 概念；
//! - 集群组建 = 各节点以共享 DB 配置启动（自注册即成员），成员预登记/增减经
//!   admin-cli `cluster join/leave` 直写注册面（M1 已迁移）；存量部署的旧 raft.db
//!   文件直接废弃（成员以共享 DB 为准），`ADK_BOOTSTRAP_MEMBERS` 组建回路随 raft
//!   退役（自注册取代组建，环境变量不再被读取）；
//! - `/internal/cluster/{status,bootstrap,membership}` 与 `/internal/raft/*` 端点
//!   已分别随 M1/M2 退役（成员表状态视图在 admin-cli `cluster status`）。
//!
//! **P4 起 307/sticky/`session_assignments` 写面与三后台回路已整体退役**：所有
//! run/stream/steer/cancel/events 请求本机处理（跨节点执行由共享队列 + bus 天然
//! 支撑），无 session affinity 部署形态。
//! 关停顺序：http 排空（graceful 或 DRAIN_TIMEOUT 强退）→ goal/subagent 任务收割。
//! 节点身份（头部身份映射）：节点 UUID = ADK_NODE_UUID 优先，缺省时首启生成
//! UUIDv7 持久于数据目录 node-uuid 文件并复用（nodes 表行/租约 owner 的键）；
//! ADK_NODE_ID 仅作多节点同机部署的数据目录隔离号（`data/node-<ADK_NODE_ID>`，
//! 无共识语义；缺省拒启防多节点共用 node-0 目录互踩身份）。
//!
//! 【部署约束文档化（NTP）】
//! lease 互斥（框架 `adk_core::LeaseStore`，经 `build_lease_store` 装配）的判定基准是
//! `expires_at vs 查询方 Utc::now()` 的跨节点时钟比较：节点间时钟偏差必须远小于
//! 租约 TTL——偏差逼近 TTL 时互斥窗口失真（过早抢占 = 双主风险窗口）。
//! **部署要求：全部集群节点运行 NTP/ chrony 同步，偏差控制在数秒以内**（V1 无
//! 混合逻辑时钟，时钟同步是互斥正确性的部署前提）。
//!
//! 【TTL 语义声明】会话键 `session:{session_id}` 的 run guard TTL
//!（AgentDeps.lease_ttl，`[ha].session_lease_ttl_secs`，缺省 600s）：单 run 互斥域
//! 租约的基础 TTL（F-5：run 执行期按 ttl/3 心跳续租，run 时长不受本值硬上限）。
//! P4 起 assignment 行已停写（sticky 面退役）；`[ha].assignment_ttl_secs` 配置项
//! 已随 P5 M3 整体移除（存量 toml 中该键被 serde 忽略）。
//!
//! 【事件流交错已知限制声明（硬要求④，F-5 深审口径修正）】分区假死复活场景：
//! 节点 A 分区期间被 B 接管（run guard 过期抢占 + run_interrupted 补写），A
//! 复活后其存量 run 若仍在写事件——**执行路径不存在 generation/fencing 校验**
//! （唯一 fencing 在 durable store 写面：finish/heartbeat/checkpoint 按 epoch
//! 拒旧主；transcript append 与 bus publish 均无 epoch 检查），A/B 的事件在
//! transcript 交错（序号各自单调，不丢不重，但阅读时序非全局单调）。交错窗口
//! 实际宽度 = 僵尸 run 剩余时长（可达分钟级），不是「存量写窗口」；收敛通道：
//! A 的 durable 心跳转 stale epoch → lost 旗标 → lost watcher 本地 interrupt
//! 收流（F-3），run 时长即交错上限。这是「共享 DB 心跳容忍过期视图 + lease 最终
//! 仲裁」的组合代价，V1 接受并声明；二期可经事件 meta 节点标识区分来源。
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use util::AppError;
use util::AppResult;
use uuid::Uuid;

use crate::ServerHandle;

/// 集群装配主入口（serve 的 cluster 分支实现；签名与 serve 对齐——共用 ServerHandle 契约）。
pub async fn serve_cluster(
    cfg: config::AppConfig,
    shutdown: CancellationToken,
) -> AppResult<ServerHandle> {
    // 0) config 校验（spec 装配顺序第 0 步，与 serve_solo 同源；§5.5 profile × 段
    //    交叉校验——cluster 必须 mysql/postgres + s3 + redis。缺此步 cluster 节点可用
    //    sqlite backend 静默启动，运行期才在共享协调面上暴露不一致，故必须在入口拒绝）
    cfg.validate()?;
    // 1) 节点身份：数据目录隔离号（ADK_NODE_ID）+ 节点 UUID（ADK_NODE_UUID 或
    //    数据目录持久文件）。P5 起 ADK_NODE_ID 无共识语义——仅作多节点同机部署的
    //    数据目录隔离（缺省拒启防多节点共用 node-0 目录互踩 node-uuid 身份）。
    let node_id: u64 = std::env::var("ADK_NODE_ID")
        .map_err(|_| {
            AppError::Invalid("cluster profile 必须设置 ADK_NODE_ID（节点数据目录隔离号）".into())
        })?
        .parse()
        .map_err(|_| AppError::Invalid("ADK_NODE_ID 必须是数字节点号".into()))?;
    let self_node_uuid = resolve_node_uuid()?;
    let self_addr = advertise_addr(&cfg)?;

    // 1) 数据库（业务事实源；fail-closed 边界）+ 迁移（幂等建全表——与 solo 分支
    //    同源；集群首节点装配即完成 schema 就绪）。Database 无 ping 方法——
    //    connect 成功即完成建池与可达性验证。集群共享 DB 以 PG 先行（D9）。
    let db_cfg = cfg
        .database
        .clone()
        .ok_or_else(|| AppError::Invalid("cluster 必须配置 [database]".into()))?;
    let db = Arc::new(db_core::Database::connect(&db_cfg).await?);
    db_migration::migrate(db.as_ref()).await?;
    // 池健康哨兵（评审 I1 补齐：与 serve_solo 对齐——漏接则 cluster 形态池饥饿
    // 回到无池标识的盲排障状态）
    db.spawn_pool_sentinels();

    // 2) kv-redis + 能力探测（fail-open 降级矩阵）。P4 起 307 降级判定面已退役，
    //    KvHealthProbe 由此不再装配（唯一消费者 ClusterRouter.probe 已删）。
    let kv_cfg = cfg
        .kv
        .clone()
        .ok_or_else(|| AppError::Invalid("cluster 必须配置 [kv]".into()))?;
    let kv = Arc::new(kv_core::redis::KvRedis::connect(&kv_cfg.addrs).await?);
    tracing::info!(descriptor = ?kv.descriptor(), "kv 后端能力探测完成");

    // 3) 成员注册（P5）：节点自注册心跳（共享 DB nodes 表）取代 gossip 发现与
    //    raft 权威层——本节点行 upsert（state=active、addr/心跳刷新）+ 失联行清理
    //    同循环承担；互达寻址 = 共享 DB 直连地址，无 gossip 端口、无 raft 目录。

    // 4) 执行面会话门依赖（对象存储先行构造：storage 由 build_domain_services 共用）
    //    P4 起 sticky 路由面（SessionRouter/session_assignments 写入/三后台回路）已
    //    退役——会话互斥唯一出口留待 M3 收敛（当前 lease_bridge 仍供 NodeScoped-
    //    SessionLease 执行面 guard 使用，router/307 判定面已删）。
    let storage_cfg = cfg
        .storage
        .clone()
        .ok_or_else(|| AppError::Invalid("cluster 必须配置 [storage]".into()))?;
    let storage = transcript::storage::ObjectStorage::new(&storage_cfg)?;
    let lease_store = build_lease_store(&db_cfg.dsn).await?;
    // P4：写短锁底层 store 直取（owner 域装饰器 NodeScopedSessionLease 与 sticky
    // 路由面已随 legacy 执行面/SessionRouter 退役——集群租约行上不再有任何
    // `session:{id}` 写入方）。
    let lease_store_for_write_lock: Option<Arc<dyn adk_core::LeaseStore>> = Some(lease_store);
    // cluster_router（路由判定中间件服务）延后到 ds 装配后构造——M5 鉴权前置需
    // ds.auth（与 handler Auth 提取器同源校验），见第 7 步后注释

    // 5) 关停信号与后台任务（CancellationToken → watch 桥接：NodeSync 以 watch 为形参）
    let (stop_tx, shutdown_rx) = watch::channel(false);
    {
        let shutdown_bridge = shutdown.clone();
        tokio::spawn(async move {
            shutdown_bridge.cancelled().await;
            stop_tx.send(true).ok();
        });
    }
    let stop_nodesync = shutdown_rx.clone();
    tokio::spawn(
        // 自注册心跳间隔（HA H1-b）：[ha].node_sync_interval_secs 注入（缺省 5s）
        crate::cluster::NodeSync::new(Arc::clone(&db), self_node_uuid, self_addr.clone())
            .with_interval(Duration::from_secs(cfg.ha.node_sync_interval_secs))
            .spawn_loop(stop_nodesync),
    );

    // 6) Leader 周期任务：无注册项（audit TTL 归档已随软删机制退役——2026-12-20
    //    owner 裁定删除一律硬删，「已归档待清理会话」集合不复存在；二期 scheduler
    //    驱动循环（adk-core::ScheduleStore，D9）届时挂同一 Leader 位。P5 起 raft
    //    Leader 位已随 consensus 退役——多副本安全的周期推进走 ScheduleStore CAS /
    //    DurableRunStore 队列原子认领，不依赖任何 leader）

    // 7) 域服务装配段（两分支共用——与 serve_solo 同源不增删）：run 租约 owner 口径
    //    统一为节点 UUID（硬要求②；桥接实例见第 4 步——P4 起 owner 域装饰器与
    //    SessionRouter 已退役）；kv 段差异：cache/pubsub 经 KvRedis
    //    派生（cache 值域适配 Vec<u8> → String，见文件尾部 shim）
    let ds = crate::build_domain_services(
        &cfg,
        Arc::clone(&db),
        Arc::new(RedisCacheStringAdapter { inner: kv.cache() }),
        // 返工对照（WSL 集成测试发现 #7 Redis 停机窗 run 域不可用）：bus pubsub
        // 经 PubSubWithFallback 双面化——订阅永不失败（POST /run 前置
        // subscribe_session 不再被 Redis 抖动打死成 6001），发布远端优先、失败
        // 降级进程内枢纽（跨节点直播降级 transcript 回放兜底，恢复自动回归）。
        // Cache 面 fail-open（CacheWithFallback）的 PubSub 同族语义。
        Arc::new(kv_core::redis::PubSubWithFallback::new(
            Arc::new(kv.pubsub()),
            Arc::new(kv_core::memory::MemoryPubSub::new(256)),
        )),
        storage.clone(),
        lease_store_for_write_lock,
        shutdown.clone(),
        // P2-B1/B2：集群节点身份（本节点 UUID）——workspace_glue 宿主登记写面
        // （projects.workspace host_node）与 native executor 亲和判定/工作区租约
        // owner（worker_id 嵌节点身份，设计 §2.1①）共用。
        Some(self_node_uuid.to_string()),
    )
    .await?;
    // 集群执行面会话门（延后构造：鉴权前置需要 ds.auth——拦截面在放行前先验
    // Bearer（401）+ 会话存在性（404），随后写审计作用域直接放行本机处理；
    // P4 起无 307/assign/decide 判定分支）
    let session_gate = Arc::new(http_api::routing::ClusterSessionGate {
        auth: Arc::clone(&ds.auth),
        db: db.as_ref().clone(),
    });
    // 子代理装配段（Task 5；与 serve_solo 同构调用 assemble_subagent_for_serve
    // 防漂移）——先于 goal 装配（runs 共享连接 + hook/sink 经 wiring 注入）与
    // http state 构造（Inner.subagents 挂点 + capabilities 能力位直填）；run store
    // 经 cluster 分支走共享库 URL（PG）
    let subagent_assembly =
        crate::assemble_subagent_for_serve(&cfg, &db, &ds, shutdown.clone()).await?;
    // goal 无人值守装配段（Task 9；与 serve_solo 同构调用 assemble_goal_for_serve
    // 防漂移）——run store 经 cluster 分支走共享库 URL（PG，goal/postgres 已由
    // feature 链开启）
    let goal_assembly = crate::assemble_goal_for_serve(
        &cfg,
        &db,
        &ds,
        subagent_assembly.as_ref(),
        shutdown.clone(),
    )
    .await?;
    // 原生审批服务兜底组装（审批链原生化对齐；与 serve_solo 同构）：goal 未启用
    // 时 REST 决策主路径仍需收件箱/原生 decide。goal 装配段已注入带 run store 版
    // 时本调用被幂等忽略（首个注入胜出）。
    if let Err(e) = ds.approval_gate.init_approval_service(None) {
        tracing::warn!(error = %e, "原生审批服务兜底组装失败（REST 决策回落窄面路径）");
    }
    // scheduler 驱动接线（流程测试 #6；与 serve_solo 同构——fire 生产者与 goal
    // worker 同源 runs/队列，enabled 才挂）
    crate::spawn_scheduler_driver(
        &cfg,
        ds.schedules.clone(),
        goal_assembly.as_ref().map(|a| a.runs.clone()),
        shutdown.clone(),
    );
    // 8) http 装配：build_router_with_cluster（公共域 state + 路由判定中间件置于
    //    audit_mw 内层，硬要求⑤）。P5 起 raft 内部端点（/internal/raft/*）与集群
    //    管理端点（/internal/cluster/*）均已退役——路由表只剩公共域 + 会话门。
    let state = crate::assemble_http_state(
        &cfg,
        Arc::clone(&db),
        Arc::new(RedisCacheStringAdapter { inner: kv.cache() }),
        &ds,
        goal_assembly.as_ref().map(|a| a.runtime.clone()),
        subagent_assembly.as_ref().map(|a| a.runtime()),
    );

    // M4 三后台回路（assignment 心跳/周期 takeover/负载上报）已随 P4 sticky 面
    // 整体退役：assignment 行停写、无心跳续租需求；负载 gossip 上报（report_load）
    // 已随 Discovery 退役（P5）。
    let app = http_api::build_router_with_cluster(state.clone(), session_gate);

    let listener = tokio::net::TcpListener::bind(&cfg.server.listen)
        .await
        .map_err(|e| AppError::Internal(format!("http 监听失败 {}：{e}", cfg.server.listen)))?;
    let addr: SocketAddr = listener
        .local_addr()
        .map_err(|e| AppError::Internal(format!("获取监听地址失败：{e}")))?;
    tracing::info!(%addr, node_id, %self_node_uuid, %self_addr, "集群节点就绪（cluster profile；自注册心跳见 nodes 表）");

    // §5.2 优雅关停：graceful 挂 shutdown.cancelled()（同 solo 定稿：取消前置于排空
    // 窗口 + 排空超时兜底），任务句柄入 tasks() 注册表（join(addr) 语义不变）。
    // P5 起无 raft/gossip 尾步（consensus/Discovery 已退役）——排空完成后只剩
    // goal/subagent 任务收割；自注册心跳随 NodeSync 的 watch 停止信号自退（心跳
    // 行留下最后 active 态，由任意存活节点的失联清理置 gone——升级/重启场景
    // last_heartbeat_at 停更即失联，无需显式退网）。
    let run_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        // 排空超时兜底（流程测试实测修正，与 solo lib.rs 同构）：timeout 窗口只在
        // 关停信号后约束排空阶段——原实现无条件包住 serve_task，节点启动 30s 后
        // 被强制排空。select 先等 cancel（常驻期无限运行），命中后才限窗排空
        let run_shutdown_select = run_shutdown.clone();
        // serve 进独立任务（JoinHandle: Unpin——同 solo lib.rs 修正，IntoFuture 面
        // 不满足 select/timeout 的 Future 约束）
        let mut serve_handle = tokio::spawn(async move {
            axum::serve(listener, app.into_make_service())
                .with_graceful_shutdown(async move {
                    run_shutdown.cancelled().await;
                })
                .await
        });
        let join_err = |e: tokio::task::JoinError| std::io::Error::other(e.to_string());
        let result = tokio::select! {
            joined = &mut serve_handle => joined.map_err(join_err).and_then(|r| r),
            _ = run_shutdown_select.cancelled() => {
                match tokio::time::timeout(crate::DRAIN_TIMEOUT, &mut serve_handle).await {
                    Ok(joined) => joined.map_err(join_err).and_then(|r| r),
                    Err(_) => {
                        tracing::warn!(
                            timeout_secs = crate::DRAIN_TIMEOUT.as_secs(),
                            "优雅排空超时，存留连接强制终止"
                        );
                        Ok(())
                    }
                }
            }
        };
        if let Err(e) = result {
            tracing::error!(error = %e, "服务循环异常退出");
        }
        // 回归覆盖：cluster_setup_test::cluster_stack_reaches_ready
        //（ADK_TEST_CLUSTER=1）的 join 超时断言——关停悬挂即超时失败。
        // goal worker 收割（Task 9 关停协作）：与 serve_solo 同款限时 join（run_loop
        // 已随 shutdown 自退——放弃执行中 run 不 finish）
        if let Some(assembly) = goal_assembly {
            crate::join_goal_workers(assembly.workers).await;
        }
        // 孤儿 sweeper 收割（Task 5 关停协作）：与 serve_solo 同款限时 join
        //（select shutdown 随取消自退——清理是幂等周期任务，中断无副作用）
        if let Some(assembly) = subagent_assembly
            && tokio::time::timeout(std::time::Duration::from_secs(5), assembly.sweeper)
                .await
                .is_err()
        {
            tracing::warn!("subagent 孤儿 sweeper join 超时（进程退出兜底）");
        }
    });
    if let Ok(mut m) = crate::tasks().lock() {
        m.insert(addr, task);
    }

    Ok(ServerHandle { addr, shutdown })
}

fn advertise_addr(cfg: &config::AppConfig) -> AppResult<String> {
    if let Ok(addr) = std::env::var("ADK_ADVERTISE_ADDR") {
        return Ok(addr);
    }
    // 兜底：监听地址去掉 0.0.0.0 通配（部署文档要求生产显式配置 ADK_ADVERTISE_ADDR）
    let listen = cfg.server.listen.clone();
    let host = listen
        .rsplit_once(':')
        .map(|(h, _)| h.to_string())
        .unwrap_or_else(|| listen.clone());
    let port = listen
        .rsplit_once(':')
        .map(|(_, p)| p.to_string())
        .unwrap_or_else(|| "8080".into());
    Ok(format!("http://{host}:{port}"))
}

/// 节点 UUID 解析（头部身份映射）：ADK_NODE_UUID 环境变量优先；缺省时读数据目录
/// node-uuid 文件，不存在则生成 UUIDv7 写入并复用（首启生成、重启稳定，运维零负担）。
/// 裁决依据（2026-12-06 主控拍板）：此方案避免动已合并迁移的列类型（nodes/
/// session_assignments.node_id 恒为 Uuid）；持久文件节点身份与自注册 addr 解耦——
/// 重启换 addr 不换身份（P5 起 UUID 即集群唯一节点身份，无独立共识号）。
fn resolve_node_uuid() -> AppResult<Uuid> {
    if let Ok(v) = std::env::var("ADK_NODE_UUID") {
        return Uuid::parse_str(&v)
            .map_err(|e| AppError::Invalid(format!("ADK_NODE_UUID 非法 UUID：{e}")));
    }
    let path = data_dir().join("node-uuid");
    if let Ok(existing) = std::fs::read_to_string(&path)
        && let Ok(u) = Uuid::parse_str(existing.trim())
    {
        return Ok(u);
    }
    let u = Uuid::now_v7();
    std::fs::create_dir_all(data_dir())
        .map_err(|e| AppError::Internal(format!("数据目录创建失败：{e}")))?;
    std::fs::write(&path, u.to_string())
        .map_err(|e| AppError::Internal(format!("node-uuid 写入失败：{e}")))?;
    Ok(u)
}

fn data_dir() -> PathBuf {
    std::env::var("ADK_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./data"))
        .join(format!("node-{}", node_id_or_zero()))
}

/// 框架租约 store 装配（dsn 后端分派，Task 11 两分支共用）：
/// - `postgres://…` → 框架 PostgresLeaseStore：集群租约必须落共享协调库（跨节点
///   互斥/接管仲裁的前提是租约行在共享面——本地文件会破互斥），adk-session
///   postgres feature 由 server-core cluster feature 透传开启；
/// - `mysql://…` → 显式 Invalid 拒绝（框架 adk-session 租约面仅 postgres/sqlite
///   两实现，无 mysql——评审 I-1：静默落 SqliteLeaseStore 会以误导性"lease store
///   连接失败"启动崩溃；validate 的 cluster 矩阵描述的是业务库合法域，lease 面
///   的实现边界在装配点报精确错误并引导改 postgres）；
/// - 其余（sqlite://…）→ 框架 SqliteLeaseStore：主库同文件独立 sqlx 池（测试/
///   本地形态）。
///
/// 两后端 migrate() 幂等自建 `adk_leases` 表（框架注册表 `_adk_lease_migrations`）；
/// 租约是瞬态数据（重启即过期），无存量迁移诉求。
async fn build_lease_store(dsn: &str) -> AppResult<Arc<dyn adk_core::LeaseStore>> {
    const CONNECT: &str = "lease store 连接失败";
    const MIGRATE: &str = "lease store 迁移失败";
    if dsn.starts_with("mysql") {
        return Err(AppError::Invalid(
            "框架租约层（lease）不支持 mysql 后端（仅支持 postgres/sqlite）：\
             cluster 的会话互斥依赖共享租约面，请将 [database] backend 与 dsn 改为 postgres"
                .into(),
        ));
    }
    if dsn.starts_with("postgres") {
        let store = adk_session::PostgresLeaseStore::new(dsn)
            .await
            .map_err(|e| AppError::Internal(format!("{CONNECT}：{}", e.message)))?;
        store
            .migrate()
            .await
            .map_err(|e| AppError::Internal(format!("{MIGRATE}：{}", e.message)))?;
        Ok(Arc::new(store))
    } else {
        let store = adk_session::SqliteLeaseStore::new(dsn)
            .await
            .map_err(|e| AppError::Internal(format!("{CONNECT}：{}", e.message)))?;
        store
            .migrate()
            .await
            .map_err(|e| AppError::Internal(format!("{MIGRATE}：{}", e.message)))?;
        Ok(Arc::new(store))
    }
}

fn node_id_or_zero() -> u64 {
    std::env::var("ADK_NODE_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

// kv 存活探测已随 P4 307 降级面退役（原 KvHealthProbe 装配点删除；探测键
// `__healthcheck__` 语义备忘：一次 set_with_ttl + get 往返即视为存活）。

// ---------------------------------------------------------------------------
// 集群 run 租约装饰器与 kv 值域适配（装配层 shim；契约差异见各自注释）
// ---------------------------------------------------------------------------

/// RedisCache（kv-redis 定稿值域 Cache<String, Vec<u8>>）→ http-api Inner.cache
/// 值域 Cache<String, String> 的装配层适配 shim（契约差异登记：brief 假设 KvRedis
/// 派生 cache 可直接填 Inner.cache——实际两处值域泛型不同，此处薄转发对齐）。
struct RedisCacheStringAdapter {
    inner: kv_core::redis::RedisCache,
}

#[async_trait::async_trait]
impl kv_core::Cache<String, String> for RedisCacheStringAdapter {
    async fn get(&self, key: &String) -> AppResult<Option<String>> {
        Ok(self
            .inner
            .get(key)
            .await?
            // from_utf8_lossy 在本适配面往返无损：值只经本 shim 的 set_with_ttl 写入
            //（String → into_bytes，UTF-8 恒真），读回 bytes 必为合法 UTF-8，lossy 零
            // 替换；替换分支仅是防御 Redis 侧外部写入/数据损坏的兜底（坏字节以
            // U+FFFD 呈现而非 panic），不影响域内值语义。
            .map(|v| String::from_utf8_lossy(&v).into_owned()))
    }

    async fn set_with_ttl(&self, key: String, value: String, ttl: Duration) -> AppResult<()> {
        self.inner.set_with_ttl(key, value.into_bytes(), ttl).await
    }
}

// ---------------------------------------------------------------------------
// 测试（feature cluster 门控）：B1 组建清单解析面已随 ADK_BOOTSTRAP_MEMBERS 退役
// （P5 自注册取代组建——清单解析/快败测试随之删除；lease 装配拒绝面的覆盖在
// build_lease_store 的 mysql 拒绝分支，运行面由 cluster_setup_test 集成用例承担）。
// ---------------------------------------------------------------------------
