//! cluster profile 装配（设计 §5.1 启动顺序的集群分支 + §5.2 优雅关停逆序）。
//! 启动顺序：config 校验(§5.5 交叉校验) → 节点身份解析 → db(迁移) → kv-redis(探测) →
//! Discovery → RaftNode → SessionRouter/ClusterRouter → NodeSync 循环 →
//! http 监听(raft_routes + 内部集群端点 + 路由中间件) → ready。
//! 首启组建（B1）：ADK_BOOTSTRAP_MEMBERS 设了即挂组建回路——在 http 监听就绪后
//! 后台重试 RaftNode::bootstrap 至集群选出 Leader（Raft 传输 RPC 与业务端口合并，
//! 组建必须晚于监听接受连接）；admin-cli `cluster init` 走 /internal/cluster/
//! bootstrap 端点为手动等价入口。两入口幂等，可复跑。
//! 关停逆序：http 停新连接 → 释放租约 → Raft shutdown → gossip leave → kv 探针停。
//! 其中 Raft shutdown/gossip leave 在 http 排空完成（graceful 结束或 DRAIN_TIMEOUT
//! 强退）之后执行——排空窗口内 leader 仍在服务 raft RPC，选举扰动不与排空交叠。
//! 节点身份（头部身份映射）：Raft 号 = ADK_NODE_ID（u64，运维分配）；
//! 节点 UUID = ADK_NODE_UUID 优先，缺省时首启生成 UUIDv7 持久于数据目录 node-uuid
//! 文件并复用（协调库行/租约 owner 的键）。
//!
//! 【部署约束文档化（ledger Task 11 硬要求③——NTP）】
//! lease 互斥（框架 `adk_core::LeaseStore`，经 `build_lease_store` 装配）与 assignment 行新鲜度的判定基准是
//! `expires_at vs 查询方 Utc::now()` 的跨节点时钟比较：节点间时钟偏差必须远小于
//! 租约 TTL（assignment 行 TTL 30s）——偏差逼近 TTL 时，持约节点的"未过期"与新
//! 节点的"已过期"判定不一致，互斥窗口失真（过早接管 = 双主风险窗口）。
//! **部署要求：全部集群节点运行 NTP/ chrony 同步，偏差控制在数秒以内**（V1 无
//! 混合逻辑时钟，时钟同步是互斥正确性的部署前提）。
//!
//! 【TTL 两级语义声明（硬要求①）】同一会话键 `session:{session_id}` 上有两级租约：
//! - assignment 行 TTL（SessionRouter.ttl，`[ha].assignment_ttl_secs`，缺省 30s）：
//!   sticky 路由新鲜度/心跳窗口，接管检测窗口 = TTL + 检测周期；
//! - run guard TTL（AgentDeps.lease_ttl，`[ha].session_lease_ttl_secs`，缺省 600s）：
//!   单 run 互斥域租约的基础 TTL（F-5：run 执行期按 ttl/3 心跳续租，run 时长
//!   不受本值硬上限），run 进行中未释放时 takeover 门①（lease acquire 仲裁）拒绝
//!   未过期 guard——**run 进行中宕机的接管延迟上限实为该 TTL**（宕机即停止续租；
//!   assignment TTL 只覆盖空闲会话场景）。两级 TTL 同 key 不同 owner 域（见下），
//!   互不覆盖语义、由 takeover 门①统一仲裁。HA H1-b：两值均可经 [ha] 段调快
//!   （fencing epoch 兜底；调快的代价见 config [ha] 段文档）。
//!
//! 【事件流交错已知限制声明（硬要求④，F-5 深审口径修正）】分区假死复活场景：
//! 节点 A 分区期间被 B 接管（run guard 过期抢占 + run_interrupted 补写），A
//! 复活后其存量 run 若仍在写事件——**执行路径不存在 generation/fencing 校验**
//! （唯一 fencing 在 durable store 写面：finish/heartbeat/checkpoint 按 epoch
//! 拒旧主；transcript append 与 bus publish 均无 epoch 检查），A/B 的事件在
//! transcript 交错（序号各自单调，不丢不重，但阅读时序非全局单调）。交错窗口
//! 实际宽度 = 僵尸 run 剩余时长（可达分钟级），不是「存量写窗口」；收敛通道：
//! A 的 durable 心跳转 stale epoch → lost 旗标 → lost watcher 本地 interrupt
//! 收流（F-3），run 时长即交错上限。这是 gossip 容忍过期视图 + lease 最终仲裁
//! 的组合代价，V1 接受并声明；二期可经事件 meta 节点标识区分来源。
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use util::AppError;
use util::AppResult;
use util_crypto::KeyProvider;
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
    // 1) 节点身份：Raft 号（ADK_NODE_ID）+ 节点 UUID（ADK_NODE_UUID 或数据目录持久文件）
    let node_id: u64 = std::env::var("ADK_NODE_ID")
        .map_err(|_| {
            AppError::Invalid("cluster profile 必须设置 ADK_NODE_ID（集群节点号）".into())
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

    // 2) kv-redis + 能力探测 + 健康探针（fail-open 降级矩阵）
    let kv_cfg = cfg
        .kv
        .clone()
        .ok_or_else(|| AppError::Invalid("cluster 必须配置 [kv]".into()))?;
    let kv = Arc::new(kv_redis::KvRedis::connect(&kv_cfg.addrs).await?);
    tracing::info!(descriptor = ?kv.descriptor(), "kv 后端能力探测完成");
    // 存活探测走 Cache trait 语义（kv_core 定稿无 ping，不新增 trait 方法）：
    // 一次 set_with_ttl("__healthcheck__")+get 往返即视为存活（probe_kv 见文末辅助函数区）。
    let cache_for_probe: Arc<dyn kv_core::Cache<String, Vec<u8>>> = Arc::new(kv.cache());
    let probe = kv_redis::KvHealthProbe::spawn(
        Arc::new(move || {
            let cache = Arc::clone(&cache_for_probe);
            Box::pin(async move { probe_kv(cache.as_ref()).await })
                as futures::future::BoxFuture<'static, bool>
        }),
        Duration::from_secs(5),
    );

    // 3) 发现层（gossip；seeds 来自 [cluster] 段；节点 UUID 随 gossip 上报）
    let cluster_cfg = cfg.cluster.clone().unwrap_or_default();
    let discovery = Arc::new(
        cluster::Discovery::new(&cluster_cfg, &self_addr, &self_node_uuid.to_string()).await?,
    );

    // 4) 权威层（Raft；节点本地独立 SQLite 文件）
    let data_dir = data_dir();
    std::fs::create_dir_all(&data_dir)
        .map_err(|e| AppError::Internal(format!("数据目录创建失败：{e}")))?;
    // 内部端点鉴权令牌（HA H3）：主密钥派生（各节点同密钥同值，主密钥不上线）——
    // raft 出站 RPC 附头 + raft_routes/internal_cluster_routes 服务端校验同源
    let internal_token =
        util_crypto::internal_endpoint_token(&util_crypto::EnvKeyProvider.master_key()?);
    let raft = Arc::new(
        consensus::RaftNode::open(
            node_id,
            &data_dir.join("raft.db"),
            Some(internal_token.clone()),
        )
        .await?,
    );
    // B1 首启组建清单（装配期快败解析；真正组建在 http 监听就绪后执行——Raft
    // 传输 RPC 与业务端口合并，对端选主投票需本端监听已接受连接，见 serve_task）
    let bootstrap_members = match std::env::var("ADK_BOOTSTRAP_MEMBERS") {
        Ok(raw) if !raw.trim().is_empty() => Some(parse_bootstrap_members(&raw, node_id)?),
        _ => None,
    };

    // 5) 会话路由 + 集群路由判定（对象存储先行构造：TranscriptStore 事件 blob 共用）
    //    会话互斥唯一出口：同一框架 store + 单桥接实例（lease_bridge）由
    //    SessionRouter（assign/takeover 仲裁）与 run 侧装饰器（NodeScopedSessionLease）
    //    共用——同 key 同互斥出口，防重入门闩覆盖两面（评审 I-2）
    let storage_cfg = cfg
        .storage
        .clone()
        .ok_or_else(|| AppError::Invalid("cluster 必须配置 [storage]".into()))?;
    let storage = storage::ObjectStorage::new(&storage_cfg)?;
    let transcript = Arc::new(transcript::TranscriptStore::new(
        db.as_ref().clone(),
        storage.clone(),
    ));
    let lease_store = build_lease_store(&db_cfg.dsn).await?;
    // 桥接单实例（评审 M-1 装配约束 + I-2 修复面）：SessionRouter（路由面）与
    // NodeScopedSessionLease（执行面）共用同一 StoreSessionLease——防重入门闩对
    // 两面同时生效，同 owner（节点 UUID）混合调用不再绕过守卫
    let lease_bridge = agent::StoreSessionLease::new(lease_store);
    let session_router = Arc::new(
        cluster::SessionRouter::new(
            Arc::clone(&db),
            Arc::clone(&discovery) as Arc<dyn cluster::MembershipView>,
            lease_bridge.clone(),
            transcript,
            self_addr.clone(),
            self_node_uuid,
        )
        // assignment/租约 TTL（HA H1-b）：[ha].assignment_ttl_secs 注入（缺省 30s）
        .with_ttl(Duration::from_secs(cfg.ha.assignment_ttl_secs)),
    );
    // cluster_router（路由判定中间件服务）延后到 ds 装配后构造——M5 鉴权前置需
    // ds.auth（与 handler Auth 提取器同源校验），见第 8 步后注释

    // 6) 关停信号与后台任务（CancellationToken → watch 桥接：NodeSync 以 watch 为形参）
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
        // nodes 表心跳同步间隔（HA H1-b）：[ha].node_sync_interval_secs 注入（缺省 5s）
        cluster::NodeSync::new(Arc::clone(&discovery), Arc::clone(&db))
            .with_interval(Duration::from_secs(cfg.ha.node_sync_interval_secs))
            .spawn_loop(stop_nodesync),
    );

    // 7) Leader 周期任务：无注册项（audit TTL 归档已随软删机制退役——2026-12-20
    //    owner 裁定删除一律硬删，「已归档待清理会话」集合不复存在；二期 scheduler
    //    驱动循环（adk-core::ScheduleStore，D9）届时挂同一 Leader 位）

    // 8) 域服务装配段（两分支共用——与 serve_solo 同源不增删）：run 租约 owner 口径
    //    统一为节点 UUID（硬要求②，NodeScopedSessionLease 装饰器；桥接实例与
    //    SessionRouter 共用，见第 5 步）；kv 段差异：cache/pubsub 经 KvRedis
    //    派生（cache 值域适配 Vec<u8> → String，见文件尾部 shim）
    let leases: Arc<dyn agent::SessionLease> = Arc::new(NodeScopedSessionLease {
        store: lease_bridge,
        node_uuid: self_node_uuid,
    });
    let mut ds = crate::build_domain_services(
        &cfg,
        Arc::clone(&db),
        Arc::new(RedisCacheStringAdapter { inner: kv.cache() }),
        // 返工对照（WSL 集成测试发现 #7 Redis 停机窗 run 域不可用）：bus pubsub
        // 经 PubSubWithFallback 双面化——订阅永不失败（POST /run 前置
        // subscribe_session 不再被 Redis 抖动打死成 6001），发布远端优先、失败
        // 降级进程内枢纽（跨节点直播降级 transcript 回放兜底，恢复自动回归）。
        // Cache 面 fail-open（CacheWithFallback）的 PubSub 同族语义。
        Arc::new(kv_redis::PubSubWithFallback::new(
            Arc::new(kv.pubsub()),
            Arc::new(kv_memory::MemoryPubSub::new(256)),
        )),
        storage.clone(),
        leases,
        shutdown.clone(),
    )
    .await?;
    // 集群路由判定服务（延后构造：M5 鉴权前置需要 ds.auth——执行面拦截面在
    // decide()（assign 落行 + 租约获取）前先验 Bearer（401）+ 会话存在性（404），
    // session_assignments（无 FK 无回收）与租约写面对匿名/不存在会话流量关闭）
    let cluster_router = Arc::new(http_api::routing::ClusterRouter {
        native_gate: ds
            .native
            .as_ref()
            .map(|n| Arc::clone(&n.gate) as Arc<dyn agent::native_kernel::NativeRoutePredicate>),
        router: Arc::clone(&session_router),
        self_node: self_addr.clone(),
        self_node_uuid,
        probe: Arc::clone(&probe),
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
    // 9) http 装配：build_router_with_cluster（公共域 state + 路由判定中间件置于
    //    audit_mw 内层，硬要求⑤）+ raft 内部端点 + 集群管理端点
    let state = crate::assemble_http_state(
        &cfg,
        Arc::clone(&db),
        Arc::new(RedisCacheStringAdapter { inner: kv.cache() }),
        &ds,
        goal_assembly.as_ref().map(|a| a.runtime.clone()),
        subagent_assembly.as_ref().map(|a| a.runtime()),
    );

    // attended 恢复 worker spawn（HA H2，cluster 面）：backlog 交接 + 空闲轮询
    // 双源 claim `attended` 队列——他节点宕机的残留 run 由本节点 checkpoint 续跑
    // （SSE 经 bus 全节点可达，客户端无感迁移）。takeover 对齐 sticky 路由
    //（session_router Some）；leases 与 run 侧同一互斥出口（DomainServices 携出）。
    if let Some((durable, backlog)) = ds.attended.take() {
        crate::attended_recovery::spawn(
            crate::attended_recovery::RecoveryDeps {
                agent: Arc::clone(&ds.agent),
                durable,
                leases: Arc::clone(&ds.leases),
                // guard 残留等待上限基数（B-1 持有等待：wait_cap = 本值 + 60s）
                guard_ttl: Duration::from_secs(cfg.ha.session_lease_ttl_secs),
                poll_interval: Duration::from_millis(cfg.ha.attended_poll_interval_ms),
                registry: Arc::clone(&state.runs),
                bus: ds.bus.clone(),
                db: Arc::clone(&db),
                // R3 EXHAUST sweep 补终态行写面（与在线 run 同一实例）
                transcript: state.transcript.clone(),
                session_router: Some(Arc::clone(&session_router)),
            },
            backlog,
            shutdown.clone(),
        );
    }

    // M4 接线：三后台回路（生命周期同 NodeSync——select shutdown 自退；tick 幂等，
    // 失败下轮重试）。间隔口径：assignment TTL 30s——心跳 10s（每 TTL 三次续租，
    // 容忍丢拍）；接管扫描 15s（检测窗口 = TTL + 扫描间隔，带 run 接管延迟上限
    // 仍为 600s run guard）；负载上报 10s（gossip KV 扩散，assign 负载选节点数据面）。
    {
        // ① 执行心跳：本节点活跃 run 的 assignment 行续租（sticky 只在行新鲜期
        //   成立——原生产零续租致 30s 后必过期重指派，M4 断面①）
        let hb_router = Arc::clone(&session_router);
        let hb_state = state.clone();
        let hb_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(10));
            loop {
                tokio::select! {
                    _ = hb_shutdown.cancelled() => return,
                    _ = ticker.tick() => {
                        for sid in hb_state.runs.active_sessions() {
                            if let Err(e) = hb_router.heartbeat(sid).await {
                                tracing::warn!(session = %sid, error = %e, "执行心跳续租失败（下轮重试）");
                            }
                        }
                    }
                }
            }
        });
    }
    {
        // ② 周期接管扫描：过期 assignment 行逐行 takeover（互斥双门行级仲裁；
        //   宕机节点带 run 的补写 run_interrupted 自此生产可达——M4 断面②）
        let to_router = Arc::clone(&session_router);
        let to_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(15));
            loop {
                tokio::select! {
                    _ = to_shutdown.cancelled() => return,
                    _ = ticker.tick() => match to_router.takeover_due(50).await {
                        Ok(taken) if !taken.is_empty() => {
                            tracing::info!(count = taken.len(), "周期接管完成（过期 assignment 行已易主）");
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "接管扫描失败（下轮重试）"),
                    },
                }
            }
        });
    }
    {
        // ③ 负载上报：本节点活跃 run 数写 gossip KV（report_load 原生产零调用致
        //   负载恒缺、assign 退化为 uuid 最小者优先——M4 断面③）
        let ld_discovery = Arc::clone(&discovery);
        let ld_state = state.clone();
        let ld_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(10));
            loop {
                tokio::select! {
                    _ = ld_shutdown.cancelled() => return,
                    _ = ticker.tick() => {
                        let sessions = ld_state.runs.active_sessions().len();
                        ld_discovery
                            .report_load("sessions", &sessions.to_string())
                            .await;
                    }
                }
            }
        });
    }
    let mut app = http_api::build_router_with_cluster(state.clone(), cluster_router);
    app = app
        .merge(consensus::raft_routes(
            raft.raft().clone(),
            Some(internal_token.clone()),
        ))
        .merge(internal_cluster_routes(
            Arc::clone(&raft),
            Arc::clone(&discovery),
            Some(internal_token),
        ));

    let listener = tokio::net::TcpListener::bind(&cfg.server.listen)
        .await
        .map_err(|e| AppError::Internal(format!("http 监听失败 {}：{e}", cfg.server.listen)))?;
    let addr: SocketAddr = listener
        .local_addr()
        .map_err(|e| AppError::Internal(format!("获取监听地址失败：{e}")))?;
    tracing::info!(%addr, node_id, "集群节点就绪（cluster profile）");

    // §5.2 优雅关停：graceful 挂 shutdown.cancelled()（同 solo 定稿：取消前置于排空
    // 窗口 + 排空超时兜底），任务句柄入 tasks() 注册表（join(addr) 语义不变）。
    // 集群逆序尾步（http 排空后）：Raft shutdown → gossip leave——实现在下方
    // serve_task 结束（graceful 排空完成或 DRAIN_TIMEOUT 强退）之后，与本文件头部
    // §5.2 声明一致：排空窗口内 leader 仍在服务 raft RPC，选举扰动窗口不与 http
    // 排空交叠；DRAIN_TIMEOUT 兜底保证 SSE 长连接悬挂时尾步仍可达（kv 探针循环
    // 随进程终止——KvHealthProbe 无 stop 手柄，进程级单 serve 语义下无害）。
    let run_shutdown = shutdown.clone();
    let raft_for_stop = Arc::clone(&raft);
    let discovery_for_stop = Arc::clone(&discovery);
    let task = tokio::spawn(async move {
        let state_for_cancel = state.clone();
        // B1 首启组建（ADK_BOOTSTRAP_MEMBERS 设了才挂）：Raft 传输 RPC 与业务端口
        // 合并——组建必须在 axum::serve 开始接受连接后进行，否则并行组建节点的选主
        // 投票无从送达（TCP 背积压不受理）。后台重试至组建成功或关停：三节点冷启动
        // 时「本端组建先于对端监听完成」是常态而非错误，重试使任意启动顺序都收敛；
        // 组建完成前 /internal/cluster/status 恒 leader=null（J1 判定锚：admin-cli
        // status 见 leader 即组建完成）。已初始化集群复跑幂等（NotAllowed 容错 +
        // ClusterMeta 非空不覆写），env 常驻无副作用。
        if let Some(members) = bootstrap_members {
            let raft_for_bootstrap = Arc::clone(&raft_for_stop);
            let bootstrap_shutdown = run_shutdown.clone();
            tokio::spawn(async move {
                let mut attempt: u64 = 0;
                loop {
                    if bootstrap_shutdown.is_cancelled() {
                        return;
                    }
                    attempt += 1;
                    match raft_for_bootstrap.bootstrap_records(members.clone()).await {
                        Ok(()) => {
                            tracing::info!(
                                attempts = attempt,
                                "集群组建完成（Raft 选主完成，ClusterMeta 成员表就绪）"
                            );
                            return;
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                attempt,
                                "集群组建未完成（等待对端就绪/多数派可达），2s 后重试"
                            );
                        }
                    }
                    tokio::select! {
                        _ = bootstrap_shutdown.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    }
                }
            });
        }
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
                    cancel_cluster_active_sessions(&state_for_cancel).await;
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
        // §5.2 集群专属逆序步（第 4/5 步，http 排空完成后才执行）：Raft shutdown →
        // gossip leave。回归覆盖：cluster_setup_test::cluster_stack_reaches_ready
        // （ADK_TEST_CLUSTER=1）的 join 超时断言——尾步悬挂即关停超时失败。
        if let Err(e) = raft_for_stop.shutdown().await {
            tracing::warn!(error = %e, "raft 关停失败（继续退网）");
        }
        discovery_for_stop.leave().await;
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

/// §5.2 第 1 步排空截止窗口（与 serve_solo 同款语义）：集群分支的活跃会话取消。
/// cancel_active_sessions 为 crate 内共享实现，此处转发保持单一实现（防漂移）。
async fn cancel_cluster_active_sessions(state: &http_api::AppState) {
    let runs = &state.runs;
    let _ = crate::cancel_active_sessions(runs, |sid: uuid::Uuid| {
        let agent = state.agent.clone();
        Box::pin(async move {
            if let Some(agent) = agent {
                let _ = agent
                    .cancel(uuid::Uuid::nil(), uuid::Uuid::nil(), sid)
                    .await;
            }
        })
    })
    .await;
}

/// 内部集群管理端点（admin-cli 消费；HA H3 起带令牌鉴权——`x-adk-internal-token`
/// 头恒时校验（util_crypto::tokens_equal），令牌=主密钥派生（各节点/运维面同密
/// 钥同值，主密钥本体不上线路）；None=未配置放行（单机开发形态）。部署层 ACL
///（/internal/ 仅集群网段可达）仍为外圈防线——鉴权与 ACL 双门叠加。
/// membership 请求体为成员表清单（KB 级），axum 默认 2MB body limit 足够，不放宽；
/// raft 快照路由的放宽见 consensus::raft_routes）。
pub fn internal_cluster_routes(
    raft: Arc<consensus::RaftNode>,
    discovery: Arc<cluster::Discovery>,
    token: Option<String>,
) -> axum::Router {
    use axum::extract::State;
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    #[derive(serde::Deserialize)]
    struct MembershipRequest {
        nodes: Vec<consensus::NodeRecord>,
    }

    /// bootstrap 请求体与 membership 同形（成员表清单；须含目标节点自身——
    /// initialize 要求发起节点可 campaign，服务端校验给出精确错误）。
    #[derive(serde::Deserialize)]
    struct BootstrapRequest {
        nodes: Vec<consensus::NodeRecord>,
    }

    async fn status(
        State((raft, discovery)): State<(Arc<consensus::RaftNode>, Arc<cluster::Discovery>)>,
    ) -> axum::Json<serde_json::Value> {
        axum::Json(serde_json::json!({
            "node_id": raft.node_id(),
            // advisory 口径（metrics 异步发布，open 后极小窗口恒 false）；组建判定
            // 以 leader/meta 为准——J1 判定锚是 is_leader=true 且 meta.members 非空
            "initialized": raft.is_initialized(),
            "leader": raft.leader(),
            "is_leader": raft.is_leader(),
            "meta": raft.read_meta().await.unwrap_or_default(),
            "members": discovery.members().await,
        }))
    }

    /// 集群首启组建（B1；admin-cli `cluster init` 消费）：幂等——已初始化集群复跑
    /// 安全（initialize NotAllowed 容错跳过 + ClusterMeta 非空不覆写），崩溃窗口
    /// （配置日志已提交、ClusterMeta 未写）复跑即自愈。组建失败（多数派未可达）
    /// 归 500，调用方复跑即重试。
    async fn bootstrap(
        State((raft, _)): State<(Arc<consensus::RaftNode>, Arc<cluster::Discovery>)>,
        axum::Json(req): axum::Json<BootstrapRequest>,
    ) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, String)> {
        raft.bootstrap_records(req.nodes)
            .await
            .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        Ok(axum::Json(serde_json::json!({
            "ok": true,
            "initialized": raft.is_initialized(),
            "leader": raft.leader(),
            "meta": raft.read_meta().await.unwrap_or_default(),
        })))
    }

    async fn membership(
        State((raft, _)): State<(Arc<consensus::RaftNode>, Arc<cluster::Discovery>)>,
        axum::Json(req): axum::Json<MembershipRequest>,
    ) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, String)> {
        raft.change_membership(req.nodes)
            .await
            .map(|_| axum::Json(serde_json::json!({ "ok": true })))
            .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    }

    axum::Router::new()
        .route("/internal/cluster/status", get(status))
        .route("/internal/cluster/bootstrap", post(bootstrap))
        .route("/internal/cluster/membership", post(membership))
        // 内部端点鉴权（HA H3）：令牌配置后要求 `x-adk-internal-token` 恒等；
        // 401 不带细节（防探测）
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let expected = token.clone();
                async move {
                    if consensus::verify_internal_token(
                        req.headers()
                            .get(consensus::INTERNAL_TOKEN_HEADER)
                            .and_then(|v| v.to_str().ok()),
                        &expected,
                    ) {
                        next.run(req).await
                    } else {
                        axum::http::StatusCode::UNAUTHORIZED.into_response()
                    }
                }
            },
        ))
        .with_state((raft, discovery))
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

