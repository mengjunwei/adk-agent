//! PlatformSubagentHost 五方法集成测试（subagent P3 T2）：start 形态 / carve 对半取窄 /
//! refused 群（start 三类 depth/target/活跃上限；fork 分支不豁免同臂——终审 T3
//! 「四类」旧文案勘正）/ start_key 幂等 / from_runs 派生与 scope 隔离 /
//! Steered-Queued 二分 / finished 拒续 / cancel 全清 / registry 活跃桥原子面。
//!
//! 夹具沿 goal integration_test Rig 形态：test_sqlite 业务库（launches + sessions 全表
//! 迁移）+ 独立文件 SqliteRunStore + 可编程 steerer 假实现（真 runner 桥单测见
//! steer_registry_register_and_steer_roundtrip）+ sink spy。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok / is_err，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::subagent::{
    FollowUp, SubagentHost, SubagentLaunch, SubagentMode, SubagentParent, SubagentRequest,
    SubagentScope, SubagentStart, SubagentStatus,
};
use adk_core::{
    BudgetTracker, Content, DurableRunStore, Llm, NewRun, RunBudget, RunCheckpointRef, RunFilter,
    RunOutcome, RunState, Tool, ToolContext,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, GetRequest, SessionService as _, SqliteRunStore};
use config::StorageSection;
use config::SubagentSection;
use futures::StreamExt;
use sea_orm::ConnectionTrait as _;
use sea_orm::EntityTrait as _;
use serde_json::{Value, json};
use subagent::host::{
    PlatformSubagentHost, SessionSteerer, SteerAttempt, SteerRegistry, SubagentEventSink,
};
use subagent::{LaunchStore, launch_to_row};
use transcript::{EventKind, EventRole, NewSessionEvent, SessionEvent, TranscriptStore};
use util::AppResult;
use uuid::Uuid;

/// 测试固定租户与用户（各测试独立 db 文件，库内唯一）。
const TENANT: &str = "22222222-2222-2222-2222-222222222222";
const USER: &str = "33333333-3333-3333-3333-333333333333";
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const TEAM: &str = "44444444-4444-4444-4444-444444444444";

/// 字符串转 Uuid（测试常量恒合法；解析失败返回 nil uuid 让后续断言可见地失败）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// adk Result 展开辅助（panic! 形态，带错误码与消息）。
fn must_adk<T>(r: adk_core::Result<T>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what} 失败：{} {}", e.code, e.message),
    }
}

/// AppResult 展开辅助（panic! 形态）。
fn must<T>(r: AppResult<T>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what} 失败：{e:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试假实现：可编程 steerer + sink spy
// ---------------------------------------------------------------------------

/// steerer 行为档（测试按用例编程）。
#[derive(Debug, Clone, Copy)]
enum SteerBehavior {
    /// 直返 Delivered（携带 steer_id）——Steered 臂断言面。
    Delivered(&'static str),
    /// 无活跃轮——Queued 臂断言面。
    NoActive,
    /// steering 路径错误——Rejected 兜底面。
    Rejected(&'static str),
}

/// 可编程 steerer 假实现：记录被询问的 session_id，按档返回 SteerAttempt。
struct SpySteerer {
    behavior: std::sync::Mutex<SteerBehavior>,
    calls: std::sync::Mutex<Vec<String>>,
}

impl SpySteerer {
    fn new(behavior: SteerBehavior) -> Self {
        Self {
            behavior: std::sync::Mutex::new(behavior),
            calls: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn set_behavior(&self, behavior: SteerBehavior) {
        *self.behavior.lock().unwrap_or_else(|e| e.into_inner()) = behavior;
    }

    fn snapshot_calls(&self) -> Vec<String> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[async_trait::async_trait]
impl SessionSteerer for SpySteerer {
    async fn steer_if_active(
        &self,
        _app_name: &str,
        _user_id: &str,
        session_id: &str,
        _message: &str,
    ) -> SteerAttempt {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(session_id.to_string());
        match *self.behavior.lock().unwrap_or_else(|e| e.into_inner()) {
            SteerBehavior::Delivered(steer_id) => SteerAttempt::Delivered {
                steer_id: steer_id.to_string(),
            },
            SteerBehavior::NoActive => SteerAttempt::NoActiveRun,
            SteerBehavior::Rejected(reason) => SteerAttempt::Rejected(reason.to_string()),
        }
    }
}

/// sink spy：记录三回调收到的 record（本任务只断言 on_started 面）。
#[derive(Default)]
struct SinkSpy {
    started: std::sync::Mutex<Vec<adk_core::subagent::SubagentRecord>>,
    waiting: std::sync::Mutex<Vec<adk_core::subagent::SubagentRecord>>,
    finished: std::sync::Mutex<Vec<adk_core::subagent::SubagentRecord>>,
}

impl SinkSpy {
    fn snapshot_started(&self) -> Vec<adk_core::subagent::SubagentRecord> {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl SubagentEventSink for SinkSpy {
    fn on_started(&self, record: &adk_core::subagent::SubagentRecord) {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record.clone());
    }
    fn on_running(&self, _record: &adk_core::subagent::SubagentRecord) {}
    fn on_waiting(&self, record: &adk_core::subagent::SubagentRecord) {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record.clone());
    }
    fn on_finished(&self, record: &adk_core::subagent::SubagentRecord) {
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record.clone());
    }
}

// ---------------------------------------------------------------------------
// 夹具：业务库（launches/sessions）+ 独立文件 runs store + host 全参装配
// ---------------------------------------------------------------------------

struct Fixture {
    /// host 恒 Arc（blocking 面测试 spawn start 任务需要可克隆宿主；旧测试
    /// `fx.host.start(...)` 经 Deref 同形工作）。
    host: Arc<PlatformSubagentHost>,
    runs: Arc<SqliteRunStore>,
    /// runs store 文件 URL（F-2 判别测试二连接回写 created_at 用）。
    runs_url: String,
    launches: Arc<LaunchStore>,
    sessions: Arc<session::DbSessionService>,
    /// fork 复制臂 transcript（host 同实例——子会话事件读取 / 父会话预置通道）。
    transcript: Arc<TranscriptStore>,
    /// 业务库句柄（fork 拒绝面直查 sessions 残行——LaunchStore 之外的裸 SQL 面）。
    db: db_core::Database,
    sink: Arc<SinkSpy>,
    steerer: Arc<SpySteerer>,
    /// notice 抑制登记簿（host 与 sink 装饰器共享——blocking 面断言用）。
    block_waits: Arc<subagent::BlockWaitRegistry>,
    tenant: Uuid,
    user: Uuid,
    parent_session: Uuid,
}

/// tenants/users 种子行（session create 校验归属——goal integration_test 同款）。
async fn seed_tenant_user(db: &db_core::Database) {
    let sqls = [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uid(TENANT))),
                sea_orm::Value::String(Some("host-test".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uid(USER))),
                sea_orm::Value::String(Some("host-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("host 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：DbSessionService create 的 fallback_team
        // 需要租户已有未归档 teams 行（teams.created_by FK→users，置于 users 后）
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(uid(TENANT))),
                sea_orm::Value::String(Some("默认团队".into())),
                sea_orm::Value::Uuid(Some(uid(USER))),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 供应商行（sessions.provider_id 必选语义 FK 父行）
        (
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES (?, ?, ?, 'host-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uid("host-provider"))),
                sea_orm::Value::Uuid(Some(uid(TENANT))),
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(uid(USER))),
            ],
        ),
    ];
    for (sql, values) in sqls {
        let stmt = sea_orm::Statement::from_sql_and_values(db.backend(), sql, values);
        if let Err(e) = db.conn().execute_raw(stmt).await {
            panic!("种子行写入失败：{e}");
        }
    }
}

async fn fixture_with(cfg: SubagentSection) -> Fixture {
    fixture_full(cfg, subagent::BlockingConfig::default()).await
}

/// 全参夹具（blocking 面测试缩小时距/换 attended 队列名）。
async fn fixture_full(cfg: SubagentSection, blocking: subagent::BlockingConfig) -> Fixture {
    // 业务库：launches/sessions/tenants/users 全表迁移
    let db = match db_core::Database::test_sqlite().await {
        Ok(db) => db,
        Err(e) => panic!("夹具失败：{e:?}"),
    };
    if let Err(e) = db_migration::migrate(&db).await {
        panic!("业务库迁移失败：{e:?}");
    }
    seed_tenant_user(&db).await;
    // 真实持久会话路径：local 对象存储 + transcript（goal integration_test 同款）
    let root = std::env::temp_dir().join(format!("subagent-host-{}", Uuid::now_v7().simple()));
    if std::fs::create_dir_all(&root).is_err() {
        panic!("临时目录创建失败");
    }
    let storage_cfg = StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    };
    let objects = match transcript::storage::ObjectStorage::new(&storage_cfg) {
        Ok(s) => s,
        Err(e) => panic!("对象存储构造失败：{e:?}"),
    };
    // TranscriptStore 不可 Clone（装配惯例：各消费方独立构造）——sessions 内部
    // 实例与 host fork 复制实例分离，同一 db 句柄 + 同 root 后端数据互见
    let transcript = Arc::new(transcript::TranscriptStore::new(
        db.clone(),
        objects.clone(),
    ));
    let sessions = Arc::new(session::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects),
    ));
    // run store：独立 SQLite 文件（双池裁决）
    let file =
        std::env::temp_dir().join(format!("subagent-host-runs-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let runs = match SqliteRunStore::new(&url).await {
        Ok(s) => s,
        Err(e) => panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message),
    };
    if let Err(e) = runs.migrate().await {
        panic!("adk_runs 迁移失败：{} {}", e.code, e.message);
    }
    let runs = Arc::new(runs);
    let launches = Arc::new(LaunchStore::new(db.clone()));
    let steerer = Arc::new(SpySteerer::new(SteerBehavior::NoActive));
    let sink = Arc::new(SinkSpy::default());
    let block_waits = Arc::new(subagent::BlockWaitRegistry::new());
    let host = Arc::new(PlatformSubagentHost::new(
        runs.clone() as Arc<dyn DurableRunStore>,
        transcript.clone(),
        sessions.clone() as Arc<dyn adk_session::SessionService>,
        launches.clone(),
        cfg,
        steerer.clone() as Arc<dyn SessionSteerer>,
        sink.clone() as Arc<dyn SubagentEventSink>,
        blocking,
        block_waits.clone(),
    ));
    Fixture {
        host,
        runs,
        runs_url: url,
        launches,
        sessions,
        transcript,
        db,
        sink,
        steerer,
        block_waits,
        tenant: uid(TENANT),
        user: uid(USER),
        parent_session: Uuid::now_v7(),
    }
}

