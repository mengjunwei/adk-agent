//! Raft Leader 驱动的 singleton 周期任务（设计 §3.1/§0.2：不引入 apalis/cron，tokio
//! interval 自持；Leader 切换自动漂移——失去 Leader 立即停、重获重新起算）。
//! V1 注册任务：audit TTL 归档（main 现状 audit::AuditRecorderImpl::archive_session_events，
//! 装配处闭包包装）。
//! 二期前瞻（D9）：scheduler 驱动循环（adk-core::ScheduleStore）挂本 drive 的 Leader 位——
//! ScheduleStore advance revision CAS 保多副本安全，Leader 仅省轮询非正确性依赖；
//! apalis 永久否决。
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::watch;
use util::AppResult;

/// 周期任务本体：返回共享 future 的闭包（归档函数在装配处包装成此形态）。
pub type PeriodicJob = Arc<dyn Fn() -> BoxFuture<'static, AppResult<()>> + Send + Sync>;

pub struct JobSpec {
    pub name: &'static str,
    pub period: Duration,
    pub job: PeriodicJob,
}

/// Leader 判定源（RaftNode 实现之；测试用 Fake）。
pub trait LeadershipSource: Send + Sync {
    fn is_leader(&self) -> bool;
}

pub struct LeaderElectionDrive {
    source: Arc<dyn LeadershipSource>,
    jobs: Vec<JobSpec>,
    poll: Duration,
}

impl LeaderElectionDrive {
    pub fn new(source: Arc<dyn LeadershipSource>) -> Self {
        Self {
            source,
            jobs: Vec::new(),
            poll: Duration::from_millis(500),
        }
    }

    pub fn register(&mut self, spec: JobSpec) -> &mut Self {
        self.jobs.push(spec);
        self
    }

    /// 运行直到 shutdown 信号。仅 Leader 期间派发任务；执行失败记日志下轮重试（不中断）。
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> AppResult<()> {
        let mut next_due: Vec<Option<tokio::time::Instant>> = vec![None; self.jobs.len()];
        let mut ticker = tokio::time::interval(self.poll);
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    return Ok(());
                }
                _ = ticker.tick() => {
                    let leading = self.source.is_leader();
                    for (i, spec) in self.jobs.iter().enumerate() {
                        if !leading {
                            // 失去 Leader：重置起算（重获后立即跑一轮）
                            next_due[i] = None;
                            continue;
                        }
                        let now = tokio::time::Instant::now();
                        let due = next_due[i].unwrap_or(now);
                        if now < due {
                            continue;
                        }
                        next_due[i] = Some(now + spec.period);
                        let job = Arc::clone(&spec.job);
                        let name = spec.name;
                        tokio::spawn(async move {
                            if let Err(e) = job().await {
                                tracing::warn!(job = name, error = %e, "leader 周期任务执行失败（下轮重试）");
                            }
                        });
                    }
                }
            }
        }
    }
}