/// ADK_BOOTSTRAP_MEMBERS 首启组建清单解析（B1）：逗号分隔的 `node_id=addr` 清单
/// （如 `1=http://10.0.0.1:8080,2=http://10.0.0.2:8080`）。格式错误在装配期快败
/// （启动即拒，不进重试回路）；清单必须含本节点号——initialize 要求发起节点可
/// campaign，缺本节点号在共识层报 NotInMembers，此处前置给出可读错误。
fn parse_bootstrap_members(raw: &str, node_id: u64) -> AppResult<Vec<consensus::NodeRecord>> {
    let mut records = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(AppError::Invalid(
                "ADK_BOOTSTRAP_MEMBERS 存在空片段（格式：node_id=addr 逗号分隔）".into(),
            ));
        }
        let (id, addr) = part.split_once('=').ok_or_else(|| {
            AppError::Invalid(format!(
                "ADK_BOOTSTRAP_MEMBERS 片段「{part}」非法（格式：node_id=addr）"
            ))
        })?;
        let member_id: u64 = id.trim().parse().map_err(|_| {
            AppError::Invalid(format!(
                "ADK_BOOTSTRAP_MEMBERS 节点号「{id}」非法（须为数字）"
            ))
        })?;
        let addr = addr.trim();
        if addr.is_empty() {
            return Err(AppError::Invalid(format!(
                "ADK_BOOTSTRAP_MEMBERS 节点 {member_id} 的 addr 为空（格式：node_id=addr）"
            )));
        }
        if !seen.insert(member_id) {
            return Err(AppError::Invalid(format!(
                "ADK_BOOTSTRAP_MEMBERS 重复节点号 {member_id}"
            )));
        }
        records.push(consensus::NodeRecord {
            node_id: member_id,
            addr: addr.to_string(),
        });
    }
    if !seen.contains(&node_id) {
        return Err(AppError::Invalid(format!(
            "ADK_BOOTSTRAP_MEMBERS 必须包含本节点号 {node_id}（initialize 要求发起节点可 campaign）"
        )));
    }
    Ok(records)
}