async fn fixture() -> Fixture {
    fixture_with(SubagentSection::default()).await
}

/// 测试父（app=tenant UUID 串、user=owner UUID 串、session=父业务会话 UUID——平台口径）。
fn parent_of(fx: &Fixture) -> SubagentParent {
    SubagentParent::new(
        fx.tenant.to_string(),
        fx.user.to_string(),
        fx.parent_session.to_string(),
        "lead",
    )
}

fn scope_of(fx: &Fixture) -> SubagentScope {
    SubagentScope::new(
        fx.tenant.to_string(),
        fx.user.to_string(),
        fx.parent_session.to_string(),
    )
}

/// 带 name 与 start 幂等键的 start 请求（brief 主形态）。
fn start_req(fx: &Fixture, task: &str, key: &str) -> SubagentStart {
    SubagentStart::new(parent_of(fx), SubagentRequest::new(task).with_name("tri"))
        .with_idempotency_key(key)
}

/// 列出某子会话全部 runs（oldest first）。
async fn runs_of(fx: &Fixture, session_id: &str) -> Vec<adk_core::RunRecord> {
    must_adk(
        fx.runs
            .list(RunFilter::default().session_id(session_id))
            .await,
        "runs list",
    )
}

/// 数 (tenant, user) 名下未归档会话数（session-store list 过滤口径）——夹具不建
/// 父会话，计数即子会话数（重放孤儿子会话检测面）。
async fn count_sessions(fx: &Fixture) -> usize {
    // 直查 sessions 表行数（tenant+owner 过滤）——afa131c 起子代理子会话经
    // ctx_origin 标记被 sessions.list 用户列表过滤排除（产品语义：spawn 内部
    // 会话不泄漏用户列表），断言"子会话行存在/不重复 carve"须绕过列表过滤面
    use sea_orm::{ConnectionTrait, Statement, Value};
    let rows = fx
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT id FROM sessions WHERE tenant_id = ?1 AND owner_user_id = ?2",
            [Value::Uuid(Some(fx.tenant)), Value::Uuid(Some(fx.user))],
        ))
        .await
        .unwrap_or_else(|e| panic!("sessions 行数查询失败: {e}"));
    rows.len()
}

// ---------------------------------------------------------------------------
// fork 复制臂测试辅助（codec 行形态沿 fork_test 夹具；断言全 panic! 形态）
// ---------------------------------------------------------------------------

/// 父会话行建立（transcript.append 需会话行存在——fork 预置前置）。
async fn ensure_parent_session(fx: &Fixture) {
    let created = fx
        .sessions
        .create(CreateRequest {
            app_name: fx.tenant.to_string(),
            user_id: fx.user.to_string(),
            session_id: Some(fx.parent_session.to_string()),
            state: Default::default(),
        })
        .await;
    assert!(
        created.is_ok(),
        "父会话行建立失败：{:?}",
        created.err().map(|e| (e.code, e.message))
    );
}

/// codec 行 meta（RowMeta JSON 形态：serde 无 rename_all 且字段无 default——
/// 键 snake_case 全字段齐备，row_to_event 反序列化可成功重建；fork_test
/// codec_meta 同款形态补 usage/finish_reason/llm_request 三 Option 键）。
fn fork_codec_meta(invocation: &str, author: &str, parts: Vec<Value>) -> Value {
    json!({
        "id": format!("parent:1:{invocation}"),
        "timestamp": "2026-12-06T00:00:00Z",
        "invocation_id": invocation,
        "branch": "",
        "author": author,
        "actions": {
            "state_delta": {},
            "artifact_delta": {},
            "skip_summarization": false,
            "transfer_to_agent": null,
            "escalate": false,
        },
        "parts": parts,
        "usage": null,
        "finish_reason": null,
        "partial": false,
        "turn_complete": true,
        "llm_request": null,
        "long_running_tool_ids": [],
        "provider_metadata": {},
    })
}

/// FunctionCall part（锁定源码 types.rs untagged 序列化形态——to_value 生成）。
fn fork_call_part(id: &str) -> Value {
    serde_json::to_value(adk_core::Part::FunctionCall {
        name: "t".into(),
        args: json!({}),
        id: Some(id.into()),
        thought_signature: None,
    })
    .unwrap_or_default()
}

/// FunctionResponse part（function_response 键 camelCase——to_value 生成）。
fn fork_response_part(id: &str) -> Value {
    serde_json::to_value(adk_core::Part::FunctionResponse {
        function_response: adk_core::FunctionResponseData {
            name: "t".into(),
            response: json!({ "ok": true }),
            inline_data: Vec::new(),
            file_data: Vec::new(),
        },
        id: Some(id.into()),
        annotations: None,
    })
    .unwrap_or_default()
}

/// codec 行构造（kind/role/text 直定，meta 用 fork_codec_meta）。
fn fork_codec_row(
    kind: i16,
    role: Option<i16>,
    text: &str,
    invocation: &str,
    author: &str,
    parts: Vec<Value>,
) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role,
        agent_path: String::new(),
        text: Some(text.into()),
        content_ref: None,
        content_digest: None,
        meta: Some(fork_codec_meta(invocation, author, parts)),
        input_tokens: None,
        output_tokens: None,
    }
}

/// 父会话预置 codec 行（transcript.append 直写——host 同实例互见）。
async fn seed_parent_codec_rows(fx: &Fixture, rows: Vec<NewSessionEvent>) {
    let mut rows = rows;
    if let Err(e) = fx.transcript.append(fx.parent_session, &mut rows).await {
        panic!("父会话预置失败：{e:?}");
    }
}

/// 完整配对 codec 行组（user msg + 配对 call/result——尾部闭合不被修剪）。
fn paired_call_rows() -> Vec<NewSessionEvent> {
    vec![
        fork_codec_row(
            EventKind::MESSAGE,
            Some(EventRole::USER),
            "你好",
            "inv-1",
            "user",
            vec![],
        ),
        fork_codec_row(
            EventKind::TOOL_CALL,
            Some(EventRole::ASSISTANT),
            "我来查",
            "inv-2",
            "model",
            vec![fork_call_part("call-1")],
        ),
        fork_codec_row(
            EventKind::TOOL_RESULT,
            Some(EventRole::TOOL),
            "查到了",
            "inv-3",
            "tool",
            vec![fork_response_part("call-1")],
        ),
    ]
}

/// mode=Fork start 请求（带 name 与幂等键——主形态）。
fn fork_start(fx: &Fixture, task: &str, key: &str) -> SubagentStart {
    SubagentStart::new(
        parent_of(fx),
        SubagentRequest::new(task)
            .with_mode(SubagentMode::Fork)
            .with_name("tri"),
    )
    .with_idempotency_key(key)
}

/// 子会话行键（record.session_id 去 subagent- 前缀——复制目标与 sessions 行同键）。
fn child_key(session_id: &str) -> Uuid {
    Uuid::parse_str(session_id.strip_prefix("subagent-").unwrap_or(session_id)).unwrap_or_default()
}

/// 子会话回读（limit 用 i64::MAX 口径——sqlite 方言把 LIMIT 绑定为 i64，
/// u64::MAX 溢出；fork 实证坑同款口径）。
async fn read_child(fx: &Fixture, session_id: &str) -> Vec<SessionEvent> {
    match fx
        .transcript
        .read(child_key(session_id), 0, i64::MAX as u64)
        .await
    {
        Ok(v) => v,
        Err(e) => panic!("子会话回读失败：{e:?}"),
    }
}

/// 断言 invocation_id 带 fork- 前缀（期望值 = 前缀 + 原值）。
fn assert_fork_prefix(row: &SessionEvent, orig: &str) {
    let want = format!("fork-{orig}");
    let got = row
        .meta
        .as_ref()
        .and_then(|m| m.get("invocation_id"))
        .and_then(Value::as_str);
    assert_eq!(got, Some(want.as_str()), "invocation_id 应为 {want}");
}

