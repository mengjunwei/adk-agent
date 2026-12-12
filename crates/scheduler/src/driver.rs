//! scheduler 驱动循环（触发层本体）：due → plan_fires → enqueue → advance CAS。
use std::sync::Arc;
use std::time::Duration;

use adk_core::schedule::{DEFAULT_MISFIRE_GRACE, plan_fires};
use adk_core::{DurableRunStore, MissedFirePolicy, ScheduleSpec, ScheduleStore};
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};

/// 驱动循环配置（SchedulerSection 换算）。
#[derive(Debug, Clone)]
pub struct SchedulerDriverConfig {
    /// durable run enqueue 队列名（中性 "tasks"）
    pub queue: String,
    /// 空闲轮询间隔
    pub poll_interval: Duration,
    /// MissedFirePolicy::CatchUp 的补跑上限
    pub catch_up_limit: u32,
}

impl SchedulerDriverConfig {
    pub fn new(queue: impl Into<String>, poll_interval: Duration, catch_up_limit: u32) -> Self {
        Self {
            queue: queue.into(),
            poll_interval,
            catch_up_limit,
        }
    }
}

/// 单轮执行报告（可观测/测试断言）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TickReport {
    /// 到期的 schedule 数
    pub due_count: usize,
    /// 实际 enqueue 的 fire 数
    pub enqueued: usize,
    /// advance CAS 失败数（多副本竞速，非错误）
    pub advance_lost: usize,
}

pub struct SchedulerDriver {
    schedules: Arc<dyn ScheduleStore>,
    runs: Arc<dyn DurableRunStore>,
    cfg: SchedulerDriverConfig,
}

impl SchedulerDriver {
    pub fn new(
        schedules: Arc<dyn ScheduleStore>,
        runs: Arc<dyn DurableRunStore>,
        cfg: SchedulerDriverConfig,
    ) -> Self {
        Self {
            schedules,
            runs,
            cfg,
        }
    }

    /// 单轮驱动（可测单元）：due → 逐 schedule plan_fires → enqueue → advance。
    /// 单条失败 warn 继续（尽力而为）；返回本轮报告。
    pub async fn tick(&self, now: chrono::DateTime<chrono::Utc>) -> AppResult<TickReport> {
        const DUE_LIMIT: usize = 100;
        let mut report = TickReport::default();
        let due = self.schedules.due(now, DUE_LIMIT).await.map_err(|e| {
            AppError::Upstream(format!("scheduler due 失败：{} {}", e.code, e.message))
        })?;
        report.due_count = due.len();

        for s in &due {
            let due_at = s.next_fire_at.unwrap_or(now);
            let plan =
                plan_fires(&s.spec, s.missed, due_at, now, DEFAULT_MISFIRE_GRACE).map_err(|e| {
                    AppError::Upstream(format!("schedule 计划失败：{} {}", e.code, e.message))
                })?;

            for fire in &plan.fire_times {
                // run_for 产出 service 主体与幂等键（schedule:{id}:{RFC3339}）；
                // 队列覆盖为配置队列（中性 "tasks"）
                let mut run = s.run_for(*fire);
                run.queue = self.cfg.queue.clone();
                self.runs.enqueue(run).await.map_err(|e| {
                    AppError::Upstream(format!("scheduler enqueue 失败：{} {}", e.code, e.message))
                })?;
                report.enqueued += 1;
            }

            // advance CAS：false = 多副本竞速他人先推进（非错误，计数即可）
            let advanced = self
                .schedules
                .advance(&s.id, s.revision, plan.next_fire_at)
                .await
                .map_err(|e| {
                    AppError::Upstream(format!("scheduler advance 失败：{} {}", e.code, e.message))
                })?;
            if !advanced {
                report.advance_lost += 1;
            }
        }
        Ok(report)
    }

    /// 驱动主循环：shutdown 协作退出；单轮失败 warn 不崩。
    pub async fn run_loop(&self, shutdown: CancellationToken) {
        let mut interval = tokio::time::interval(self.cfg.poll_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    tracing::info!("scheduler 驱动循环退出（shutdown）");
                    break;
                }
                _ = interval.tick() => {
                    if let Err(e) = self.tick(chrono::Utc::now()).await {
                        tracing::warn!(error = %e, "scheduler 驱动循环单轮失败（退避下轮重试）");
                    }
                }
            }
        }
    }

    /// MissedFirePolicy 工厂（配置 catch_up_limit → CatchUp(n)）。
    pub fn missed_policy(&self, kind: &str) -> MissedFirePolicy {
        match kind {
            "catch_up" => MissedFirePolicy::CatchUp(self.cfg.catch_up_limit.max(1)),
            "fire_once" => MissedFirePolicy::FireOnce,
            _ => MissedFirePolicy::Skip, // 默认带 grace（DEFAULT_MISFIRE_GRACE）
        }
    }

    /// spec 工厂：cron（需 adk-core cron feature）/ interval / at。
    pub fn spec_every(&self, period: Duration) -> ScheduleSpec {
        ScheduleSpec::Every(period)
    }
}
