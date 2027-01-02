//! blocking 派发等待臂（item 338：UX 336 批 2 后端根治——start_subagent 恒
//! blocking，Zed 同款 spawn_agent 语义）。
//!
//! ============ 语义 ============
//!
//! attended 父轮（queue = attended-native）调 start_subagent：host.start 在首轮
//! enqueue 后 **await 子 run 终态再返回**——工具回执携带子任务终答全文
//!（`SubagentRecord.result`，from_runs 从 `result.text` 派生），父 run 完成时点
//! =交付时点，终答进父上下文。对照锚点：Zed `spawn_agent_tool.rs:215`（工具
//! await 子代理整轮、终答即工具输出）。
//!
//! 等待三边界（全为降级返回，子任务一律不取消——D-4）：
//! - **超时**（D-3）：`min(blocking_timeout_secs, 父 run 剩余预算−安全余量)`；
//!   降级回执注明「转后台继续跑+进度可见」。父 run 预算估算锚 = `created_at`
//!   （enqueue ≤ claim——框架 run_timeout 是 claim 起算的固定 deadline，心跳
//!   只续租约；created_at 锚给出剩余**下界**，等待必在硬杀点前降级返回，宁早
//!   勿晚——越过硬杀点则工具 future 被连根 drop，父 run 直接 Failed 无回执，
//!   比降级差一档）。
//! - **停靠审批**（D-2）：子 run Waiting 且 checkpoint AwaitingApproval →
//!   降级返回（回执注明停靠审批+转后台），不悬挂不静默；批 1 前端「去处理」
//!   入口承接。普通 Waiting（Retry-After 退避等瞬态）不算停靠——继续等。
//! - **父轮取消**（D-4）：poll 父 run `cancel_requested`/`Cancelled`（store 侧
//!   信号——`SubagentStart` 不携带取消令牌，框架外部依赖不可改）；退出等待，
//!   子任务继续跑完，notice 链照常回报。
//!
//! 无人值守轮禁 blocking（D-5）：goal/scheduler 父轮（queue = "tasks"）占
//! GoalWorker 并发槽，子 run 同队列排队——worker 数耗尽时互等饿死；且父轮
//! 不可寻址/判别失败（runs 无非终态父 run）时一律按无人值守处理（安全方向：
//! 回退现状异步语义，零回归）。
//!
//! ============ notice 抑制（D-8） ============
//!
//! blocking 交付后父模型已在回执拿到终答，notice 链再投递会新开冗余确认轮。
//! [`BlockWaitRegistry`] 以子 run durable run_id 为键：host 进入等待即登记，
//! 交付路径**滞留条目**（防与 worker `on_finished` 臂的乱序竞态——检查先于
//! 释放的窗口会让已交付结果再投一轮），降级路径即时释放（此后子任务真完成时
//! notice 正常投递——回执已说明「转后台」，通知是补完故事）。键按 run_id 而
//! 非 subagent id：同子代理后续 follow-up run 的完成回报不受影响。
//!
//! 红线：本模块零写 board / pending_injections 通道；等待轮询只读 runs store。
use std::collections::HashSet;
use std::future::pending;
use std::sync::Mutex;
use std::time::Duration;

use adk_core::subagent::SubagentRecord;
use adk_core::{DurableRunStore, RunCheckpointRef, RunFilter, RunRecord, RunState};

/// blocking 等待轮询间隔（设计 §三.1 口径 300-500ms 取中）。
pub const BLOCKING_POLL_INTERVAL: Duration = Duration::from_millis(400);

/// 父 run 剩余预算的安全余量：心跳粒度（lease_ttl/3 ≈ 10s）+ 回执返回后父模型
/// 收尾（总结/下一步工具）所需时间。宁大勿小——余量不足时父 run 被框架
/// run_timeout 硬杀，降级回执整个丢失。
const WAIT_SAFETY_MARGIN: Duration = Duration::from_secs(30);

/// blocking 等待策略（装配处单点构造；测试可缩小时距加速）。
#[derive(Debug, Clone)]
pub struct BlockingConfig {
    /// attended 父轮队列名（= `agent::native_kernel::NATIVE_QUEUE`，server-core
    /// 装配透传——subagent crate 不依赖 agent crate，字符串经装配单源传递）。
    /// 父 run 队列等于此值才允许 blocking（D-5 无人值守禁 blocking 的判别键）。
    pub attended_queue: String,
    /// 父 attended run 单 attempt 超时（[ha] native_kernel_run_timeout_secs 口径，
    /// 默认 600s）——等待上限被它约束（run_timeout 联动，不悬挂）。
    pub parent_run_timeout: Duration,
    /// 自有等待上限（[subagent] blocking_timeout_secs；None = 0 不限）。
    pub own_ceiling: Option<Duration>,
    /// 等待轮询间隔。
    pub poll_interval: Duration,
}

