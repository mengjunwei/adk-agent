//! attended 恢复 worker（HA H2 核心价值面）：节点宕机 → 他节点 checkpoint 续跑。
//!
//! 职责：claim `attended` 队列中「租约过期的 Running run（crash 残留）」与「未认领
//! 的 Queued run」，按框架恢复语义续跑——`Runner::recover_unanswered_calls` 从
//! ActionLedger 补答中断 worker 留下的未答调用（「开始但无结果」答 outcome_unknown、
//! 「已完成」答账本记录——**恢复期间没有任何工具会二次执行**），随后以空 user turn
//! 续跑同会话（模型看到完整对话含恢复的调用结果）。事件经 bus 发布：原节点的 SSE
//! 连接（跨节点经 Redis pubsub）与重连客户端都能继续收到——**SSE 客户端无感迁移**。
//!
//! 接管时序（评审 B-1 修复·持有等待形态）：claim 单赢家（fencing epoch）→
//! guard 残留期**不放弃 claim**——`hold_until_guard_release` 按 lease_ttl 心跳
//! 续租持有、轮询等旧节点 guard 翻 false（零增量 attempt 损耗；放弃即重复 claim
//! 再烧 attempt，缺省 attended 租约 60s ≪ guard 残留 600s，两次 claim 就烧尽
//! max_attempts）→ 等待超限（guard_ttl+裕量）才放弃——**显式收口 Cancelled**
//! （F-1 修复：裸放弃不成立，框架 claim 对 attempt≥max_attempts 的过期租约行走
//! EXHAUST 静默判死）→ guard 可抢才 takeover（assignment 转移）+ 续跑。
//! guard TTL（`[ha].session_lease_ttl_secs`）决定「run 进行中宕机」的接管延迟
//! 上限；attended 租约 TTL（`[ha].attended_lease_ttl_secs`）只决定 crash 探测
//! 窗口。
//!
//! 两域互不干扰（回归锁口径）：本 worker 只 claim `attended` 队列；无人值守域
//! goal worker 只 claim `tasks` 队列——同一 store 实例、不同队列命名空间。
//!
//! EXHAUST 判死 sweep（R3 观测面补偿）：框架 claim 对 `attempt >= max_attempts`
//! 且租约过期的行执行 EXHAUST UPDATE（转 Failed + error 前缀）后 `continue`
//! 取下一候选——无错误返回、无日志、无事件回调（adk-session run_store.rs:546-
//! 557），「恢复续跑再崩」的 run 用户面悬死（无 SSE 终态帧、无 transcript 行）。
//! 独立周期 sweep 以 `DurableRunStore::list` 拉 Failed 行、按 error 前缀识别
//! 判死，补 transcript RUN_INTERRUPTED 行 + bus 终态帧 + WARN——静默判死翻译
//! 为用户可见终态（max_attempts=2 不动：观测面补偿，不改框架重试语义）。
//!
//! 续跑并发（F-6）：resume_one 内联 await 改逐 run spawn + 信号量限流——多
//! crash 恢复时长从串行和降为并行（会话注册表 + durable 并发键已保证互斥，
//! 串行非正确性必需）。
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};
use uuid::Uuid;

/// 本进程活跃 run 登记簿（run_status/关停取消面感知恢复中 run；Arc 共享面）。
use http_api::routes::run::RunRegistry;

/// 恢复续跑并发上限（F-6 限流常数，取值依据 2026-12-22 池现状）：SQLite 写池
/// max=4 / 读池 8，MySQL/PG 8/8（db-core `connect_pool`），acquire_timeout 10s。
/// resume 期 DB 连接均为逐语句短暂借出（SeaORM 无跨 await 持连接）+ 各自独立
/// 池（业务库 / adk-runs durable 库 / 租约库），限流值 = 最紧池（SQLite 写 4）
/// 满额不超：SQLite 形态不放大写竞争（池饥饿事故 2026-12-07 口径），PG 形态
/// 半载余量；前台 run 共享业务库池，排队由 acquire_timeout 快败兜底。
const RESUME_CONCURRENCY: usize = 4;