// ---------------------------------------------------------------------------
// 用例 1：start 建子会话 + enqueue 首轮 + sink.on_started
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_creates_subagent_session_and_enqueues_first_run() {
    let fx = fixture().await;
    let record = must_adk(
        fx.host.start(start_req(&fx, "盘点开放缺陷", "k-1")).await,
        "start",
    );
    assert_eq!(
        record.status,
        SubagentStatus::Queued,
        "无人值守轮未 claim 前应 Queued"
    );
    assert!(
        record.session_id.starts_with("subagent-"),
        "子会话形态应为 subagent-{{id}}，实际 {}",
        record.session_id
    );
    assert_eq!(record.name, "tri");

    // runs store 里首轮：input 内嵌 subagent launch + text，幂等键/并发键齐
    let runs = runs_of(&fx, &record.session_id).await;
    assert_eq!(runs.len(), 1, "首轮应恰好 1 条 run");
    let first = &runs[0];
    assert_eq!(
        first.input["subagent"]["id"],
        json!(record.id),
        "input 内嵌 launch"
    );
    assert_eq!(first.input["text"], json!("盘点开放缺陷"));
    assert!(
        first.input.get("runLimits").is_none(),
        "无 tracker 无 ask → unlimited slice，runLimits 键省略"
    );
    assert_eq!(
        first.concurrency_key.as_deref(),
        Some(format!("subagent:{}", record.id).as_str()),
        "并发键承载子轮串行"
    );
    assert_eq!(first.idempotency_key.as_deref(), Some("subagent-start:k-1"));
    assert_eq!(
        first.session_id.as_deref(),
        Some(record.session_id.as_str())
    );
    assert_eq!(first.target, "root", "V1 单默认 target root");

    // 子会话已建（get-or-create）
    let got = fx
        .sessions
        .get(GetRequest {
            app_name: fx.tenant.to_string(),
            user_id: fx.user.to_string(),
            session_id: record.session_id.clone(),
            num_recent_events: None,
            after: None,
        })
        .await;
    assert!(
        got.is_ok(),
        "子会话应已创建：{:?}",
        got.err().map(|e| (e.code, e.message))
    );

    // sink.on_started 收到（enqueue 后返回前）
    let started = fx.sink.snapshot_started();
    assert_eq!(started.len(), 1, "started 事件应恰一次");
    assert_eq!(started[0].id, record.id);
}

// ---------------------------------------------------------------------------
// 用例 2：carve 对半 / 取窄（tracker 剩余扣减）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_carves_budget_from_tracker() {
    let fx = fixture().await;
    let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_model_calls(10)));

    // 子代理 1：ask None → 父剩余对半 div_ceil(2) = 5
    let r1 = must_adk(
        fx.host
            .start(
                SubagentStart::new(parent_of(&fx), SubagentRequest::new("对半任务"))
                    .with_tracker(tracker.clone()),
            )
            .await,
        "start 对半",
    );
    let runs1 = runs_of(&fx, &r1.session_id).await;
    assert_eq!(
        runs1[0].input["runLimits"]["budget"]["maxModelCalls"],
        json!(5),
        "ask None → 剩余 10 对半 = 5"
    );

    // 子代理 2：ask Some(max_model_calls=3) → min(3, 剩余 5) = 3（只窄不宽）
    let r2 = must_adk(
        fx.host
            .start(
                SubagentStart::new(
                    parent_of(&fx),
                    SubagentRequest::new("取窄任务")
                        .with_budget(RunBudget::new().max_model_calls(3)),
                )
                .with_tracker(tracker.clone()),
            )
            .await,
        "start 取窄",
    );
    let runs2 = runs_of(&fx, &r2.session_id).await;
    assert_eq!(
        runs2[0].input["runLimits"]["budget"]["maxModelCalls"],
        json!(3),
        "ask Some(3) → min(3, left 5) = 3"
    );

    // 父 tracker 剩余扣减：10 - 5 - 3 = 2
    assert_eq!(
        tracker.remaining().max_model_calls,
        Some(2),
        "carve 应从父剩余扣减 slice"
    );
}

// ---------------------------------------------------------------------------
// 用例 3：三类 refused（depth / target / 活跃上限）——fork 不再顶层拒绝
// （fork 与 fresh 共走全部治理，fork 专属拒绝面 = 大小超限，见 F3）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_refused_depth_target_running() {
    let fx = fixture().await;
    // depth：伪嵌套父会话（session 前缀 subagent- → 判定 depth=2 > max_depth=1）
    let nested = SubagentParent::new(
        fx.tenant.to_string(),
        fx.user.to_string(),
        "subagent-not-a-real-session".to_string(),
        "child",
    );
    let deep = fx
        .host
        .start(SubagentStart::new(nested, SubagentRequest::new("t")))
        .await;
    match deep {
        Err(e) => assert_eq!(e.code, "subagent.refused", "嵌套超限应 refused"),
        Ok(_) => panic!("嵌套子代理应被拒绝（max_depth=1）"),
    }
    // target：非 None 且 != "root" → refused（V1 单默认 target）
    let other = fx
        .host
        .start(SubagentStart::new(
            parent_of(&fx),
            SubagentRequest::new("t").with_target("researcher"),
        ))
        .await;
    match other {
        Err(e) => {
            assert_eq!(e.code, "subagent.refused", "未知 target 应 refused");
            // QA-DEF-P2-12：拒绝文案点名 agent/mode 字段混淆与出路（owner 实测
            // glm-5.3-flash 把 mode 值 "fresh" 填进 agent 后一步自纠依赖此文案）
            assert!(
                e.message.contains("agent") && e.message.contains("mode"),
                "拒绝文案应点名 agent/mode 字段归属：{}",
                e.message
            );
        }
        Ok(_) => panic!("target=other 应被拒绝"),
    }
    // 活跃上限：默认 max_running=8，第 9 个 refused
    for i in 0..8 {
        must_adk(
            fx.host
                .start(start_req(&fx, &format!("t{i}"), &format!("k-{i}")))
                .await,
            "start 应成功",
        );
    }
    let ninth = fx.host.start(start_req(&fx, "第9个", "k-9")).await;
    match ninth {
        Err(e) => assert_eq!(e.code, "subagent.refused", "活跃超限应 refused"),
        Ok(_) => panic!("max_running=8 后第 9 个 start 应被拒绝"),
    }
}

// ---------------------------------------------------------------------------
// 用例 4：start_key 幂等（crash replay 返回既有 record，不重复 enqueue）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_idempotent_by_start_key() {
    let fx = fixture().await;
    let r1 = must_adk(
        fx.host.start(start_req(&fx, "首次", "k-1")).await,
        "start 首次",
    );
    let r2 = must_adk(
        fx.host.start(start_req(&fx, "重放", "k-1")).await,
        "start 重放",
    );
    assert_eq!(r2.id, r1.id, "同 start_key 重放应返回同一子代理");
    let runs = runs_of(&fx, &r1.session_id).await;
    assert_eq!(runs.len(), 1, "重放不得重复 enqueue 首轮");
    assert_eq!(
        fx.sink.snapshot_started().len(),
        1,
        "重放路径不应再次发 started 事件"
    );
}

// ---------------------------------------------------------------------------
// 用例 4b：重放在副作用之前短路（tracker 不重复 carve、无孤儿子会话）——
// start_key 预检修复面（审查 M1）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_replay_does_not_recarve_or_orphan_session() {
    let fx = fixture().await;
    let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_model_calls(10)));
    let r1 = must_adk(
        fx.host
            .start(
                SubagentStart::new(parent_of(&fx), SubagentRequest::new("首启"))
                    .with_idempotency_key("k-re")
                    .with_tracker(tracker.clone()),
            )
            .await,
        "start 首启",
    );
    let budget_before = tracker.remaining().max_model_calls;
    let sessions_before = count_sessions(&fx).await;
    assert_eq!(budget_before, Some(5), "首启 carve 对半后父剩余 5");
    assert_eq!(sessions_before, 1, "首启只建 1 个子会话");

    // 同 start_key 重放（crash replay 形态）
    let r2 = must_adk(
        fx.host
            .start(
                SubagentStart::new(parent_of(&fx), SubagentRequest::new("重放"))
                    .with_idempotency_key("k-re")
                    .with_tracker(tracker.clone()),
            )
            .await,
        "start 重放",
    );
    assert_eq!(r2.id, r1.id, "重放应返回同一子代理");
    assert_eq!(
        tracker.remaining().max_model_calls,
        budget_before,
        "重放不得重复 carve（预检在副作用前短路）"
    );
    assert_eq!(
        count_sessions(&fx).await,
        sessions_before,
        "重放不得新建孤儿子会话"
    );
    let runs = runs_of(&fx, &r1.session_id).await;
    assert_eq!(runs.len(), 1, "重放不得重复 enqueue 首轮");
}

// ---------------------------------------------------------------------------
// 用例 5：get/list 从 runs 派生 + scope 隔离 + 残条不可见
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_list_derive_from_runs_scoped() {
    let fx = fixture().await;
    let r1 = must_adk(
        fx.host.start(start_req(&fx, "任务一", "k-1")).await,
        "start r1",
    );
    let r2 = must_adk(
        fx.host.start(start_req(&fx, "任务二", "k-2")).await,
        "start r2",
    );

    // 跨 scope：另一父会话的 scope 一律不可见
    let other_scope = SubagentScope::new(
        fx.tenant.to_string(),
        fx.user.to_string(),
        Uuid::now_v7().to_string(),
    );
    assert!(
        must_adk(fx.host.get(&other_scope, &r1.id).await, "跨 scope get").is_none(),
        "跨 scope id 应 None"
    );
    assert!(
        must_adk(fx.host.list(&other_scope).await, "跨 scope list").is_empty(),
        "跨 scope list 应空"
    );

    // 本 scope：两条、created_at 升序（登记序）
    let scope = scope_of(&fx);
    let list = must_adk(fx.host.list(&scope).await, "本 scope list");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, r1.id, "升序首条应为先登记的 r1");
    assert_eq!(list[1].id, r2.id);

    // 直写 runs store 驱动 r1 latest 终态（claim + finish Completed）
    let claimed = match must_adk(
        fx.runs
            .claim("tasks", "test-worker", Duration::from_secs(5))
            .await,
        "claim 首轮",
    ) {
        Some(c) => c,
        None => panic!("队列应有可 claim 的 r1 首轮"),
    };
    assert_eq!(
        claimed.record.session_id.as_deref(),
        Some(r1.session_id.as_str()),
        "claim 应拿到 r1 首轮（oldest first）"
    );
    must_adk(
        fx.runs
            .finish(
                &claimed.record.run_id,
                claimed.epoch,
                RunOutcome::Completed(json!({ "text": "子代理答案" })),
            )
            .await,
        "finish 首轮",
    );
    let got = match must_adk(fx.host.get(&scope, &r1.id).await, "get r1") {
        Some(g) => g,
        None => panic!("get 应命中 r1"),
    };
    assert_eq!(
        got.status,
        SubagentStatus::Completed,
        "latest 终态应派生 Completed"
    );
    assert_eq!(
        got.result.as_deref(),
        Some("子代理答案"),
        "result 取 latest run 文本"
    );

    // 残条（登记存在但 runs 空）：get/list 均不可见（Task 5 sweeper 清理对象）
    let orphan = SubagentLaunch::new("sa-orphan", "orphan", "root", parent_of(&fx), "残条任务");
    let row = must(launch_to_row(&orphan, fx.tenant), "残条 row 构造");
    must(fx.launches.insert(&row).await, "残条 insert");
    assert!(
        must_adk(fx.host.get(&scope, "sa-orphan").await, "残条 get").is_none(),
        "无 runs 的登记不可见"
    );
    let list2 = must_adk(fx.host.list(&scope).await, "残条后 list");
    assert_eq!(list2.len(), 2, "残条不进派生列表");
}