/// 节点 UUID 解析（头部身份映射）：ADK_NODE_UUID 环境变量优先；缺省时读数据目录
/// node-uuid 文件，不存在则生成 UUIDv7 写入并复用（首启生成、重启稳定，运维零负担）。
/// 裁决依据（2026-12-06 主控拍板）：此方案避免动已合并迁移的列类型（nodes/
/// session_assignments.node_id 恒为 Uuid）；持久文件节点身份与 gossip addr、Raft u64 号
/// 三标识各自解耦——重启换 addr 不换身份，Raft 重编号不影响协调库行。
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

/// kv 存活探测（Cache trait 语义——kv_core 定稿无 ping，不新增 trait 方法）：
/// 一次 set_with_ttl("__healthcheck__") + get 往返即视为存活；探测键 1s TTL 自动过期，不污染键空间。
async fn probe_kv(cache: &dyn kv_core::Cache<String, Vec<u8>>) -> bool {
    let key = "__healthcheck__".to_string();
    cache
        .set_with_ttl(key.clone(), b"1".to_vec(), Duration::from_secs(1))
        .await
        .is_ok()
        && matches!(cache.get(&key).await, Ok(Some(_)))
}

// ---------------------------------------------------------------------------
// 集群 run 租约装饰器与 kv 值域适配（装配层 shim；契约差异见各自注释）
// ---------------------------------------------------------------------------

