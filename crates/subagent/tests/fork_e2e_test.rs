//! fork 上下文完整性端到端测试（fork 计划 Task 5）：装配形态真链——真 sqlite
//! 双池、真 TranscriptStore、内存 bus 语义（sink spy 直查）、假模型 ScriptedLlm、
//! 真 GoalWorker run_loop 后台自驱，对标 goal integration_test Rig 先例与既有
//! e2e_test 装配（差异只在启动方式经工厂链 start_subagent 工具的 mode 参数——
//! 模型 function_call args 携带 "mode":"fork"，SubagentTools 解析后进 host.start
//! Fork 分支）。
//!
//! 全链五步断言（计划 Produces 编号）：
//! 1. 子会话 transcript：父完整 codec 行全复制且带 fork- 前缀、未闭合尾部被剪、
//!    ordinal 1..N 续排
//! 2. `DbSessionService::load(子会话)` 重建事件 == 复制行集合（回放路径零改动即
//!    生效——fork 上下文完整性最终断言；fork- 前缀过滤与子轮新增行正交，对
//!    worker claim 时序鲁棒）
//! 3. 子 run 被 worker claim 执行（假模型产出文本）→ finish → notice 回报父会话
//!    （既有链在 fork 模式下原样工作——零回归断言）
//! 4. GET `/api/sessions/{父}/subagents` 快照 mode=="fork" 的数据源断言：launches
//!    登记行 mode==Fork 且 row_to_launch 重建一致（快照映射单一源 `launch.mode`
//!    的 wire 透出面由 server-core 装配测试断言 + wire roundtrip 测试承担——
//!    subagent crate 不反依赖 http-api，等价面留痕）
//! 5. 派生 status==Completed、result 文本为假模型产出
//!
//! fresh 对照：同链 mode 缺省（工具 args 无 mode 键）→ 子会话零事件（fork 与
//! fresh 行为分叉在工厂链形态下的锚定；断言点在 start 返回后立刻——单 worker
//! 串行保证子 run 尚未被 claim）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_else(panic!) / is_ok，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::subagent::{SubagentHost as _, SubagentMode, SubagentScope, SubagentStatus};
use adk_core::{
    ActionLedger, DurableRunStore, InMemoryActionLedger, Llm, NewRun, RunFilter, RunState,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SessionService as _;
use adk_session::SqliteRunStore;
use config::{GoalRunBudget, SubagentSection};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};
use subagent::host::{PlatformSubagentHost, SessionSteerer, SteerAttempt, SubagentEventSink};
use subagent::notice::{SubagentActivityHook, SubagentOutcomeSink};
use subagent::store::LaunchStore;
use tokio_util::sync::CancellationToken;
use transcript::{EventKind, EventRole, NewSessionEvent, SessionEvent, TranscriptStore};
use uuid::Uuid;

/// 测试租户（DbSessionService 语义：app_name = tenant UUID 字符串）。
const TENANT: &str = "77777777-7777-7777-7777-777777777777";
/// 测试属主（user_id = owner_user_id UUID 字符串）。
const USER: &str = "88888888-8888-8888-8888-888888888888";
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const TEAM: &str = "99999999-9999-9999-9999-999999999999";
const QUEUE: &str = "subagent-fork-e2e-q";
const AGENT: &str = "subagent_fork_e2e_agent";

/// 字符串转 Uuid（测试常量恒合法）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 测试替身（e2e_test 同款形态）
// ---------------------------------------------------------------------------

/// 无操作 steerer：恒 NoActiveRun——notice 投递走 Queued 臂（Steered 臂由
/// host_test SpySteerer 覆盖，本文件聚焦 fork 上下文链）。
struct NoopSteerer;

#[async_trait::async_trait]
impl SessionSteerer for NoopSteerer {
    async fn steer_if_active(
        &self,
        _app_name: &str,
        _user_id: &str,
        _session_id: &str,
        _message: &str,
    ) -> SteerAttempt {
        SteerAttempt::NoActiveRun
    }
}