// ---------------------------------------------------------------------------
// 用例 6：Steered 臂（steerer 命中 Delivered）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn send_steers_active_run_via_registry() {
    let fx = fixture().await;
    fx.steerer.set_behavior(SteerBehavior::Delivered("st-9"));
    let r1 = must_adk(
        fx.host.start(start_req(&fx, "长任务", "k-1")).await,
        "start",
    );
    let follow = must_adk(
        fx.host.send(&scope_of(&fx), &r1.id, "压缩到两百字").await,
        "send",
    );
    match follow {
        FollowUp::Steered { steer_id, run_id } => {
            assert_eq!(steer_id, "st-9", "steer_id 应透传 steerer 桥");
            let runs = runs_of(&fx, &r1.session_id).await;
            assert_eq!(runs.len(), 1, "Steered 不新增 run");
            assert_eq!(run_id, runs[0].run_id, "run_id 应指向活跃 latest run");
        }
        other => panic!("应 Steered，实际 {other:?}"),
    }
    let calls = fx.steerer.snapshot_calls();
    assert_eq!(
        calls.last().map(String::as_str),
        Some(r1.session_id.as_str()),
        "steerer 应按子会话 id 被询问"
    );
}

// ---------------------------------------------------------------------------
// 用例 6b：Rejected 兜底臂（steering 路径错误 → Queued 排队，不丢消息——deviations ⑦）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn send_rejected_steering_falls_back_to_queued() {
    let fx = fixture().await;
    fx.steerer
        .set_behavior(SteerBehavior::Rejected("guardrail refused"));
    let r1 = must_adk(
        fx.host.start(start_req(&fx, "守卫任务", "k-1")).await,
        "start",
    );
    let follow = must_adk(
        fx.host.send(&scope_of(&fx), &r1.id, "换条路查").await,
        "send",
    );
    assert!(
        matches!(follow, FollowUp::Queued { .. }),
        "Rejected 应转 Queued 兜底（警告留痕），实际 {follow:?}"
    );
    let runs = runs_of(&fx, &r1.session_id).await;
    assert_eq!(runs.len(), 2, "兜底应新增 follow-up run");
    assert_eq!(
        runs[1].input["text"],
        json!("换条路查"),
        "消息原文入队不丢失"
    );
}

// ---------------------------------------------------------------------------
// 用例 7：Queued 臂（无活跃轮 → follow-up run 排队）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn send_queues_follow_up_when_no_active() {
    let fx = fixture().await; // 默认 steerer = NoActiveRun
    let r1 = must_adk(
        fx.host.start(start_req(&fx, "首轮任务", "k-1")).await,
        "start",
    );
    let follow = must_adk(
        fx.host.send(&scope_of(&fx), &r1.id, "再查一步").await,
        "send",
    );
    let run_id = match follow {
        FollowUp::Queued { run_id } => run_id,
        other => panic!("应 Queued，实际 {other:?}"),
    };
    let runs = runs_of(&fx, &r1.session_id).await;
    assert_eq!(runs.len(), 2, "follow-up 应新增一条 run");
    let latest = runs.last().unwrap_or_else(|| panic!("runs 非空"));
    assert_eq!(latest.run_id, run_id, "Queued.run_id 应指向新 run");
    assert_eq!(
        latest.input["text"],
        json!("再查一步"),
        "follow-up text = message"
    );
    assert_eq!(
        latest.concurrency_key.as_deref(),
        Some(format!("subagent:{}", r1.id).as_str()),
        "并发键保证前轮结束才执行"
    );
    assert!(
        latest.idempotency_key.is_none(),
        "follow-up 无幂等键（模型重复调用是行为非重放，deviations ⑤）"
    );
    assert_eq!(
        latest.input["subagent"]["id"],
        json!(r1.id),
        "launch 同量内嵌"
    );
}

// ---------------------------------------------------------------------------
// 用例 8：cancelled 后 send 拒续（subagent.finished）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn send_refused_after_cancelled() {
    let fx = fixture().await;
    let r1 = must_adk(
        fx.host.start(start_req(&fx, "会被取消", "k-1")).await,
        "start",
    );
    must_adk(fx.host.cancel(&scope_of(&fx), &r1.id).await, "cancel");
    let sent = fx.host.send(&scope_of(&fx), &r1.id, "还想继续").await;
    match sent {
        Err(e) => assert_eq!(e.code, "subagent.finished", "cancelled 拒续应 finished 码"),
        Ok(f) => panic!("cancelled 后 send 应拒绝，实际 {f:?}"),
    }
}

// ---------------------------------------------------------------------------
// 用例 9：cancel 清全部未完结 runs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_requests_all_unfinished_runs() {
    let fx = fixture().await;
    let r1 = must_adk(
        fx.host.start(start_req(&fx, "首轮任务", "k-1")).await,
        "start",
    );
    // 首轮 claim → Running
    let claimed = match must_adk(
        fx.runs
            .claim("tasks", "test-worker", Duration::from_secs(5))
            .await,
        "claim 首轮",
    ) {
        Some(c) => c,
        None => panic!("队列应有可 claim 的首轮"),
    };
    assert_eq!(
        claimed.record.session_id.as_deref(),
        Some(r1.session_id.as_str())
    );
    // follow-up 排队（steerer 默认 NoActiveRun——worker 不在 registry，走 Queued 臂）
    let follow = must_adk(fx.host.send(&scope_of(&fx), &r1.id, "补一条").await, "send");
    assert!(
        matches!(follow, FollowUp::Queued { .. }),
        "follow-up 应排队"
    );
    let before = runs_of(&fx, &r1.session_id).await;
    assert_eq!(before.len(), 2, "Running 首轮 + Queued follow-up 并存");
    assert_eq!(before[0].state, RunState::Running);
    assert_eq!(before[1].state, RunState::Queued);

    // cancel：两 run 全部 request_cancel
    let record = must_adk(fx.host.cancel(&scope_of(&fx), &r1.id).await, "cancel");
    let after = runs_of(&fx, &r1.session_id).await;
    let first = &after[0];
    let second = &after[1];
    assert_eq!(
        second.state,
        RunState::Cancelled,
        "queued follow-up 应立即终态"
    );
    assert_eq!(
        first.state,
        RunState::Running,
        "running 首轮由下一 checkpoint 收尾（store 只打标）"
    );
    assert!(
        first.cancel_requested,
        "running 首轮应带 cancel_requested 标记"
    );
    // latest run（follow-up）已 Cancelled → 派生 record.status == Cancelled
    assert_eq!(record.status, SubagentStatus::Cancelled);
}

// ---------------------------------------------------------------------------
// 用例 10：SteerRegistry 活跃桥原子面（真 Runner + ScriptedLlm + 慢工具窗口）
// ---------------------------------------------------------------------------

/// registry 桥测试慢工具：300ms 窗口内 steer 可送达。
struct SteerSlowTool;

#[async_trait::async_trait]
impl Tool for SteerSlowTool {
    fn name(&self) -> &str {
        "slow_tool"
    }
    fn description(&self) -> &str {
        "registry 桥测试慢工具：延迟后返回"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(json!({ "ok": true, "echo": args }))
    }
}

