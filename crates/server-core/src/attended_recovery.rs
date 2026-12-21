//! attended 恢复 worker（HA H2 核心价值面）：节点宕机 → 他节点 checkpoint 续跑。
//!
//! 职责：claim `attended` 队列中「租约过期的 Running run（crash 残留）」与「未认领
//! 的 Queued run」，按框架恢复语义续跑——`Runner::recover_unanswered_calls` 从
//! ActionLedger 补答中断 worker 留下的未答调用（「开始但无结果」答 outcome_unknown、
//! 「已完成」答账本记录——**恢复期间没有任何工具会二次执行**），随后以空 user turn
//! 续跑同会话（模型看到完整对话含恢复的调用结果）。事件经 bus 发布：原节点的 SSE
//! 连接（跨节点经 Redis pubsub）与重连客户端都能继续收到——**SSE 客户端无感迁移**。
//!
//! 接管时序：claim 单赢家（fencing epoch）→ 会话互斥 guard 预检（`is_held`）——
//! 旧节点 guard 残留未过期时**不 claim**（claim 即计 attempt，反复 claim 会烧完
//! max_attempts 误判死）→ guard 可抢才 claim + takeover（assignment 转移）+ 续跑。
//! guard TTL（`[ha].session_lease_ttl_secs`）决定「run 进行中宕机」的接管延迟上限；
//! durable 租约 TTL（`[ha].attended_lease_ttl_secs`）只决定 crash 探测窗口。
//!
//! 两域互不干扰（回归锁口径）：本 worker 只 claim `attended` 队列；无人值守域
//! goal worker 只 claim `tasks` 队列——同一 store 实例、不同队列命名空间。
use std::sync::Arc;
use std::time::Duration;

use sea_orm::EntityTrait;
use tokio_util::sync::CancellationToken;
use util::AppResult;
use uuid::Uuid;

/// 本进程活跃 run 登记簿（run_status/关停取消面感知恢复中 run；Arc 共享面）。
use http_api::routes::run::RunRegistry;

/// 恢复 worker 装配依赖（serve 层组装——state 就绪后 spawn，两处调用防漂移：
/// serve_solo / serve_cluster）。
pub(crate) struct RecoveryDeps {
    pub agent: Arc<agent::AgentService>,
    pub durable: Arc<agent::AttendedDurable>,
    /// 会话互斥 guard 出口（与 run 侧同实例——is_held 预检 + resume 内 acquire
    /// 同一互斥域；guard TTL 走 AgentDeps.lease_ttl=[ha].session_lease_ttl_secs，
    /// resume_run 消费 AgentDeps 同值，此处不重复携带）。
    pub leases: Arc<dyn agent::SessionLease>,
    /// 恢复轮询间隔（[ha].attended_poll_interval_ms）。
    pub poll_interval: Duration,
    pub registry: Arc<RunRegistry>,
    pub bus: bus::EventBus,
    /// 会话 team_id 读取（sessions 表 PK 点查——恢复面只读装配材料）。
    pub db: Arc<db_core::Database>,
    /// cluster：assignment 转移（takeover）对齐 sticky 路由；None（solo）跳过。
    /// 字段随 cluster feature 门控（cluster crate 为可选依赖）。
    #[cfg(feature = "cluster")]
    pub session_router: Option<Arc<cluster::SessionRouter>>,
}

/// spawn 恢复 worker（backlog 交接 + 空闲轮询双源；shutdown 协作退出）。
pub(crate) fn spawn(
    deps: RecoveryDeps,
    mut backlog: tokio::sync::mpsc::UnboundedReceiver<adk_core::run_store::ClaimedRun>,
    shutdown: CancellationToken,
) {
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
                    // 空闲轮询：guard 预检在 resume 侧逐 run 做（claim 的是队列头，
                    // 逐 run 判定才能跳过 guard 残留的 run 不烧 attempt）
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
            resume_one(&deps, next).await;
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
    // guard 预检：旧节点 guard 残留未过期 → 放弃 claim（无 finish——租约到期后
    // 重试；guard 预检保证了重复 claim 不会发生，attempt 不烧）
    if deps.leases.is_held(session_id).await {
        tracing::info!(
            durable_run_id = %durable_run_id,
            session = %session_id,
            "会话 guard 仍被持有（旧节点残留），本次放弃——guard 过期后重试"
        );
        return;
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
        tracing::warn!(session = %session_id, "本地注册表冲突（异常并发），放弃本次——租约到期重试");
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