/// EXHAUST 判死 sweep 周期：判死本身在 claim 时即时发生，sweep 只补观测面
/// （transcript 行 + SSE 终态帧），翻译延迟 ≤60s 可接受（run 已终死）；周期
/// 过短则徒增 list 扫描频次（Failed 行随历史线性累积——F-7 prune 落地前的
/// 已登记面）。
const EXHAUST_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// 框架 EXHAUST 判死 error 前缀（adk-core run_store.rs 内存实现 :1074 与
/// adk-session run_store.rs SQL 实现 EXHAUST bind 同文案："attempts exhausted:
/// the lease of attempt {attempt} of {max} expired"——两实现同前缀，框架未导
/// 出常量，本地锁定；普通 Failed（模型错误等）error 无此前缀，不误翻译）。
const EXHAUST_ERROR_PREFIX: &str = "attempts exhausted: ";

/// 恢复 worker 装配依赖（serve 层组装——state 就绪后 spawn，两处调用防漂移：
/// serve_solo / serve_cluster）。
pub(crate) struct RecoveryDeps {
    pub agent: Arc<agent::AgentService>,
    pub durable: Arc<agent::AttendedDurable>,
    /// 会话互斥 guard 出口（与 run 侧同实例——持有等待 is_held 轮询 + resume 内
    /// acquire 同一互斥域；guard TTL 走 AgentDeps.lease_ttl=[ha].session_lease_
    /// ttl_secs，resume_run 消费 AgentDeps 同值，此处不重复携带）。
    pub leases: Arc<dyn agent::SessionLease>,
    /// guard 残留等待上限基数（HA H1-b `[ha].session_lease_ttl_secs`）：持有等待
    /// 的 wait_cap = 本值 + 60s 裕量（评审 B-1 修复——旧节点 guard 残留最长本值，
    /// 覆盖到「合法可接管」再进 resume，零 attempt 损耗）。
    pub guard_ttl: Duration,
    /// 恢复轮询间隔（[ha].attended_poll_interval_ms）。
    pub poll_interval: Duration,
    pub registry: Arc<RunRegistry>,
    pub bus: bus::EventBus,
    /// 会话 team_id 读取（sessions 表 PK 点查——恢复面只读装配材料）。
    pub db: Arc<db_core::Database>,
    /// transcript 落库出口（R3 EXHAUST sweep 补终态生命周期行——与在线 run 同
    /// 一 TranscriptStore 实例；恢复 run 的行经 AgentService 内部 deps 落库，
    /// 不走本字段）。
    pub transcript: transcript::TranscriptStore,
    /// cluster：assignment 转移（takeover）对齐 sticky 路由；None（solo）跳过。
    /// 字段随 cluster feature 门控（cluster crate 为可选依赖）。
    #[cfg(feature = "cluster")]
    pub session_router: Option<Arc<cluster::SessionRouter>>,
}

/// EXHAUST sweep 依赖窄面（从 RecoveryDeps 携出——sweep 是纯观测面，不触
/// agent/registry/poll；窄面使 sweep 单测无需装配完整 AgentService）。
struct SweepDeps {
    durable: Arc<agent::AttendedDurable>,
    leases: Arc<dyn agent::SessionLease>,
    transcript: transcript::TranscriptStore,
    db: Arc<db_core::Database>,
    bus: bus::EventBus,
    /// sweep 短暂持 guard 的 TTL（同互斥域口径——append 即放，取 run 侧同值）。
    guard_ttl: Duration,
}

impl SweepDeps {
    fn from_recovery(deps: &RecoveryDeps) -> Self {
        Self {
            durable: Arc::clone(&deps.durable),
            leases: Arc::clone(&deps.leases),
            transcript: deps.transcript.clone(),
            db: Arc::clone(&deps.db),
            bus: deps.bus.clone(),
            guard_ttl: deps.guard_ttl,
        }
    }
}