#[tokio::test]
async fn steer_registry_register_and_steer_roundtrip() {
    // 真 Runner 装配（最小面：app + agent + session service）
    let db = match db_core::Database::test_sqlite().await {
        Ok(db) => db,
        Err(e) => panic!("夹具失败：{e:?}"),
    };
    if let Err(e) = db_migration::migrate(&db).await {
        panic!("业务库迁移失败：{e:?}");
    }
    seed_tenant_user(&db).await;
    let root = std::env::temp_dir().join(format!("subagent-reg-{}", Uuid::now_v7().simple()));
    if std::fs::create_dir_all(&root).is_err() {
        panic!("临时目录创建失败");
    }
    let storage_cfg = StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    };
    let objects = match transcript::storage::ObjectStorage::new(&storage_cfg) {
        Ok(s) => s,
        Err(e) => panic!("对象存储构造失败：{e:?}"),
    };
    let transcript = transcript::TranscriptStore::new(db.clone(), objects);
    let sessions: Arc<dyn adk_session::SessionService> =
        Arc::new(session::DbSessionService::new(db, transcript));
    let tenant = uid(TENANT);
    // 会话先建（runner.run 需要 session 存在；子会话形态 subagent-{uuid}——
    // session-store parse_session_key 宽容面，存储键 = 去前缀 UUID）
    let launch_key = Uuid::now_v7();
    let reg_session = format!("subagent-{launch_key}");
    let created = sessions
        .create(adk_session::CreateRequest {
            app_name: tenant.to_string(),
            user_id: uid(USER).to_string(),
            session_id: Some(reg_session.clone()),
            state: Default::default(),
        })
        .await;
    assert!(
        created.is_ok(),
        "registry 测试会话应可建：{:?}",
        created.err()
    );

    let llm = Arc::new(ScriptedLlm::new(
        "reg-llm",
        [
            ScriptedResponse::function_call("slow_tool", json!({})),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = match LlmAgentBuilder::new("worker")
        .description("registry 桥测试 agent")
        .instruction("按脚本执行。")
        .model(llm.clone() as Arc<dyn Llm>)
        .tool(Arc::new(SteerSlowTool) as Arc<dyn Tool>)
        .build()
    {
        Ok(a) => a,
        Err(e) => panic!("LlmAgent 构建失败：{} {}", e.code, e.message),
    };
    let runner = match Runner::builder()
        .app_name(tenant.to_string())
        .agent(Arc::new(agent))
        .session_service(sessions.clone())
        .build()
    {
        Ok(r) => Arc::new(r),
        Err(e) => panic!("Runner 构建失败：{} {}", e.code, e.message),
    };

    let registry = SteerRegistry::new();
    // 未注册：NoActiveRun
    match registry
        .steer(
            &tenant.to_string(),
            &uid(USER).to_string(),
            &reg_session,
            "msg",
        )
        .await
    {
        SteerAttempt::NoActiveRun => {}
        other => panic!("未注册应 NoActiveRun，实际 {other:?}"),
    }
    // 注册 + 启动活跃 run（慢工具窗口 300ms；150ms 时 steer）
    registry.register(&reg_session, runner.clone());
    let run_runner = runner.clone();
    let user_id = adk_core::UserId::new_unchecked(uid(USER).to_string());
    let session_id = adk_core::SessionId::new_unchecked(reg_session.to_string());
    let run_task = tokio::spawn(async move {
        let stream = run_runner
            .run(user_id, session_id, Content::new("user").with_text("开始"))
            .await;
        // 消费到 run 结束（错误即止——ScriptedLlm 脚本耗尽的收尾形态可接受）
        if let Ok(mut s) = stream {
            while let Some(item) = s.next().await {
                if item.is_err() {
                    break;
                }
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    match registry
        .steer(
            &tenant.to_string(),
            &uid(USER).to_string(),
            &reg_session,
            "插句话",
        )
        .await
    {
        SteerAttempt::Delivered { steer_id } => {
            assert!(!steer_id.is_empty(), "Delivered 应携带框架 steer_id");
        }
        other => panic!("活跃窗口内 steer 应 Delivered，实际 {other:?}"),
    }
    // 注销：NoActiveRun（活跃 run 结束与否均不可经桥触达）
    registry.deregister(&reg_session);
    match registry
        .steer(
            &tenant.to_string(),
            &uid(USER).to_string(),
            &reg_session,
            "again",
        )
        .await
    {
        SteerAttempt::NoActiveRun => {}
        other => panic!("注销后应 NoActiveRun，实际 {other:?}"),
    }
    let _ = run_task.await;
}

// ---------------------------------------------------------------------------
// 用例 F1：fork 复制父历史入子会话 + fork_src_ordinal 登记列
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fork_copies_parent_history_into_child_session() {
    let fx = fixture().await;
    ensure_parent_session(&fx).await;
    seed_parent_codec_rows(&fx, paired_call_rows()).await;
    let record = must_adk(
        fx.host.start(fork_start(&fx, "fork 任务", "k-f1")).await,
        "start fork",
    );
    assert_eq!(
        record.status,
        SubagentStatus::Queued,
        "fork 首轮无人值守 Queued 形态与 fresh 一致"
    );
    // 子会话 transcript：父 codec 行全复制且带 fork- 前缀
    let copied = read_child(&fx, &record.session_id).await;
    assert_eq!(copied.len(), 3, "父 3 行全复制");
    assert_fork_prefix(&copied[0], "inv-1");
    assert_fork_prefix(&copied[1], "inv-2");
    assert_fork_prefix(&copied[2], "inv-3");
    // 登记列：fork_src_ordinal = 复制点父 max ordinal（3）
    let row = match must(fx.launches.get(&record.id).await, "launch get") {
        Some(r) => r,
        None => panic!("launch 行应存在"),
    };
    assert_eq!(
        row.fork_src_ordinal,
        Some(3),
        "登记列 = 复制点父 max ordinal"
    );
    assert_eq!(row.mode, SubagentMode::Fork, "登记行 mode 落 fork");
}

// ---------------------------------------------------------------------------
// 用例 F2：子会话上下文分层——历史复制 + task 由首轮 run 承载
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fork_child_sees_parent_history_plus_task() {
    let fx = fixture().await;
    ensure_parent_session(&fx).await;
    seed_parent_codec_rows(&fx, paired_call_rows()).await;
    let record = must_adk(
        fx.host.start(fork_start(&fx, "接着盘点", "k-f2")).await,
        "start fork",
    );
    // task 不落会话历史——由首轮 run input.text 承载（run 执行时才落子会话）
    let runs = runs_of(&fx, &record.session_id).await;
    assert_eq!(runs.len(), 1, "首轮恰 1 条");
    assert_eq!(
        runs[0].input["text"],
        json!("接着盘点"),
        "task 在首轮 input"
    );
    // 子会话 load 语义（codec::row_to_event 重建）事件数 == 复制数——复制行
    // 天然成为子代理首轮上下文（回放路径零改动即生效）
    let copied = read_child(&fx, &record.session_id).await;
    let mut rebuilt = 0usize;
    for row in &copied {
        match session::store::codec::row_to_event(row) {
            Ok(Some(_)) => rebuilt += 1,
            Ok(None) => panic!("复制行应可经 load 语义重建（codec 形态）"),
            Err(e) => panic!("重建失败：{e:?}"),
        }
    }
    assert_eq!(rebuilt, 3, "复制行全部可重建为子会话历史事件");
}

// ---------------------------------------------------------------------------
// 用例 F3：fork 大小超限拒绝零残条（先限后写——零登记零 enqueue）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fork_refused_over_limit_zero_residue() {
    let fx = fixture_with(SubagentSection {
        fork_max_events: 1,
        ..SubagentSection::default()
    })
    .await;
    ensure_parent_session(&fx).await;
    seed_parent_codec_rows(&fx, paired_call_rows()).await;
    let result = fx.host.start(fork_start(&fx, "超限", "k-f3")).await;
    match result {
        Err(e) => assert_eq!(e.code, "subagent.refused", "fork 大小超限透 refused 协议码"),
        Ok(_) => panic!("超限 fork 应被拒绝"),
    }
    // 零登记零 enqueue：launches 表零行——幂等键未消耗，重放安全
    let rows = must(
        fx.launches.list_by_parent(fx.parent_session).await,
        "list_by_parent",
    );
    assert!(rows.is_empty(), "复制失败零登记（重放安全）");
    // 残会话行存在但零事件：ensure_session 先行的既有顺序一致——孤儿空会话行
    // 无害（零可见零寻址），不回滚 ensure_session（计划 deviations ④ 留痕）
    let all = match db_entities::sessions::Entity::find()
        .all(fx.db.conn())
        .await
    {
        Ok(v) => v,
        Err(e) => panic!("sessions 直查失败：{e}"),
    };
    assert_eq!(all.len(), 2, "父 + 残子会话行（空行无害——purge 随父）");
    let child = match all.iter().find(|s| s.id != fx.parent_session) {
        Some(s) => s.id,
        None => panic!("残子会话行应存在"),
    };
    let events = match fx.transcript.read(child, 0, i64::MAX as u64).await {
        Ok(v) => v,
        Err(e) => panic!("残子回读失败：{e:?}"),
    };
    assert!(events.is_empty(), "先限后写——残子会话零事件");
}

// ---------------------------------------------------------------------------
// 用例 F4：depth 与活跃上限对 fork 零豁免
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fork_respects_max_depth_and_active_limit() {
    // depth 臂：subagent- 前缀父（合法 UUID 形态——排除 scope UUID 臂误伤）
    // + Fork → depth=2 > max_depth=1 拒（fork 不递归由既有约束覆盖）
    let fx = fixture().await;
    let nested = SubagentParent::new(
        fx.tenant.to_string(),
        fx.user.to_string(),
        format!("subagent-{}", Uuid::now_v7()),
        "child",
    );
    let deep = fx
        .host
        .start(SubagentStart::new(
            nested,
            SubagentRequest::new("t").with_mode(SubagentMode::Fork),
        ))
        .await;
    match deep {
        Err(e) => assert_eq!(e.code, "subagent.refused", "fork 不豁免 depth"),
        Ok(_) => panic!("嵌套 fork 应被拒绝（max_depth=1）"),
    }
    // 活跃上限臂：max_running=1 满员后 fork refused（治理面无 fork 特例）
    let fx1 = fixture_with(SubagentSection {
        max_running: 1,
        ..SubagentSection::default()
    })
    .await;
    must_adk(
        fx1.host.start(start_req(&fx1, "占位", "k-occ")).await,
        "占位 start",
    );
    let second = fx1.host.start(fork_start(&fx1, "fork 超员", "k-f4")).await;
    match second {
        Err(e) => assert_eq!(e.code, "subagent.refused", "fork 不豁免活跃上限"),
        Ok(_) => panic!("满员后 fork 应被拒绝（max_running=1）"),
    }
}

// ---------------------------------------------------------------------------
// 用例 F5：start_key 幂等——复制不重跑（幂等预检在复制臂之前短路）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fork_idempotent_by_start_key() {
    let fx = fixture().await;
    ensure_parent_session(&fx).await;
    seed_parent_codec_rows(&fx, paired_call_rows()).await;
    let r1 = must_adk(
        fx.host.start(fork_start(&fx, "首次", "k-f5")).await,
        "start 首次",
    );
    let r2 = must_adk(
        fx.host.start(fork_start(&fx, "重放", "k-f5")).await,
        "start 重放",
    );
    assert_eq!(r2.id, r1.id, "同 start_key 重放返回同一子代理");
    let copied = read_child(&fx, &r1.session_id).await;
    assert_eq!(copied.len(), 3, "复制不重跑——子会话事件不翻倍");
    let runs = runs_of(&fx, &r1.session_id).await;
    assert_eq!(runs.len(), 1, "重放不重复 enqueue 首轮");
}

// ---------------------------------------------------------------------------
// 用例 F6：fresh 零复制回归（fork 与 fresh 行为分叉锚定）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fresh_zero_copy_regression() {
    let fx = fixture().await;
    ensure_parent_session(&fx).await;
    seed_parent_codec_rows(&fx, paired_call_rows()).await;
    let record = must_adk(
        fx.host.start(start_req(&fx, "fresh 任务", "k-f6")).await,
        "start fresh",
    );
    let copied = read_child(&fx, &record.session_id).await;
    assert!(copied.is_empty(), "fresh 子会话零事件（零复制）");
    let row = match must(fx.launches.get(&record.id).await, "launch get") {
        Some(r) => r,
        None => panic!("launch 行应存在"),
    };
    assert_eq!(row.fork_src_ordinal, None, "fresh 登记列 None");
}

// ---------------------------------------------------------------------------
// 用例 F7：fork 子 run 预算派生零 carryover——budget 只读 runLimits slice
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fork_then_child_run_budget_zero_carryover() {
    let fx = fixture().await;
    ensure_parent_session(&fx).await;
    seed_parent_codec_rows(&fx, paired_call_rows()).await;
    let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_model_calls(10)));
    let record = must_adk(
        fx.host
            .start(
                SubagentStart::new(
                    parent_of(&fx),
                    SubagentRequest::new("fork 预算").with_mode(SubagentMode::Fork),
                )
                .with_idempotency_key("k-f7")
                .with_tracker(tracker.clone()),
            )
            .await,
        "start fork",
    );
    // carve 面：父剩余 10 对半 = 5（复制历史不参与 carve——carve 在复制臂之前）
    let runs = runs_of(&fx, &record.session_id).await;
    assert_eq!(
        runs[0].input["runLimits"]["budget"]["maxModelCalls"],
        json!(5),
        "首轮 runLimits.budget = carve slice"
    );
    // 直写 runs store 模拟子 run 完成 → from_runs 派生
    let claimed = match must_adk(
        fx.runs
            .claim("tasks", "test-worker", Duration::from_secs(5))
            .await,
        "claim 首轮",
    ) {
        Some(c) => c,
        None => panic!("队列应有可 claim 的首轮"),
    };
    must_adk(
        fx.runs
            .finish(
                &claimed.record.run_id,
                claimed.epoch,
                RunOutcome::Completed(json!({ "text": "fork 答案" })),
            )
            .await,
        "finish 首轮",
    );
    let scope = scope_of(&fx);
    let got = match must_adk(fx.host.get(&scope, &record.id).await, "get") {
        Some(g) => g,
        None => panic!("get 应命中 fork 子代理"),
    };
    assert_eq!(
        got.budget.max_model_calls,
        Some(5),
        "派生 budget = input slice（复制历史零 carryover）"
    );
    assert_eq!(got.status, SubagentStatus::Completed);
    assert_eq!(got.result.as_deref(), Some("fork 答案"));
}

/// 无定价模型兜底（真机 01a25504 实证）：模型按 schema 传 maxCostUsd → carve 后
/// 子预算带 cost cap，框架 PricingCatalog 无 glm 条目 → cost unknown 硬拒
/// （agent.resource_exhausted，spawn 即败）。host 兜底剥 max_cost + 开 unpriced
/// （调用数上限保留），子 run 不再被成本核算拒绝。
#[tokio::test]
async fn start_strips_cost_cap_for_unpriced_models() {
    let fx = fixture().await;
    let tracker = Arc::new(BudgetTracker::new(
        RunBudget::new().max_model_calls(10).max_cost_usd(2.0),
    ));

    // ask = maxModelCalls 5 + maxCostUsd 2.0（模型按 schema 传入的形态）
    let r = must_adk(
        fx.host
            .start(
                SubagentStart::new(
                    parent_of(&fx),
                    SubagentRequest::new("带成本上限任务")
                        .with_name("cost-cap-probe")
                        .with_budget(RunBudget::new().max_model_calls(5).max_cost_usd(2.0)),
                )
                .with_tracker(tracker.clone()),
            )
            .await,
        "start 带成本上限",
    );
    let runs = runs_of(&fx, &r.session_id).await;
    let budget = &runs[0].input["runLimits"]["budget"];
    assert!(
        budget.get("maxCostUsd").is_none() && budget.get("max_cost_usd").is_none(),
        "cost cap 必须被剥除（无定价模型 cost unknown 硬拒根修）：{budget}"
    );
    assert_eq!(
        budget["maxModelCalls"],
        json!(5),
        "调用数上限保留（预算仍有非成本约束）"
    );
}

// ---- QA-DEF-P2-13①：fresh 子会话继承父会话供应商绑定 ----

/// 父会话行绑定**第二个**供应商（旧盲选 first_team_provider 恒命中首个）——
/// spawn 后子会话行业务列应继承父绑定的第二个（继承语义 > id 序盲选）
#[tokio::test]
async fn spawn_inherits_parent_provider_binding() {
    let fx = fixture().await;
    // 第二供应商（区别于夹具首供应商 host-provider——旧盲选恒命中首个）
    let second = Uuid::now_v7();
    let second_sql = sea_orm::Statement::from_sql_and_values(
        fx.db.backend(),
        "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
         api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
         VALUES (?, ?, ?, 'second-provider', 1, 'https://second.invalid/v1', NULL, NULL, 1, ?, 1)",
        [
            sea_orm::Value::Uuid(Some(second)),
            sea_orm::Value::Uuid(Some(fx.tenant)),
            sea_orm::Value::Uuid(Some(uid(TEAM))),
            sea_orm::Value::Uuid(Some(fx.user)),
        ],
    );
    if let Err(e) = fx.db.conn().execute_raw(second_sql).await {
        panic!("第二供应商种子失败：{e}");
    }
    // 项目行 + 父会话行（sessions.project_id NOT NULL FK 父行；父绑第二供应商）
    let project = Uuid::now_v7();
    for (sql, values) in [
        (
            "INSERT INTO projects (id, tenant_id, team_id, name, created_by, \
             created_at, updated_at) VALUES (?, ?, ?, 'inh-project', ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(project)),
                sea_orm::Value::Uuid(Some(fx.tenant)),
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(fx.user)),
                sea_orm::Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
                sea_orm::Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
            ],
        ),
        (
            "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, \
             project_id, provider_id, source, last_active_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 2, ?, ?, 1, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(fx.parent_session)),
                sea_orm::Value::Uuid(Some(fx.tenant)),
                sea_orm::Value::Uuid(Some(fx.user)),
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(project)),
                sea_orm::Value::Uuid(Some(second)),
                sea_orm::Value::SmallInt(Some(1)),
                sea_orm::Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
                sea_orm::Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
                sea_orm::Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
            ],
        ),
    ] {
        let stmt = sea_orm::Statement::from_sql_and_values(fx.db.backend(), sql, values);
        if let Err(e) = fx.db.conn().execute_raw(stmt).await {
            panic!("父会话/项目种子失败：{e}");
        }
    }
    let _ = must_adk(
        fx.host.start(start_req(&fx, "继承任务", "k-inherit")).await,
        "spawn 应成功",
    );
    // 子会话业务行（id != 父）provider 应继承 = 第二供应商（sqlite uuid 列为
    // BLOB 形态：字符串字面量 SQL 比较恒失配——全量拉取后 Rust 侧过滤）
    let all = fx
        .db
        .conn()
        .query_all_raw(sea_orm::Statement::from_string(
            fx.db.backend(),
            "SELECT id, provider_id FROM sessions;".to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("子会话查询失败：{e}"));
    let rows: Vec<(Uuid, Uuid)> = all
        .iter()
        .filter_map(|r| {
            let id = r.try_get::<Uuid>("", "id").ok()?;
            let provider = r.try_get::<Uuid>("", "provider_id").ok()?;
            (id != fx.parent_session && provider == second).then_some((id, provider))
        })
        .collect();
    assert_eq!(rows.len(), 1, "恰一个子会话行继承第二供应商");
    assert_ne!(rows[0].0, fx.parent_session, "子行非父行");
    let _ = rows[0].1;
}