/// 集群 run 租约装饰器（ledger Task 11 硬要求②——owner 口径统一）：
/// run 侧会话互斥租约的 owner 从发起用户 UUID 统一为**节点 UUID**——与
/// SessionRouter::assign/takeover 的 acquire owner 同域（头部身份映射：lease owner
/// 与 assignment 节点键统一写节点 UUID）。统一后的互斥语义：
/// - 跨节点互斥不变：异节点 acquire（owner 不同）互为冲突（None → 4002）；
/// - takeover 遗留 guard 释放通道（"30s 内新 run 4002"问题的消除面）：接管方在
///   takeover 尾部软释放 guard（见 cluster::SessionRouter::takeover——互斥仲裁
///   完成即让渡，行 CAS 与补写已落定），本节点新 run acquire 立即可抢占过期行，
///   不再被 takeover 遗留 guard（30s TTL）顶成 4002；
/// - 进程重启遗留 guard（run 崩溃未释放）仍由 600s TTL 过期自愈（不判 owner——
///   同 owner 重入不计数是 LeaseStore 互斥语义，本装饰器不改）。
///
/// 【D9 双租约划界（goal P2 Task 6 锚点）】本装饰器只服务 **attended run** 的
/// 会话租约域（经 `build_domain_services` 进 `AgentDeps.leases`，agent::service
/// 执行期 acquire、收尾显式 release）。goal 无人值守轮**不走 AgentService、不
/// acquire 会话租约**：其执行权由 `adk_runs` 行内 lease 管（claim 单赢家 +
/// epoch fencing，跨节点任意 goal worker 可认领任意会话的无人值守轮，与会话
/// assignment 无关）。因此：
/// - 会话租约（leases/session_assignments）只回答"attended 会话在哪个节点"，
///   goals 表不带任何租约列；
/// - 同会话 attended run（持会话租约）与无人值守轮**可并存**——不同租约域互不
///   阻塞；`concurrency_key` 串行只约束 run 层不并发双跑，不阻止跨域并存。
///
/// 回归锁：cluster_setup_test::goal_unattended_run_does_not_acquire_session_lease。
struct NodeScopedSessionLease {
    /// agent 桥接实例（内含防重入守卫——同 owner 未过期重入保守拒绝，语义与
    /// solo 路径一致）；owner 覆盖在装饰层完成，桥接层不感知集群身份
    store: agent::StoreSessionLease,
    node_uuid: Uuid,
}