impl Default for BlockingConfig {
    fn default() -> Self {
        Self {
            attended_queue: "attended-native".to_string(),
            parent_run_timeout: Duration::from_secs(600),
            own_ceiling: Some(Duration::from_secs(config::DEFAULT_BLOCKING_TIMEOUT_SECS)),
            poll_interval: BLOCKING_POLL_INTERVAL,
        }
    }
}

/// blocking 等待退出原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// 子 run 终态（Completed/Failed/Cancelled）——交付路径，回执携带终答/终态。
    Delivered,
    /// 等待超限（自有上限或父 run 剩余预算先到）——降级转后台。
    Timeout,
    /// 父 run 被取消（cancel_requested 打标或已终态 Cancelled）——退出等待，
    /// 子任务继续跑（D-4）。
    ParentCancelled,
    /// 子 run 停靠审批（Waiting + AwaitingApproval checkpoint）——降级转后台
    /// 等人处理（D-2）。
    ChildHeldForApproval,
}

/// notice 抑制登记簿（D-8；host 与 SubagentOutcomeSink 共享，装配处单点构造）。
/// 键 = 子 run durable run_id。Mutex 操作零 await（contains/insert/remove 即刻
/// 释放——不跨 await 点，await_holding_lock 红线）。
#[derive(Default)]
pub struct BlockWaitRegistry {
    inner: Mutex<HashSet<String>>,
}

impl BlockWaitRegistry {
    /// 空登记簿。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一条 blocking 等待（host 进入等待前调用；重复登记幂等——crash 重放
    /// 双发窗口）。
    pub fn begin(&self, child_run_id: impl Into<String>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(child_run_id.into());
    }

    /// 释放（降级退出路径）：此后该子 run 的完成 notice 正常投递。交付路径
    /// **不调用**——条目滞留进程内，堵住 worker on_finished 臂晚于 host 观察
    /// 终态到达的乱序竞态（检查先于释放 → 冗余 notice 轮）。
    pub fn release(&self, child_run_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(child_run_id);
    }

    /// 该子 run 是否处于 blocking 等待中或已经 blocking 交付（notice 抑制判定）。
    pub fn is_blocking(&self, child_run_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(child_run_id)
    }
}

/// 父会话当前活跃 run（blocking 判别 + 取消监听 + 预算估算的载体）。
/// 判别键收紧（评审 F-1）：只认 `attended_queue` 队列上 **Running**（或已打
/// cancel_requested）的 run——正在执行本工具调用的 run 必是 Running；排队的
/// notice run / goal 轮（共享 "tasks" 队列）与排队未 claim 的双发 run 一律
/// 不命中，否则排队 notice run 会抢走判别键令 attended 轮静默退异步。
/// 终态行一律排除（delta N-1）：框架 `finish(Cancelled)` 保留 cancel_requested
/// 标志——不排终态则历史取消行（尤其晚于活 run 入队时被 .rev() 先命中）会
/// 误判为活跃父轮写虚假降级文案。store 查询失败按 None 处理（安全向：异步
/// 派发），warn 留痕。
pub async fn active_parent_run(
    runs: &dyn DurableRunStore,
    parent_session_id: &str,
    attended_queue: &str,
) -> Option<RunRecord> {
    let all = match runs
        .list(
            RunFilter::default()
                .queue(attended_queue)
                .session_id(parent_session_id),
        )
        .await
    {
        Ok(all) => all,
        Err(error) => {
            tracing::warn!(
                error = %error,
                parent = parent_session_id,
                "父会话 run 查询失败——blocking 判别按无人值守处理（异步派发）"
            );
            return None;
        }
    };
    all.into_iter()
        .rev()
        .find(|r| !r.state.is_terminal() && (r.state == RunState::Running || r.cancel_requested))
}

