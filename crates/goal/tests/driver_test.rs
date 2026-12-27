//! scheduler 驱动循环行为测试（临时文件 SQLite 双 store，不触网）。
use std::sync::Arc;
use std::time::Duration;

use adk_core::run_store::{InMemoryRunStore, NewRun};
use adk_core::{DurableRunStore, ScheduleStore};
use adk_core::{MissedFirePolicy, ScheduleSpec};
use chrono::Utc;
use goal::scheduler::{SchedulerDriver, SchedulerDriverConfig};

/// 夹具：临时文件 SqliteScheduleStore + InMemoryRunStore。
async fn fixture() -> (Arc<dyn ScheduleStore>, Arc<dyn DurableRunStore>, String) {
    let file = std::env::temp_dir().join(format!("adk-sched-{}.db", uuid::Uuid::now_v7().simple()));
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let schedules = Arc::new(
        adk_session::SqliteScheduleStore::new(&dsn)
            .await
            .unwrap_or_else(|e| panic!("schedule store 构造失败: {e}")),
    );
    schedules
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("schedule store migrate 失败: {e}"));
    (schedules, Arc::new(InMemoryRunStore::new()), dsn)
}

fn driver(schedules: Arc<dyn ScheduleStore>, runs: Arc<dyn DurableRunStore>) -> SchedulerDriver {
    SchedulerDriver::new(
        schedules,
        runs,
        SchedulerDriverConfig::new("tasks", Duration::from_millis(50), 3),
    )
}

/// 构造一条每 50ms 触发的 schedule（next_fire_at = 过去 → due）。
fn every_schedule(
    id: &str,
    period_ms: u64,
    next_fire_at: chrono::DateTime<chrono::Utc>,
) -> adk_core::Schedule {
    adk_core::Schedule::new(
        id,
        ScheduleSpec::Every(Duration::from_millis(period_ms)),
        NewRun::new(
            "tasks",
            "app",
            "user",
            "目标会话",
            serde_json::json!({"k": "v"}),
        ),
        MissedFirePolicy::FireOnce,
    )
    .with_next_fire_at(next_fire_at)
}

#[tokio::test]
async fn interval_due_enqueues_once_with_idempotency() {
    let (schedules, runs, _dsn) = fixture().await;
    let drv = driver(schedules.clone(), runs.clone());
    let now = Utc::now();
    schedules
        .upsert(every_schedule(
            "s-every",
            50,
            now - chrono::Duration::seconds(1),
        ))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));

    let report = drv
        .tick(now)
        .await
        .unwrap_or_else(|e| panic!("tick 失败: {e}"));
    assert_eq!(report.enqueued, 1, "到期触发一次 enqueue：{report:?}");

    // 幂等键防重复 + FireOnce 追补节奏：Every(50ms) 窗口内每轮补最新一条
    //（第二轮 next_fire_at 已推进但仍有未追补的过期 fire）
    let report2 = drv
        .tick(now + chrono::Duration::seconds(10))
        .await
        .unwrap_or_else(|e| panic!("第二次 tick 失败: {e}"));
    assert_eq!(
        report2.enqueued, 1,
        "FireOnce 每轮恰好补一条（追补而非全补）：{report2:?}"
    );
}

#[tokio::test]
async fn queue_overridden_to_configured_tasks() {
    let (schedules, runs, _dsn) = fixture().await;
    let drv = driver(schedules.clone(), runs.clone());
    let now = Utc::now();
    schedules
        .upsert(every_schedule(
            "s-q",
            50,
            now - chrono::Duration::seconds(1),
        ))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    drv.tick(now)
        .await
        .unwrap_or_else(|e| panic!("tick 失败: {e}"));
    // InMemoryRunStore 无 list 全量接口——经 claim("tasks") 断言队列覆盖：
    let claimed = runs
        .claim("tasks", "worker-verify", Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("claim 失败: {e}"));
    assert!(
        claimed.is_some(),
        "run 必须落在配置队列（中性 tasks）供 worker claim"
    );
}

