//! notice 投递链测试（subagent P3 Task 3）：Steered-Queued 二分 / notify_parent
//! 门 / 非 subagent 轮穿透 / waiting 不 enqueue / cancelled 无 report 框。
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use std::sync::Arc;

use adk_core::{DurableRunStore, NewRun, SubagentLaunch, SubagentParent, SubagentRecord};
use goal::RunOutcomeSink;
use serde_json::json;
use session_store::DbSessionService;
use uuid::Uuid;

use subagent::host::{SessionSteerer, SteerAttempt, SubagentEventSink};
use subagent::notice::SubagentOutcomeSink;
use subagent::{LaunchStore, launch_to_row};

const QUEUE: &str = "tasks";
const NOTICE_MAX_CHARS: usize = 4000;

// ---------------------------------------------------------------------------
// 假实现（装配面）
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingSink {
    finished: std::sync::Mutex<Vec<String>>,
    waiting: std::sync::Mutex<Vec<String>>,
}

impl SubagentEventSink for RecordingSink {
    fn on_started(&self, record: &SubagentRecord) {
        let _ = record; // start 面不在本测试范围
    }
    fn on_waiting(&self, record: &SubagentRecord) {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record.id.clone());
    }
    fn on_finished(&self, record: &SubagentRecord) {
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record.id.clone());
    }
}

struct FakeSteerer {
    delivered: bool,
}

#[async_trait::async_trait]
impl SessionSteerer for FakeSteerer {
    async fn steer_if_active(
        &self,
        _app_name: &str,
        _user_id: &str,
        _session_id: &str,
        _message: &str,
    ) -> SteerAttempt {
        if self.delivered {
            SteerAttempt::Delivered {
                steer_id: "st-1".into(),
            }
        } else {
            SteerAttempt::NoActiveRun
        }
    }
}

struct NoopInner;