/// spawn 恢复 worker（backlog 交接 + 空闲轮询双源；shutdown 协作退出）与
/// EXHAUST 判死 sweep 任务（R3——独立周期任务，首拍即扫补重启窗）。
pub(crate) fn spawn(
    deps: RecoveryDeps,
    mut backlog: tokio::sync::mpsc::UnboundedReceiver<adk_core::run_store::ClaimedRun>,
    shutdown: CancellationToken,
) {
    let deps = Arc::new(deps);
    // F-6：续跑并发闸（逐 run spawn + 信号量限流，常数依据见 RESUME_CONCURRENCY）
    let permits = Arc::new(tokio::sync::Semaphore::new(RESUME_CONCURRENCY));
    // sweep 任务自己的 shutdown 句柄（worker 块 move 原 token，先克隆）
    let sweep_shutdown = shutdown.clone();
    {
        let deps = Arc::clone(&deps);
        let permits = Arc::clone(&permits);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(deps.poll_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let next = tokio::select! {
                    _ = shutdown.cancelled() => return,
                    claimed = backlog.recv() => match claimed {
                        Some(c) => c,
                        None => return, // 交接通道关闭（镜像面已撤）——worker 退出
                    },
                    _ = ticker.tick() => {
                        // 空闲轮询：claim 队列头（guard 残留的持有等待在 resume_one
                        // 侧逐 run 做——等待期心跳续租，不放弃不重 claim）。F-6：
                        // 无空闲闸位不 claim——claim 后闸满排队会白烧租约寿命
                        //（残留留给下拍/他节点收敛）
                        if permits.available_permits() == 0 {
                            continue;
                        }
                        match deps
                            .durable
                            .store()
                            .claim(agent::ATTENDED_QUEUE, &worker_id(&deps), deps.durable.lease_ttl())
                            .await
                        {
                            Ok(Some(claimed)) => claimed,
                            Ok(None) => continue,
                            Err(e) => {
                                tracing::warn!(error = %e.message, "attended 恢复轮询 claim 失败（下轮重试）");
                                continue;
                            }
                        }
                    }
                };
                // F-6：逐 run 并发续跑。backlog 交接的 run 已被 begin 排干认领
                //——必须接住（spawn 不丢）；闸位满时任务在闸内等待（租约寿命
                // 由 claim TTL 覆盖，等待期无心跳——RESUME_CONCURRENCY 限流使
                // 排队窗远小于租约 TTL 的常态成立）。
                let task_deps = Arc::clone(&deps);
                let task_permits = Arc::clone(&permits);
                tokio::spawn(async move {
                    let Ok(_permit) = task_permits.acquire().await else {
                        return;
                    };
                    resume_one(&task_deps, next).await;
                });
            }
        });
    }
    // R3 sweep：EXHAUST 静默判死 → 用户可见终态。seen = 本进程已处理 durable
    // run_id 集（省重复幂等查询；正确性锚在 transcript 终态行——多节点/多轮
    // 去重与重启重扫见 sweep_exhausted 注）。
    let sweep_deps = SweepDeps::from_recovery(&deps);
    let seen = tokio::sync::Mutex::new(HashSet::new());
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(EXHAUST_SWEEP_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = sweep_shutdown.cancelled() => return,
                _ = ticker.tick() => sweep_exhausted(&sweep_deps, &seen).await,
            }
        }
    });
}

/// claim worker 观测身份（节点 UUID 或 solo 标记；不参与互斥）。
fn worker_id(deps: &RecoveryDeps) -> String {
    deps.durable.worker_name().to_string()
}

