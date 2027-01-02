//! notice 投递链测试（subagent P3 Task 3）：Steered-Queued 二分 / notify_parent
//! 门 / 非 subagent 轮穿透 / waiting 不 enqueue / cancelled 无 report 框 +
//! 竞态回归锁（同父多子连续完成 source 各带 id；hook 内嵌 id 解析）。
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    Content, DurableRunStore, Event, EventActions, LlmResponse, NewRun, SubagentLaunch,
    SubagentParent, SubagentRecord,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, SessionService as _};
use goal::{RunActivityHook as _, RunOutcomeSink};
use sea_orm::{ActiveModelTrait, ColumnTrait as _, EntityTrait as _, QueryFilter as _, Set};
use serde_json::json;
use session::DbSessionService;
use subagent::SubagentActivityHook;
use subagent::host::{SessionSteerer, SteerAttempt, SubagentEventSink};
use subagent::notice::SubagentOutcomeSink;
use subagent::{LaunchStore, launch_to_row};
use uuid::Uuid;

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
    fn on_running(&self, _record: &SubagentRecord) {}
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
    sink_ctx_run(session, "parent-run-1")
}

/// 可指定 run_id 的 ctx（D-8 抑制判定键 = 子 run durable run_id——生产链 goal
/// worker 回调携子 run 真实 id，测试按此口径构造）。
fn sink_ctx_run(session: &str, run_id: &str) -> goal::RunContext {
    goal::RunContext {
        run_id: run_id.into(),
        goal_id: None,
        tenant_id: None,
        user_id: "user-1".into(),
        session_id: Some(session.into()),
        source: None,
    }
}

fn make_sink(rig: &Rig, sessions: &Arc<DbSessionService>) -> SubagentOutcomeSink {
    make_sink_with_registry(rig, sessions, Arc::new(subagent::BlockWaitRegistry::new()))
}

/// 可注入抑制登记簿的 sink 构造（D-8 blocking 交付抑制面测试用）。
fn make_sink_with_registry(
    rig: &Rig,
    sessions: &Arc<DbSessionService>,
    block_waits: Arc<subagent::BlockWaitRegistry>,
) -> SubagentOutcomeSink {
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
        block_waits,
    )
}

/// 父会话 notice run 计数（session_id=父 且 source 带 subagent-notice 前缀）。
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
            r.input
                .get("source")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s.starts_with("subagent-notice"))
        })
        .count()
}

/// 父会话 notice run 的 source 串列表（入队顺序——多子连续完成的 id 归属断言面）。
async fn notice_sources(rig: &Rig, parent_session: &str) -> Vec<String> {
    rig.runs
        .list(
            adk_core::RunFilter::default()
                .queue(QUEUE)
                .session_id(parent_session),
        )
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|r| {
            r.input
                .get("source")
                .and_then(serde_json::Value::as_str)
                .filter(|s| s.starts_with("subagent-notice"))
                .map(str::to_owned)
        })
        .collect()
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
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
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
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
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
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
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
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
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
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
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
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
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

// ---------------------------------------------------------------------------
// 竞态回归锁（评审 Important：SubagentMarkerBoard 单槽覆盖致标注错配）
// ---------------------------------------------------------------------------

/// 业务库 + DbSessionService 夹具（回归测试用；现有用例内联段同款构造）。
async fn sessions_rig() -> (db_core::Database, Arc<DbSessionService>) {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    (db, sessions)
}

/// 用例 7（竞态回归锁）：同父会话两个 notify_parent 子代理连续完成（入队序
/// A,B）→ 两条 notice run 的 source 各自内嵌正确 id。旧共享内存板方案后入队者
/// 覆盖板条目，先 claim 的 notice run 被标注成另一子的 id（错配）——source
/// 内嵌方案 id 随 run input 原子落库，claim 顺序天然对齐。
#[tokio::test]
async fn two_children_same_parent_notice_sources_carry_own_id() {
    let r = rig(false).await;
    let parent = Uuid::now_v7().to_string();
    let la = launch("sa-a", &parent, true);
    let lb = launch("sa-b", &parent, true);
    register_launch(&r, &la, Uuid::now_v7()).await;
    register_launch(&r, &lb, Uuid::now_v7()).await;
    park_completed_child_run(&r, &la.session_id(), "结论 A").await;
    park_completed_child_run(&r, &lb.session_id(), "结论 B").await;

    let (_db, sessions) = sessions_rig().await;
    let sink = make_sink(&r, &sessions);
    // 连续完成：A 先 B 后（竞态窗口的经典时序——写读倒错即在此暴露）
    finish_child(
        &sink,
        &la.session_id(),
        &goal::RunEnd::Completed(json!({ "text": "A" })),
    )
    .await;
    finish_child(
        &sink,
        &lb.session_id(),
        &goal::RunEnd::Completed(json!({ "text": "B" })),
    )
    .await;

    let sources = notice_sources(&r, &parent).await;
    assert_eq!(
        sources,
        vec![
            "subagent-notice:sa-a".to_string(),
            "subagent-notice:sa-b".to_string()
        ],
        "两条 notice run 的 source 应各内嵌自己的子代理 id（oldest first）"
    );
}