#[async_trait::async_trait]
impl agent::SessionLease for NodeScopedSessionLease {
    async fn acquire(
        &self,
        session_id: Uuid,
        _owner: Uuid,
        ttl: Duration,
    ) -> AppResult<Option<agent::SessionLeaseGuard>> {
        // owner 参数（发起用户）被节点身份覆盖——集群互斥的持有者主体是节点
        self.store.acquire(session_id, self.node_uuid, ttl).await
    }

    async fn release(&self, guard: agent::SessionLeaseGuard) -> AppResult<()> {
        self.store.release(guard).await
    }

    async fn renew(&self, guard: &agent::SessionLeaseGuard, ttl: Duration) -> AppResult<bool> {
        // guard.owner 已是节点身份（acquire 覆写产物）——桥接层透传即可
        self.store.renew(guard, ttl).await
    }

    async fn is_held(&self, session_id: Uuid) -> bool {
        self.store.is_held(session_id).await
    }

    fn raw_lease_store(&self) -> Option<Arc<dyn adk_core::LeaseStore>> {
        self.store.raw_lease_store()
    }
}

/// RedisCache（kv-redis 定稿值域 Cache<String, Vec<u8>>）→ http-api Inner.cache
/// 值域 Cache<String, String> 的装配层适配 shim（契约差异登记：brief 假设 KvRedis
/// 派生 cache 可直接填 Inner.cache——实际两处值域泛型不同，此处薄转发对齐）。
struct RedisCacheStringAdapter {
    inner: kv_redis::RedisCache,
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
// 测试：owner 口径统一（硬要求②）与透传语义（SQLite 夹具；feature cluster 门控）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::NodeScopedSessionLease;
    use agent::SessionLease;
    use std::sync::Arc;
    use std::time::Duration;
    use uuid::Uuid;