/// 续跑单个 claimed run：取消检 → guard 预检 → takeover 对齐 → resume → 收尾。
async fn resume_one(deps: &RecoveryDeps, claimed: adk_core::run_store::ClaimedRun) {
    let record = &claimed.record;
    let durable_run_id = record.run_id.clone();
    // 解析身份三元组（enqueue 时以 UUID 字符串落库；解析失败 = 脏数据，判死）
    let (Some(tenant_id), Some(owner_user_id), Some(session_id)) = (
        Uuid::parse_str(&record.app_name).ok(),
        Uuid::parse_str(&record.user_id).ok(),
        record
            .session_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok()),
    ) else {
        tracing::warn!(durable_run_id = %durable_run_id, "attended run 身份解析失败（非 UUID 落库），finish 判死");
        deps.durable
            .finish(
                &claimed,
                adk_core::run_store::RunOutcome::Failed {
                    error: "身份解析失败（app/user/session 非 UUID）".into(),
                    retryable: false,
                    backoff: None,
                },
            )
            .await;
        return;
    };
    // 取消检：cancel 面在执行节点死前落的 request_cancel——已取消 run 不复活
    if record.cancel_requested {
        tracing::info!(durable_run_id = %durable_run_id, session = %session_id, "attended run 已被取消（crash 前落库），不复活");
        deps.durable
            .finish(&claimed, adk_core::run_store::RunOutcome::Cancelled)
            .await;
        return;
    }
    // guard 预检（评审 B-1 修复·持有等待）：claim 已发生（attempt 已计一次）——
    // guard 残留期**不放弃**（放弃即重复 claim 再烧 attempt：缺省 attended 租约
    // 60s ≪ guard 残留 600s，两次 claim 即烧尽 max_attempts）。持有等待（心跳续
    // 租，零增量 attempt）到 guard 翻 false 再进 resume；等待超限
    // hold_until_guard_release **显式收口 Cancelled** 并返回 false（F-1 修复：
    // 裸放弃不成立——框架 claim 对 attempt≥max_attempts 的过期租约行走 EXHAUST
    // 静默转 Failed 终态，无 SSE 无终态行无日志，「到期自愈可再认领」不成立）。
    if !deps
        .durable
        .hold_until_guard_release(
            deps.leases.as_ref(),
            &claimed,
            session_id,
            deps.guard_ttl + Duration::from_secs(60),
        )
        .await
    {
        return; // 等待超限——claim 已由 hold_until_guard_release 收口 Cancelled（F-1）
    }
    // assignment 转移（cluster）：sticky 路由对齐恢复节点（best-effort——失败不阻
    // 续跑，事件经 bus 全节点可达；guard 由 resume 内 acquire 正式仲裁）
    #[cfg(feature = "cluster")]
    if let Some(router) = &deps.session_router
        && let Err(e) = router.takeover(session_id).await
    {
        tracing::warn!(session = %session_id, error = %e, "attended 恢复 takeover 失败（继续本地续跑）");
    }
    // team_id 读取（sessions PK 点查；行已删 = 会话被删，run 判死）
    let team_id = db_entities::sessions::Entity::find_by_id(session_id)
        .one(deps.db.conn())
        .await
        .ok()
        .flatten()
        .map(|m| m.team_id);
    let Some(team_id) = team_id else {
        tracing::warn!(session = %session_id, "会话行不存在（已删除），attended run 判死");
        deps.durable
            .finish(
                &claimed,
                adk_core::run_store::RunOutcome::Failed {
                    error: "会话已删除".into(),
                    retryable: false,
                    backoff: None,
                },
            )
            .await;
        return;
    };
    // 输入复原（messages 不复原——续跑不发用户 turn）
    let Some(input) = agent::restore_run_input(record) else {
        tracing::warn!(durable_run_id = %durable_run_id, "attended run 输入复原失败，判死");
        deps.durable
            .finish(
                &claimed,
                adk_core::run_store::RunOutcome::Failed {
                    error: "输入 JSON 复原失败".into(),
                    retryable: false,
                    backoff: None,
                },
            )
            .await;
        return;
    };
    // 本地活跃登记（run_status / 关停取消面感知恢复中 run）；注册表满（本地并发
    // 异常）→ 放弃本次（租约到期重试）
    let Ok(run_uuid) = Uuid::parse_str(&input.run_id) else {
        tracing::warn!(durable_run_id = %durable_run_id, "attended run 业务 run_id 非 UUID，判死");
        deps.durable
            .finish(
                &claimed,
                adk_core::run_store::RunOutcome::Failed {
                    error: "业务 run_id 非 UUID".into(),
                    retryable: false,
                    backoff: None,
                },
            )
            .await;
        return;
    };
    if deps
        .registry
        .register_or_fail(session_id, run_uuid)
        .is_err()
    {
        // F-1 修复：本地注册表冲突（异常并发）不得裸放弃——旧注释「租约到期重试」
        // 与框架 EXHAUST 静默判死事实矛盾（attempt 已烧尽的 claim 到期即被下一轮
        // 轮询静默转 Failed 终态，无任何事件）。显式收口 Cancelled。
        tracing::warn!(
            session = %session_id,
            durable_run_id = %durable_run_id,
            "本地注册表冲突（异常并发），显式收口 Cancelled（防 EXHAUST 静默判死，F-1）"
        );
        deps.durable
            .finish(&claimed, adk_core::run_store::RunOutcome::Cancelled)
            .await;
        return;
    }
    tracing::info!(
        durable_run_id = %durable_run_id,
        session = %session_id,
        attempt = record.attempt,
        "接管中断 run：checkpoint 续跑开始"
    );
    // 续跑主体（AgentService::resume_run：guard acquire → 装配 → recover_unanswered_calls
    // → 空 user turn pump → durable finish 收口）
    let mut sink = RecoverySink {
        bus: deps.bus.clone(),
        session_id,
    };
    let res = deps
        .agent
        .resume_run(
            tenant_id,
            team_id,
            owner_user_id,
            session_id,
            &deps.durable,
            claimed,
            &input,
            &mut sink,
        )
        .await;
    deps.registry.remove(run_uuid);
    match res {
        Ok(()) => {
            tracing::info!(durable_run_id = %durable_run_id, session = %session_id, "接管续跑收尾完成")
        }
        Err(e) => {
            tracing::warn!(durable_run_id = %durable_run_id, session = %session_id, error = ?e, "接管续跑异常收尾")
        }
    }
}