// ---------------------------------------------------------------------------
// blocking 派发臂（item 338 六面：交付 / 超时降级 / 停靠审批降级 / 取消中断 /
// 幂等重放不丢等待 / 无人值守禁 blocking）
// ---------------------------------------------------------------------------

/// blocking 面夹具配置：可缩轮询间隔与自有上限（其余沿默认——attended 队列
/// "attended-native"、父 run_timeout 600s）。
fn blocking_cfg(poll_ms: u64, own_ms: Option<u64>) -> subagent::BlockingConfig {
    subagent::BlockingConfig {
        poll_interval: Duration::from_millis(poll_ms),
        own_ceiling: own_ms.map(Duration::from_millis),
        ..subagent::BlockingConfig::default()
    }
}

/// 父 run 预置：enqueue（指定队列）+ claim——Running + heartbeat 打点（阻塞
/// 等待的判别/取消监听/预算估算载体）。
async fn claim_parent_run(fx: &Fixture, queue: &str) -> String {
    let run = NewRun::new(
        queue,
        fx.tenant.to_string(),
        fx.user.to_string(),
        "lead",
        json!({ "text": "父轮任务" }),
    )
    .with_session_id(fx.parent_session.to_string());
    match fx.runs.enqueue(run).await {
        Ok(adk_core::Enqueued::Created(_)) | Ok(adk_core::Enqueued::Existing(_)) => {}
        other => panic!("父 run enqueue 失败：{other:?}"),
    }
    match fx
        .runs
        .claim(queue, "blocking-test-worker", Duration::from_secs(30))
        .await
    {
        Ok(Some(claimed)) => claimed.record.run_id,
        other => panic!("父 run claim 失败：{other:?}"),
    }
}