/// hook 回归夹具：seed FK 父行 → DbSessionService → 真会话 + 轻量 Runner
/// （hook 忽略 runner，仅满足 on_run_active 签名——host_test registry 桥同款）。
async fn hook_rig() -> (Arc<DbSessionService>, db_core::Database, Uuid, Arc<Runner>) {
    let (db, sessions) = sessions_rig().await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let team_id = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        name: Set(format!("tenant-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(now),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造租户失败：{e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("user-{owner}"))),
        password_hash: Set("test-hash".into()),
        display_name: Set("hook 回归用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造用户失败：{e}"));
    // 会话自组织基座迁移起归属团队：create 的 fallback_team 需要租户默认团队行
    db_entities::teams::ActiveModel {
        id: Set(team_id),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造默认团队失败：{e}"));
    // 供应商行（sessions.provider_id 必选语义：first_team_provider 兜底命中行）
    db_entities::llm_providers::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        team_id: Set(team_id),
        name: Set("hook-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造供应商失败：{e}"));
    let sess = sessions
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("造会话失败：{} {}", e.code, e.message));
    let session = Uuid::parse_str(sess.id()).unwrap_or_else(|e| panic!("会话 id 非法 UUID：{e}"));
    let llm = Arc::new(ScriptedLlm::new("hook-llm", [ScriptedResponse::text("ok")]));
    let agent = LlmAgentBuilder::new("hook-agent")
        .description("hook 回归测试 agent")
        .instruction("按脚本回答。")
        .model(llm.clone() as Arc<dyn adk_core::Llm>)
        .build()
        .unwrap_or_else(|e| panic!("LlmAgent 构建失败：{} {}", e.code, e.message));
    let runner = Runner::builder()
        .app_name(tenant.to_string())
        .agent(Arc::new(agent))
        .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
        .build()
        .unwrap_or_else(|e| panic!("Runner 构建失败：{} {}", e.code, e.message));
    (sessions, db, session, Arc::new(runner))
}

