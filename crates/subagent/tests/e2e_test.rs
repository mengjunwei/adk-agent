//! 子代理端到端全链集成测试（subagent P3 Task 6）：launch → 子 run 独立子会话
//! 执行 → finish → notice 注入父会话（agent_path 标注）→ GET 回读 Completed 的
//! 七步断言 + 工具天花板拒绝测试。
//!
//! 装配形态（等价路径，计划授权：Task 5 server-core 装配并行实现中——本文件
//! 直构 PlatformSubagentHost + GoalWorker，Task 5 合入后真路由覆盖由装配测试
//! 承担）：真 sqlite 双池（业务库 + adk_runs 独立文件）+ DbSessionService 真实
//! 持久会话路径 + ScriptedLlm 假模型 + 真 worker run_loop 后台自驱。父轮 run
//! 直接入队共享队列（无人值守父轮同样可发起子代理——Task 4 goal 链装配语义的
//! 等价小实例），agent 挂 SubagentTools 四工具（工厂闭包注入）+ EchoTool。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_else(panic!) / is_ok，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::subagent::{
    SubagentHost as _, SubagentParent, SubagentRequest, SubagentScope, SubagentStart,
    SubagentStatus, ToolCeiling,
};
use adk_core::{
    ActionLedger, DurableRunStore, InMemoryActionLedger, Llm, NewRun, PolicyDecision, RunFilter,
    RunRecord, RunState, Tool, ToolContext, ToolPolicy, ToolPolicyRequest,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use config::{GoalRunBudget, SubagentSection};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink};
use sea_orm::{ColumnTrait, ConnectionTrait as _, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use subagent::host::{PlatformSubagentHost, SessionSteerer, SteerAttempt, SubagentEventSink};
use subagent::notice::{SubagentActivityHook, SubagentOutcomeSink};
use subagent::store::LaunchStore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// 测试租户（DbSessionService 语义：app_name = tenant UUID 字符串）。
const TENANT: &str = "55555555-5555-5555-5555-555555555555";
/// 测试属主（user_id = owner_user_id UUID 字符串）。
const USER: &str = "66666666-6666-6666-6666-666666666666";
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const TEAM: &str = "77777777-7777-7777-7777-777777777777";
const QUEUE: &str = "subagent-e2e-q";
const AGENT: &str = "subagent_e2e_agent";

/// 字符串转 Uuid（测试常量恒合法）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 测试替身
// ---------------------------------------------------------------------------

/// 越权工具：ceiling 测试里"父工具集外"的执行对象（agent 上有、allowed 集没有）。
struct EchoTool;

#[async_trait::async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo_tool"
    }
    fn description(&self) -> &str {
        "测试回声工具：原样返回参数"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        Ok(json!({ "echo": args }))
    }
}

/// 无操作 steerer：恒 NoActiveRun——notice 投递走 Queued 臂（父轮已结束的真实
/// 形态；Steered 臂由 host_test SpySteerer 覆盖，本文件聚焦 Queued 链）。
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

/// sink spy：记录四回调收到的 record（started/running/finished 全链断言面）。
#[derive(Default)]
struct SinkSpy {
    started: std::sync::Mutex<Vec<adk_core::subagent::SubagentRecord>>,
    running: std::sync::Mutex<Vec<adk_core::subagent::SubagentRecord>>,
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
    fn snapshot_running(&self) -> Vec<adk_core::subagent::SubagentRecord> {
        self.running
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
    fn on_running(&self, record: &adk_core::subagent::SubagentRecord) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record.clone());
    }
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

/// 无操作 inner sink：SubagentOutcomeSink 装饰器的委派目标（goal lifecycle 的
/// 测试替代——goal 记账语义已由 goal 域全套件覆盖，本文件只观测 subagent 臂）。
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
// ---------------------------------------------------------------------------