/// 等待子 run 首轮出现（start 的 enqueue 相对 spawn 是异步面——poll 到即返）。
async fn wait_child_run(fx: &Fixture, queue: &str) -> adk_core::RunRecord {
    for _ in 0..100 {
        let runs = must_adk(
            fx.runs.list(RunFilter::default().queue(queue)).await,
            "runs list",
        );
        if let Some(found) = runs.iter().rev().find(|r| {
            r.session_id
                .as_deref()
                .is_some_and(|s| s.starts_with("subagent-"))
        }) {
            return found.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("子 run 2s 内未入队");
}

/// 子 run 的 session_id（Option 收窄——子 run 恒带会话）。
fn session_id_of(record: &adk_core::RunRecord) -> String {
    record.session_id.clone().unwrap_or_default()
}

/// 子 run 认领（tasks 队列——claim 即 Running）。跳过同队列非 child run
///（F-1 场景的排队 notice run——认领后不收尾，继续取下一个直到 child）。
async fn claim_child(fx: &Fixture) -> (String, u64) {
    for _ in 0..20 {
        match fx
            .runs
            .claim("tasks", "blocking-child-worker", Duration::from_secs(30))
            .await
        {
            Ok(Some(claimed)) => {
                if claimed
                    .record
                    .session_id
                    .as_deref()
                    .is_some_and(|s| s.starts_with("subagent-"))
                {
                    return (claimed.record.run_id, claimed.epoch);
                }
                // 非 child run：留在 claim 态不收尾（租约 30s 自然回收），取下一个
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(20)).await,
            other => panic!("子 run claim 失败：{other:?}"),
        }
    }
    panic!("子 run 20 次认领内未取得");
}

/// 阻塞 start 任务收束（spawn 句柄 → record；task panic 透传为 panic）。
async fn join_start(
    handle: tokio::task::JoinHandle<adk_core::Result<adk_core::subagent::SubagentRecord>>,
) -> adk_core::subagent::SubagentRecord {
    match handle.await {
        Ok(result) => must_adk(result, "blocking start"),
        Err(e) => panic!("start 任务 panic：{e}"),
    }
}

/// 面 1（D-1 交付）：attended 父轮 blocking start——子 run 完成 → 回执 Completed
/// 且终答全文进 result；登记条目滞留（D-8 notice 抑制保持）。
#[tokio::test]
async fn blocking_start_awaits_child_and_delivers_result() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, None)).await;
    claim_parent_run(&fx, "attended-native").await;
    let handle = tokio::spawn({
        let host = fx.host.clone();
        let req = start_req(&fx, "blocking 交付调研", "k-blocking-1");
        async move { host.start(req).await }
    });
    let child = wait_child_run(&fx, "tasks").await;
    let (child_run_id, epoch) = claim_child(&fx).await;
    if let Err(e) = fx
        .runs
        .finish(
            &child_run_id,
            epoch,
            RunOutcome::Completed(json!({ "text": "SNMP trap 是网络设备告警通知机制" })),
        )
        .await
    {
        panic!("子 run finish 失败：{} {}", e.code, e.message);
    }
    let record = join_start(handle).await;
    assert_eq!(
        record.status,
        SubagentStatus::Completed,
        "blocking 交付=子 run 终态（父 run 完成时点=交付时点）"
    );
    assert_eq!(
        record.result.as_deref(),
        Some("SNMP trap 是网络设备告警通知机制"),
        "终答全文随回执进父上下文"
    );
    assert!(
        record.error.is_none(),
        "交付路径无降级说明：{:?}",
        record.error
    );
    assert!(
        fx.block_waits.is_blocking(&child.run_id),
        "交付路径登记条目滞留（D-8：该 run 的 notice 投递被抑制）"
    );
}

/// 面 2（D-3 超时降级）：子 run 未终态且自有上限到 → 降级返回在途快照 +
/// 「转后台」说明；子任务不被取消（D-4）、登记条目释放（此后 notice 照常）。
#[tokio::test]
async fn blocking_timeout_degrades_and_child_survives() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, Some(150))).await;
    claim_parent_run(&fx, "attended-native").await;
    let handle = tokio::spawn({
        let host = fx.host.clone();
        let req = start_req(&fx, "超时降级调研", "k-blocking-t");
        async move { host.start(req).await }
    });
    let child = wait_child_run(&fx, "tasks").await;
    let record = join_start(handle).await;
    assert_eq!(
        record.status,
        SubagentStatus::Queued,
        "超时降级返回在途快照"
    );
    let note = record.error.as_deref().unwrap_or_default();
    assert!(note.contains("background"), "降级说明注明转后台：{note}");
    // 子任务不取消（D-4）：子 run 仍 Queued 原样在队
    let runs = runs_of(&fx, &session_id_of(&child)).await;
    assert_eq!(runs.len(), 1, "子 run 恒 1 条");
    assert_eq!(runs[0].state, RunState::Queued, "超时降级不取消子任务");
    assert!(
        !fx.block_waits.is_blocking(&child.run_id),
        "降级释放登记条目——此后子 run 完成 notice 照常投递"
    );
}

/// 面 3（D-2 停靠审批降级）：子 run 停靠审批（checkpoint AwaitingApproval +
/// wait(None)——goal worker park 同形）→ 即刻降级返回 waitingForHuman 快照 +
/// 「去处理」指引；不悬挂、不静默。
#[tokio::test]
async fn blocking_approval_held_degrades_without_hang() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, None)).await;
    claim_parent_run(&fx, "attended-native").await;
    let handle = tokio::spawn({
        let host = fx.host.clone();
        let req = start_req(&fx, "停靠审批调研", "k-blocking-a");
        async move { host.start(req).await }
    });
    let child = wait_child_run(&fx, "tasks").await;
    let (child_run_id, epoch) = claim_child(&fx).await;
    if let Err(e) = fx
        .runs
        .set_checkpoint(
            &child_run_id,
            epoch,
            RunCheckpointRef::AwaitingApproval {
                session_id: session_id_of(&child),
                invocation_id: None,
                fingerprints: vec!["fp-1".into()],
                expires_at: None,
            },
        )
        .await
    {
        panic!("checkpoint 写入失败：{} {}", e.code, e.message);
    }
    if let Err(e) = fx.runs.wait(&child_run_id, epoch, None).await {
        panic!("子 run park 失败：{} {}", e.code, e.message);
    }
    let record = join_start(handle).await;
    assert_eq!(
        record.status,
        SubagentStatus::WaitingForHuman,
        "停靠审批 → waitingForHuman 快照降级返回"
    );
    let note = record.error.as_deref().unwrap_or_default();
    assert!(note.contains("approval"), "降级说明注明停靠审批：{note}");
    assert!(
        !fx.block_waits.is_blocking(&child_run_id),
        "停靠降级释放登记条目（批后完成 notice 照常补报）"
    );
}

/// 面 4（D-4 取消中断）：父 run 被 request_cancel（Running 打标形态）→ 等待
/// 即刻退出（select! 取消臂）+ 降级说明；子任务继续跑完（不级联取消）。
#[tokio::test]
async fn blocking_wait_exits_when_parent_run_cancelled() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, None)).await;
    let parent_run_id = claim_parent_run(&fx, "attended-native").await;
    let handle = tokio::spawn({
        let host = fx.host.clone();
        let req = start_req(&fx, "取消中断调研", "k-blocking-c");
        async move { host.start(req).await }
    });
    let child = wait_child_run(&fx, "tasks").await;
    if let Err(e) = fx.runs.request_cancel(&parent_run_id).await {
        panic!("父 run 取消失败：{} {}", e.code, e.message);
    }
    let record = join_start(handle).await;
    let note = record.error.as_deref().unwrap_or_default();
    assert!(
        note.contains("cancelled"),
        "等待被父轮取消中断，降级说明点名取消：{note}"
    );
    // D-4：子任务继续跑（未被级联取消）
    let runs = runs_of(&fx, &session_id_of(&child)).await;
    assert_eq!(runs[0].state, RunState::Queued, "父取消不级联子任务");
    assert!(
        !fx.block_waits.is_blocking(&child.run_id),
        "取消降级释放登记条目——子任务完成 notice 照常回报"
    );
}