#[tokio::test]
async fn catch_up_caps_backfill() {
    let (schedules, runs, _dsn) = fixture().await;
    // CatchUp(3)：30 分钟未触发、每 10 分钟一次 → 3 个过期 fire 全补，第 4 个以后截断
    let long_ago = Utc::now() - chrono::Duration::minutes(30);
    schedules
        .upsert(
            adk_core::Schedule::new(
                "s-catchup",
                ScheduleSpec::Every(Duration::from_secs(600)),
                NewRun::new("tasks", "app", "user", "目标会话", serde_json::json!({})),
                MissedFirePolicy::CatchUp(3),
            )
            .with_next_fire_at(long_ago),
        )
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let drv = driver(schedules.clone(), runs.clone());
    let report = drv
        .tick(Utc::now())
        .await
        .unwrap_or_else(|e| panic!("tick 失败: {e}"));
    assert_eq!(
        report.enqueued, 3,
        "CatchUp(3) 补跑上限 3 条（实际 {report:?}）"
    );
}

#[tokio::test]
async fn skip_policy_expires_grace() {
    let (schedules, runs, _dsn) = fixture().await;
    // Skip + grace 60s：due_at 非整周期对齐（最新 occurrence 超 grace）→ 0 fire
    let long_ago = Utc::now() - chrono::Duration::hours(2) - chrono::Duration::minutes(5);
    schedules
        .upsert(
            adk_core::Schedule::new(
                "s-skip",
                ScheduleSpec::Every(Duration::from_secs(600)),
                NewRun::new("tasks", "app", "user", "目标会话", serde_json::json!({})),
                MissedFirePolicy::Skip,
            )
            .with_next_fire_at(long_ago),
        )
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let drv = driver(schedules.clone(), runs.clone());
    let report = drv
        .tick(Utc::now())
        .await
        .unwrap_or_else(|e| panic!("tick 失败: {e}"));
    assert_eq!(
        report.enqueued, 0,
        "Skip 策略过期超 grace 不补跑：{report:?}"
    );
}

#[tokio::test]
async fn paused_schedule_never_due() {
    let (schedules, runs, _dsn) = fixture().await;
    schedules
        .upsert(
            adk_core::Schedule::new(
                "s-paused",
                ScheduleSpec::Every(Duration::from_secs(1)),
                NewRun::new("tasks", "app", "user", "目标会话", serde_json::json!({})),
                MissedFirePolicy::FireOnce,
            )
            .with_next_fire_at(Utc::now() - chrono::Duration::seconds(5))
            .with_paused(true),
        )
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let drv = driver(schedules.clone(), runs.clone());
    let report = drv
        .tick(Utc::now())
        .await
        .unwrap_or_else(|e| panic!("tick 失败: {e}"));
    assert_eq!(report.due_count, 0, "paused 永不 due：{report:?}");
    assert_eq!(report.enqueued, 0);
}

#[tokio::test]
async fn concurrent_ticks_no_duplicate_enqueue() {
    // 双驱动并发 tick（多副本模拟）：幂等键防重复——store 内每 fire 恰一条
    let (schedules, runs, _dsn) = fixture().await;
    let now = Utc::now();
    schedules
        .upsert(every_schedule(
            "s-conc",
            600_000,
            now - chrono::Duration::seconds(1),
        ))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let drv_a = driver(schedules.clone(), runs.clone());
    let drv_b = driver(schedules.clone(), runs.clone());
    let (ra, rb) = tokio::join!(drv_a.tick(now), drv_b.tick(now));
    let total = ra.unwrap_or_else(|e| panic!("a 失败: {e}")).enqueued
        + rb.unwrap_or_else(|e| panic!("b 失败: {e}")).enqueued;
    // 两个驱动都 plan 到同 fire：幂等键冲突使 store 内仅一条，计数可能双计——
    // 关键断言是 store 侧唯一性：
    let claimed_a = runs
        .claim("tasks", "w-a", Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("claim a 失败: {e}"));
    let claimed_b = runs
        .claim("tasks", "w-b", Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("claim b 失败: {e}"));
    assert!(
        claimed_a.is_some() && claimed_b.is_none(),
        "同 fire 幂等键防重：store 内恰一条（a={claimed_a:?} b={claimed_b:?}）"
    );
    let _ = total;
}

#[tokio::test]
async fn run_loop_exits_promptly_on_shutdown() {
    let (schedules, runs, _dsn) = fixture().await;
    let drv = Arc::new(driver(schedules, runs));
    let shutdown = tokio_util::sync::CancellationToken::new();
    let token = shutdown.clone();
    let handle = tokio::spawn(async move {
        drv.run_loop(token).await;
    });
    shutdown.cancel();
    let started = std::time::Instant::now();
    let _ = tokio::time::timeout(Duration::from_millis(500), handle).await;
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "shutdown 后 500ms 内必须退出"
    );
}