/// EXHAUST 静默判死 sweep（R3）：拉 attended 队列 Failed 行、按 error 前缀识
/// 别框架 EXHAUST 判死，逐行翻译为用户可见终态。`seen` = 本进程已处理集（含
/// 「已翻译」「已存在终态行」「不可补形态」——省重复幂等查询）；正确性锚在
/// transcript 终态行检查（跨节点/跨重启去重：seen 随进程重启清空后重扫，幂
/// 等由终态行锚兜住；多节点 sweep 的 check-then-write 并发窗口最坏重复一行
/// 审计补写，对齐 router takeover 补写的窗口容忍口径）。list 全量扫 Failed
/// 行的成本随历史线性累积——F-7（查询下推 + prune）落地前的已登记面。
async fn sweep_exhausted(deps: &SweepDeps, seen: &tokio::sync::Mutex<HashSet<String>>) {
    let failed = match deps
        .durable
        .store()
        .list(
            adk_core::run_store::RunFilter::default()
                .queue(agent::ATTENDED_QUEUE)
                .states([adk_core::run_store::RunState::Failed]),
        )
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e.message, "EXHAUST sweep list 失败（下轮重试）");
            return;
        }
    };
    for record in failed {
        let Some(err) = record.error.as_deref() else {
            continue;
        };
        if !err.starts_with(EXHAUST_ERROR_PREFIX) {
            continue;
        }
        {
            let seen = seen.lock().await;
            if seen.contains(&record.run_id) {
                continue;
            }
        }
        if translate_exhausted(deps, &record, err).await {
            seen.lock().await.insert(record.run_id.clone());
        }
    }
}