/// 面 5（幂等重放不丢等待）：同 start_key 重放（先创建入队、后重放——串行
/// crash replay 主场景的确定性形态；并发双发窗口是登记 deviations 的既有病态，
/// derive 空窗 not_found，不属本测面）→ 恰 1 条子 run（不重复派发）；子 run
/// Running 期间重放重新进入等待，完成时 blocking 交付同一终答。
#[tokio::test]
async fn blocking_replay_same_start_key_rewaits_without_redispatch() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, None)).await;
    claim_parent_run(&fx, "attended-native").await;
    // 先创建一路（blocking 等待在后台挂着——子 run 已入队）
    let h1 = tokio::spawn({
        let host = fx.host.clone();
        let req = start_req(&fx, "重放调研", "k-replay");
        async move { host.start(req).await }
    });
    let child = wait_child_run(&fx, "tasks").await;
    let sid = session_id_of(&child);
    // 子 run 在途（Queued 未 claim）时重放同 key：幂等预检命中 → 派生非终态
    // 快照 → blocking_tail 重新进入等待（不重复派发、不丢等待）
    let h2 = tokio::spawn({
        let host = fx.host.clone();
        let req = start_req(&fx, "重放调研", "k-replay");
        async move { host.start(req).await }
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let runs = runs_of(&fx, &sid).await;
    assert_eq!(
        runs.len(),
        1,
        "同 start_key 重放不重复派发（恰 1 条子 run）"
    );
    let (child_run_id, epoch) = claim_child(&fx).await;
    if let Err(e) = fx
        .runs
        .finish(
            &child_run_id,
            epoch,
            RunOutcome::Completed(json!({ "text": "重放收敛终答" })),
        )
        .await
    {
        panic!("子 run finish 失败：{} {}", e.code, e.message);
    }
    let r1 = join_start(h1).await;
    let r2 = join_start(h2).await;
    assert_eq!(r1.id, r2.id, "两路收敛同一子代理");
    assert_eq!(
        r1.status,
        SubagentStatus::Completed,
        "创建路径 blocking 交付"
    );
    assert_eq!(
        r2.status,
        SubagentStatus::Completed,
        "重放路径不丢等待（同样 blocking 交付）"
    );
    assert_eq!(r1.result.as_deref(), Some("重放收敛终答"));
    assert_eq!(r2.result.as_deref(), Some("重放收敛终答"));
    let runs = runs_of(&fx, &sid).await;
    assert_eq!(runs.len(), 1, "交付后子 run 数仍 1");
}

/// 面 6（D-5 无人值守禁 blocking）：父 run 在共享队列（goal/scheduler 形态）→
/// start 即回在途快照（异步语义零回归）、无降级说明、不进抑制登记簿。
#[tokio::test]
async fn unattended_parent_run_keeps_async_dispatch() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, None)).await;
    claim_parent_run(&fx, "tasks").await;
    let began = std::time::Instant::now();
    let record = must_adk(
        fx.host
            .start(start_req(&fx, "无人值守调研", "k-unattended"))
            .await,
        "start",
    );
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "无人值守轮立即返回（阻塞回归会在等待臂悬挂）"
    );
    assert_eq!(
        record.status,
        SubagentStatus::Queued,
        "异步语义=入队快照即回"
    );
    assert!(record.error.is_none(), "无人值守无降级说明");
    assert!(
        !fx.block_waits.is_blocking(&record.run_id),
        "无人值守不进抑制登记簿（完成 notice 照常投递）"
    );
}

/// F-2 判别测试辅助：二连接直写 adk_runs.created_at_us（回拨父 run 的 enqueue
/// 锚——模拟「派发晚于 claim」的长任务场景；run store 无更新面，表 schema 见
/// adk-session run_store.rs run_table! 宏，列值=Unix 微秒）。
async fn backdate_parent_created_at(fx: &Fixture, run_id: &str, created_before_now_secs: i64) {
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: fx.runs_url.clone(),
    })
    .await
    .unwrap_or_else(|e| panic!("runs 二连接失败：{e:?}"));
    let created_us = (chrono::Utc::now() - chrono::Duration::seconds(created_before_now_secs))
        .timestamp_micros();
    let stmt = sea_orm::Statement::from_sql_and_values(
        db.backend(),
        "UPDATE adk_runs SET created_at_us = ? WHERE run_id = ?",
        [
            sea_orm::Value::BigInt(Some(created_us)),
            sea_orm::Value::String(Some(run_id.to_string())),
        ],
    );
    if let Err(e) = db.conn().execute_raw(stmt).await {
        panic!("created_at 回拨失败：{e}");
    }
    db.close().await;
}

/// 评审 F-1 判别测试：attended 轮派发时父会话挂一条**排队 notice run**（tasks
/// 队列、比父 run 更晚入队）——判别键不被抢占，blocking 语义保持（旧实现取
/// 「最新非终态 run」会被 notice run 劫持静默退异步）。
#[tokio::test]
async fn queued_notice_run_does_not_hijack_attended_discriminator() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, None)).await;
    claim_parent_run(&fx, "attended-native").await;
    // 排队 notice run（notice.rs Queued 臂入队形态：tasks 队列 + source 内嵌 id
    // + 父会话并发键——比父 run 晚入队，旧 .rev() 取最新非终态会命中它）
    let notice = NewRun::new(
        "tasks",
        fx.tenant.to_string(),
        fx.user.to_string(),
        "lead",
        json!({
            "text": "子代理完成通知",
            "source": "subagent-notice:fake-id",
            "subagent_id": "fake-id",
            "parent_session": fx.parent_session.to_string()
        }),
    )
    .with_session_id(fx.parent_session.to_string());
    match fx.runs.enqueue(notice).await {
        Ok(_) => {}
        other => panic!("notice run enqueue 失败：{other:?}"),
    }
    let handle = tokio::spawn({
        let host = fx.host.clone();
        let req = start_req(&fx, "判别不被劫持调研", "k-f1");
        async move { host.start(req).await }
    });
    let child = wait_child_run(&fx, "tasks").await;
    let (child_run_id, epoch) = claim_child(&fx).await;
    if let Err(e) = fx
        .runs
        .finish(
            &child_run_id,
            epoch,
            RunOutcome::Completed(json!({ "text": "判别不被劫持终答" })),
        )
        .await
    {
        panic!("子 run finish 失败：{} {}", e.code, e.message);
    }
    let record = join_start(handle).await;
    assert_eq!(
        record.status,
        SubagentStatus::Completed,
        "排队 notice run 不抢判别键——blocking 交付保持（旧实现此处为 Queued 异步即回）"
    );
    assert_eq!(record.result.as_deref(), Some("判别不被劫持终答"));
    assert!(record.error.is_none(), "交付路径无降级说明");
    assert!(
        fx.block_waits.is_blocking(&child.run_id),
        "交付滞留登记条目（D-8）"
    );
}

/// 评审 F-2 判别测试（集成）：派发晚于 claim——父 run enqueue 锚回拨 580s
/// （心跳仍新鲜的真实长任务形态），框架硬杀点=claim+600s 距今不足安全余量窗
/// → 等待截止取 0 即刻降级（旧 heartbeat_at 锚会误判剩余 ~570s 白等至硬杀、
/// 父轮 Failed 无回执）。断言：不越硬杀点（快速降级）、说明正常、子任务不受
/// 影响、登记条目释放。
#[tokio::test]
async fn blocking_wait_degrades_instead_of_crossing_kill_point_when_dispatch_late() {
    let fx = fixture_full(SubagentSection::default(), blocking_cfg(20, None)).await;
    let parent_run_id = claim_parent_run(&fx, "attended-native").await;
    backdate_parent_created_at(&fx, &parent_run_id, 580).await;
    let began = std::time::Instant::now();
    let record = must_adk(
        fx.host
            .start(start_req(&fx, "晚派发调研", "k-f2-late"))
            .await,
        "start",
    );
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "距硬杀点不足安全余量窗 → 即刻降级（旧 heartbeat_at 锚会白等至框架硬杀）"
    );
    assert_eq!(record.status, SubagentStatus::Queued, "降级返回在途快照");
    let note = record.error.as_deref().unwrap_or_default();
    assert!(note.contains("background"), "降级说明注明转后台：{note}");
    assert!(
        !fx.block_waits.is_blocking(&record.run_id),
        "降级释放登记条目——子任务完成 notice 照常补报"
    );
}

/// delta N-1 判别测试：历史取消行（框架 finish(Cancelled) 保留 cancel_requested
/// 标志）不被当活跃父轮——活 Running run 在前、历史取消行在后（.rev() 先命中
/// 后者的旧实现会选中它写虚假降级文案），判别必须回落活 run。
#[tokio::test]
async fn active_parent_run_skips_cancelled_history_with_retained_flag() {
    let fx = fixture().await;
    // 活 run（先入队，claim 即 Running）
    let live_id = claim_parent_run(&fx, "attended-native").await;
    // 历史取消行（后入队——.rev() 遍历先命中；Running→request_cancel→finish
    // (Cancelled)，cancel_requested 标志随终态保留）
    let dead = NewRun::new(
        "attended-native",
        fx.tenant.to_string(),
        fx.user.to_string(),
        "lead",
        json!({ "text": "已取消历史轮" }),
    )
    .with_session_id(fx.parent_session.to_string());
    match fx.runs.enqueue(dead).await {
        Ok(_) => {}
        other => panic!("历史 run enqueue 失败：{other:?}"),
    }
    let (dead_id, dead_epoch) = match fx
        .runs
        .claim(
            "attended-native",
            "n1-history-worker",
            Duration::from_secs(30),
        )
        .await
    {
        Ok(Some(claimed)) => (claimed.record.run_id, claimed.epoch),
        other => panic!("历史 run claim 失败：{other:?}"),
    };
    if let Err(e) = fx.runs.request_cancel(&dead_id).await {
        panic!("历史 run request_cancel 失败：{} {}", e.code, e.message);
    }
    if let Err(e) = fx
        .runs
        .finish(&dead_id, dead_epoch, RunOutcome::Cancelled)
        .await
    {
        panic!("历史 run finish 失败：{} {}", e.code, e.message);
    }
    // 终态保留标志的前置实证（guard 的动因；框架若改为清除则本测试天然弱化）
    let dead_row = must_adk(fx.runs.get(&dead_id).await, "历史 run get");
    assert!(
        dead_row.is_some_and(|r| r.cancel_requested && r.state == RunState::Cancelled),
        "前置：finish(Cancelled) 保留 cancel_requested 标志"
    );
    // 判别回落活 run（终态历史行排除）
    let found = subagent::blocking::active_parent_run(
        fx.runs.as_ref(),
        &fx.parent_session.to_string(),
        "attended-native",
    )
    .await
    .unwrap_or_else(|| panic!("判别应命中活 run"));
    assert_eq!(
        found.run_id, live_id,
        "终态历史行（保留 cancel_requested）不命中，判别回落活 run"
    );
    assert_eq!(found.state, RunState::Running, "命中行是活 Running run");
}