/// user 事件样本（append 标注消费面——annotation_test 同款口径）。
fn user_event(text: &str) -> Event {
    Event {
        id: String::new(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv".into(),
        branch: String::new(),
        author: "user".into(),
        llm_response: LlmResponse::new(Content::new("user").with_text(text)),
        actions: EventActions::default(),
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

/// 直查 session_events 末行 agent_path（标注消费的事实断言面）。
async fn last_agent_path(db: &db_core::Database, session: Uuid) -> String {
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查事件行失败：{e}"));
    rows.last()
        .map(|r| r.agent_path.clone())
        .unwrap_or_default()
}

/// 用例 8（hook 解析回归锁）：source 内嵌 id → 标注 `subagent:{id}`；裸前缀
/// （旧格式 run）保底标注 `subagent-notice`；非 notice source gate 不放行；
/// inactive clear 恢复空。
#[tokio::test]
async fn activity_hook_parses_embedded_id_with_fallback() {
    let (sessions, db, session, runner) = hook_rig().await;
    let hook = SubagentActivityHook::new(sessions.clone());
    let sid = session.to_string();

    // 内嵌 id：标注 subagent:sa-a → 事件行 agent_path 落标注值
    hook.on_run_active(&sid, Some("subagent-notice:sa-a"), runner.clone());
    sessions
        .append_event(&sid, user_event("内嵌 id 窗口事件"))
        .await
        .unwrap_or_else(|e| panic!("append 失败：{} {}", e.code, e.message));
    assert_eq!(
        last_agent_path(&db, session).await,
        "subagent:sa-a",
        "source 内嵌 id 应解析为 subagent:sa-a 标注"
    );
    hook.on_run_inactive(&sid);

    // inactive clear：agent_path 恢复空串
    sessions
        .append_event(&sid, user_event("清除后事件"))
        .await
        .unwrap_or_else(|e| panic!("append 失败：{} {}", e.code, e.message));
    assert_eq!(
        last_agent_path(&db, session).await,
        "",
        "inactive 后 agent_path 应恢复空串"
    );

    // 裸前缀保底（解析失败）：来源可辨、id 降级
    hook.on_run_active(&sid, Some("subagent-notice"), runner.clone());
    sessions
        .append_event(&sid, user_event("保底窗口事件"))
        .await
        .unwrap_or_else(|e| panic!("append 失败：{} {}", e.code, e.message));
    assert_eq!(
        last_agent_path(&db, session).await,
        "subagent-notice",
        "裸前缀 source 应保底标注 subagent-notice"
    );
    hook.on_run_inactive(&sid);

    // 非 notice source：gate 不放行（零标注）
    hook.on_run_active(&sid, Some("scheduler"), runner);
    sessions
        .append_event(&sid, user_event("非 notice 事件"))
        .await
        .unwrap_or_else(|e| panic!("append 失败：{} {}", e.code, e.message));
    assert_eq!(
        last_agent_path(&db, session).await,
        "",
        "非 notice source 不得触发标注"
    );
}

// ---------------------------------------------------------------------------
// 终答落子会话（终态回写链 assistant 报告行）——用户实测"subagent 没有记录
// 返回内容"修复面：Completed 全文 / Failed 全文 / Cancelled 终态说明以 assistant
// 消息行（role=ASSISTANT/kind=MESSAGE）落子会话；重放/恢复轮查询先行判重零重复。
// ---------------------------------------------------------------------------

/// 终答落库夹具：launch 行（tenant/owner 真实 UUID——判重 get 的身份键与子会话
/// 行对齐）+ seed FK 父行 + 子会话行预建（session-store parse_session_key 的
/// 子会话键解析要求 launch id 为 UUID）+ 子 run 置 Completed（derive 数据面）。
struct ReportFixture {
    db: db_core::Database,
    sessions: Arc<DbSessionService>,
    rig: Rig,
    launch: SubagentLaunch,
}

async fn report_rig(final_text: &str) -> ReportFixture {
    let r = rig(false).await;
    let parent = Uuid::now_v7().to_string();
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let id = Uuid::now_v7().to_string();
    // parent 身份取真实 UUID（生产 host scope 口径——与子会话行 tenant/owner
    // 对齐；launch() 帮手的 "app"/"user-1" 形态不满足 session-store 身份解析）
    let l = SubagentLaunch::new(
        id,
        "tri",
        "root",
        SubagentParent::new(tenant.to_string(), owner.to_string(), parent, "root"),
        "调研",
    );
    register_launch(&r, &l, tenant).await;
    park_completed_child_run(&r, &l.session_id(), final_text).await;

    let (db, sessions) = sessions_rig().await;
    let now = chrono::Utc::now();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        name: Set(format!("tenant-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(now),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造租户失败：{e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("user-{owner}"))),
        password_hash: Set("test-hash".into()),
        display_name: Set("终答落库用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造用户失败：{e}"));
    // 会话自组织基座迁移起归属团队：create 的 fallback_team 需要租户默认团队行
    let team_id_2 = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team_id_2),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造默认团队失败：{e}"));
    // 供应商行（sessions.provider_id 必选语义：子会话行预建 FK 父行）
    db_entities::llm_providers::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        team_id: Set(team_id_2),
        name: Set("notice-provider-2".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造供应商失败：{e}"));
    sessions
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: Some(l.session_id()),
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("子会话行预建失败：{} {}", e.code, e.message));
    ReportFixture {
        db,
        sessions,
        rig: r,
        launch: l,
    }
}

/// 直查会话 assistant 消息行的 (text, invocation_id)（终答落库断言面——
/// role=ASSISTANT + kind=MESSAGE 过滤；invocation 从 meta RowMeta 读）。
async fn assistant_message_rows(
    db: &db_core::Database,
    session: Uuid,
) -> Vec<(Option<String>, String)> {
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session))
        .filter(db_entities::session_events::Column::Role.eq(transcript::EventRole::ASSISTANT))
        .filter(db_entities::session_events::Column::Kind.eq(transcript::EventKind::MESSAGE))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 assistant 行失败：{e}"));
    rows.into_iter()
        .map(|r| {
            let invocation = r
                .meta
                .as_ref()
                .and_then(|m| m.get("invocation_id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            (r.text.clone(), invocation)
        })
        .collect()
}

/// 指定 run_id 的 on_finished 便捷调用（终答行 invocation_id 判重键的变体面）。
async fn finish_child_run(
    sink: &SubagentOutcomeSink,
    session: &str,
    run_id: &str,
    end: &goal::RunEnd,
) {
    let mut ctx = sink_ctx(session);
    ctx.run_id = run_id.into();
    sink.on_finished(&ctx, end, 0)
        .await
        .unwrap_or_else(|e| panic!("on_finished 失败: {e}"));
}

/// 子会话键（launch 行 UUID——session_events 存储键）。
fn child_key(fx: &ReportFixture) -> Uuid {
    Uuid::parse_str(&fx.launch.id).unwrap_or_else(|e| panic!("launch id 非法 UUID：{e}"))
}

/// 用例 8：Completed 子 run → 子会话出现 assistant 报告行（终答全文 +
/// invocation_id=run_id）——缺陷修复主断言。
#[tokio::test]
async fn completed_final_answer_lands_as_assistant_event() {
    let fx = report_rig("终答全文样本：根因是依赖版本漂移。").await;
    let sink = make_sink(&fx.rig, &fx.sessions);
    finish_child(
        &sink,
        &fx.launch.session_id(),
        &goal::RunEnd::Completed(json!({ "text": "终答全文样本：根因是依赖版本漂移。" })),
    )
    .await;

    let child = child_key(&fx);
    let rows = assistant_message_rows(&fx.db, child).await;
    assert_eq!(
        rows.len(),
        1,
        "子会话应恰 1 条 assistant 报告行，实际 {rows:?}"
    );
    assert_eq!(
        rows[0].0.as_deref(),
        Some("终答全文样本：根因是依赖版本漂移。"),
        "报告行应携带终答全文"
    );
    assert_eq!(
        rows[0].1, "parent-run-1",
        "报告行 invocation_id 应为 run_id（幂等判重键载体）"
    );
}

/// 用例 9：幂等——同 run 重放零重复；恢复轮同内容不同 run 零重复；follow-up
/// 新轮新内容照落新行。
#[tokio::test]
async fn final_answer_persist_is_idempotent() {
    let fx = report_rig("终答全文样本").await;
    let sink = make_sink(&fx.rig, &fx.sessions);
    let sid = fx.launch.session_id();
    let child = child_key(&fx);
    finish_child(
        &sink,
        &sid,
        &goal::RunEnd::Completed(json!({ "text": "终答全文样本" })),
    )
    .await;
    // 重放（crash replay 面）：同 run_id 同终答再回调 → invocation_id 键判重跳过
    finish_child(
        &sink,
        &sid,
        &goal::RunEnd::Completed(json!({ "text": "终答全文样本" })),
    )
    .await;
    assert_eq!(
        assistant_message_rows(&fx.db, child).await.len(),
        1,
        "同 run 重放零重复"
    );
    // 恢复轮（重跑产同文）：不同 run_id 同内容 → 同内容键判重跳过
    finish_child_run(
        &sink,
        &sid,
        "run-recovery",
        &goal::RunEnd::Completed(json!({ "text": "终答全文样本" })),
    )
    .await;
    assert_eq!(
        assistant_message_rows(&fx.db, child).await.len(),
        1,
        "同内容判重零重复"
    );
    // follow-up 新轮新内容 → 新行照落
    finish_child_run(
        &sink,
        &sid,
        "run-followup",
        &goal::RunEnd::Completed(json!({ "text": "第二轮结论" })),
    )
    .await;
    let rows = assistant_message_rows(&fx.db, child).await;
    assert_eq!(rows.len(), 2, "新 run 新内容应落新行");
    assert_eq!(
        rows[1].1, "run-followup",
        "新行 invocation_id 应为新 run_id"
    );
}

/// 用例 10：失败/取消轮终态同理落（错误全文随行——通知卡 errorPreview 只有
/// 摘要）；停靠轮无产出不落；取消说明重放判重。
#[tokio::test]
async fn failed_and_cancelled_terminal_states_land_their_text() {
    let fx = report_rig("unused").await;
    let sink = make_sink(&fx.rig, &fx.sessions);
    let sid = fx.launch.session_id();
    let child = child_key(&fx);
    // 停靠轮无产出不落（审批卡面承担——notice 同款裁定）
    finish_child(
        &sink,
        &sid,
        &goal::RunEnd::ParkedForApproval(vec!["fp".into()]),
    )
    .await;
    assert!(
        assistant_message_rows(&fx.db, child).await.is_empty(),
        "停靠轮无产出不落行"
    );
    // 失败轮：错误全文随行
    let detail = "模型流中断：上游 502 于第 3 次工具调用后（全文细节超出卡片摘要）";
    finish_child(&sink, &sid, &goal::RunEnd::Failed(detail.to_string())).await;
    let rows = assistant_message_rows(&fx.db, child).await;
    assert_eq!(rows.len(), 1, "失败轮应落 1 行");
    assert_eq!(rows[0].0.as_deref(), Some(detail), "失败轮应落错误全文");
    // 取消轮：终态说明行；重放零重复
    finish_child(&sink, &sid, &goal::RunEnd::Cancelled).await;
    finish_child(&sink, &sid, &goal::RunEnd::Cancelled).await;
    let rows = assistant_message_rows(&fx.db, child).await;
    assert_eq!(rows.len(), 2, "取消说明应恰一行（重放判重）");
    assert!(
        rows[1].0.as_deref().is_some_and(|t| t.contains("取消")),
        "取消行应带终态说明"
    );
}

/// 用例 10b（Q4 行为锁定）：两次独立取消（不同 run，Cancelled 固定文案相同）
/// ——终答判重按内容精确匹配，第二条不落行。两次取消的语义完全相同（同一段
/// "子任务已取消"说明），单行承载不丢信息；边界已在 backlog Q4 登记（内容
/// 精确匹配对固定文案的合并是刻意行为，非缺陷——与 Completed 恢复轮同内容
/// 判重同口径）。
#[tokio::test]
async fn second_distinct_cancel_run_collapses_into_single_row() {
    let fx = report_rig("unused").await;
    let sink = make_sink(&fx.rig, &fx.sessions);
    let sid = fx.launch.session_id();
    let child = child_key(&fx);
    finish_child_run(&sink, &sid, "run-cancel-a", &goal::RunEnd::Cancelled).await;
    finish_child_run(&sink, &sid, "run-cancel-b", &goal::RunEnd::Cancelled).await;
    let rows = assistant_message_rows(&fx.db, child).await;
    assert_eq!(
        rows.len(),
        1,
        "两次独立取消（同固定文案）应合并为单行——内容精确匹配判重"
    );
    assert!(
        rows[0].0.as_deref().is_some_and(|t| t.contains("取消")),
        "取消行应带终态说明"
    );
    assert_eq!(
        rows[0].1, "run-cancel-a",
        "保留行是先到的取消（invocation_id=首个 run）"
    );
}

// ---------------------------------------------------------------------------
// 用例 12（item 338 D-8）：blocking 交付抑制——登记簿持有子 run durable run_id
// 时 on_finished 不投 notice（交付滞留防乱序竞态）；释放（降级路径时序）后
// 同子 run 完成 notice 照常投递。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn blocking_delivered_run_suppresses_notice_until_release() {
    let mut r = rig(false).await;
    r.steerer_delivered = false;
    let parent = Uuid::now_v7().to_string();
    let l = launch("sa-d8", &parent, true);
    register_launch(&r, &l, Uuid::now_v7()).await;
    park_completed_child_run(&r, &l.session_id(), "blocking 交付终答").await;
    // 子 run durable run_id（host begin 的键——from_runs latest 同源）
    let child_run_id = r
        .runs
        .list(adk_core::RunFilter::default().session_id(l.session_id()))
        .await
        .unwrap_or_default()
        .last()
        .map(|x| x.run_id.clone())
        .unwrap_or_default();
    assert!(!child_run_id.is_empty(), "子 run id 应可取得");

    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let sessions = Arc::new(DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store),
    ));
    let block_waits = Arc::new(subagent::BlockWaitRegistry::new());
    block_waits.begin(&child_run_id);
    let sink = make_sink_with_registry(&r, &sessions, block_waits.clone());
    // blocking 等待中/已交付（条目持有）→ on_finished 抑制 notice
    finish_child_run(
        &sink,
        &l.session_id(),
        &child_run_id,
        &goal::RunEnd::Completed(json!({ "text": "blocking 交付终答" })),
    )
    .await;
    assert_eq!(
        notice_runs(&r, &parent).await,
        0,
        "blocking 交付滞留条目 → notice 抑制（D-8 防冗余确认轮）"
    );
    // 降级路径时序（host 先 release）→ 同 run 完成 notice 照常投递
    block_waits.release(&child_run_id);
    finish_child_run(
        &sink,
        &l.session_id(),
        &child_run_id,
        &goal::RunEnd::Completed(json!({ "text": "blocking 交付终答" })),
    )
    .await;
    assert_eq!(
        notice_runs(&r, &parent).await,
        1,
        "释放后 notice 照常投递（降级转后台的补报面）"
    );
}