/// 单行翻译：补 transcript RUN_INTERRUPTED 生命周期行（用户回放面终态）+ bus
/// 终态帧（在线/重连客户端解除「运行中」悬置）+ WARN（运维面）。返回 false =
/// 瞬态失败（下轮重试）；true = 已收口（含不可补形态——脏数据行不再重试）。
async fn translate_exhausted(
    deps: &SweepDeps,
    record: &adk_core::run_store::RunRecord,
    err: &str,
) -> bool {
    let durable_run_id = record.run_id.clone();
    // 身份解析（enqueue 以 UUID 字符串落库，与 resume_one 同口径；脏数据不可
    // 补——seen 收口不再重试）
    let Some(session_id) = record
        .session_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        tracing::warn!(
            durable_run_id = %durable_run_id,
            "EXHAUST 判死行 session_id 非 UUID，无法补终态（观测面缺口）"
        );
        return true;
    };
    let Some(run_id) = record
        .input
        .get("run_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
    else {
        tracing::warn!(
            durable_run_id = %durable_run_id,
            session = %session_id,
            "EXHAUST 判死行业务 run_id 缺失，无法补终态（观测面缺口）"
        );
        return true;
    };
    // 幂等锚：本 run_id 已有终态生命周期行（前轮/他节点已补）→ 跳过
    match terminal_lifecycle_row_exists(deps, session_id, &run_id).await {
        Ok(true) => return true,
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(
                session = %session_id,
                durable_run_id = %durable_run_id,
                error = ?e,
                "EXHAUST sweep 终态行锚查询失败（下轮重试）"
            );
            return false;
        }
    }
    // transcript.append 并发约定「写入方须持会话租约」：EXHAUST 判死即释放
    // 并发键，同会话可能已有新 run 在泵事件。guard 冲突（None）= 会话活跃，
    // 本轮跳过下轮再补；guard 短暂持有（append 即放）不影响互斥域。
    let guard = match deps
        .leases
        .acquire(session_id, Uuid::now_v7(), deps.guard_ttl)
        .await
    {
        Ok(Some(g)) => g,
        Ok(None) => {
            tracing::info!(
                session = %session_id,
                durable_run_id = %durable_run_id,
                "EXHAUST sweep 会话 guard 活跃持有，本轮跳过（下轮再补）"
            );
            return false;
        }
        Err(e) => {
            tracing::warn!(
                session = %session_id,
                durable_run_id = %durable_run_id,
                error = ?e,
                "EXHAUST sweep guard 获取失败（下轮重试）"
            );
            return false;
        }
    };
    let reason = "连续崩溃：恢复重试已烧尽".to_string();
    let mut batch = vec![transcript::NewSessionEvent {
        kind: transcript::EventKind::RUN_INTERRUPTED,
        role: Some(transcript::EventRole::SYSTEM),
        agent_path: String::new(),
        text: Some(reason.clone()),
        content_ref: None,
        content_digest: None,
        meta: Some(serde_json::json!({
            "runId": run_id,
            "reason": "attempts_exhausted",
            "durableRunId": durable_run_id,
            "attempt": record.attempt,
            "error": err,
        })),
        input_tokens: None,
        output_tokens: None,
    }];
    let appended = deps.transcript.append(session_id, &mut batch).await;
    let _ = deps.leases.release(guard).await;
    if let Err(e) = appended {
        tracing::warn!(
            session = %session_id,
            durable_run_id = %durable_run_id,
            error = ?e,
            "EXHAUST 判死终态行补写失败（下轮重试）"
        );
        return false;
    }
    // SSE 终态帧（bus 全节点可达；原执行节点已死——重连/重放订阅面与
    // transcript 回放双兜底）。发布失败不回滚已落行（回放兜底）。
    if let Err(e) = deps
        .bus
        .publish_session_event(
            session_id,
            wire::SseEvent::RunInterrupted {
                run_id,
                reason: reason.clone(),
            },
        )
        .await
    {
        tracing::warn!(
            session = %session_id,
            durable_run_id = %durable_run_id,
            error = ?e,
            "EXHAUST 判死终态帧发布失败（transcript 行已补，回放兜底）"
        );
    }
    tracing::warn!(
        session = %session_id,
        durable_run_id = %durable_run_id,
        attempt = record.attempt,
        error = %err,
        "attended run 恢复重试烧尽被判死（框架 EXHAUST 静默），已补用户可见终态（R3 sweep）"
    );
    true
}

/// 幂等锚查询：本 run_id 是否已有终态生命周期行。终态行仅 3 种（FINISHED/
/// ERROR/INTERRUPTED），行数有限；meta.runId 在 Rust 侧匹配（无方言 JSON
/// 函数——SQLite/PG 同构，json_extract 垫片已退役）。
async fn terminal_lifecycle_row_exists(
    deps: &SweepDeps,
    session_id: Uuid,
    run_id: &str,
) -> AppResult<bool> {
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .filter(db_entities::session_events::Column::Kind.is_in([
            transcript::EventKind::RUN_FINISHED,
            transcript::EventKind::RUN_ERROR,
            transcript::EventKind::RUN_INTERRUPTED,
        ]))
        .all(deps.db.conn())
        .await
        .map_err(|e| AppError::Database(format!("session_events 终态行查询失败：{e}")))?;
    Ok(rows.iter().any(|m| {
        m.meta
            .as_ref()
            .and_then(|meta| meta.get("runId").and_then(|v| v.as_str()))
            == Some(run_id)
    }))
}