/// sink spy：记录 started/finished 回调收到的 record（⑤ 派生终态断言面）。
#[derive(Default)]
struct SinkSpy {
    started: std::sync::Mutex<Vec<adk_core::subagent::SubagentRecord>>,
    finished: std::sync::Mutex<Vec<adk_core::subagent::SubagentRecord>>,
}

impl SinkSpy {
    fn snapshot_started(&self) -> Vec<adk_core::subagent::SubagentRecord> {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn snapshot_finished(&self) -> Vec<adk_core::subagent::SubagentRecord> {
        self.finished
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
    fn on_waiting(&self, _record: &adk_core::subagent::SubagentRecord) {}
    fn on_finished(&self, record: &adk_core::subagent::SubagentRecord) {
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record.clone());
    }
}

/// 无操作 inner sink：SubagentOutcomeSink 装饰器的委派目标（goal 记账语义由
/// goal 域全套件覆盖，本文件只观测 notice 投递与派生面）。
struct NoopSink;

#[async_trait::async_trait]
impl RunOutcomeSink for NoopSink {
    async fn on_started(&self, _ctx: &RunContext) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_usage(&self, _ctx: &RunContext, _total_tokens: i64) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_progress(&self, _ctx: &RunContext, _made_progress: bool) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_approval_held(
        &self,
        _ctx: &RunContext,
        _fingerprints: Vec<String>,
    ) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_finished(
        &self,
        _ctx: &RunContext,
        _end: &RunEnd,
        _usage: i64,
    ) -> util::AppResult<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Rig 装配：真 sqlite 双池 + DbSessionService + ScriptedLlm + 真 worker
//（e2e_test Rig 同款；差异：transcript Arc 暴露——父会话预置/子会话断言通道，
//  host 用同实例，sessions 内部独立构造同 db 句柄互见）
// ---------------------------------------------------------------------------

struct Rig {
    runs: Arc<SqliteRunStore>,
    sessions: Arc<session::DbSessionService>,
    transcript: Arc<TranscriptStore>,
    launches: Arc<LaunchStore>,
    host: Arc<PlatformSubagentHost>,
    spy: Arc<SinkSpy>,
    llm: Arc<ScriptedLlm>,
    tenant: Uuid,
    user: Uuid,
}

impl Rig {
    async fn new(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        // 业务库：subagent_launches/sessions/tenants/users 全表迁移
        let db = match db_core::Database::test_sqlite().await {
            Ok(db) => db,
            Err(e) => panic!("夹具失败：{e:?}"),
        };
        if let Err(e) = db_migration::migrate(&db).await {
            panic!("业务库迁移失败：{e:?}");
        }
        seed_tenant_user(&db).await;
        // 真实持久会话路径：local 对象存储 + transcript（goal integration_test 同款）
        let root =
            std::env::temp_dir().join(format!("subagent-fork-e2e-{}", Uuid::now_v7().simple()));
        if std::fs::create_dir_all(&root).is_err() {
            panic!("临时目录创建失败");
        }
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: root.display().to_string(),
            bucket: String::new(),
            ..Default::default()
        };
        let objects = match transcript::storage::ObjectStorage::new(&storage_cfg) {
            Ok(s) => s,
            Err(e) => panic!("对象存储构造失败：{e}"),
        };
        // TranscriptStore 不可 Clone（装配惯例：各消费方独立构造）——测试断言/
        // 预置实例、sessions 内部实例与 host fork 复制实例同 db 句柄 + 同 root
        // 后端数据互见
        let transcript = Arc::new(transcript::TranscriptStore::new(
            db.clone(),
            objects.clone(),
        ));
        let sessions = Arc::new(session::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), objects),
        ));
        // run store：独立 SQLite 文件（双池裁决）
        let file = std::env::temp_dir().join(format!(
            "subagent-fork-e2e-runs-{}.db",
            Uuid::now_v7().simple()
        ));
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
        let tenant = uid(TENANT);
        let user = uid(USER);
        let launches = Arc::new(LaunchStore::new(db.clone()));
        let spy = Arc::new(SinkSpy::default());
        let cfg = SubagentSection {
            enabled: true,
            queue: QUEUE.into(),
            ..SubagentSection::default()
        };
        let host = Arc::new(PlatformSubagentHost::new(
            runs.clone() as Arc<dyn DurableRunStore>,
            transcript.clone(),
            sessions.clone() as Arc<dyn adk_session::SessionService>,
            launches.clone(),
            cfg,
            Arc::new(NoopSteerer) as Arc<dyn SessionSteerer>,
            spy.clone() as Arc<dyn SubagentEventSink>,
            subagent::BlockingConfig::default(),
            Arc::new(subagent::BlockWaitRegistry::new()),
        ));
        let llm = Arc::new(ScriptedLlm::new("subagent-fork-e2e-llm", responses));
        Self {
            runs,
            sessions,
            transcript,
            launches,
            host,
            spy,
            llm,
            tenant,
            user,
        }
    }

    /// 父会话行建立（transcript.append 需会话行存在——预置前置）。
    async fn ensure_parent_session(&self, parent: Uuid) {
        let created = self
            .sessions
            .create(adk_session::CreateRequest {
                app_name: self.tenant.to_string(),
                user_id: self.user.to_string(),
                session_id: Some(parent.to_string()),
                state: Default::default(),
            })
            .await;
        assert!(
            created.is_ok(),
            "父会话行建立失败：{:?}",
            created.err().map(|e| (e.code, e.message))
        );
    }

    /// 父会话预置 codec 行（transcript.append 直写——host 同实例互见）。
    async fn seed_parent_rows(&self, parent: Uuid, rows: Vec<NewSessionEvent>) {
        let mut rows = rows;
        if let Err(e) = self.transcript.append(parent, &mut rows).await {
            panic!("父会话预置失败：{e:?}");
        }
    }

    /// 会话行回读（limit 用 i64::MAX 口径——sqlite 方言把 LIMIT 绑定为 i64，
    /// u64::MAX PosOverflow；fork 实证坑同款口径）。
    async fn read_rows(&self, session: Uuid) -> Vec<SessionEvent> {
        match self.transcript.read(session, 0, i64::MAX as u64).await {
            Ok(v) => v,
            Err(e) => panic!("会话行回读失败：{e:?}"),
        }
    }

    /// 某会话全部 run（session 过滤——派生面查询口径）。
    async fn runs_of_session(&self, session: &str) -> Vec<adk_core::RunRecord> {
        match self
            .runs
            .list(RunFilter::default().session_id(session))
            .await
        {
            Ok(list) => list,
            Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
        }
    }
}

