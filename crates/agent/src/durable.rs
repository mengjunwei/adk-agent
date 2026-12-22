//! attended run 持久执行镜像面（HA H2）：RunRegistry（节点内存簿记）的对位物——
//! 把 attended run 的活跃状态（run 上下文/进度/checkpoint）迁框架 DurableRunStore。
//!
//! 语义对齐（adk-core run_store.rs 状态机）：
//! - run 开始 → `enqueue`（queue=`attended`，concurrency_key=`session:{id}` +
//!   `OnConflict::Reject`——跨节点单活跃，对位 RunRegistry 的单会话单活跃）→
//!   `claim`（本节点立即认领，取得 fencing epoch）；
//! - 执行中 → 心跳续租（ttl/3 周期）；心跳返回 cancel_requested = true（取消
//!   请求已落库）或 stale epoch 时置 `lost` 旗标——**lost 由 run 侧 watcher 消费
//!   触发本地 interrupt 收流（F-3 修复：跨节点取消对存活 run 生效）**；执行
//!   节点宕机形态由恢复面取消检承接（request_cancel 已落库的 run 不复活）；
//! - 产生任何进展之前先落 `checkpoint`（`RunCheckpointRef::Session`）；
//! - 收尾 → `finish`（Completed/Failed{retryable:false}/Cancelled）——挂起
//!   （Held）与中断同 finish(Cancelled) 语义收口（等待连续性由审批域表承载，
//!   resume run 是全新 durable run）；
//! - 节点宕机（无 finish、租约过期）→ 恢复 worker claim 续跑（attempt+1，
//!   max_attempts 上限防循环）。
//!
//! fail-open 装配：存储不可达/构造失败 → `AgentDeps.attended_runs = None`（行为
//! 退化为纯内存簿记，只 warn 不阻断 serve）；begin 阶段存储错误同样降级放行。
//! 并发正确性（fencing epoch/单赢家 claim/幂等入队）由框架 store 承担并带
//! conformance 套件——本模块只做调用编排，不自研任何分布式原语。
use std::sync::Arc;
use std::time::Duration;

use adk_core::DurableRunStore;
use adk_core::run_store::{ClaimedRun, NewRun, OnConflict, RunCheckpointRef, RunOutcome};
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::deps::RunInput;

/// attended run 的 durable 队列名（与无人值守域中性队列 `tasks` 隔离——两域
/// 互不干扰：claim 各自队列，互不见对方 run）。
pub const ATTENDED_QUEUE: &str = "attended";

/// 会话并发键（单会话单活跃的 durable 事实源）。
fn concurrency_key(session_id: Uuid) -> String {
    format!("session:{session_id}")
}

/// 恢复 worker 的交接通道：inline claim 排干队列时捎带的他人过期 run
/// （crash 残留），交 server-core 恢复 worker 续跑。None（测试形态）时
/// 捎带面按 attempt 分流放弃（见 `hand_off`——attempt 未烧尽可被再 claim，
/// 已烧尽显式收口 Cancelled 防 EXHAUST 静默判死）。
pub type BacklogTx = tokio::sync::mpsc::UnboundedSender<ClaimedRun>;
pub type BacklogRx = tokio::sync::mpsc::UnboundedReceiver<ClaimedRun>;

/// 本轮 attended 镜像凭据（begin 产物）：claim + 心跳句柄。run() 持有并穿
/// run_locked，收尾统一 settle（心跳停 + durable 终态落库）。
pub struct AttendedClaim {
    pub claim: ClaimedRun,
    pub heartbeat: HeartbeatHandle,
}

impl AttendedClaim {
    /// 心跳停 + durable 终态落库（run_locked 收尾统一出口）。outcome 映射见
    /// 调用侧：Completed→Completed / Failed→Failed{retryable:false} / 其余
    /// （挂起/中断/取消）→Cancelled——等待连续性由审批域表承载，resume run
    /// 是全新 durable run。
    pub async fn settle(&self, durable: &AttendedDurable, outcome: RunOutcome) {
        self.heartbeat.stop();
        durable.finish(&self.claim, outcome).await;
    }
}