/// 恢复 run 的 SSE 下发面：事件发布到 bus topic（transcript 生命周期行由 agent
/// 侧 emit 落库——与在线路径同源；产物抄送桥缺席 = 旁路，恢复面不抄送）。
struct RecoverySink {
    bus: bus::EventBus,
    session_id: Uuid,
}

#[async_trait::async_trait]
impl agent::EventSink for RecoverySink {
    async fn send(&mut self, ev: wire::SseEvent) -> AppResult<()> {
        self.bus.publish_session_event(self.session_id, ev).await
    }
}

#[cfg(test)]
mod tests {
    use super::{EXHAUST_ERROR_PREFIX, SweepDeps, sweep_exhausted};
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    use adk_session::SessionService as _;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter};
    use uuid::Uuid;

    /// R3 回归锁：框架 claim 对 attempt≥max_attempts 的过期行 EXHAUST 静默判死
    /// （Failed+error 前缀，无事件无日志——adk-session run_store.rs:546-557）
    /// 后，sweep 必须把判死翻译为用户可见终态：transcript RUN_INTERRUPTED 行
    /// （meta.runId=业务 run_id）落库，且二次 sweep 幂等（transcript 终态行锚
    /// 去重——不重复补行）。
    #[tokio::test]
    async fn sweep_translates_exhaust_failure_into_visible_terminal_state() {
        // 库 + 会话行（transcript.append 需 sessions 行与租户/团队种子）
        let db = db_core::Database::test_sqlite()
            .await
            .unwrap_or_else(|e| panic!("SQLite 夹具失败：{e}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("迁移失败：{e}"));
        let tenant = Uuid::now_v7();
        let owner = Uuid::now_v7();
        let session = Uuid::now_v7();
        db_entities::tenants::ActiveModel {
            id: sea_orm::Set(tenant),
            created_by: sea_orm::Set(None),
            name: sea_orm::Set("sweep 探针租户".into()),
            brand_ref: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),
            status: sea_orm::Set(1),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed tenants 失败：{e}"));
        db_entities::users::ActiveModel {
            id: sea_orm::Set(owner),
            username: sea_orm::Set(Some("sweep-probe".into())),
            password_hash: sea_orm::Set("test-only".into()),
            display_name: sea_orm::Set("sweep 探针".into()),
            is_platform_admin: sea_orm::Set(false),
            created_at: sea_orm::Set(chrono::Utc::now()),
            disabled_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("seed users 失败：{e}"));
        let team = Uuid::now_v7();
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
        // 供应商行（sessions.create 的 providerId 必选语义——state 携带绑定键，
        // lib.rs 探针夹具同款形态）
        let provider = Uuid::now_v7();
        db_entities::llm_providers::ActiveModel {
            id: sea_orm::Set(provider),
            tenant_id: sea_orm::Set(tenant),
            team_id: sea_orm::Set(team),
            name: sea_orm::Set("sweep-provider".into()),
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
        session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(
                db.clone(),
                storage::ObjectStorage::new(&config::StorageSection {
                    backend: "local".into(),
                    endpoint: std::env::temp_dir()
                        .join(format!("adk-sweep-{}", Uuid::now_v7().simple()))
                        .display()
                        .to_string(),
                    bucket: String::new(),
                })
                .unwrap_or_else(|e| panic!("对象存储失败：{e}")),
            ),
        )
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

        // 竞态前置：两次 claim 各自租约过期后第三次 claim 触发框架 EXHAUST
        //（max_attempts=2——与生产 durable.rs 同值），行静默转 Failed+前缀
        let store: Arc<dyn adk_core::DurableRunStore> =
            Arc::new(adk_core::run_store::InMemoryRunStore::new());
        let new_run = adk_core::run_store::NewRun::new(
            agent::ATTENDED_QUEUE,
            tenant.to_string(),
            owner.to_string(),
            "root",
            serde_json::json!({ "run_id": "run-sweep-1", "messages": [] }),
        )
        .with_session_id(session.to_string())
        .with_idempotency_key("run-sweep-1")
        .with_max_attempts(2);
        let seeded = store
            .enqueue(new_run)
            .await
            .unwrap_or_else(|e| panic!("enqueue 失败：{} {}", e.code, e.message))
            .record()
            .unwrap_or_else(|| panic!("行必须 Created"))
            .clone();
        for _ in 0..2 {
            let claimed = store
                .claim(
                    agent::ATTENDED_QUEUE,
                    "node-sweep-test",
                    Duration::from_millis(60),
                )
                .await
                .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message));
            assert!(claimed.is_some(), "attempt 未烧尽的过期行必须可再认领");
            tokio::time::sleep(Duration::from_millis(90)).await;
        }
        let exhausted = store
            .claim(
                agent::ATTENDED_QUEUE,
                "node-sweep-test",
                Duration::from_millis(60),
            )
            .await
            .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message));
        assert!(
            exhausted.is_none(),
            "attempt≥max_attempts 的过期行必须被框架 EXHAUST 静默判死（claim 返回空）"
        );
        let row = store
            .get(&seeded.run_id)
            .await
            .unwrap_or_else(|e| panic!("get 失败：{} {}", e.code, e.message))
            .unwrap_or_else(|| panic!("行必须存在"));
        assert_eq!(
            row.state,
            adk_core::run_store::RunState::Failed,
            "EXHAUST 判死行状态=Failed"
        );
        assert!(
            row.error
                .as_deref()
                .unwrap_or_default()
                .starts_with(EXHAUST_ERROR_PREFIX),
            "判死 error 必须带框架前缀（sweep 识别锚）：{:?}",
            row.error
        );

        // sweep：判死翻译为用户可见终态
        let sweep_deps = SweepDeps {
            durable: Arc::new(agent::AttendedDurable::without_backlog(
                store.clone(),
                "node-sweep-test",
                Duration::from_secs(60),
            )),
            leases: Arc::new(agent::StoreSessionLease::new(Arc::new(
                adk_core::InMemoryLeaseStore::new(),
            ))),
            transcript: transcript::TranscriptStore::new(
                db.clone(),
                storage::ObjectStorage::new(&config::StorageSection {
                    backend: "local".into(),
                    endpoint: std::env::temp_dir()
                        .join(format!("adk-sweep-{}", Uuid::now_v7().simple()))
                        .display()
                        .to_string(),
                    bucket: String::new(),
                })
                .unwrap_or_else(|e| panic!("对象存储失败：{e}")),
            ),
            db: Arc::new(db.clone()),
            bus: bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64))),
            guard_ttl: Duration::from_secs(60),
        };
        let seen = tokio::sync::Mutex::new(HashSet::new());
        sweep_exhausted(&sweep_deps, &seen).await;
        let interrupted_rows = |db: &db_core::Database| {
            let db = db.clone();
            async move {
                db_entities::session_events::Entity::find()
                    .filter(db_entities::session_events::Column::SessionId.eq(session))
                    .filter(db_entities::session_events::Column::Kind.is_in([
                        transcript::EventKind::RUN_FINISHED,
                        transcript::EventKind::RUN_ERROR,
                        transcript::EventKind::RUN_INTERRUPTED,
                    ]))
                    .all(db.conn())
                    .await
                    .unwrap_or_else(|e| panic!("终态行查询失败：{e}"))
            }
        };
        let rows = interrupted_rows(&db).await;
        assert_eq!(
            rows.len(),
            1,
            "EXHAUST 判死必须补恰一条用户可见终态行（R3 缺陷位：静默判死无终态行）"
        );
        assert_eq!(
            rows[0].kind,
            transcript::EventKind::RUN_INTERRUPTED,
            "终态行种类=RUN_INTERRUPTED"
        );
        assert_eq!(
            rows[0]
                .meta
                .as_ref()
                .and_then(|m| m.get("runId").and_then(|v| v.as_str())),
            Some("run-sweep-1"),
            "终态行 meta.runId 必须带业务 run_id（幂等锚与回放对齐键）"
        );

        // 二次 sweep（fresh seen——模拟他节点/重启重扫）：终态行锚去重，不重复补行
        let seen2 = tokio::sync::Mutex::new(HashSet::new());
        sweep_exhausted(&sweep_deps, &seen2).await;
        assert_eq!(
            interrupted_rows(&db).await.len(),
            1,
            "二次 sweep 必须幂等（transcript 终态行锚去重）"
        );
    }
}