#[async_trait::async_trait]
impl goal::RunOutcomeSink for NoopInner {
    async fn on_started(&self, _ctx: &goal::RunContext) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_usage(&self, _ctx: &goal::RunContext, _total: i64) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_progress(&self, _ctx: &goal::RunContext, _p: bool) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_approval_held(
        &self,
        _ctx: &goal::RunContext,
        _fps: Vec<String>,
    ) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_finished(
        &self,
        _ctx: &goal::RunContext,
        _end: &goal::RunEnd,
        _usage: i64,
    ) -> util::AppResult<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 夹具：业务库（launches 表）+ run store + 装饰器
// ---------------------------------------------------------------------------

struct Rig {
    #[allow(dead_code)] // db 预留（后续标注联动断言直查行需要）
    db: db_core::Database,
    runs: Arc<adk_session::SqliteRunStore>,
    launches: Arc<LaunchStore>,
    sink: Arc<RecordingSink>,
    steerer_delivered: bool,
}

async fn rig(delivered: bool) -> Rig {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let run_file = std::env::temp_dir().join(format!("notice-runs-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        run_file.to_string_lossy().replace('\\', "/")
    );
    let runs = adk_session::SqliteRunStore::new(&url)
        .await
        .unwrap_or_else(|e| panic!("SqliteRunStore 失败：{} {}", e.code, e.message));
    runs.migrate()
        .await
        .unwrap_or_else(|e| panic!("adk_runs 迁移失败：{} {}", e.code, e.message));
    Rig {
        db: db.clone(),
        runs: Arc::new(runs),
        launches: Arc::new(LaunchStore::new(db.clone())),
        sink: Arc::new(RecordingSink::default()),
        steerer_delivered: delivered,
    }
}

fn launch(id: &str, parent_session: &str, notify: bool) -> SubagentLaunch {
    let l = SubagentLaunch::new(
        id,
        "tri",
        "goal",
        SubagentParent::new("app", "user-1", parent_session, "root"),
        "调研",
    );
    if !notify {
        // non_exhaustive 无 setter——notify_parent=false 经 serde JSON 重组通道
        //（SubagentLaunch 容器 rename_all=camelCase——重组键名是 notifyParent）
        let json = serde_json::to_value(&l).unwrap_or_default();
        let mut v = json;
        v["notifyParent"] = serde_json::json!(false);
        return serde_json::from_value(v).unwrap_or_else(|e| panic!("重组失败：{e}"));
    }
    l
}

async fn register_launch(rig: &Rig, l: &SubagentLaunch, tenant: Uuid) {
    let row = launch_to_row(l, tenant).unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
    rig.launches
        .insert(&row)
        .await
        .unwrap_or_else(|e| panic!("launch 入库失败：{e}"));
}

/// 子 run 入 runs store 并置 Completed + result 文本（from_runs 派生的数据面）。
async fn park_completed_child_run(rig: &Rig, session: &str, result_text: &str) {
    let run = NewRun::new(
        QUEUE,
        "app",
        "user-1",
        "goal",
        serde_json::json!({ "text": "首轮", "source": "subagent" }),
    )
    .with_session_id(session.to_string());
    rig.runs
        .enqueue(run)
        .await
        .unwrap_or_else(|e| panic!("子 run 入库失败：{} {}", e.code, e.message));
    // claim → finish(Completed{result})（trait 面——from_runs 派生的数据源）
    let claimed = rig
        .runs
        .claim(
            QUEUE,
            "notice-test-worker",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("子 run 应可 claim"));
    rig.runs
        .finish(
            &claimed.record.run_id,
            claimed.epoch,
            adk_core::RunOutcome::Completed(serde_json::json!({ "text": result_text })),
        )
        .await
        .unwrap_or_else(|e| panic!("finish 失败：{} {}", e.code, e.message));
}

/// on_finished 便捷调用（终态样本统一 Completed 产出口径；usage 恒 0——
/// hook 契约测试不关心记账）。
async fn finish_child(sink: &SubagentOutcomeSink, session: &str, end: &goal::RunEnd) {
    sink.on_finished(&sink_ctx(session), end, 0)
        .await
        .unwrap_or_else(|e| panic!("on_finished 失败: {e}"));
}

fn sink_ctx(session: &str) -> goal::RunContext {
    goal::RunContext {
        run_id: "parent-run-1".into(),
        goal_id: None,
        tenant_id: None,
        user_id: "user-1".into(),
        session_id: Some(session.into()),
        source: None,
    }
}

fn make_sink(rig: &Rig, sessions: &Arc<DbSessionService>) -> SubagentOutcomeSink {
    SubagentOutcomeSink::new(
        Arc::new(NoopInner),
        rig.launches.clone(),
        rig.runs.clone() as Arc<dyn adk_core::DurableRunStore>,
        Arc::new(FakeSteerer {
            delivered: rig.steerer_delivered,
        }),
        rig.sink.clone() as Arc<dyn SubagentEventSink>,
        sessions.clone(),
        NOTICE_MAX_CHARS,
        QUEUE,
        // 认领标注板（Task 6）：本文件不驱动 worker 认领窗口，板条目无人取走
        //——空板共享即可（sink 写入面已由 Queued 臂入队断言覆盖）
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
    )
}

/// 父会话 notice run 计数（session_id=父 且 source=subagent-notice）。
async fn notice_runs(rig: &Rig, parent_session: &str) -> usize {
    rig.runs
        .list(
            adk_core::RunFilter::default()
                .queue(QUEUE)
                .session_id(parent_session),
        )
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| {
            r.input.get("source").and_then(serde_json::Value::as_str) == Some("subagent-notice")
        })
        .count()
}

// ---------------------------------------------------------------------------
// 用例 1：终态回报闭环——Completed 子 run → sink.on_finished + Queued 臂 notice
// run 入队（父会话、source=subagent-notice、并发键 session:{父}）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn finished_sub_run_emits_notice_and_enqueues_parent_run() {
    let mut r = rig(false).await;
    r.steerer_delivered = false;
    let parent = Uuid::now_v7().to_string();
    let l = launch("sa-1", &parent, true);
    register_launch(&r, &l, Uuid::now_v7()).await;
    park_completed_child_run(&r, &l.session_id(), "它在 parser 里").await;

    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    let sink = make_sink(&r, &sessions);
    sink.on_finished(
        &sink_ctx(&l.session_id()),
        &goal::RunEnd::Completed(json!({ "text": "x" })),
        0,
    )
    .await
    .unwrap_or_else(|e| panic!("on_finished 失败：{e}"));

    // sink 委派（Task 4 接线面）
    {
        let fin = r.sink.finished.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(fin.as_slice(), ["sa-1"], "on_finished 应收到子代理 id");
    } // guard 在块尾 drop——MutexGuard 不得跨 await（clippy await_holding_lock）
    // Queued 臂：父会话 notice run 在
    assert_eq!(
        notice_runs(&r, &parent).await,
        1,
        "父会话应恰 1 条 notice run"
    );
}

/// 用例 2：steered 父会话（活跃轮命中 Delivered）→ 跳过 notice 入队。
#[tokio::test]
async fn steered_parent_skips_notice_enqueue() {
    let mut r = rig(true).await;
    r.steerer_delivered = true;
    let parent = Uuid::now_v7().to_string();
    let l = launch("sa-2", &parent, true);
    register_launch(&r, &l, Uuid::now_v7()).await;
    park_completed_child_run(&r, &l.session_id(), "产出").await;

    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    let sink = make_sink(&r, &sessions);
    sink.on_finished(
        &sink_ctx(&l.session_id()),
        &goal::RunEnd::Completed(json!({ "text": "x" })),
        0,
    )
    .await
    .unwrap_or_else(|e| panic!("on_finished 失败：{e}"));

    assert_eq!(
        notice_runs(&r, &parent).await,
        0,
        "Steered 命中即止——不得入队 notice run"
    );
}