/// attended durable 镜像面（AgentDeps.attended_runs；None = 域关闭）。
pub struct AttendedDurable {
    store: Arc<dyn DurableRunStore>,
    /// claim worker 身份（节点 UUID 字符串；观测面，不参与互斥）。
    worker: String,
    lease_ttl: Duration,
    /// 他人过期 run 交接通道（恢复 worker 消费；测试 None）。
    backlog: Option<BacklogTx>,
}

impl AttendedDurable {
    /// 装配构造（server-core 唯一入口）：store 已连接迁移、worker 身份、租约
    /// TTL、交接通道发端。返回 (镜像面, 交接通道收端)。
    pub fn new(
        store: Arc<dyn DurableRunStore>,
        worker: impl Into<String>,
        lease_ttl: Duration,
    ) -> (Self, BacklogRx) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                store,
                worker: worker.into(),
                lease_ttl,
                backlog: Some(tx),
            },
            rx,
        )
    }

    /// 测试构造：无交接通道（inline 排干捎带的他人 run 直接放弃）。
    pub fn without_backlog(
        store: Arc<dyn DurableRunStore>,
        worker: impl Into<String>,
        lease_ttl: Duration,
    ) -> Self {
        Self {
            store,
            worker: worker.into(),
            lease_ttl,
            backlog: None,
        }
    }

    pub fn store(&self) -> &Arc<dyn DurableRunStore> {
        &self.store
    }

    /// claim worker 身份（观测面：恢复 worker 的 claim 调用与日志字段用）。
    pub fn worker_name(&self) -> &str {
        &self.worker
    }

    pub fn lease_ttl(&self) -> Duration {
        self.lease_ttl
    }

    /// run 开始登记：enqueue（并发键冲突 → Conflict 4002 对位）+ claim（排干
    /// 队列直至认领到本 run；捎带的他人过期 run 交恢复 worker）。返回 None =
    /// 存储面故障降级（fail-open 放行，run 照常执行但不持久）。
    pub async fn begin(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        input: &RunInput,
    ) -> AppResult<Option<ClaimedRun>> {
        let stored = serde_json::json!({
            "run_id": input.run_id,
            "trace_id": input.trace_id,
            "model_override": input.model_override,
            "thinking": input.thinking,
            "messages": input.messages,
        });
        let new_run = NewRun::new(
            ATTENDED_QUEUE,
            tenant_id.to_string(),
            owner_user_id.to_string(),
            "root",
            stored,
        )
        .with_session_id(session_id.to_string())
        // 幂等键 = 业务 run_id：同 run 重放（SSE 断连重试等）不重复入队
        .with_idempotency_key(input.run_id.clone())
        .with_concurrency_key(concurrency_key(session_id), OnConflict::Reject)
        // attempt 计恢复 claim；上限 2 = 原始 + 一次恢复。恢复面 guard 残留期走
        // 持有等待（hold_until_guard_release，零增量 attempt）——本上限不被
        // guard 等待消耗（评审 B-1 修复口径），仅覆盖「恢复续跑再崩」真重试
        .with_max_attempts(2);
        let enqueued = match self.store.enqueue(new_run).await {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(
                    session_id = %session_id,
                    error = %e.message,
                    "attended durable enqueue 失败（降级为内存簿记，不阻断 run）"
                );
                return Ok(None);
            }
        };
        let Some(record) = enqueued.record() else {
            // OnConflict::Reject：他节点有未完结 durable run 持并发键 → 4002
            //（跨节点单活跃；同节点已被进程内 RunRegistry 先挡）
            let adk_core::run_store::Enqueued::Rejected { blocking_run_id } = enqueued else {
                unreachable!("record()==None 仅 Rejected")
            };
            return Err(AppError::Conflict(format!(
                "会话已有进行中的 run（durable {blocking_run_id}）"
            )));
        };
        let durable_run_id = record.run_id.clone();
        // claim 排干：队列里若积压他人 crash 残留（过期租约 Running / 未认领
        // Queued），claim 先返回它们——捎带给恢复 worker，继续认领直到本 run。
        // 上限兜底防异常积压打爆本轮（残留留给恢复 worker 轮询收敛）。
        for _ in 0..16 {
            match self
                .store
                .claim(ATTENDED_QUEUE, &self.worker, self.lease_ttl)
                .await
            {
                Ok(Some(claimed)) if claimed.record.run_id == durable_run_id => {
                    return Ok(Some(claimed));
                }
                Ok(Some(other)) => {
                    self.hand_off(other).await;
                }
                Ok(None) => {
                    // 极小概率：他节点恢复 worker 的 poll 在 enqueue 与 claim
                    // 之间抢走本 run（单赢家 claim）。本请求降级放行（内存簿
                    // 记）；被抢 run 由抢得方按恢复语义续跑，自洽。
                    //
                    // F-8（enqueue↔claim↔cancel 三方毫秒竞态收口）——回读必须
                    // 先于下面的 M-2 request_cancel（否则读到的是自己随后落的
                    // 收敛标记，恒 Cancelled 误判）：窗口内用户 cancel（cancel
                    // 面 M-3 补落路径）可把仍 Queued 的行直接转 Cancelled 终态
                    //（框架 request_cancel 对 Queued 即终态化），本 claim 排空
                    // 随之得 None——降级放行会让已取消的 run 在本节点照常执行
                    //（心跳对终态行恒错误、lost 旗标永不置位，取消丢失）。
                    // 回读见 Cancelled = 用户意图已落库，中止本地执行上抛 Err
                    //（run ②' 释放 guard 终止；此刻 run 尚未可见——零帧零行，
                    // 无需补终态）。Running（他节点抢得）维持既有降级语义：抢
                    // 得方心跳消费取消旗标协作收流。回读失败维持放行（与
                    // enqueue 降级同 fail-open 口径）。
                    match self.store.get(&durable_run_id).await {
                        Ok(Some(record))
                            if record.state == adk_core::run_store::RunState::Cancelled =>
                        {
                            tracing::info!(
                                session_id = %session_id,
                                durable_run_id = %durable_run_id,
                                "attended durable 行已取消（enqueue↔claim 窗用户 cancel 直转终态），中止本地执行（F-8）"
                            );
                            return Err(AppError::Conflict(
                                "run 已取消（durable 行终态），本地执行中止".into(),
                            ));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::warn!(
                                durable_run_id = %durable_run_id,
                                error = %e.message,
                                "降级回读行态失败（维持内存簿记放行）"
                            );
                        }
                    }
                    //
                    // 孤儿行收敛（评审 M-2）：落 request_cancel 标记——抢得方
                    // 心跳见旗标即协作取消；行若仍 Queued 则直接转 Cancelled
                    // 终态。降级必须等价「不持久」：不留非终态孤儿占并发键
                    //（假性 4002）与喂恢复面幽灵续跑。
                    if let Err(cancel_err) = self.store.request_cancel(&durable_run_id).await {
                        tracing::warn!(
                            durable_run_id = %durable_run_id,
                            error = %cancel_err.message,
                            "降级 request_cancel 落库失败（残留孤儿行待恢复面收敛）"
                        );
                    }
                    tracing::warn!(
                        session_id = %session_id,
                        durable_run_id = %durable_run_id,
                        "attended durable claim 落空（run 被他节点认领），降级为内存簿记"
                    );
                    return Ok(None);
                }
                Err(e) => {
                    // 孤儿行收敛（评审 M-2，同上）：claim 失败=行仍 Queued 未认领
                    //——request_cancel 直接转 Cancelled 终态，消掉假性 4002 锁闭
                    if let Err(cancel_err) = self.store.request_cancel(&durable_run_id).await {
                        tracing::warn!(
                            durable_run_id = %durable_run_id,
                            error = %cancel_err.message,
                            "降级 request_cancel 落库失败（残留孤儿行待恢复面收敛）"
                        );
                    }
                    tracing::warn!(
                        session_id = %session_id,
                        error = %e.message,
                        "attended durable claim 失败（降级为内存簿记，不阻断 run）"
                    );
                    return Ok(None);
                }
            }
        }
        tracing::warn!(
            session_id = %session_id,
            durable_run_id = %durable_run_id,
            "attended durable claim 排干超限，本 run 降级为内存簿记"
        );
        // 孤儿行收敛（评审 M-2，同前两路）：排干超限时本 run 仍 Queued——
        // request_cancel 直接转 Cancelled 终态，消掉假性 4002 与幽灵续跑
        if let Err(cancel_err) = self.store.request_cancel(&durable_run_id).await {
            tracing::warn!(
                durable_run_id = %durable_run_id,
                error = %cancel_err.message,
                "降级 request_cancel 落库失败（残留孤儿行待恢复面收敛）"
            );
        }
        Ok(None)
    }

    /// 他人过期 run 交接（backlog 满员/缺席时按 attempt 分流，F-1 同族收口）：
    /// 本 claim 仍有剩余 attempt（record.attempt < max_attempts）→ 裸放弃（租约
    /// 到期后可被恢复面正常再认领）；已烧尽（attempt >= max_attempts）→ **显式
    /// 收口 Cancelled**——裸放弃在租约到期后会被框架 claim 的 EXHAUST 分支静默
    /// 判死（Failed 终态无 SSE 无终态行无日志），显式终态优于静默判死。
    async fn hand_off(&self, claimed: ClaimedRun) {
        let bounced = match &self.backlog {
            Some(tx) => match tx.send(claimed) {
                Ok(()) => return,
                Err(bounced) => {
                    tracing::warn!("attended 恢复交接通道已关闭，交接失败");
                    bounced.0
                }
            },
            None => claimed,
        };
        if bounced.record.attempt >= bounced.record.max_attempts {
            tracing::warn!(
                durable_run_id = %bounced.record.run_id,
                attempt = bounced.record.attempt,
                max_attempts = bounced.record.max_attempts,
                "交接失败且 attempt 已烧尽，显式收口 Cancelled（防 EXHAUST 静默判死，F-1）"
            );
            self.finish(&bounced, adk_core::run_store::RunOutcome::Cancelled)
                .await;
        } else {
            tracing::warn!(
                durable_run_id = %bounced.record.run_id,
                attempt = bounced.record.attempt,
                max_attempts = bounced.record.max_attempts,
                "交接失败（attempt 未烧尽），裸放弃——租约到期后恢复面可再认领"
            );
        }
    }

    /// guard 残留等待（评审 B-1 修复·持有等待形态，恢复面消费）：claim 已发生
    /// （attempt 已计一次）——会话 guard 仍被旧节点残留持有期间**不放弃 claim**
    /// （放弃即重复 claim 再烧 attempt，缺省 60s 租约 ≪ 600s guard 残留下两次
    /// claim 就烧尽 max_attempts 把 crash 残留 run 静默判死）。改为持有等待：
    /// 按 lease_ttl 心跳续租该 claim，轮询等 guard 翻 false 后返回 true（零增量
    /// attempt 损耗）。
    ///
    /// `wait_cap` 到期仍被持有则**显式收口 Cancelled 并返回 false**（F-1 修复：
    /// 裸放弃不成立——框架 claim 对 `attempt >= max_attempts && 租约过期` 的行走
    /// EXHAUST 静默转 Failed 终态，无 SSE 无终态行无日志，旧注释「到期后行可再
    /// 认领自愈」与实现事实矛盾）。stale epoch（他节点已接管本 claim）同样返回
    /// false——此时收口 finish 被 fencing 拒绝（no-op），行归新主续跑，语义自洽。
    ///
    /// `wait_cap` 由调用方给（生产 = `[ha].session_lease_ttl_secs` + 60s 裕量；
    /// 测试传小值）。
    pub async fn hold_until_guard_release(
        &self,
        leases: &dyn crate::deps::SessionLease,
        claimed: &ClaimedRun,
        session_id: Uuid,
        wait_cap: Duration,
    ) -> bool {
        let started = std::time::Instant::now();
        let poll = (self.lease_ttl / 3).max(Duration::from_millis(50));
        loop {
            if !leases.is_held(session_id).await {
                return true; // guard 已释，可进 resume
            }
            if started.elapsed() >= wait_cap {
                tracing::warn!(
                    session = %session_id,
                    durable_run_id = %claimed.record.run_id,
                    waited_ms = started.elapsed().as_millis() as u64,
                    "guard 残留等待超限，显式收口 Cancelled（裸放弃会被框架 EXHAUST 静默判死，F-1）"
                );
                self.finish(claimed, adk_core::run_store::RunOutcome::Cancelled)
                    .await;
                return false;
            }
            // claim 租约续期（等待期可能超过 ttl——过期会被他人抢走导致本次
            // 等待作废）；stale epoch = 他节点已接管本 claim，放弃。
            match self
                .store
                .heartbeat(&claimed.record.run_id, claimed.epoch, self.lease_ttl)
                .await
            {
                Ok(_) => {}
                Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE => {
                    tracing::warn!(
                        durable_run_id = %claimed.record.run_id,
                        "等待期 claim 被他节点接管（stale epoch），放弃本次"
                    );
                    return false;
                }
                Err(e) => {
                    // 瞬时存储错误：ttl 头寸覆盖数拍，下拍重试
                    tracing::warn!(
                        durable_run_id = %claimed.record.run_id,
                        error = %e.message,
                        "等待期心跳失败（下拍重试）"
                    );
                }
            }
            tokio::time::sleep(poll).await;
        }
    }

    /// 进展前 checkpoint（框架语义：先落引用再动会话）。
    pub async fn checkpoint_session(
        &self,
        claim: &ClaimedRun,
        session_id: Uuid,
        invocation_id: &str,
    ) {
        let checkpoint = RunCheckpointRef::Session {
            session_id: session_id.to_string(),
            invocation_id: Some(invocation_id.to_string()),
        };
        if let Err(e) = self
            .store
            .set_checkpoint(&claim.record.run_id, claim.epoch, checkpoint)
            .await
        {
            tracing::warn!(
                durable_run_id = %claim.record.run_id,
                error = %e.message,
                "attended durable checkpoint 落库失败（续跑退化为从头重放输入）"
            );
        }
    }

    /// 执行中心跳任务（ttl/3 周期续租）：返回句柄（收尾取消 + 失联/取消旗标）。
    /// 心跳 cancel_requested=true 或 stale epoch（租约被他节点接管）→ 置 `lost`
    /// 并退出（F-3：run 侧 lost watcher 轮询消费该旗标触发本地 interrupt 收流
    /// ——跨节点取消对存活 run 生效；stale 后 finish 被 fencing 拒绝——旧主不得
    /// 覆盖新主，正是 fencing 语义）。
    pub fn spawn_heartbeat(&self, claim: &ClaimedRun) -> HeartbeatHandle {
        let store = Arc::clone(&self.store);
        let run_id = claim.record.run_id.clone();
        let epoch = claim.epoch;
        let ttl = self.lease_ttl;
        let interval = ttl / 3;
        let stop = CancellationToken::new();
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = HeartbeatHandle {
            stop: stop.clone(),
            lost: Arc::clone(&lost),
        };
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await; // interval 首拍立即返回，跳过
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = ticker.tick() => {
                        match store.heartbeat(&run_id, epoch, ttl).await {
                            // true = cancel_requested：置旗标退出（本地取消已由
                            // cancel 端点同步触发；此处只确认 durable 侧语义）
                            Ok(true) => {
                                tracing::info!(durable_run_id = %run_id, "心跳见取消请求");
                                lost.store(true, std::sync::atomic::Ordering::SeqCst);
                                return;
                            }
                            Ok(false) => {}
                            Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE => {
                                tracing::warn!(
                                    durable_run_id = %run_id,
                                    "租约已被他节点接管（stale epoch），停止心跳；finish 将被 fencing 拒绝"
                                );
                                lost.store(true, std::sync::atomic::Ordering::SeqCst);
                                return;
                            }
                            Err(e) => {
                                // 瞬时存储错误：下拍重试；连续失联由 TTL 过期兜底
                                //（他节点接管后本节点心跳转 stale epoch 分支）
                                tracing::warn!(durable_run_id = %run_id, error = %e.message, "心跳失败（下拍重试）");
                            }
                        }
                    }
                }
            }
        });
        handle
    }

    /// 收尾落库（run_locked 终态统一出口）：Completed/Failed{retryable:false}/
    /// Cancelled。fencing 拒绝（stale epoch）只 warn——旧主不得覆盖新主。
    pub async fn finish(&self, claim: &ClaimedRun, outcome: RunOutcome) {
        if let Err(e) = self
            .store
            .finish(&claim.record.run_id, claim.epoch, outcome)
            .await
        {
            tracing::warn!(
                durable_run_id = %claim.record.run_id,
                error = %e.message,
                "attended durable finish 失败（run 留待租约过期恢复路径收敛）"
            );
        }
    }

    /// 取消落库（cancel 面调用）：执行节点存活时心跳可见并协作取消；执行节点
    /// 已死时防"他节点把已取消 run 续跑起来"。
    pub async fn request_cancel(&self, durable_run_id: &str) {
        if let Err(e) = self.store.request_cancel(durable_run_id).await {
            tracing::warn!(
                durable_run_id = %durable_run_id,
                error = %e.message,
                "attended durable request_cancel 失败（取消不落库，恢复路径可能续跑已取消 run）"
            );
        }
    }
}