/// seed 租户与属主父行（sessions FK 依赖；goal integration_test 同款）。
async fn seed_tenant_user(db: &db_core::Database) {
    let tenant = uid(TENANT);
    let user = uid(USER);
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("subagent-fork-e2e-test".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("subagent-fork-e2e-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("fork e2e 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：fallback_team 需要租户已有 teams 行
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("默认团队".into())),
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 供应商行（sessions.provider_id 必选语义 FK 父行）
        (
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES (?, ?, ?, 'fork-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uid("fork-provider"))),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(user)),
            ],
        ),
    ] {
        if db
            .conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                sql,
                values,
            ))
            .await
            .is_err()
        {
            panic!("租户/属主父行造数失败");
        }
    }
}

/// 经工厂构造 GoalWorker（Runner 挂 SubagentTools 四工具 + ScriptedLlm；outcome
/// 传 SubagentOutcomeSink 装饰器——Noop inner + 真 notice 投递链。e2e_test
/// make_worker 同款）。
fn make_worker(rig: &Rig) -> GoalWorker {
    let factory: Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> = {
        let runs = rig.runs.clone();
        let sessions = rig.sessions.clone();
        let llm = rig.llm.clone();
        let host = rig.host.clone();
        let app_name = rig.tenant.to_string();
        Arc::new(move || {
            let ledger: Arc<dyn ActionLedger> = Arc::new(InMemoryActionLedger::new());
            let mut agent_builder = LlmAgentBuilder::new(AGENT)
                .description("fork e2e 测试 agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>);
            for t in adk_agent::subagents::SubagentTools::new(host.clone()).tools() {
                agent_builder = agent_builder.tool(t);
            }
            let agent = match agent_builder.build() {
                Ok(a) => a,
                Err(e) => panic!("LlmAgent 构建失败：{} {}", e.code, e.message),
            };
            match Runner::builder()
                .app_name(app_name.clone())
                .agent(Arc::new(agent))
                .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
                .durable_run_store(runs.clone() as Arc<dyn DurableRunStore>)
                .action_ledger(ledger)
                .build()
            {
                Ok(r) => Ok(r),
                Err(e) => panic!("Runner 构建失败：{} {}", e.code, e.message),
            }
        })
    };
    let cfg = GoalWorkerConfig {
        queue: QUEUE.into(),
        worker_id: "subagent-fork-e2e-worker".into(),
        lease_ttl: Duration::from_secs(5),
        poll_interval: Duration::from_millis(20),
        heartbeat_interval: Duration::from_millis(200),
        max_attempts: 3,
        empty_run_blocked_threshold: 3,
        run_budget: GoalRunBudget::default(),
        target: AGENT.into(),
        wait_until_secs: None,
        // 标注联动 hook：notice run 认领窗口 agent_path 标注（既有链 fork 模式
        // 原样工作——零回归面的一部分）
        activity_hook: Some(Arc::new(SubagentActivityHook::new(rig.sessions.clone()))),
        event_forwarder: None,
        // 治理两挂点 None（终审 fork T3「夹具形态漂移」收口：80a1c34 加字段本
        // 夹具未随批——fork e2e 不走审批停靠/治理审计面，None 即本测语境）
        approval_service: None,
        audit: None,
        verify_every_rounds: 0,
    };
    let sink: Arc<dyn RunOutcomeSink> = Arc::new(SubagentOutcomeSink::new(
        Arc::new(NoopSink),
        rig.launches.clone(),
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        Arc::new(NoopSteerer) as Arc<dyn SessionSteerer>,
        rig.spy.clone() as Arc<dyn SubagentEventSink>,
        rig.sessions.clone(),
        4000,
        QUEUE,
        Arc::new(subagent::BlockWaitRegistry::new()),
    ));
    match GoalWorker::new(
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone() as Arc<dyn adk_session::SessionService>,
        Arc::new(goal::FactoryRunnerProvider(move || factory())),
        sink,
        cfg,
    ) {
        Ok(w) => w,
        Err(e) => panic!("GoalWorker 构造失败：{e}"),
    }
}

/// 后台驱动 worker 循环（真装配形态：run_loop 自驱吞队列）。
fn spawn_loop(worker: GoalWorker, shutdown: CancellationToken) {
    tokio::spawn(async move {
        let _ = worker.run_loop(shutdown).await;
    });
}

/// 轮询直至判定成立（run_loop 异步驱动无同步点可等；15s 超时即 panic）。
async fn wait_for(what: &'static str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if check().await {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("15s 内未满足：{what}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------------------
// codec 行辅助（host_test fork 段同款形态：RowMeta JSON 全字段齐备——serde 无
// rename_all 且无 default，row_to_event/load 反序列化可成功重建）
// ---------------------------------------------------------------------------

/// codec 行 meta（RowMeta JSON 形态）。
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

/// FunctionCall part（锁定源码 untagged 序列化形态——to_value 生成）。
fn fork_call_part(id: &str) -> Value {
    serde_json::to_value(adk_core::Part::FunctionCall {
        name: "deps_tool".into(),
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
            name: "deps_tool".into(),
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
fn codec_row(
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

/// 两轮完整对话 codec 行组：轮 1 user+model、轮 2 配对 call/result。
fn two_complete_turns() -> Vec<NewSessionEvent> {
    vec![
        codec_row(
            EventKind::MESSAGE,
            Some(EventRole::USER),
            "第一轮：帮我梳理依赖清单",
            "inv-f1-1",
            "user",
            vec![],
        ),
        codec_row(
            EventKind::MESSAGE,
            Some(EventRole::ASSISTANT),
            "已梳理：三个直接依赖",
            "inv-f1-2",
            "model",
            vec![],
        ),
        codec_row(
            EventKind::MESSAGE,
            Some(EventRole::USER),
            "第二轮：查一下哪个已过期",
            "inv-f1-3",
            "user",
            vec![],
        ),
        codec_row(
            EventKind::TOOL_CALL,
            Some(EventRole::ASSISTANT),
            "我来查过期",
            "inv-f1-4",
            "model",
            vec![fork_call_part("call-1")],
        ),
        codec_row(
            EventKind::TOOL_RESULT,
            Some(EventRole::TOOL),
            "查到了：app-a 已过期",
            "inv-f1-5",
            "tool",
            vec![fork_response_part("call-1")],
        ),
    ]
}

/// 未闭合尾部 tool_call（call-9 无应答——"calls still waiting for a response
/// left out" 的字面剪除对象）。
fn unclosed_tail_call() -> NewSessionEvent {
    codec_row(
        EventKind::TOOL_CALL,
        Some(EventRole::ASSISTANT),
        "尾部未闭合调用",
        "inv-f1-6",
        "model",
        vec![fork_call_part("call-9")],
    )
}

/// 行的 invocation_id（meta JSON 直取——fork- 前缀断言面）。
fn invocation_of(row: &SessionEvent) -> String {
    row.meta
        .as_ref()
        .and_then(|m| m.get("invocation_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// 子会话行键（session_id 去 subagent- 前缀——复制目标与 sessions 行同键）。
fn child_key(session_id: &str) -> Uuid {
    Uuid::parse_str(session_id.strip_prefix("subagent-").unwrap_or(session_id)).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 用例一：fork 上下文完整性全链五步断言（工厂链 start_subagent(mode="fork")）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_fork_context_integrity_full_chain() {
    // 脚本四响应（单 worker 串行——顺序确定）：父轮 function_call(mode=fork) →
    // 父轮收尾 → 子轮结论 → notice 轮收尾
    let rig = Rig::new(vec![
        ScriptedResponse::function_call(
            "start_subagent",
            json!({
                "task": "接着两轮对话继续调查依赖",
                "name": "续查员",
                "mode": "fork"
            }),
        ),
        ScriptedResponse::text("已 fork 子代理接续上下文。"),
        ScriptedResponse::text("fork 子代理结论：继承上下文后继续调查完成。"),
        ScriptedResponse::text("已收到 fork 回报。"),
    ])
    .await;
    let parent = Uuid::now_v7();
    rig.ensure_parent_session(parent).await;
    // 父会话预置：两轮完整对话（5 codec 行）+ 一条未闭合尾部 tool_call
    let mut seed = two_complete_turns();
    seed.push(unclosed_tail_call());
    rig.seed_parent_rows(parent, seed).await;

    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());
    // ① 父会话 run 入队（无人值守形态直入共享队列——工厂链起点）
    let first = NewRun::new(
        QUEUE,
        TENANT,
        USER,
        AGENT,
        json!({ "text": "请 fork 一个子代理接着查" }),
    )
    .with_session_id(parent.to_string());
    match (rig.runs.clone() as Arc<dyn DurableRunStore>)
        .enqueue(first)
        .await
    {
        Ok(_) => {}
        Err(e) => panic!("父 run 入队失败：{} {}", e.code, e.message),
    }
    // start_subagent 工具执行 → sink.on_started（enqueue 后返回前发出）
    let spy = rig.spy.clone();
    wait_for("sink.on_started 到达", || async {
        !spy.snapshot_started().is_empty()
    })
    .await;
    let started = rig.spy.snapshot_started();
    let record_id = started[0].id.clone();
    let child_session = started[0].session_id.clone();
    if child_session != format!("subagent-{record_id}") {
        panic!("子会话应为 subagent-{record_id} 形态，实际 {child_session}");
    }

    // ---- 断言 1：子会话 transcript——父完整行全复制带 fork- 前缀、复制点尾部
    // ---- 未闭合段被剪、ordinal 1..N 续排。
    // ---- 修剪语义对齐（计划偏差③字面）：剪的是**复制点尾部**未闭合段——真链
    // ---- 中即 runner 落库的 start_subagent function_call 行（发起调用的
    // ---- tool_result 尚未落库，子会话无"自己被创建"的残影）；预置行组的
    // ---- inv-f1-6 相对复制点已是历史中段，按 "as it stands" 本义原样保留。
    // ---- fork- 前缀过滤与子轮新增行正交，对 worker claim 时序鲁棒。
    let rows = rig.read_rows(child_key(&child_session)).await;
    let copied: Vec<&SessionEvent> = rows
        .iter()
        .filter(|r| invocation_of(r).starts_with("fork-"))
        .collect();
    if copied.len() != 7 {
        panic!(
            "fork- 前缀复制行应恰 7（父预置 6 行全部保留 + 父轮 user turn；复制点尾部 \
             未闭合 start_subagent 调用被剪），实际 {}",
            copied.len()
        );
    }
    for (i, row) in copied.iter().enumerate() {
        let want_ordinal = (i + 1) as i64;
        if row.ordinal != want_ordinal {
            panic!(
                "复制行 ordinal 应 1..N 续排，第 {} 行期望 {want_ordinal} 实际 {}",
                i + 1,
                row.ordinal
            );
        }
    }
    for (i, want_text) in [
        "第一轮：帮我梳理依赖清单",
        "已梳理：三个直接依赖",
        "第二轮：查一下哪个已过期",
        "我来查过期",
        "查到了：app-a 已过期",
        "尾部未闭合调用",
    ]
    .into_iter()
    .enumerate()
    {
        if copied[i].text.as_deref() != Some(want_text) {
            panic!(
                "复制行 {} text 应等值父行 {want_text:?}，实际 {:?}",
                i + 1,
                copied[i].text
            );
        }
        let want_inv = format!("fork-inv-f1-{}", i + 1);
        if invocation_of(copied[i]) != want_inv {
            panic!(
                "复制行 {} invocation_id 应 {want_inv}，实际 {}",
                i + 1,
                invocation_of(copied[i])
            );
        }
    }
    // 第 7 行 = 父轮 user turn（runner 落库 codec 行，复制时加 fork- 前缀——
    // 父轮进行中的即时快照形态）
    if copied[6].text.as_deref() != Some("请 fork 一个子代理接着查") {
        panic!("复制行 7 应为父轮 user turn，实际 {:?}", copied[6].text);
    }
    // 历史中段未闭合调用（inv-f1-6）原样保留已在上面逐行检查中锚定——偏差③：
    // 修剪只处理复制点尾部段，预置行组相对复制点已非尾部
    // 复制点尾部未闭合段（start_subagent function_call 残影）不得进子会话
    let fc_residual = copied.iter().any(|r| {
        r.text
            .as_deref()
            .is_some_and(|t| t.contains("start_subagent"))
    });
    if fc_residual {
        panic!("子会话不得含 start_subagent 调用残影行（复制点尾部未闭合段应被剪）");
    }

    // ---- 断言 2：DbSessionService.load 语义（SessionService::get 公开面——
    // ---- 内部即 load(tenant, owner, sid) 的 transcript 读 + codec 重建）重建
    // ---- 事件 == 复制行集合（回放路径零改动即生效——fork 上下文完整性最终
    // ---- 断言；同以 fork- 前缀过滤锚定复制体，子轮执行行正交）
    let session = match rig
        .sessions
        .get(adk_session::GetRequest {
            app_name: rig.tenant.to_string(),
            user_id: rig.user.to_string(),
            session_id: child_session.clone(),
            num_recent_events: None,
            after: None,
        })
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("子会话 load 语义（get）失败：{} {}", e.code, e.message),
    };
    let rebuilt = session.events().all();
    let fork_events: Vec<_> = rebuilt
        .iter()
        .filter(|ev| ev.invocation_id.starts_with("fork-"))
        .collect();
    if fork_events.len() != 7 {
        panic!(
            "load 重建的 fork- 前缀事件应恰 7（父预置 6 + 父轮 user turn），实际 {}（全部 {}）",
            fork_events.len(),
            rebuilt.len()
        );
    }
    for (i, ev) in fork_events.iter().take(6).enumerate() {
        let want = format!("fork-inv-f1-{}", i + 1);
        if ev.invocation_id != want {
            panic!(
                "重建事件第 {} 条 invocation_id 应 {want}，实际 {}",
                i + 1,
                ev.invocation_id
            );
        }
    }

    // ---- 断言 3+5：子 run 被 worker claim 执行（假模型产出）→ finish →
    // ---- notice 回报父会话（既有链 fork 模式零回归）；派生 Completed +
    // ---- result 文本为假模型产出
    let spy = rig.spy.clone();
    wait_for("sink.on_finished 到达且 Completed", || async {
        spy.snapshot_finished()
            .last()
            .is_some_and(|r| r.status == SubagentStatus::Completed && r.id == record_id)
    })
    .await;
    let finished = rig.spy.snapshot_finished();
    let done = &finished[finished.len() - 1];
    if !done
        .result
        .as_deref()
        .is_some_and(|t| t.contains("继续调查完成"))
    {
        panic!(
            "子代理 result 应为假模型产出的结论文本，实际 {:?}",
            done.result
        );
    }
    // notice 回报：父会话 notice run 入队并被 claim 执行完（source 内嵌子代理 id）
    let parent_str = parent.to_string();
    let expected_source = format!("subagent-notice:{record_id}");
    wait_for("父会话 notice run 完结", || async {
        rig.runs_of_session(&parent_str).await.iter().any(|r| {
            r.input.get("source").and_then(Value::as_str) == Some(expected_source.as_str())
                && r.state == RunState::Completed
        })
    })
    .await;

    // ---- 断言 4：GET /api/sessions/{父}/subagents 快照 mode=="fork" 的数据源：
    // ---- launches 登记行 mode==Fork + fork_src_ordinal 登记 + row_to_launch
    // ---- 重建一致（wire 快照映射单一源 = launch.mode——server-core 装配测试
    // ---- 与 wire roundtrip 测试承担映射面断言，此处锚定数据源）
    let row = match rig.launches.get(&record_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("launch 登记行应存在 {record_id}"),
        Err(e) => panic!("launches.get 失败：{e:?}"),
    };
    if row.mode != SubagentMode::Fork {
        panic!("登记行 mode 应为 fork，实际 {:?}", row.mode);
    }
    let src_ordinal = row.fork_src_ordinal.unwrap_or_default();
    if src_ordinal < 8 {
        panic!(
            "fork_src_ordinal 应 >= 复制时刻父 max ordinal 8（6 预置 + user turn + 被剪 \
             start_subagent 调用行），实际 {src_ordinal}"
        );
    }
    let launch = match subagent::row_to_launch(&row) {
        Ok(l) => l,
        Err(e) => panic!("row_to_launch 重建失败：{e}"),
    };
    if launch.mode != SubagentMode::Fork {
        panic!(
            "重建 launch.mode 应为 fork（快照 mode 数据源），实际 {:?}",
            launch.mode
        );
    }

    // ---- 断言 5：GET 回读等价面（host.get 派生）——status/result 终态
    let scope = SubagentScope::new(TENANT, USER, parent.to_string());
    let read = match rig.host.get(&scope, &record_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("GET 回读应命中 {record_id}"),
        Err(e) => panic!("host.get 失败：{} {}", e.code, e.message),
    };
    if read.status != SubagentStatus::Completed {
        panic!("回读 status 应 Completed，实际 {:?}", read.status);
    }
    if !read
        .result
        .as_deref()
        .is_some_and(|t| t.contains("继续调查完成"))
    {
        panic!("回读 result 应含假模型结论文本，实际 {:?}", read.result);
    }
    shutdown.cancel();
}

// ---------------------------------------------------------------------------
// 用例二：fresh 对照——同链 mode 缺省 → 子会话零复制事件（行为分叉锚定）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_fresh_mode_default_zero_copy() {
    // 脚本四响应：function_call 无 mode 键（fresh 缺省路径——工具 schema enum
    // 缺省语义的工厂链形态）+ 父轮收尾 + 子轮 + notice 轮（脚本耗尽会让父 run
    // 快速 Failed 并提前放行子 run claim——补足保持链路终态干净）
    let rig = Rig::new(vec![
        ScriptedResponse::function_call(
            "start_subagent",
            json!({ "task": "fresh 任务无历史", "name": "新查员" }),
        ),
        ScriptedResponse::text("已派出全新子代理。"),
        ScriptedResponse::text("fresh 子代理完成。"),
        ScriptedResponse::text("已收到回报。"),
    ])
    .await;
    let parent = Uuid::now_v7();
    rig.ensure_parent_session(parent).await;
    // 父会话同样预置完整历史（fork/fresh 同起点的分叉对照前提）
    rig.seed_parent_rows(parent, two_complete_turns()).await;

    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());
    let first = NewRun::new(
        QUEUE,
        TENANT,
        USER,
        AGENT,
        json!({ "text": "请派一个全新子代理" }),
    )
    .with_session_id(parent.to_string());
    match (rig.runs.clone() as Arc<dyn DurableRunStore>)
        .enqueue(first)
        .await
    {
        Ok(_) => {}
        Err(e) => panic!("父 run 入队失败：{} {}", e.code, e.message),
    }
    let spy = rig.spy.clone();
    wait_for("sink.on_started 到达", || async {
        !spy.snapshot_started().is_empty()
    })
    .await;
    let started = rig.spy.snapshot_started();
    let record_id = started[0].id.clone();
    let child_session = started[0].session_id.clone();

    // 零复制锚定（时序无关）：fresh 子会话任意时刻不得出现 fork- 前缀行——
    // 子轮自身落库行 invocation 为 runner 原生形态，与 fork 复制体正交
    let child = child_key(&child_session);
    let rows = rig.read_rows(child).await;
    let copied = rows
        .iter()
        .filter(|r| invocation_of(r).starts_with("fork-"))
        .count();
    if copied != 0 {
        panic!("fresh 子会话不得有 fork- 前缀复制行（mode 缺省零复制），实际 {copied} 行");
    }
    // 登记行锚定：mode==Fresh、fork_src_ordinal None（fork 与 fresh 行为分叉）
    let row = match rig.launches.get(&record_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("launch 登记行应存在 {record_id}"),
        Err(e) => panic!("launches.get 失败：{e:?}"),
    };
    if row.mode != SubagentMode::Fresh {
        panic!("fresh 登记行 mode 应为 fresh，实际 {:?}", row.mode);
    }
    if row.fork_src_ordinal.is_some() {
        panic!(
            "fresh 登记行 fork_src_ordinal 应 None，实际 {:?}",
            row.fork_src_ordinal
        );
    }
    shutdown.cancel();
}