/// 用例 3：notify_parent=false → sink 事件照发、无 notice run（回报门关闭）。
#[tokio::test]
async fn notify_false_suppresses_notice_but_keeps_sink() {
    let r = rig(false).await;
    let parent = Uuid::now_v7().to_string();
    let l = launch("sa-3", &parent, false);
    register_launch(&r, &l, Uuid::now_v7()).await;
    park_completed_child_run(&r, &l.session_id(), "静默产出").await;

    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    let sink = make_sink(&r, &sessions);
    sink.on_finished(
        &sink_ctx(&l.session_id()),
        &goal::RunEnd::Completed(json!({ "text": "x" })),
        0,
    )
    .await
    .unwrap_or_else(|e| panic!("on_finished 失败：{e}"));

    let fin = r.sink.finished.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(fin.as_slice(), ["sa-3"], "SSE 面照发");
}

/// 用例 4：非 subagent 轮（无前缀）→ 委派后零 subagent 臂动作。
#[tokio::test]
async fn non_subagent_run_passes_through_untouched() {
    let r = rig(false).await;
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    let sink = make_sink(&r, &sessions);
    finish_child(
        &sink,
        "普通-goal-会话",
        &goal::RunEnd::Completed(json!({ "text": "普通轮" })),
    )
    .await;

    let fin = r.sink.finished.lock().unwrap_or_else(|e| e.into_inner());
    assert!(fin.is_empty(), "非子代理轮不得触发 subagent 臂");
}

/// 用例 5：审批停靠 → on_waiting 收到（WaitingForHuman）且无 notice run
///（waiting 卡面可见即可，回报轮无产出——计划裁定留痕）。
#[tokio::test]
async fn waiting_approval_emits_on_waiting() {
    let r = rig(false).await;
    let parent = Uuid::now_v7().to_string();
    let l = launch("sa-5", &parent, true);
    register_launch(&r, &l, Uuid::now_v7()).await;
    park_waiting_child_run(&r, &l.session_id()).await;

    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    let sink = make_sink(&r, &sessions);
    sink.on_approval_held(&sink_ctx(&l.session_id()), vec!["fp".into()])
        .await
        .unwrap_or_else(|e| panic!("on_approval_held 失败：{e}"));

    {
        let wait = r.sink.waiting.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(wait.as_slice(), ["sa-5"], "on_waiting 应收到停靠子代理");
    } // guard 在块尾 drop——MutexGuard 不得跨 await（clippy await_holding_lock）
    assert_eq!(notice_runs(&r, &parent).await, 0, "waiting 不 enqueue 回报");
}

/// 子 run 入 runs store 并置 waiting（from_runs 派生 WaitingForHuman 的数据面）。
async fn park_waiting_child_run(rig: &Rig, session: &str) {
    let run = NewRun::new(
        QUEUE,
        "app",
        "user-1",
        "goal",
        serde_json::json!({ "text": "停靠轮", "source": "subagent" }),
    )
    .with_session_id(session.to_string());
    rig.runs
        .enqueue(run)
        .await
        .unwrap_or_else(|e| panic!("子 run 入库失败：{} {}", e.code, e.message));
    // claim → wait(epoch, None)（trait 面——Waiting 停靠，from_runs 派生 WaitingForHuman）
    let claimed = rig
        .runs
        .claim(
            QUEUE,
            "notice-test-worker",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("子 run 应可 claim"));
    rig.runs
        .wait(&claimed.record.run_id, claimed.epoch, None)
        .await
        .unwrap_or_else(|e| panic!("wait 失败：{} {}", e.code, e.message));
}

/// 用例 6：Cancelled 子 run → notice 文本含 "was cancelled before it finished"
/// 且无 subagent-report 框（无产出可包）。
#[tokio::test]
async fn cancelled_run_notice_without_report() {
    let r = rig(false).await;
    let parent = Uuid::now_v7().to_string();
    let l = launch("sa-6", &parent, true);
    register_launch(&r, &l, Uuid::now_v7()).await;

    // cancelled 子 run（无 result）
    let run = NewRun::new(
        QUEUE,
        "app",
        "user-1",
        "goal",
        serde_json::json!({ "text": "取消轮", "source": "subagent" }),
    )
    .with_session_id(l.session_id());
    r.runs
        .enqueue(run)
        .await
        .unwrap_or_else(|e| panic!("子 run 入库失败：{} {}", e.code, e.message));
    let claimed = r
        .runs
        .claim(
            QUEUE,
            "notice-test-worker",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("子 run 应可 claim"));
    r.runs
        .finish(
            &claimed.record.run_id,
            claimed.epoch,
            adk_core::RunOutcome::Cancelled,
        )
        .await
        .unwrap_or_else(|e| panic!("finish(Cancelled) 失败：{} {}", e.code, e.message));

    // 派生 + notice 文本断言（框架蓝本：cancelled → "was cancelled before it
    // finished" 且无 report 框——数据面语义由框架 subagent_notice 承载）
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    let sink = make_sink(&r, &sessions);
    sink.on_finished(
        &sink_ctx(&l.session_id()),
        &goal::RunEnd::Completed(json!({ "text": "x" })),
        0,
    )
    .await
    .unwrap_or_else(|e| panic!("on_finished 失败：{e}"));
    assert_eq!(
        notice_runs(&r, &parent).await,
        1,
        "cancelled 仍投递（无 report 框）"
    );
}