/// 心跳任务句柄：收尾取消；`lost` = 心跳见 cancel_requested 或 stale epoch
///（F-3：run 侧 lost watcher 轮询消费，触发本地 interrupt 收流——跨节点取消
/// 对存活 run 生效）。
pub struct HeartbeatHandle {
    stop: CancellationToken,
    lost: Arc<std::sync::atomic::AtomicBool>,
}

impl HeartbeatHandle {
    /// 停止心跳任务（run 收尾必调——不停止会以 stale epoch 告警噪音退出）。
    pub fn stop(&self) {
        self.stop.cancel();
    }

    pub fn lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// lost 旗标本体（F-3：lost watcher 后台任务的 'static 捕获面——轮询此
    /// AtomicBool 触发本地 interrupt 收流）。
    pub(crate) fn lost_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.lost)
    }
}

/// durable run 输入 JSON → RunInput 复原（恢复 worker 续跑用）：
/// messages 复原（F-4：D0/D1 崩溃窗「enqueue→claim→装配→pump 首拍」用户行尚未
/// 落库，恢复面据此检测补发用户 turn——执行中接管（D2）时 Runner 已把用户行落
/// transcript，resume 侧按「入队时刻起会话无 user 行」判定不补发）；
/// attachments 不复原（原始字节不入 durable input JSON——行体积面；与
/// persist_user_turn_on_failure 纯文本降级同口径）；run_id/trace_id/
/// model_override/thinking 复原——transcript 生命周期行与 SSE 终态引用原
/// run_id（UI 侧同一 run 延续）。
pub fn restore_run_input(record: &adk_core::run_store::RunRecord) -> Option<RunInput> {
    let stored = record.input.as_object()?;
    let messages = stored
        .get("messages")
        .and_then(|v| serde_json::from_value::<Vec<wire::dto::RunMessage>>(v.clone()).ok())
        .unwrap_or_default();
    Some(RunInput {
        run_id: stored.get("run_id")?.as_str()?.to_string(),
        trace_id: stored
            .get("trace_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        messages,
        attachments: Vec::new(),
        model_override: stored
            .get("model_override")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok()),
        thinking: stored
            .get("thinking")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}