/// F-3（评审低危）：超时/取消出口与子 run 完成同窗——截止触发后的现读已见
/// 终态时按**交付**处理（回执携带终答，不再追加「转后台」自相矛盾说明，
/// 抑制登记条目滞留堵住冗余 notice 轮）。交付/停靠出口不适用（交付本就是
/// 终态语义；停靠的 waitingForHuman 非终态）。
pub fn downgrade_to_delivered(outcome: WaitOutcome, record: &SubagentRecord) -> bool {
    !matches!(
        outcome,
        WaitOutcome::Delivered | WaitOutcome::ChildHeldForApproval
    ) && record.status.is_terminal()
}

/// 等待截止时长：`min(自有上限, 父 run 剩余预算 − 安全余量)`。
///
/// 父 run 剩余预算估算锚点 = `created_at`（评审 F-2）：框架 run_timeout 是
/// **claim 起算的固定 deadline**（worker.rs:1076 `tokio::time::timeout(timeout,
/// attempt)`——心跳只续租约不续 run_timeout），而 `created_at`（enqueue 时点）
/// ≤ claim 时点，故 `timeout − (now − created_at)` 对真实剩余是**下界**估计
/// ——宁早勿晚方向，等待必在硬杀点前降级返回；反观 `heartbeat_at` 锚会随
/// 心跳前移（claim+心跳周期漂移），派发晚于 claim+30s 的长任务场景系统性
/// 高估剩余、等待越过硬杀点→父轮 Failed 无回执+滞留登记吞 notice。代价是
/// 排队时间计入已耗时（排队长的 attended 轮会提前降级——安全向，降级回执+
/// notice 补报闭环）。无父 run 上下文（调用面不会发生——判别已前置）返回
/// 自有上限原值。
pub fn wait_deadline(
    cfg: &BlockingConfig,
    parent_run: Option<&RunRecord>,
    now: chrono::DateTime<chrono::Utc>,
) -> Duration {
    let own = cfg.own_ceiling;
    let parent_bound = parent_run.and_then(|run| {
        // 锚=created_at（≤ claim——硬杀点安全下界，见函数头注；heartbeat_at
        // 锚随心跳前移高估剩余越过硬杀点，评审 F-2 弃用）
        let budget_end =
            run.created_at + chrono::Duration::from_std(cfg.parent_run_timeout).ok()?;
        let remaining = (budget_end - now).to_std().unwrap_or(Duration::ZERO);
        // 剩余 − 余量；负值钳 0（调用方见 0 即刻降级——父 run 已近超时，等待
        // 只会白耗）
        Some(
            remaining
                .checked_sub(WAIT_SAFETY_MARGIN)
                .unwrap_or(Duration::ZERO),
        )
    });
    match (own, parent_bound) {
        (Some(own), Some(parent)) => own.min(parent),
        (Some(own), None) => own,
        (None, Some(parent)) => parent,
        (None, None) => Duration::ZERO,
    }
}

