//! LeaderElectionDrive 测试。
//! 【适配说明】brief 原用 tokio start_paused 虚拟时钟——需为 workspace tokio 开启
//! "test-util" feature（全局影响面），故改用真实时钟：sleep 时长（600ms）大于 drive
//! 的 poll 间隔（500ms），保证每个等待窗口内 ticker 至少 tick 一次。
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use consensus::JobSpec;
use consensus::LeaderElectionDrive;
use consensus::LeadershipSource;
use tokio::sync::watch;

struct FakeSource(AtomicBool);

impl LeadershipSource for FakeSource {
    fn is_leader(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

fn counter_job(counter: &Arc<AtomicUsize>) -> JobSpec {
    let c = Arc::clone(counter);
    JobSpec {
        name: "count-job",
        period: Duration::from_millis(10),
        job: Arc::new(move || {
            let c = Arc::clone(&c);
            Box::pin(async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }),
    }
}

#[tokio::test]
async fn drive_runs_only_when_leader() {
    let source = Arc::new(FakeSource(AtomicBool::new(false)));
    let counter = Arc::new(AtomicUsize::new(0));
    let mut drive = LeaderElectionDrive::new(Arc::clone(&source) as Arc<dyn LeadershipSource>);
    drive.register(counter_job(&counter));
    let (tx, rx) = watch::channel(false);
    let handle = tokio::spawn(drive.run(rx));
    // 非 Leader 期间（600ms > poll 500ms，ticker 至少 tick 一次）
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "非 Leader 期间不得执行任务"
    );
    source.0.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        counter.load(Ordering::SeqCst) >= 1,
        "成为 Leader 后任务按周期执行"
    );
    let _ = tx.send(true);
    let _ = handle.await;
}

#[tokio::test]
async fn drive_stops_when_leadership_lost() {
    let source = Arc::new(FakeSource(AtomicBool::new(true)));
    let counter = Arc::new(AtomicUsize::new(0));
    let mut drive = LeaderElectionDrive::new(Arc::clone(&source) as Arc<dyn LeadershipSource>);
    drive.register(counter_job(&counter));
    let (tx, rx) = watch::channel(false);
    let handle = tokio::spawn(drive.run(rx));
    tokio::time::sleep(Duration::from_millis(600)).await;
    let ran = counter.load(Ordering::SeqCst);
    assert!(ran >= 1);
    source.0.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let after = counter.load(Ordering::SeqCst);
    assert_eq!(after, ran, "失去 Leader 后任务必须立即停止派发");
    let _ = tx.send(true);
    let _ = handle.await;
}