struct Rig {
    db: db_core::Database,
    runs: Arc<SqliteRunStore>,
    sessions: Arc<session::DbSessionService>,
    launches: Arc<LaunchStore>,
    host: Arc<PlatformSubagentHost>,
    spy: Arc<SinkSpy>,
    llm: Arc<ScriptedLlm>,
    tenant: Uuid,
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
        let root = std::env::temp_dir().join(format!("subagent-e2e-{}", Uuid::now_v7().simple()));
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
        // TranscriptStore 不可 Clone（装配惯例：各消费方独立构造）——sessions 内部
        // 实例与 host fork 复制实例分离，同一 db 句柄 + 同 root 后端数据互见
        let transcript = transcript::TranscriptStore::new(db.clone(), objects.clone());
        let sessions = Arc::new(session::DbSessionService::new(db.clone(), transcript));
        // run store：独立 SQLite 文件（双池裁决）
        let file =
            std::env::temp_dir().join(format!("subagent-e2e-runs-{}.db", Uuid::now_v7().simple()));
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
        let launches = Arc::new(LaunchStore::new(db.clone()));
        let spy = Arc::new(SinkSpy::default());
        let cfg = SubagentSection {
            enabled: true,
            queue: QUEUE.into(),
            ..SubagentSection::default()
        };
        let host = Arc::new(PlatformSubagentHost::new(
            runs.clone() as Arc<dyn DurableRunStore>,
            Arc::new(transcript::TranscriptStore::new(db.clone(), objects)),
            sessions.clone() as Arc<dyn adk_session::SessionService>,
            launches.clone(),
            cfg,
            Arc::new(NoopSteerer) as Arc<dyn SessionSteerer>,
            spy.clone() as Arc<dyn SubagentEventSink>,
            subagent::BlockingConfig::default(),
            Arc::new(subagent::BlockWaitRegistry::new()),
        ));
        let llm = Arc::new(ScriptedLlm::new("subagent-e2e-llm", responses));
        Self {
            db,
            runs,
            sessions,
            launches,
            host,
            spy,
            llm,
            tenant,
        }
    }

    /// 子会话全部 run（session 过滤——派生面查询口径）。
    async fn runs_of_session(&self, session: &str) -> Vec<RunRecord> {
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
                sea_orm::Value::String(Some("subagent-e2e-test".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("subagent-e2e-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("e2e 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：run 启动经 DbSessionService create，
        // fallback_team 需要租户已有未归档 teams 行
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
             VALUES (?, ?, ?, 'provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uid("provider"))),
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

/// 经工厂构造 GoalWorker（Runner 挂四工具 + EchoTool + ScriptedLlm；outcome
/// 传 SubagentOutcomeSink 装饰器——Noop inner + 真 notice 投递链）。
fn make_worker(rig: &Rig) -> GoalWorker {
    let factory: Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> = {
        let runs = rig.runs.clone();
        let sessions = rig.sessions.clone();
        let llm = rig.llm.clone();
        let host = rig.host.clone();
        let app_name = rig.tenant.to_string();
        Arc::new(move || {
            let ledger: Arc<dyn ActionLedger> = Arc::new(InMemoryActionLedger::new());
            // SubagentTools 四工具（Task 4 goal 链装配语义的等价小实例：工厂闭包
            // 捕获 host 逐个 .tool() 注入——无人值守父轮可发起子代理）
            let mut agent_builder = LlmAgentBuilder::new(AGENT)
                .description("e2e 测试 agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .tool(Arc::new(EchoTool) as Arc<dyn Tool>);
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
        worker_id: "subagent-e2e-worker".into(),
        lease_ttl: Duration::from_secs(5),
        poll_interval: Duration::from_millis(20),
        heartbeat_interval: Duration::from_millis(200),
        max_attempts: 3,
        empty_run_blocked_threshold: 3,
        run_budget: GoalRunBudget::default(),
        target: AGENT.into(),
        wait_until_secs: None,
        // 标注联动 hook（Task 3 产物上场）：notice run 认领窗口 agent_path 标注
        //（子代理 id 经 run input source 内嵌串解析——无共享内存板）
        activity_hook: Some(Arc::new(SubagentActivityHook::new(rig.sessions.clone()))),
        // 无人值守轮事件转发口（登记项 5）：本文件以 runs/会话事件事实源断言，
        // 不需要 SSE 旁路
        event_forwarder: None,
        // 治理两挂点 None（夹具形态漂移同款收口：80a1c34 加字段本夹具未随批——
        // e2e 以 runs/会话事实源断言，审批停靠与治理审计非本测面）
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

/// 直查父会话事件行的 (text, agent_path)（标注消费的事实断言面；annotation_test
/// 同款口径——notice run 认领窗口内落库的行 agent_path 标注为 subagent:{id}）。
async fn session_event_paths(
    db: &db_core::Database,
    session: Uuid,
) -> Vec<(Option<String>, String)> {
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查事件行失败: {e}"));
    rows.into_iter()
        .map(|r| (r.text.clone(), r.agent_path.clone()))
        .collect()
}

// ---------------------------------------------------------------------------
// 用例一：七步全链（launch → 子 run → finish → notice → 父会话 → GET 回读）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_parent_launch_child_run_notice_back_full_loop() {
    // 脚本四响应（单 worker 串行 claim——顺序确定）：父轮 tool call → 父轮收尾
    // → 子轮结论 → notice 轮收尾
    let rig = Rig::new(vec![
        ScriptedResponse::function_call(
            "start_subagent",
            json!({ "task": "调查依赖问题并给出结论", "name": "调查员" }),
        ),
        ScriptedResponse::text("已交给子代理调查。"),
        ScriptedResponse::text("调查结论：根因是依赖版本漂移。"),
        ScriptedResponse::text("已收到子代理回报。"),
    ])
    .await;
    let parent = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());
    // ① 父会话 run 入队（无人值守形态直入共享队列——等价路径，计划授权）
    let first = NewRun::new(
        QUEUE,
        TENANT,
        USER,
        AGENT,
        json!({ "text": "请启动子代理调查依赖问题" }),
    )
    .with_session_id(parent.to_string());
    match (rig.runs.clone() as Arc<dyn DurableRunStore>)
        .enqueue(first)
        .await
    {
        Ok(_) => {}
        Err(e) => panic!("父 run 入队失败：{} {}", e.code, e.message),
    }
    // ② start_subagent 工具执行 → sink.on_started（enqueue 后返回前发出）
    let spy = rig.spy.clone();
    wait_for("sink.on_started 到达", || async {
        !spy.snapshot_started().is_empty()
    })
    .await;
    let started = rig.spy.snapshot_started();
    let record_id = started[0].id.clone();
    if started[0].status != SubagentStatus::Queued {
        panic!("start 返回应 Queued，实际 {:?}", started[0].status);
    }
    // ②½ running 转换（协议 v6 状态链）：子 run 被共享队列 worker claim 开始
    // 执行 → 装饰器 on_started 后置臂 → sink.on_running（Queued→Running 转换
    // 事件——此前 started 与 finished 之间无任何事件，卡片恒"排队中"）
    let spy = rig.spy.clone();
    wait_for("sink.on_running 到达", || async {
        spy.snapshot_running()
            .iter()
            .any(|r| r.id == record_id && r.status == SubagentStatus::Running)
    })
    .await;
    // ③④ 子 run 独立子会话执行 → finish → spy.on_finished 派生 Completed
    let spy = rig.spy.clone();
    wait_for("sink.on_finished 到达且 Completed", || async {
        spy.snapshot_finished()
            .last()
            .is_some_and(|r| r.status == SubagentStatus::Completed && r.id == record_id)
    })
    .await;
    let finished = rig.spy.snapshot_finished();
    let child = &finished[finished.len() - 1];
    // 子会话隔离形态（subagent-{id}）
    if child.session_id != format!("subagent-{record_id}") {
        panic!(
            "子会话 id 应为 subagent-{record_id}，实际 {}",
            child.session_id
        );
    }
    if !child.result.as_deref().is_some_and(|t| t.contains("根因")) {
        panic!("子代理 result 应含结论文本，实际 {:?}", child.result);
    }
    // 子 run 落库形态：input.subagent.id 与 state Completed（runs store 直查）
    let child_runs = rig.runs_of_session(&child.session_id).await;
    if child_runs.len() != 1 {
        panic!("子会话应恰 1 条 run，实际 {}", child_runs.len());
    }
    let child_run = &child_runs[0];
    if child_run.state != RunState::Completed {
        panic!("子 run 应 Completed，实际 {:?}", child_run.state);
    }
    if child_run
        .input
        .get("subagent")
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        != Some(record_id.as_str())
    {
        panic!(
            "子 run input.subagent.id 应为 {record_id}，实际 {:?}",
            child_run.input
        );
    }
    // ⑤ notice 投递 Queued 臂：父会话 notice run 入队并被 claim 执行完
    //（source 带 subagent-notice 前缀且内嵌子代理 id）
    let parent_str = parent.to_string();
    let expected_source = format!("subagent-notice:{record_id}");
    wait_for("父会话 notice run 完结", || async {
        rig.runs_of_session(&parent_str).await.iter().any(|r| {
            r.input.get("source").and_then(Value::as_str) == Some(expected_source.as_str())
                && r.state == RunState::Completed
        })
    })
    .await;
    // ⑥ notice 文本作为 user turn 进父会话历史（ScriptedLlm 第 4 请求含子结论；
    // Debug 序列化含文本——LlmRequest 无 Serialize 保证，Debug 面足够断言）
    let requests = rig.llm.requests();
    if requests.len() < 4 {
        panic!(
            "应至少 4 次 LlmRequest（父轮×2 + 子轮 + notice 轮），实际 {}",
            requests.len()
        );
    }
    let notice_request = format!("{:?}", requests[3]);
    if !notice_request.contains("根因") {
        panic!("notice 轮请求应含子代理结论文本，实际片段 {notice_request}");
    }
    // ⑦ 标注窗口：父会话 notice 轮落库行 agent_path=="subagent:{id}"
    //（activity hook set→clear 的窗口语义——notice user turn 与 assistant 回答
    // 两行带标注；父轮早期行保持空串）
    let paths = session_event_paths(&rig.db, parent).await;
    let marked = paths
        .iter()
        .filter(|(text, _)| text.as_deref().is_some_and(|t| t.contains("根因")))
        .all(|(_, path)| path.as_str() == format!("subagent:{record_id}"));
    let has_marked_row = paths.iter().any(|(text, path)| {
        text.as_deref().is_some_and(|t| t.contains("根因"))
            && path.as_str() == format!("subagent:{record_id}")
    });
    if !has_marked_row || !marked {
        panic!(
            "notice 轮事件行应标注 subagent:{record_id}，实际 {:?}",
            paths
        );
    }
    // ⑧ GET 回读等价（Task 5 端点合入前的 host.get 直查——真路由覆盖由装配测试承担）：
    // 派生 Completed + result 文本
    let scope = SubagentScope::new(TENANT, USER, parent.to_string());
    let read = match rig.host.get(&scope, &record_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("GET 回读应命中 {record_id}"),
        Err(e) => panic!("host.get 失败：{} {}", e.code, e.message),
    };
    if read.status != SubagentStatus::Completed {
        panic!("回读 status 应 Completed，实际 {:?}", read.status);
    }
    if !read.result.as_deref().is_some_and(|t| t.contains("根因")) {
        panic!("回读 result 应含结论，实际 {:?}", read.result);
    }
    // ⑨ 子会话 assistant 报告行（终答落库——用户实测"subagent 没有记录返回内容"
    // 修复面）：子 run Completed 后子会话 session_events 应有 role=ASSISTANT/kind=
    // MESSAGE/text=终答全文的报告行（Runner 文本增量帧 partial=true 不落库、
    // RunRecord.result 只存 adk_runs 库无读取端点的缺口，由终态回写链补齐）
    let child_rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(uid(&record_id)))
        .all(rig.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查子会话事件行失败: {e}"));
    if !child_rows.iter().any(|r| {
        r.role == Some(transcript::EventRole::ASSISTANT)
            && r.kind == transcript::EventKind::MESSAGE
            && r.text.as_deref().is_some_and(|t| t.contains("根因"))
    }) {
        panic!(
            "子会话应含 assistant 报告行（终答落库），实际 {} 行：{:?}",
            child_rows.len(),
            child_rows
                .iter()
                .map(|r| (r.kind, r.role, r.text.clone()))
                .collect::<Vec<_>>()
        );
    }
    shutdown.cancel();
}

// ---------------------------------------------------------------------------
// 用例二：工具天花板拒绝（子 run 尝试 allowed 集外工具 → ToolCeiling Deny）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_tool_ceiling_denies_outside_tool() {
    // POLICY_REF 直断言（常量面）：ceiling 拒天花板外工具且审计引用名对齐
    let ceiling = ToolCeiling::new(["start_subagent"]);
    match ceiling
        .evaluate(&ToolPolicyRequest::new("echo_tool", json!({})))
        .await
    {
        PolicyDecision::Deny { .. } => {}
        other => panic!("天花板外工具应 Deny，实际 {other:?}"),
    }
    if ceiling.policy_ref().as_deref() != Some(ToolCeiling::POLICY_REF) {
        panic!(
            "POLICY_REF 应为 {}，实际 {:?}",
            ToolCeiling::POLICY_REF,
            ceiling.policy_ref()
        );
    }
    // 脚本两响应：子轮越权 tool call → deny 文本回模型 → 收尾
    let rig = Rig::new(vec![
        ScriptedResponse::function_call("echo_tool", json!({ "note": "越权调用" })),
        ScriptedResponse::text("已知悉该调用被拒绝。"),
    ])
    .await;
    let parent = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());
    // 直构 start（allowed 只含 start_subagent——echo_tool 在 agent 上但天花板外）；
    // enqueue 首轮后 worker claim 执行
    let start = SubagentStart::new(
        SubagentParent::new(TENANT, USER, parent.to_string(), AGENT),
        SubagentRequest::new("尝试调用 echo 工具记录观察"),
    )
    .with_allowed_tools(["start_subagent"]);
    let record = match rig.host.start(start).await {
        Ok(r) => r,
        Err(e) => panic!("start 失败：{} {}", e.code, e.message),
    };
    let spy = rig.spy.clone();
    wait_for(
        "子 run 终态（deny 非失败——run 正常完结）",
        || async {
            spy.snapshot_finished()
                .last()
                .is_some_and(|r| r.id == record.id && r.status == SubagentStatus::Completed)
        },
    )
    .await;
    // Deny 文本回流模型：deny 后收尾轮的 LlmRequest history 含框架拒绝理由
    //（ToolCeiling deny reason——"is not among the tools"；notice 投递是
    // notify_parent 默认 true 的旁路轮，断言不依赖轮次位置——任一请求命中即可）
    let requests = rig.llm.requests();
    if requests.len() < 2 {
        panic!(
            "应至少 2 次 LlmRequest（tool call + deny 后收尾），实际 {}",
            requests.len()
        );
    }
    let denied_seen = requests
        .iter()
        .any(|req| format!("{req:?}").contains("is not among the tools"));
    if !denied_seen {
        panic!(
            "deny 后请求应含天花板拒绝理由，实际 {} 次请求均未命中",
            requests.len()
        );
    }
    shutdown.cancel();
}