/// 等待子 run 终态/停靠/取消/超限（四出口见 [`WaitOutcome`]）。返回退出时刻的
/// 子会话 runs（登记序）供派生回执 record；降级出口同样现读（终态快照可信）。
///
/// 三竞争 future（tokio select!）：子终态 poll、父取消 poll、截止计时——取消
/// 信号经 store 侧 `cancel_requested`/`Cancelled` 传导（`SubagentStart` 不携带
/// 取消令牌，框架外部依赖不可改，设计 §一.1 硬约束）。
pub async fn wait_child_terminal(
    runs: &std::sync::Arc<dyn DurableRunStore>,
    child_session_id: &str,
    parent_run_id: Option<&str>,
    deadline: Duration,
    poll: Duration,
) -> (WaitOutcome, Vec<RunRecord>) {
    let child_store = runs.clone();
    let child_session = child_session_id.to_string();
    // 臂 1：子 run 终态 / 停靠审批 poll（停靠只认 AwaitingApproval checkpoint
    // ——普通 Waiting 含 Retry-After 退避瞬态，继续等）
    let child_poll = async move {
        loop {
            let current = child_store
                .list(RunFilter::default().session_id(&child_session))
                .await
                .unwrap_or_default();
            if let Some(latest) = current.last() {
                if latest.state.is_terminal() {
                    return (WaitOutcome::Delivered, current);
                }
                let held = matches!(
                    latest.checkpoint,
                    Some(RunCheckpointRef::AwaitingApproval { .. })
                ) && latest.state == RunState::Waiting;
                if held {
                    return (WaitOutcome::ChildHeldForApproval, current);
                }
            }
            tokio::time::sleep(poll).await;
        }
    };
    // 臂 2：父 run 取消 poll（cancel_requested 打标 → worker 下 checkpoint 收尾
    // 前即可感知；state 已 Cancelled 兜底）。无父 run id → 永不触发。
    let cancel_store = runs.clone();
    let cancel_poll = async move {
        if let Some(run_id) = parent_run_id {
            loop {
                if let Ok(Some(run)) = cancel_store.get(run_id).await
                    && (run.cancel_requested || run.state == RunState::Cancelled)
                {
                    break;
                }
                tokio::time::sleep(poll).await;
            }
        } else {
            pending::<()>().await;
        }
    };
    let (outcome, child_runs) = tokio::select! {
        pair = child_poll => pair,
        () = cancel_poll => {
            let fresh = runs
                .list(RunFilter::default().session_id(child_session_id))
                .await
                .unwrap_or_default();
            (WaitOutcome::ParentCancelled, fresh)
        }
        () = tokio::time::sleep(deadline) => {
            let fresh = runs
                .list(RunFilter::default().session_id(child_session_id))
                .await
                .unwrap_or_default();
            (WaitOutcome::Timeout, fresh)
        }
    };
    (outcome, child_runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{NewRun, RunState};
    use chrono::Utc;

    fn cfg_with(own: Option<u64>) -> BlockingConfig {
        BlockingConfig {
            own_ceiling: own.map(Duration::from_secs),
            ..BlockingConfig::default()
        }
    }

    /// 测试父 run（store 侧 queued 构造后改写状态——RunRecord 全 pub 字段）。
    /// `created_before_now_secs` 回拨 created_at（enqueue 锚——F-2 判别的锚点）；
    /// heartbeat 恒 = created_at（刚 claim 未心跳的形态——心跳前移是旧锚缺陷，
    /// 新锚不再消费该字段）。
    fn parent_run(created_before_now_secs: i64, now: chrono::DateTime<chrono::Utc>) -> RunRecord {
        let new = NewRun::new("q", "app", "user", "agent", serde_json::Value::Null)
            .with_session_id("parent-session");
        let anchor = now - chrono::Duration::seconds(created_before_now_secs);
        let mut run = RunRecord::queued("parent-run-1", new, anchor);
        run.state = RunState::Running;
        run.heartbeat_at = Some(anchor);
        run
    }

    /// 截止取 min：自有上限与父预算小值收敛；父预算扣安全余量。
    #[test]
    fn deadline_takes_minimum_and_subtracts_margin() {
        let cfg = cfg_with(Some(600));
        let now = Utc::now();
        // created = now：父剩余 = 600 − 30（余量）= 570 < 自有 600 → 取 570
        let run = parent_run(0, now);
        let d = wait_deadline(&cfg, Some(&run), now);
        assert_eq!(d, Duration::from_secs(570));
        // 自有上限更小 → 取自有
        let d = wait_deadline(&cfg_with(Some(60)), Some(&run), now);
        assert_eq!(d, Duration::from_secs(60));
        // 0 = 不限自有 → 只受父约束
        let d = wait_deadline(&cfg_with(None), Some(&run), now);
        assert_eq!(d, Duration::from_secs(570));
    }

    /// F-2 判别测试：派发晚于 claim（父 run 已耗 300s，心跳仍新鲜——旧
    /// heartbeat_at 锚会给出 570s 越过硬杀点）。created_at 锚 → 600−300−30
    /// = 270s ≤ 真实剩余 300s（claim 起算）——不越框架硬杀点。
    #[test]
    fn deadline_uses_enqueue_anchor_and_stays_inside_kill_point_when_dispatch_late() {
        let cfg = cfg_with(Some(600));
        let now = Utc::now();
        let mut run = parent_run(300, now);
        // 心跳新鲜（claim 后持续续期）——旧锚在此会算出 600−0−30=570s（越界）
        run.heartbeat_at = Some(now);
        let d = wait_deadline(&cfg, Some(&run), now);
        assert_eq!(d, Duration::from_secs(270), "created_at 锚：600−300−30");
        assert!(
            d <= Duration::from_secs(300),
            "等待截止必须 ≤ 真实剩余（claim+600 硬杀点起算的 300s）"
        );
    }

    /// F-2 判别测试（极端）：派发晚于 claim+570s（父 run 距硬杀点仅 30s 内）
    /// → 截止 0 即刻降级——等待绝不越过硬杀点（旧锚会给出 ~570s 白等被杀）。
    #[test]
    fn deadline_zero_when_kill_point_imminent_despite_fresh_heartbeat() {
        let cfg = cfg_with(Some(600));
        let now = Utc::now();
        let mut run = parent_run(580, now);
        run.heartbeat_at = Some(now); // 心跳新鲜——旧锚会误判剩余充足
        let d = wait_deadline(&cfg, Some(&run), now);
        assert_eq!(d, Duration::ZERO, "硬杀点 30s 余量窗内 → 即刻降级");
    }

    /// 父 run 已耗尽预算（created_at 锚 + 超时已过）→ 截止 0（即刻降级）。
    #[test]
    fn deadline_zero_when_parent_budget_spent() {
        let cfg = cfg_with(Some(600));
        let now = Utc::now();
        let run = parent_run(700, now);
        let d = wait_deadline(&cfg, Some(&run), now);
        assert_eq!(d, Duration::ZERO);
    }

    /// 无父 run 上下文 → 退自有上限（含 None 归零）。
    #[test]
    fn deadline_without_parent_run_falls_back_to_own() {
        let now = Utc::now();
        assert_eq!(
            wait_deadline(&cfg_with(Some(120)), None, now),
            Duration::from_secs(120)
        );
        assert_eq!(wait_deadline(&cfg_with(None), None, now), Duration::ZERO);
    }

    /// F-3 测试 record 构造（from_runs 派生——non_exhaustive 不可直构；状态由
    /// latest run state 映射）。
    fn record_of(state: RunState, checkpoint: Option<RunCheckpointRef>) -> SubagentRecord {
        let launch = adk_core::SubagentLaunch::new(
            "sa-1",
            "n",
            "root",
            adk_core::SubagentParent::new("app", "u", "s", "lead"),
            "task",
        );
        let new = NewRun::new("tasks", "app", "u", "root", serde_json::Value::Null)
            .with_session_id("subagent-sa-1");
        let mut run = RunRecord::queued("child-run-1", new, Utc::now());
        run.state = state;
        run.checkpoint = checkpoint;
        SubagentRecord::from_runs(&launch, &[run]).unwrap_or_else(|| panic!("派生失败"))
    }

    /// F-3：超时/取消出口与完成同窗（现读已见终态）→ 按交付处理；交付/停靠
    /// 出口不适用；非终态降级照旧。
    #[test]
    fn downgrade_to_delivered_only_for_terminal_snapshot_on_degrade_arms() {
        let completed = record_of(RunState::Completed, None);
        let running = record_of(RunState::Running, None);
        let held = record_of(
            RunState::Waiting,
            Some(RunCheckpointRef::AwaitingApproval {
                session_id: "subagent-sa-1".into(),
                invocation_id: None,
                fingerprints: vec![],
                expires_at: None,
            }),
        );

        // 超时 × 现读已 Completed → 交付（无自相矛盾「转后台」说明）
        assert!(downgrade_to_delivered(WaitOutcome::Timeout, &completed));
        // 父取消 × 现读已终态（子恰好同时取消/完成）→ 交付
        assert!(downgrade_to_delivered(
            WaitOutcome::ParentCancelled,
            &completed
        ));
        // 超时 × 仍在途 → 照旧降级
        assert!(!downgrade_to_delivered(WaitOutcome::Timeout, &running));
        // 父取消 × 仍在途 → 照旧降级（D-4 转后台说明）
        assert!(!downgrade_to_delivered(
            WaitOutcome::ParentCancelled,
            &running
        ));
        // 停靠出口（waitingForHuman 非终态）不适用
        assert!(!downgrade_to_delivered(
            WaitOutcome::ChildHeldForApproval,
            &held
        ));
        // 交付出口恒不适用
        assert!(!downgrade_to_delivered(WaitOutcome::Delivered, &completed));
    }

    /// 登记簿：begin 幂等 / release 解除 / is_blocking 判定；交付滞留语义由
    /// host 侧「不调用 release」承担（此处只验原语）。
    #[test]
    fn registry_begin_release_is_blocking() {
        let reg = BlockWaitRegistry::new();
        assert!(!reg.is_blocking("run-1"));
        reg.begin("run-1");
        reg.begin("run-1"); // 幂等
        assert!(reg.is_blocking("run-1"));
        reg.release("run-1");
        assert!(!reg.is_blocking("run-1"));
        // 其他键互不干扰
        reg.begin("run-2");
        assert!(reg.is_blocking("run-2"));
        assert!(!reg.is_blocking("run-1"));
    }
}