    // B1：ADK_BOOTSTRAP_MEMBERS 清单解析（装配期快败面；纯同步零网络）

    #[test]
    fn parse_bootstrap_members_accepts_single_member() {
        let records = super::parse_bootstrap_members("1=http://127.0.0.1:8080", 1)
            .unwrap_or_else(|e| panic!("单成员清单必须可解析：{e}"));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].node_id, 1);
        assert_eq!(records[0].addr, "http://127.0.0.1:8080");
    }

    #[test]
    fn parse_bootstrap_members_trims_and_keeps_order() {
        let records = super::parse_bootstrap_members(
            " 1=http://a:8080 , 2=http://b:8080 ,3=http://c:8080 ",
            2,
        )
        .unwrap_or_else(|e| panic!("多成员清单必须可解析：{e}"));
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].node_id, 1);
        assert_eq!(records[1].node_id, 2);
        assert_eq!(records[1].addr, "http://b:8080");
        assert_eq!(records[2].node_id, 3);
    }

    #[test]
    fn parse_bootstrap_members_rejects_duplicate_node_id() {
        let err = super::parse_bootstrap_members("1=http://a:8080,1=http://b:8080", 1)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("重复节点号 1"),
            "重复节点号必须显式拒绝：{err}"
        );
    }

    #[test]
    fn parse_bootstrap_members_requires_self_membership() {
        let err = super::parse_bootstrap_members("1=http://a:8080,2=http://b:8080", 3)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("本节点号 3"),
            "缺本节点号必须给出可读错误（initialize 要求发起节点可 campaign）：{err}"
        );
    }

    #[test]
    fn parse_bootstrap_members_rejects_malformed_fragments() {
        for bad in [
            "1http://a:8080",   // 缺 =
            "x=http://a:8080",  // 节点号非数字
            "1=",               // addr 为空
            "1=http://a:8080,", // 尾随逗号（空片段）
        ] {
            let err = super::parse_bootstrap_members(bad, 1)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(!err.is_empty(), "非法片段「{bad}」必须在装配期拒绝");
        }
    }

    fn lease_bridge() -> agent::StoreSessionLease {
        agent::StoreSessionLease::new(Arc::new(adk_core::InMemoryLeaseStore::new()))
    }

    /// 评审 I-1 锁定：cluster+mysql 形态（validate 合法放行）在 lease 装配点必须
    /// 显式归 Invalid 且文案指明框架租约面仅支持 postgres/sqlite、引导改 postgres
    /// ——不得静默落 SqliteLeaseStore 报误导性"lease store 连接失败"。
    /// （mysql 前缀检查先于连接建立，本测试零网络依赖。）
    #[tokio::test]
    async fn build_lease_store_rejects_mysql_dsn_with_actionable_error() {
        let res = super::build_lease_store("mysql://root:pass@127.0.0.1:3306/adk").await;
        let err = match res {
            Err(e) => e,
            Ok(_) => panic!("mysql dsn 必须在 lease 装配点显式拒绝"),
        };
        match err {
            util::AppError::Invalid(msg) => {
                assert!(
                    msg.contains("mysql") && msg.contains("postgres"),
                    "错误文案必须指明 mysql 不支持并引导 postgres，实际：{msg}"
                );
            }
            other => panic!("mysql dsn 必须归 Invalid（参数错误），实际：{other:?}"),
        }
    }

    /// owner 口径统一：acquire 的发起用户参数被节点 UUID 覆盖——leases 表行 owner
    /// 必须是节点 UUID 字符串（与 SessionRouter::assign/takeover 同域）。
    #[tokio::test]
    async fn acquire_owners_lease_by_node_uuid() {
        let store = lease_bridge();
        let node_uuid = Uuid::now_v7();
        let lease = NodeScopedSessionLease {
            store: store.clone(),
            node_uuid,
        };
        let session = Uuid::now_v7();
        let user = Uuid::now_v7(); // 发起用户（被覆盖的 owner 实参）
        let guard = lease
            .acquire(session, user, Duration::from_secs(30))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("空闲会话 acquire 必须成功"));
        assert_eq!(
            guard.owner, node_uuid,
            "guard owner 必须是节点 UUID（硬要求② owner 口径统一——行写入值即 guard.owner）"
        );
    }

    /// 透传语义：异 owner（节点 UUID 不同）acquire 同会话互为冲突（None → 上层 4002）；
    /// release 软释放后另一节点立即可抢占（takeover 遗留 guard 释放通道的消费面）。
    #[tokio::test]
    async fn cross_node_acquire_conflicts_then_release_opens_takeover() {
        let store = lease_bridge();
        let node_a = Uuid::now_v7();
        let node_b = Uuid::now_v7();
        let a = NodeScopedSessionLease {
            store: store.clone(),
            node_uuid: node_a,
        };
        let b = NodeScopedSessionLease {
            store: store.clone(),
            node_uuid: node_b,
        };
        let session = Uuid::now_v7();
        let g1 = a
            .acquire(session, Uuid::now_v7(), Duration::from_secs(30))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("A 节点空闲会话 acquire 成功"));
        let g1_generation = g1.generation;
        let blocked = b
            .acquire(session, Uuid::now_v7(), Duration::from_secs(30))
            .await
            .ok()
            .flatten();
        assert!(
            blocked.is_none(),
            "B 节点 acquire 他人持有（未过期）guard 必须得 None（跨节点互斥保持）"
        );
        // 释放通道：A 释放（软释放 expires_at=now）→ B 立即可抢（generation 单调 +1）
        a.release(g1).await.ok();
        let g2 = b
            .acquire(session, Uuid::now_v7(), Duration::from_secs(30))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("释放后 B 节点 acquire 必须立即可抢占（释放通道语义）"));
        assert_eq!(g2.owner, node_b, "抢占后 guard owner 是新持有节点 B");
        assert!(
            g2.generation > g1_generation,
            "fencing generation 单调不回退"
        );
    }

    /// R4/F-5 返工面组合回归锁：「NodeScoped 覆写 × 续租凭据」。acquire 的发起
    /// 用户入参被节点 UUID 覆写后，执行期续租必须以**返回 guard 自带三元组**
    /// （owner=节点 UUID）为凭据：用发起用户凭据续租，RENEW WHERE owner 失配
    /// 零命中恒 Ok(false)（4f28c59 返工前缺陷形态——集群分支所有 run 的 guard
    /// 在首个 TTL 过后失联退出，防双跑退化回 F-5 修复前形态；solo 形态
    /// owner==凭据的单测全绿不显形）。guard.owner 凭据续租则跨越 3×TTL 存活。
    #[tokio::test]
    async fn node_scoped_renewal_requires_guard_owner_credentials_across_three_ttls() {
        let store = lease_bridge();
        let node_uuid = Uuid::now_v7();
        let lease = NodeScopedSessionLease {
            store: store.clone(),
            node_uuid,
        };
        let session = Uuid::now_v7();
        let user = Uuid::now_v7();
        let ttl = Duration::from_millis(200);
        let guard = lease
            .acquire(session, user, ttl)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("空闲会话 acquire 必须成功"));
        assert_eq!(
            guard.owner, node_uuid,
            "组合前提：NodeScoped 覆写使 guard.owner=节点 UUID（≠发起用户）"
        );

        // 缺陷形态臂：发起用户凭据续租必失联（owner=节点 UUID 行上 WHERE
        // owner=user 零命中 → stale → Ok(false)）
        let user_creds = agent::SessionLeaseGuard {
            session_id: session,
            owner: user,
            generation: guard.generation,
        };
        let renewed = lease
            .renew(&user_creds, ttl)
            .await
            .unwrap_or_else(|e| panic!("续租存储错误：{e}"));
        assert!(
            !renewed,
            "发起用户凭据续租必须失联（组合缺陷形态锁——4f28c59 返工面）"
        );

        // 存活臂：guard 自带三元组续租跨越 3×TTL（续租量子 ttl/2 恒在租约窗内
        //——与 spawn_guard_renewal 的 ttl/3 同方向；框架 RENEW 无过期校验，
        // 略有调度抖动不断言脆裂）。3×TTL 后 guard 仍持有。
        let deadline = std::time::Instant::now() + 3 * ttl;
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(ttl / 2).await;
            let renewed = lease
                .renew(&guard, ttl)
                .await
                .unwrap_or_else(|e| panic!("续租存储错误：{e}"));
            assert!(
                renewed,
                "guard.owner 凭据续租必须命中（NodeScoped 覆写×guard 凭据组合形态）"
            );
        }
        assert!(
            lease.is_held(session).await,
            "3×TTL 后 guard 必须仍存活（互斥域本义——凭据失配则此处必过期）"
        );
    }

    /// is_held 透传（会话键前缀一致——与 agent::StoreSessionLease 同 key 形态）。
    #[tokio::test]
    async fn is_held_reads_same_key_shape() {
        let store = lease_bridge();
        let lease = NodeScopedSessionLease {
            store: store.clone(),
            node_uuid: Uuid::now_v7(),
        };
        let session = Uuid::now_v7();
        assert!(!lease.is_held(session).await, "空闲会话 is_held = false");
        let g = lease
            .acquire(session, Uuid::now_v7(), Duration::from_secs(30))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("acquire 失败"));
        assert!(lease.is_held(session).await, "持有后 is_held = true");
        lease.release(g).await.ok();
    }
}
