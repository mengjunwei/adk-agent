//! goal worker claim 循环测试（Task 6，spike full_chain Rig 模式平移）。
//!
//! 覆盖计划 11 个场景：全链完成、空队列 idle、关停即退、租约过期恢复（attempt=2
//! 含悬空调用回填）、max_attempts 判死、心跳感知取消、stale_epoch fencing 停笔、
//! 坏 runLimits 拒跑、审批停靠、多 worker 并发单赢家、from_section 硬校验。
//!
//! 断言形态纪律：panic! 宏 / is_ok / is_err / unwrap_or_default，禁 unwrap/expect。
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    ActionLedger, ApprovalStore, Content, DurableRunStore, Enqueued, FinishReason,
    InMemoryActionLedger, Llm, LlmResponse, NewRun, Part, PolicyDecision, RunCheckpointRef,
    RunState, Tool, ToolContext, ToolPolicy, ToolPolicyRequest,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SqliteRunStore};
use config::{GoalRunBudget, GoalSection};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink};
use serde_json::{Value, json};
use util::{AppError, AppResult};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 装配常量与测试替身
// ---------------------------------------------------------------------------

const QUEUE: &str = "test-q";
const APP: &str = "test-app";
const AGENT: &str = "test_agent";
const USER: &str = "user-1";

/// 慢工具：可配置延迟（崩溃窗口 / 取消窗口 / 审批 hold 窗口）。
struct SlowTool {
    delay: Duration,
}

#[async_trait::async_trait]
impl Tool for SlowTool {
    fn name(&self) -> &str {
        "slow_tool"
    }
    fn description(&self) -> &str {
        "测试慢工具：延迟后返回"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        tokio::time::sleep(self.delay).await;
        Ok(json!({ "ok": true, "echo": args }))
    }
}

/// 对 slow_tool 一律要求审批（审批 hold 入口，spike ApproveSpikeTool 模式平移）。
#[derive(Debug)]
struct ApproveSlowTool;

#[async_trait::async_trait]
impl ToolPolicy for ApproveSlowTool {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        if request.tool_name == "slow_tool" {
            PolicyDecision::RequireApproval {
                reason: "测试：工具需人工审批".into(),
            }
        } else {
            PolicyDecision::Allow
        }
    }
}

// ---------------------------------------------------------------------------
// 记录型 RunOutcomeSink（并发测试与分派断言的数据面）
// ---------------------------------------------------------------------------

/// 记录全部回调的 sink（毒锁取回守卫，测试断言禁 unwrap）。
#[derive(Default)]
struct RecordSink {
    started: Mutex<Vec<String>>,
    usage: Mutex<Vec<(String, i64)>>,
    progress: Mutex<Vec<(String, bool)>>,
    approvals: Mutex<Vec<(String, Vec<String>)>>,
    finished: Mutex<Vec<(String, RunEnd)>>,
}

impl RecordSink {
    fn snapshot_started(&self) -> Vec<String> {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn snapshot_finished(&self) -> Vec<(String, RunEnd)> {
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn snapshot_progress(&self) -> Vec<(String, bool)> {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl RunOutcomeSink for RecordSink {
    async fn on_started(&self, goal_ctx: &RunContext) -> AppResult<()> {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(goal_ctx.run_id.clone());
        Ok(())
    }
    async fn on_usage(&self, goal_ctx: &RunContext, total_tokens: i64) -> AppResult<()> {
        self.usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.run_id.clone(), total_tokens));
        Ok(())
    }
    async fn on_progress(&self, goal_ctx: &RunContext, made_progress: bool) -> AppResult<()> {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.run_id.clone(), made_progress));
        Ok(())
    }
    async fn on_approval_held(
        &self,
        goal_ctx: &RunContext,
        fingerprints: Vec<String>,
    ) -> AppResult<()> {
        self.approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.run_id.clone(), fingerprints));
        Ok(())
    }
    async fn on_finished(&self, goal_ctx: &RunContext, end: &RunEnd, _usage: i64) -> AppResult<()> {
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.run_id.clone(), end.clone()));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Rig 装配（spike full_chain 模式：临时文件 SqliteRunStore + InMemory 会话 +
// ScriptedLlm + 工厂 Runner）
// ---------------------------------------------------------------------------

struct Rig {
    store: Arc<SqliteRunStore>,
    sessions: Arc<InMemorySessionService>,
    llm: Arc<ScriptedLlm>,
    sink: Arc<RecordSink>,
    tools: Vec<Arc<dyn Tool>>,
    policy: Option<Arc<dyn ToolPolicy>>,
    approvals: Option<Arc<dyn ApprovalStore>>,
    ledger: Option<Arc<InMemoryActionLedger>>,
}

impl Rig {
    async fn new(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        Self::with(responses, Vec::new(), None, None, false).await
    }

    async fn with(
        responses: impl IntoIterator<Item = ScriptedResponse>,
        tools: Vec<Arc<dyn Tool>>,
        policy: Option<Arc<dyn ToolPolicy>>,
        approvals: Option<Arc<dyn ApprovalStore>>,
        with_ledger: bool,
    ) -> Self {
        let file = std::env::temp_dir().join(format!("goal-worker-{}.db", Uuid::now_v7().simple()));
        let url = format!(
            "sqlite://{}?mode=rwc",
            file.to_string_lossy().replace('\\', "/")
        );
        let store = match SqliteRunStore::new(&url).await {
            Ok(s) => s,
            Err(e) => panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message),
        };
        if let Err(e) = store.migrate().await {
            panic!("adk_runs 迁移失败：{} {}", e.code, e.message);
        }
        let store = Arc::new(store);
        let sessions = Arc::new(InMemorySessionService::new());
        let llm = Arc::new(ScriptedLlm::new("worker-test-llm", responses));
        Rig {
            store,
            sessions,
            llm,
            sink: Arc::new(RecordSink::default()),
            tools,
            policy,
            approvals,
            ledger: if with_ledger {
                Some(Arc::new(InMemoryActionLedger::new()))
            } else {
                None
            },
        }
    }
}

/// spike make_runner 平移：最小 Runner（共享 store/sessions/llm，按需挂审批/ledger/policy）。
#[allow(clippy::too_many_arguments)]
fn make_test_runner(
    app_name: &str,
    store: Arc<SqliteRunStore>,
    sessions: Arc<InMemorySessionService>,
    llm: Arc<ScriptedLlm>,
    tools: Vec<Arc<dyn Tool>>,
    approvals: Option<Arc<dyn ApprovalStore>>,
    ledger: Option<Arc<dyn ActionLedger>>,
    policy: Option<Arc<dyn ToolPolicy>>,
) -> Runner {
    let mut agent_builder = LlmAgentBuilder::new(AGENT)
        .description("worker 测试 agent")
        .instruction("按脚本回答。")
        .model(llm.clone() as Arc<dyn Llm>);
    for tool in tools {
        agent_builder = agent_builder.tool(tool);
    }
    let agent = match agent_builder.build() {
        Ok(a) => a,
        Err(e) => panic!("LlmAgent 构建失败：{} {}", e.code, e.message),
    };
    let mut builder = Runner::builder()
        .app_name(app_name)
        .agent(Arc::new(agent))
        .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
        .durable_run_store(store.clone() as Arc<dyn DurableRunStore>);
    if let Some(as_store) = approvals {
        builder = builder.approval_store(as_store);
    }
    if let Some(l) = ledger {
        builder = builder.action_ledger(l);
    }
    if let Some(p) = policy {
        builder = builder.tool_policy(p);
    }
    match builder.build() {
        Ok(r) => r,
        Err(e) => panic!("Runner 构建失败：{} {}", e.code, e.message),
    }
}

/// 经工厂构造 GoalWorker（每 worker 独建 Runner、共享 store/sessions）。
fn make_worker(rig: &Rig, cfg: GoalWorkerConfig) -> GoalWorker {
    let factory: Arc<dyn Fn() -> AppResult<Runner> + Send + Sync> = {
        let store = rig.store.clone();
        let sessions = rig.sessions.clone();
        let llm = rig.llm.clone();
        let tools = rig.tools.clone();
        let approvals = rig.approvals.clone();
        let ledger: Option<Arc<dyn ActionLedger>> =
            rig.ledger.clone().map(|l| l as Arc<dyn ActionLedger>);
        let policy = rig.policy.clone();
        Arc::new(move || {
            Ok(make_test_runner(
                APP,
                store.clone(),
                sessions.clone(),
                llm.clone(),
                tools.clone(),
                approvals.clone(),
                ledger.clone(),
                policy.clone(),
            ))
        })
    };
    match GoalWorker::new(
        rig.store.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone() as Arc<dyn adk_session::SessionService>,
        Arc::new(goal::FactoryRunnerProvider(move || factory())),
        rig.sink.clone(),
        cfg,
    ) {
        Ok(w) => w,
        Err(e) => panic!("GoalWorker 构造失败：{e}"),
    }
}

/// 常规测试配置（heartbeat < ttl 满足；poll 极短加速空闲轮；编排字段取默认档；
/// wait_until_secs=None = pause 默认档——Task 8 档位分派的基线形态）。
fn fast_cfg(worker_id: &str) -> GoalWorkerConfig {
    GoalWorkerConfig {
        queue: QUEUE.into(),
        worker_id: worker_id.into(),
        lease_ttl: Duration::from_secs(5),
        poll_interval: Duration::from_millis(20),
        heartbeat_interval: Duration::from_millis(200),
        max_attempts: 3,
        empty_run_blocked_threshold: 3,
        run_budget: GoalRunBudget::default(),
        target: AGENT.into(),
        wait_until_secs: None,
        activity_hook: None,
        event_forwarder: None,
        approval_service: None,
        audit: None,
        verify_every_rounds: 0, // F1 goal 校验轮（0 = 禁用——测试既有行为）
    }
}

/// 预建会话（产品语义：enqueue 侧预建会话并写入 NewRun.session_id）。
async fn ensure_session(rig: &Rig, session_id: &str) {
    use adk_session::SessionService as _;
    match rig
        .sessions
        .create(CreateRequest {
            app_name: APP.into(),
            user_id: USER.into(),
            session_id: Some(session_id.into()),
            state: Default::default(),
        })
        .await
    {
        Ok(_) => {}
        Err(e) => {
            if e.code != "session.already_exists" {
                panic!("预建会话失败：{} {}", e.code, e.message);
            }
        }
    }
}

/// QA-DEF-P2-13④：subagent 域 run（session_id = `subagent-{uuid}` 前缀形态，
/// host enqueue 口径）认领执行前剥前缀落业务会话——曾因 SessionId 严格 UUID
/// 解析「认领即炸 ×24」永远排队（W-OWNER-02）。
#[tokio::test]
async fn subagent_prefixed_session_run_executes() {
    let rig = Rig::new([ScriptedResponse::text("子任务完成")]).await;
    let child = uuid::Uuid::now_v7().to_string();
    let prefixed = format!("subagent-{child}");
    // 业务会话按**剥前缀形态**预建（生产 DbSessionService 对 subagent- 前缀
    // session_id 摘前缀落业务行——run 行携带前缀键，worker 认领后剥回业务 UUID）
    ensure_session(&rig, &child).await;
    let run_id = enqueue_run(&rig, &prefixed, "前缀形态任务").await;
    // 驱动一次 claim（测试手工驱动口径；生产由 goal worker 循环认领）
    let worker = make_worker(&rig, fast_cfg("worker-prefixed"));
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(true) => {}
        Ok(false) => panic!("队列非空应 claim 到 run"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }
    let record = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run {run_id} 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    assert_state(Some(record), &run_id, RunState::Completed);
}

/// 入队一条带绑定会话的 run（input = {"text": text}），返回 run_id。
async fn enqueue_run(rig: &Rig, session_id: &str, text: &str) -> String {
    enqueue_with_input(rig, session_id, json!({ "text": text })).await
}

/// 入队一条带绑定会话与自定义 input 的 run，返回 run_id。
async fn enqueue_with_input(rig: &Rig, session_id: &str, input: Value) -> String {
    let run = NewRun::new(QUEUE, APP, USER, AGENT, input).with_session_id(session_id.to_string());
    match rig.store.enqueue(run).await {
        Ok(Enqueued::Created(record)) => record.run_id.clone(),
        Ok(other) => panic!("入队应为 Created，实际 {other:?}"),
        Err(e) => panic!("入队失败：{} {}", e.code, e.message),
    }
}

/// 轮询直到 run 进入指定状态或超时（spike wait_for_state 平移，panic! 形态）。
async fn wait_for_state(
    store: &Arc<SqliteRunStore>,
    run_id: &str,
    want: RunState,
    timeout: Duration,
) -> RunState {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let state = match store.get(run_id).await {
            Ok(Some(record)) => Some(record.state),
            Ok(None) => None,
            Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
        };
        if state == Some(want) {
            return want;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("等待 {want:?} 超时，当前状态 {state:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 断言 store 中 run 的终态记录（封装重复的三段 match）。
fn assert_state(
    record: Option<adk_core::RunRecord>,
    run_id: &str,
    want: RunState,
) -> adk_core::RunRecord {
    match record {
        Some(r) if r.state == want => r,
        Some(r) => panic!("run {run_id} 应为 {want:?}，实际 {:?}", r.state),
        None => panic!("run {run_id} 应存在"),
    }
}

// ---------------------------------------------------------------------------
// 测试 1：enqueue → claim_once → finish(Completed)，租约释放 + 续跑点已记
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_runs_enqueued_run_to_completion() {
    let rig = Rig::new([ScriptedResponse::text("首次回答")]).await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "第一问").await;

    let worker = make_worker(&rig, fast_cfg("worker-a"));
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(true) => {}
        Ok(false) => panic!("队列非空应 claim 到 run"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }

    let record = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run {run_id} 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    let record = assert_state(Some(record), &run_id, RunState::Completed);
    if record.attempt != 1 {
        panic!("首次执行 attempt 应为 1，实际 {}", record.attempt);
    }
    if record.lease_owner.is_some() {
        panic!("终态应释放租约，实际 lease_owner={:?}", record.lease_owner);
    }
    if record.lease_epoch != 1 {
        panic!("首 claim epoch 应为 1，实际 {}", record.lease_epoch);
    }
    if !matches!(record.checkpoint, Some(RunCheckpointRef::Session { .. })) {
        panic!(
            "续跑点应为 Session checkpoint，实际 {:?}",
            record.checkpoint
        );
    }
    if record
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        != Some("首次回答")
    {
        panic!("结果应携带最终文本，实际 {:?}", record.result);
    }
    // sink 面：on_started 一次 + on_finished Completed
    let started = rig.sink.snapshot_started();
    if started != vec![run_id.clone()] {
        panic!("on_started 应恰记录本 run 一次，实际 {started:?}");
    }
    let finished = rig.sink.snapshot_finished();
    match finished.first() {
        Some((rid, RunEnd::Completed(_))) if rid == &run_id => {}
        other => panic!("on_finished 应记录 Completed，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 1b（O-S1 转修）：SSE 流式增量帧 + 终态全量帧不得双计终答文本
// ---------------------------------------------------------------------------

/// O-S1（QA P2-D 补测观察，item 299）：框架 SSE 流契约下同一次模型调用先吐
/// `partial=true` 增量帧（delta 求和 = 全文），再吐 `partial=false` 终态帧
/// （content = accumulated_content 全文快照）；worker `collect_event` 曾对
/// 逐帧 `Part::Text` 无条件累加 → `result.text` 双份（QA 实证
/// 「集群稳态响应OK。集群稳态响应OK。」）。本用例按生产 openai_compatible
/// 同形复现：两片 partial 增量 + 终态 turn_complete 空内容帧（框架以累积
/// 全文覆写终态事件 content）。
#[tokio::test]
async fn streamed_partial_chunks_yield_single_final_text() {
    let mut first = LlmResponse::new(Content::new("model").with_text("集群稳态"));
    first.partial = true;
    first.turn_complete = false;
    first.finish_reason = None;
    let mut second = LlmResponse::new(Content::new("model").with_text("响应OK。"));
    second.partial = true;
    second.turn_complete = false;
    second.finish_reason = None;
    let terminal = LlmResponse {
        turn_complete: true,
        finish_reason: Some(FinishReason::Stop),
        ..Default::default()
    };
    let rig = Rig::new([ScriptedResponse::stream([first, second, terminal])]).await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "双计回归").await;

    let worker = make_worker(&rig, fast_cfg("worker-stream"));
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(true) => {}
        Ok(false) => panic!("队列非空应 claim 到 run"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }

    let record = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run {run_id} 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    let record = assert_state(Some(record), &run_id, RunState::Completed);
    let text = record
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str);
    if text != Some("集群稳态响应OK。") {
        panic!("终答应恰一份（partial 增量与终态全量不得叠加），实际 {text:?}");
    }
    // sink 回执同源口径（on_finished Completed 的 result 不得双计）
    let finished = rig.sink.snapshot_finished();
    match finished.first() {
        Some((rid, RunEnd::Completed(result))) if rid == &run_id => {
            let sink_text = result.get("text").and_then(Value::as_str);
            if sink_text != Some("集群稳态响应OK。") {
                panic!("on_finished 终答应恰一份，实际 {sink_text:?}");
            }
        }
        other => panic!("on_finished 应记录 Completed，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 2：空队列 claim_once 返回 false（idle）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_idle_when_queue_empty() {
    let rig = Rig::new([ScriptedResponse::text("不应被消费")]).await;
    let worker = make_worker(&rig, fast_cfg("worker-idle"));
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(false) => {}
        Ok(true) => panic!("空队列不应 claim 到 run"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }
    let finished = rig.sink.snapshot_finished();
    if !finished.is_empty() {
        panic!("空队列不应有任何执行记录，实际 {finished:?}");
    }
}

// ---------------------------------------------------------------------------
// 测试 3：run_loop spawn 后 cancel token → 50ms 内退出（shutdown select 生效）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_shutdown_stops_loop_promptly() {
    let rig = Rig::new([ScriptedResponse::text("不应被消费")]).await;
    let worker = Arc::new(make_worker(&rig, fast_cfg("worker-shutdown")));
    let token = tokio_util::sync::CancellationToken::new();
    let handle = {
        let worker = worker.clone();
        let token = token.clone();
        tokio::spawn(async move { worker.run_loop(token).await })
    };
    // 让循环先空转几轮再关停（进入 poll sleep 分支）
    tokio::time::sleep(Duration::from_millis(30)).await;
    token.cancel();
    match tokio::time::timeout(Duration::from_millis(50), handle).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(e))) => panic!("run_loop 应以 Ok 退出，实际 Err：{e}"),
        Ok(Err(e)) => panic!("run_loop 任务 join 失败：{e}"),
        Err(_) => panic!("关停后 50ms 内 run_loop 未退出（shutdown select 未生效）"),
    }
}

// ---------------------------------------------------------------------------
// 测试 4：崩溃恢复——执行中 abort（无 finish），租约过期后新 worker claim
// （attempt=2、epoch=2），recover_unanswered_calls 回填悬空调用，恢复完成
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_recovers_expired_lease_attempt_two() {
    // 工具延迟 3s 制造崩溃窗口；崩溃轮租约 1s、心跳 10s（不续租，租约必然过期）
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "step": 1 })),
            ScriptedResponse::text("恢复后回答"),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_secs(3),
        }) as Arc<dyn Tool>],
        None,
        None,
        true, // 挂 InMemoryActionLedger（回填数据源）
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "崩溃前").await;

    // worker A：执行中"崩溃"（abort 任务，无 finish、无续租）
    let cfg_a = GoalWorkerConfig {
        lease_ttl: Duration::from_secs(1),
        heartbeat_interval: Duration::from_secs(10),
        ..fast_cfg("worker-a")
    };
    let worker_a = Arc::new(make_worker(&rig, cfg_a));
    let handle = {
        let worker = worker_a.clone();
        tokio::spawn(async move {
            worker
                .claim_once(&tokio_util::sync::CancellationToken::new())
                .await
        })
    };
    // 等工具进入执行窗口（function_call 已落库、function_response 未写）
    tokio::time::sleep(Duration::from_millis(800)).await;
    handle.abort();

    // 崩溃时 run 停留在 Running、attempt=1
    let mid = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    if mid.state != RunState::Running {
        panic!("崩溃时 run 应停留 Running，实际 {:?}", mid.state);
    }
    if mid.attempt != 1 {
        panic!("崩溃时 attempt 应为 1，实际 {}", mid.attempt);
    }

    // 等租约过期（ttl=1s，保守等 2s）
    tokio::time::sleep(Duration::from_secs(2)).await;

    // worker B：claim 恢复候选（epoch=2、attempt=2），回填悬空调用后完成
    let worker_b = make_worker(&rig, fast_cfg("worker-b"));
    match worker_b
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(true) => {}
        other => panic!("恢复轮应 claim 到 run，实际 {other:?}"),
    }
    let done = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    let done = assert_state(Some(done), &run_id, RunState::Completed);
    if done.attempt != 2 {
        panic!("恢复计入 attempt 应为 2，实际 {}", done.attempt);
    }
    if done.lease_epoch != 2 {
        panic!(
            "恢复 claim epoch 应为 2（fencing），实际 {}",
            done.lease_epoch
        );
    }
    // 恢复轮模型请求应含回填的工具响应（悬空 call 不再阻塞对话）
    let requests = rig.llm.requests();
    if requests.len() != 2 {
        panic!("应恰两次模型调用（崩溃轮+恢复轮），实际 {}", requests.len());
    }
    let has_response = requests[1].contents.iter().any(|c| {
        c.parts
            .iter()
            .any(|p| matches!(p, adk_core::Part::FunctionResponse { .. }))
    });
    if !has_response {
        panic!("恢复轮请求应含回填的工具响应（outcome_unknown）");
    }
}

// ---------------------------------------------------------------------------
// 测试 5：每次执行即崩溃 ×3 → 第 4 次 claim 不到（attempt 判死），run 置 Failed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_max_attempts_exhausted_marks_failed() {
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "n": 1 })),
            ScriptedResponse::function_call("slow_tool", json!({ "n": 2 })),
            ScriptedResponse::function_call("slow_tool", json!({ "n": 3 })),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_secs(3),
        }) as Arc<dyn Tool>],
        None,
        None,
        false,
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "反复崩溃").await;

    // 三轮"claim 即崩溃"（abort 杀掉执行中任务；租约 1s + 心跳 10s 保证过期）
    for round in 0..3 {
        let cfg = GoalWorkerConfig {
            lease_ttl: Duration::from_secs(1),
            heartbeat_interval: Duration::from_secs(10),
            ..fast_cfg(&format!("crasher-{round}"))
        };
        let worker = Arc::new(make_worker(&rig, cfg));
        let handle = tokio::spawn(async move {
            worker
                .claim_once(&tokio_util::sync::CancellationToken::new())
                .await
        });
        tokio::time::sleep(Duration::from_millis(600)).await;
        handle.abort();
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }

    // 第 4 次 claim：attempt 已达 max_attempts=3，store 判死（置 Failed）且无候选
    let worker = make_worker(&rig, fast_cfg("worker-final"));
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(false) => {}
        Ok(true) => panic!("判死后不应再 claim 到 run"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }
    let record = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    let record = assert_state(Some(record), &run_id, RunState::Failed);
    if record.attempt != 3 {
        panic!("判死时 attempt 应为 3，实际 {}", record.attempt);
    }
    let error = record.error.unwrap_or_default();
    if !error.contains("exhausted") {
        panic!("判死错误应说明 attempts exhausted，实际 {error:?}");
    }
}

// ---------------------------------------------------------------------------
// 测试 6：执行中 request_cancel → 心跳 Ok(true) → finish(Cancelled)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_heartbeat_observes_cancel_request() {
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "op": "cancel-me" })),
            ScriptedResponse::text("不应到达"),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_secs(3),
        }) as Arc<dyn Tool>],
        None,
        None,
        false,
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "会被取消").await;

    // 心跳 100ms（第一次 tick 立即；取消位在下一个 tick 被感知）
    let cfg = GoalWorkerConfig {
        heartbeat_interval: Duration::from_millis(100),
        ..fast_cfg("worker-cancel")
    };
    let worker = Arc::new(make_worker(&rig, cfg));
    let handle = tokio::spawn(async move {
        worker
            .claim_once(&tokio_util::sync::CancellationToken::new())
            .await
    });
    // 进入工具执行窗口后请求取消
    tokio::time::sleep(Duration::from_millis(300)).await;
    if let Err(e) = rig.store.request_cancel(&run_id).await {
        panic!("request_cancel 失败：{} {}", e.code, e.message);
    }
    let end = match handle.await {
        Ok(Ok(true)) => {
            let finished = rig.sink.snapshot_finished();
            match finished.first() {
                Some((rid, end)) if rid == &run_id => end.clone(),
                other => panic!("on_finished 应记录本 run，实际 {other:?}"),
            }
        }
        Ok(Ok(false)) => panic!("应 claim 到 run"),
        Ok(Err(e)) => panic!("claim_once 失败：{e}"),
        Err(e) => panic!("任务 join 失败：{e}"),
    };
    if end != RunEnd::Cancelled {
        panic!("应 Cancelled，实际 {end:?}");
    }
    let done = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    assert_state(Some(done), &run_id, RunState::Cancelled);
}

// ---------------------------------------------------------------------------
// 测试 7：epoch 失守（fencing）——原 worker 心跳被拒 → StaleAbandoned 且
// store 无本 worker 的 finish 写（停笔纪律）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_stale_epoch_abandons_without_finish() {
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "op": "stale" })),
            ScriptedResponse::text("本 worker 不应写出此答案"),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_secs(3),
        }) as Arc<dyn Tool>],
        None,
        None,
        false,
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "会被接管").await;

    // 手动 claim 拿到 ClaimedRun（模拟 worker A 的 claim，epoch=1）
    let claimed = match rig
        .store
        .claim(QUEUE, "worker-a", Duration::from_secs(1))
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => panic!("应 claim 到刚入队的 run"),
        Err(e) => panic!("claim 失败：{} {}", e.code, e.message),
    };
    if claimed.epoch != 1 {
        panic!("首 claim epoch 应为 1，实际 {}", claimed.epoch);
    }

    // 心跳 300ms（短间隔保证失守后 300ms 内感知；ttl=1s 为测试构造的非法组合，
    // 直构绕过 from_section 校验以制造检测窗口）
    let cfg = GoalWorkerConfig {
        lease_ttl: Duration::from_secs(1),
        heartbeat_interval: Duration::from_millis(300),
        ..fast_cfg("worker-a")
    };
    let worker = Arc::new(make_worker(&rig, cfg));
    let token = tokio_util::sync::CancellationToken::new();
    let handle = {
        let worker = worker.clone();
        let token = token.clone();
        let claimed = claimed.clone();
        tokio::spawn(async move { worker.execute_run(&claimed, &token).await })
    };
    // 进入执行窗口（首轮 set_checkpoint + 心跳#1 已过，工具执行中）
    tokio::time::sleep(Duration::from_millis(500)).await;
    // 模拟接管方 epoch 失守：本 worker 的心跳在下个 tick 必然被拒（stale_epoch）。
    // 计划字面为"旧 epoch 手动再 claim"，但 claim 只认租约过期的 Running run，
    // 与快心跳续租互斥（无过期窗口）；此处以同 epoch 的手动 finish 制造等效的
    // epoch 失守（run 离开 Running at epoch=1），心跳同样返回 stale，停笔路径一致。
    if let Err(e) = rig
        .store
        .finish(&run_id, claimed.epoch, adk_core::RunOutcome::Cancelled)
        .await
    {
        panic!("手动接管写入失败：{} {}", e.code, e.message);
    }
    let end = match tokio::time::timeout(Duration::from_secs(5), handle).await {
        Ok(Ok(Ok(end))) => end,
        Ok(Ok(Err(e))) => panic!("execute_run 失败：{e}"),
        Ok(Err(e)) => panic!("任务 join 失败：{e}"),
        Err(_) => panic!("5s 内未感知 epoch 失守（心跳停笔未生效）"),
    };
    if end != RunEnd::StaleAbandoned {
        panic!("应 StaleAbandoned（停笔不 finish），实际 {end:?}");
    }
    // store 无本 worker 的 finish 写：run 停留在手动写入的 Cancelled，无 result
    let done = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    let done = assert_state(Some(done), &run_id, RunState::Cancelled);
    if done.result.is_some() {
        panic!("fencing 停笔后不应写出结果，实际 {:?}", done.result);
    }
}

// ---------------------------------------------------------------------------
// 测试 8：input 带非法 runLimits（类型错）→ finish(Failed{retryable:false}) 拒跑
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_rejects_bad_run_limits() {
    let rig = Rig::new([ScriptedResponse::text("不应执行")]).await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_with_input(
        &rig,
        &session,
        json!({ "text": "带坏限额", "runLimits": { "budget": "oops" } }),
    )
    .await;

    let worker = make_worker(&rig, fast_cfg("worker-limits"));
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(true) => {}
        other => panic!("应 claim 到并拒跑，实际 {other:?}"),
    }
    let record = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    let record = assert_state(Some(record), &run_id, RunState::Failed);
    let error = record.error.unwrap_or_default();
    if !error.contains("runLimits") {
        panic!("拒跑错误应说明 runLimits 无法读取，实际 {error:?}");
    }
    let finished = rig.sink.snapshot_finished();
    match finished.first() {
        Some((rid, RunEnd::Failed(msg))) if rid == &run_id && msg.contains("runLimits") => {}
        other => panic!("on_finished 应记录 Failed(runLimits)，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 9：RequireApproval hold → set_checkpoint(AwaitingApproval) → wait 停靠
// → ParkedForApproval（关停打断停靠：run 已 Waiting+checkpoint 安全停靠）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_parks_run_for_approval() {
    // InMemoryApprovalStore 与 spike 场景 3 同形态挂上 Runner（hold 决策链路一致）
    let approvals = Arc::new(adk_core::InMemoryApprovalStore::new());
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
            ScriptedResponse::text("审批后回答"),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_millis(30),
        }) as Arc<dyn Tool>],
        Some(Arc::new(ApproveSlowTool) as Arc<dyn ToolPolicy>),
        Some(approvals.clone() as Arc<dyn ApprovalStore>),
        false,
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "需审批").await;

    // 直接 execute_run（claim_once 会停靠在 wait 上，拿不到指纹细节）
    let claimed = match rig
        .store
        .claim(QUEUE, "worker-park", Duration::from_secs(5))
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => panic!("应 claim 到刚入队的 run"),
        Err(e) => panic!("claim 失败：{} {}", e.code, e.message),
    };
    let worker = Arc::new(make_worker(&rig, fast_cfg("worker-park")));
    let token = tokio_util::sync::CancellationToken::new();
    let handle = {
        let worker = worker.clone();
        let token = token.clone();
        let claimed = claimed.clone();
        tokio::spawn(async move { worker.execute_run(&claimed, &token).await })
    };
    // 轮询等待停靠完成（state=Waiting + checkpoint=AwaitingApproval）
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let parked = loop {
        let record = match rig.store.get(&run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => panic!("run 应存在"),
            Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
        };
        let is_parked = record.state == RunState::Waiting
            && matches!(&record.checkpoint,
                Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. }) if !fingerprints.is_empty());
        if is_parked {
            break record;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "5s 内未停靠（state={:?}，checkpoint={:?}）",
                record.state, record.checkpoint
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let fingerprints = match &parked.checkpoint {
        Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. }) => fingerprints.clone(),
        other => panic!("checkpoint 应为 AwaitingApproval，实际 {other:?}"),
    };
    // 关停打断 wait 停靠（run 已 Waiting+checkpoint，安全返回 ParkedForApproval）
    token.cancel();
    let end = match tokio::time::timeout(Duration::from_secs(2), handle).await {
        Ok(Ok(Ok(end))) => end,
        Ok(Ok(Err(e))) => panic!("execute_run 失败：{e}"),
        Ok(Err(e)) => panic!("任务 join 失败：{e}"),
        Err(_) => panic!("关停后 2s 内未退出停靠"),
    };
    let RunEnd::ParkedForApproval(end_fps) = &end else {
        panic!("应 ParkedForApproval，实际 {end:?}");
    };
    if end_fps != &fingerprints {
        panic!("返回指纹应与 checkpoint 一致，实际 {end_fps:?} vs {fingerprints:?}");
    }
    let approvals = rig
        .sink
        .approvals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match approvals.first() {
        Some((rid, fps)) if rid == &run_id && fps == &fingerprints => {}
        other => panic!("on_approval_held 应记录停靠指纹，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 10：4 worker × 8 run 并发 claim_once——无同 (run_id, epoch) 重复执行、
// 每 run 恰一次 Completed（spike 场景 4 平移；worker 侧等价断言 = 每 run 恰一次
// on_started / 恰一次 Completed 终态，epoch 单赢家由 store fencing 保证）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_concurrent_claims_single_winner() {
    const RUNS: usize = 8;
    const WORKERS: usize = 4;

    let script: Vec<ScriptedResponse> = (0..RUNS)
        .map(|i| ScriptedResponse::text(format!("回答-{i}")))
        .collect();
    let rig = Rig::new(script).await;

    let mut run_ids = Vec::new();
    for i in 0..RUNS {
        let session = format!("sess-conc-{i}-{}", Uuid::now_v7().simple());
        ensure_session(&rig, &session).await;
        run_ids.push(enqueue_run(&rig, &session, &format!("问题-{i}")).await);
    }

    // 4 worker run_loop 并发吞吐直到队列空，随后关停
    let mut handles = Vec::new();
    for w in 0..WORKERS {
        let rig_ref = &rig;
        let cfg = fast_cfg(&format!("worker-{w}"));
        let worker = Arc::new(make_worker(rig_ref, cfg));
        let token = tokio_util::sync::CancellationToken::new();
        let handle_token = token.clone();
        handles.push((
            tokio::spawn(async move { worker.run_loop(handle_token).await }),
            token,
        ));
    }
    // 全部 run 到达 Completed 终态（脚本恰 8 条应答，无失败场景）
    for rid in &run_ids {
        wait_for_state(
            &rig.store,
            rid,
            RunState::Completed,
            Duration::from_secs(15),
        )
        .await;
    }
    for (_, token) in &handles {
        token.cancel();
    }
    for (handle, _) in handles {
        match tokio::time::timeout(Duration::from_secs(2), handle).await {
            Ok(Ok(Ok(()))) => {}
            other => panic!("worker run_loop 应干净退出，实际 {other:?}"),
        }
    }

    // 断言 1：每 run 恰一次 on_started（单赢家执行；epoch 重复由 store fencing 排除）
    let started = rig.sink.snapshot_started();
    let mut seen_started = std::collections::HashSet::new();
    for rid in &started {
        if !seen_started.insert(rid.clone()) {
            panic!("同 run 被重复执行（on_started 多次）：{rid}");
        }
    }
    for rid in &run_ids {
        if !seen_started.contains(rid) {
            panic!("run {rid} 无人执行");
        }
    }
    // 断言 2：每 run 恰一次 Completed 终态回调
    let finished = rig.sink.snapshot_finished();
    let mut completed_by_run = std::collections::HashMap::new();
    for (rid, end) in &finished {
        let RunEnd::Completed(_) = end else {
            panic!("无失败场景下不应出现其他终态：{rid} → {end:?}");
        };
        *completed_by_run.entry(rid.clone()).or_insert(0usize) += 1;
    }
    for rid in &run_ids {
        let count = completed_by_run.get(rid).copied().unwrap_or_default();
        if count != 1 {
            panic!("run {rid} 应恰一次 Completed，实际 {count} 次");
        }
    }
}

// ---------------------------------------------------------------------------
// 测试 11：from_section 硬校验（heartbeat < ttl / workers ≥1 / poll ≥50ms /
// max_attempts ≥1 / threshold ≥1）与换算
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_config_rejects_heartbeat_ge_ttl() {
    // ① heartbeat_interval >= lease_ttl 必须报错
    let bad_hb = GoalSection {
        heartbeat_interval_secs: 30,
        lease_ttl_secs: 30,
        ..GoalSection::default()
    };
    match GoalWorkerConfig::from_section(&bad_hb) {
        Err(AppError::Invalid(msg)) => {
            if !msg.contains("heartbeat") {
                panic!("报错应指明心跳间隔约束，实际 {msg}");
            }
        }
        Ok(_) => panic!("heartbeat==lease_ttl 必须被拒绝（租约会在两次心跳间过期）"),
        Err(e) => panic!("应返回 Invalid 错误，实际 {e:?}"),
    }
    // ② workers = 0 必须报错
    let bad_workers = GoalSection {
        workers: 0,
        ..GoalSection::default()
    };
    if GoalWorkerConfig::from_section(&bad_workers).is_ok() {
        panic!("workers=0 必须被拒绝");
    }
    // ③ poll < 50ms 必须报错
    let bad_poll = GoalSection {
        poll_interval_ms: 10,
        ..GoalSection::default()
    };
    if GoalWorkerConfig::from_section(&bad_poll).is_ok() {
        panic!("poll_interval_ms<50 必须被拒绝");
    }
    // ④ max_attempts = 0 必须报错（enqueue 侧 NewRun::with_max_attempts 数据源，
    //    0 会让 store 侧 attempt 判死失效成无限重试）
    let bad_attempts = GoalSection {
        max_attempts: 0,
        ..GoalSection::default()
    };
    match GoalWorkerConfig::from_section(&bad_attempts) {
        Err(AppError::Invalid(msg)) => {
            if !msg.contains("max_attempts") {
                panic!("报错应指明 max_attempts 约束，实际 {msg}");
            }
        }
        Ok(_) => panic!("max_attempts=0 必须被拒绝"),
        Err(e) => panic!("应返回 Invalid 错误，实际 {e:?}"),
    }
    // ⑤ empty_run_blocked_threshold = 0 必须报错（0 = 首轮即 blocked 的死链语义）
    let bad_threshold = GoalSection {
        empty_run_blocked_threshold: 0,
        ..GoalSection::default()
    };
    match GoalWorkerConfig::from_section(&bad_threshold) {
        Err(AppError::Invalid(msg)) => {
            if !msg.contains("empty_run_blocked_threshold") {
                panic!("报错应指明 threshold 约束，实际 {msg}");
            }
        }
        Ok(_) => panic!("empty_run_blocked_threshold=0 必须被拒绝"),
        Err(e) => panic!("应返回 Invalid 错误，实际 {e:?}"),
    }
    // ⑥ 合法 section：Duration 换算正确
    let ok = GoalSection {
        queue: "goals".into(),
        workers: 2,
        lease_ttl_secs: 45,
        poll_interval_ms: 500,
        heartbeat_interval_secs: 15,
        run_budget: GoalRunBudget::default(),
        ..GoalSection::default()
    };
    let cfg = match GoalWorkerConfig::from_section(&ok) {
        Ok(c) => c,
        Err(e) => panic!("合法 section 不应报错：{e}"),
    };
    if cfg.lease_ttl != Duration::from_secs(45) {
        panic!("lease_ttl 换算错误，实际 {:?}", cfg.lease_ttl);
    }
    if cfg.poll_interval != Duration::from_millis(500) {
        panic!("poll_interval 换算错误，实际 {:?}", cfg.poll_interval);
    }
    if cfg.heartbeat_interval != Duration::from_secs(15) {
        panic!(
            "heartbeat_interval 换算错误，实际 {:?}",
            cfg.heartbeat_interval
        );
    }
    if cfg.queue != "goals" || cfg.worker_id.is_empty() {
        panic!("queue 应透传、worker_id 应默认生成，实际 {cfg:?}");
    }
}

// ---------------------------------------------------------------------------
// 测试 12（Task 4 L3-1 修正）：关停放弃轮不计连击——on_progress 发出点移至
// 放弃臂之后，Abandoned 轮连击与记账同为空操作（熔断判定与记账同窗对称；
// 修正前 on_progress 在所有分派臂之前统一发出——放弃轮已计连击，熔断偏保守）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shutdown_round_does_not_count_combo() {
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "op": "shutdown" })),
            ScriptedResponse::text("关停后不应到达"),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_secs(2),
        }) as Arc<dyn Tool>],
        None,
        None,
        false,
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "执行中关停").await;

    let worker = Arc::new(make_worker(&rig, fast_cfg("worker-abandon")));
    let token = tokio_util::sync::CancellationToken::new();
    let handle = {
        let worker = worker.clone();
        let token = token.clone();
        tokio::spawn(async move { worker.claim_once(&token).await })
    };
    // 进入工具执行窗口（function_call 已流出、慢工具执行中）后关停
    tokio::time::sleep(Duration::from_millis(500)).await;
    token.cancel();
    match tokio::time::timeout(Duration::from_secs(2), handle).await {
        Ok(Ok(Ok(true))) => {}
        Ok(Ok(Ok(false))) => panic!("应 claim 到 run 再关停放弃"),
        Ok(Ok(Err(e))) => panic!("claim_once 失败：{e}"),
        Ok(Err(e)) => panic!("任务 join 失败：{e}"),
        Err(_) => panic!("关停后 2s 内未退出执行"),
    }
    // L3-1 断言：放弃轮 on_progress 未调用（连击与记账同窗空操作）
    let progress = rig.sink.snapshot_progress();
    if !progress.is_empty() {
        panic!("关停放弃轮不应计连击（on_progress 未发出），实际 {progress:?}");
    }
    // 放弃轮同样无 on_finished（既有停笔纪律回归）
    let finished = rig.sink.snapshot_finished();
    if !finished.is_empty() {
        panic!("放弃轮不应有终态回调，实际 {finished:?}");
    }
    // store：run 停留 Running（放弃轮不 finish——租约过期由他人接管的既有语义）
    let record = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run {run_id} 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    if record.state != RunState::Running {
        panic!("放弃轮不 finish 应停留 Running，实际 {:?}", record.state);
    }
}

// ---------------------------------------------------------------------------
// 测试 13（Task 4 L3-1 修正）：租约失守放弃轮不计连击——StaleAbandoned 轮
// on_progress 未发出（fencing 停笔与记账同窗；修正前已计连击）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stale_epoch_round_does_not_count_combo() {
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "op": "stale-combo" })),
            ScriptedResponse::text("本 worker 不应写出此答案"),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_secs(3),
        }) as Arc<dyn Tool>],
        None,
        None,
        false,
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "租约失守").await;

    // 手动 claim 拿到 ClaimedRun（模拟 worker A 的 claim，epoch=1）
    let claimed = match rig
        .store
        .claim(QUEUE, "worker-a", Duration::from_secs(1))
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => panic!("应 claim 到刚入队的 run"),
        Err(e) => panic!("claim 失败：{} {}", e.code, e.message),
    };

    // 心跳 300ms + ttl 1s（测试 7 同款构造：直构绕过校验制造失守检测窗口）
    let cfg = GoalWorkerConfig {
        lease_ttl: Duration::from_secs(1),
        heartbeat_interval: Duration::from_millis(300),
        ..fast_cfg("worker-a")
    };
    let worker = Arc::new(make_worker(&rig, cfg));
    let token = tokio_util::sync::CancellationToken::new();
    let handle = {
        let worker = worker.clone();
        let token = token.clone();
        let claimed = claimed.clone();
        tokio::spawn(async move { worker.execute_run(&claimed, &token).await })
    };
    // 进入工具执行窗口后制造 epoch 失守（同 epoch 手动 finish——测试 7 结论，
    // 心跳下一 tick 必被拒 stale_epoch）
    tokio::time::sleep(Duration::from_millis(500)).await;
    if let Err(e) = rig
        .store
        .finish(&run_id, claimed.epoch, adk_core::RunOutcome::Cancelled)
        .await
    {
        panic!("手动接管写入失败：{} {}", e.code, e.message);
    }
    let end = match tokio::time::timeout(Duration::from_secs(5), handle).await {
        Ok(Ok(Ok(end))) => end,
        Ok(Ok(Err(e))) => panic!("execute_run 失败：{e}"),
        Ok(Err(e)) => panic!("任务 join 失败：{e}"),
        Err(_) => panic!("5s 内未感知 epoch 失守（心跳停笔未生效）"),
    };
    if end != RunEnd::StaleAbandoned {
        panic!("应 StaleAbandoned（停笔不 finish），实际 {end:?}");
    }
    // L3-1 断言：失守放弃轮 on_progress 未调用（连击与记账同窗空操作）
    let progress = rig.sink.snapshot_progress();
    if !progress.is_empty() {
        panic!("租约失守放弃轮不应计连击（on_progress 未发出），实际 {progress:?}");
    }
    // fencing 停笔无终态回调（既有停笔纪律回归）
    let finished = rig.sink.snapshot_finished();
    if !finished.is_empty() {
        panic!("fencing 停笔不应有终态回调，实际 {finished:?}");
    }
}

// ---------------------------------------------------------------------------
// 测试 14（Task 4 L3-1 回归）：正常零进展完成轮 on_progress(false) 照常发出
// ——移位不得丢失正常轮的连击计数数据源（熔断功能面回归）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn normal_rounds_still_count_combo() {
    // 零进展完成轮构造：InlineData part——框架侧算可回答内容（正常 finish(Completed)，
    // 无「model.empty_response」断流），goal 侧 collect_event 不计进展
    //（无文本无工具调用 → made_progress=false）。纯空响应构造不出该形态：
    // 框架 empty_response 防线会把无回答轮判为流错误。
    let zero_progress = LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::InlineData {
            mime_type: "image/png".into(),
            data: vec![1, 2, 3],
            uri: None,
            annotations: None,
        }],
    });
    let rig = Rig::new([ScriptedResponse::response(zero_progress)]).await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "零进展轮").await;

    let worker = make_worker(&rig, fast_cfg("worker-zero"));
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(true) => {}
        other => panic!("零进展轮应正常执行完成，实际 {other:?}"),
    }
    let record = match rig.store.get(&run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => panic!("run {run_id} 应存在"),
        Err(e) => panic!("store.get 失败：{} {}", e.code, e.message),
    };
    assert_state(Some(record), &run_id, RunState::Completed);
    // 回归断言：正常完成轮 on_progress(false) 照常发出（连击计数数据源）
    let progress = rig.sink.snapshot_progress();
    if progress != vec![(run_id.clone(), false)] {
        panic!("正常零进展完成轮应发出 on_progress(false)，实际 {progress:?}（期望 run {run_id}）");
    }
}

// ---------------------------------------------------------------------------
// 登记项 5：无人值守轮事件 SSE 转发——pump 逐事件旁路交 event_forwarder
// （None 默认不转发 = 既有全部测试即回归面）
// ---------------------------------------------------------------------------

/// 单条转发记录：RunContext 定位 + 事件形态摘要（工具过程/文本）。
#[derive(Clone, Debug)]
struct ForwardedEvent {
    run_id: String,
    session_id: Option<String>,
    tool_calls: usize,
    tool_results: usize,
    texts: Vec<String>,
}

/// 逐事件捕获的转发替身（登记项 5：pump 旁路转发契约验证）。
#[derive(Default)]
struct RecordingForwarder {
    events: Mutex<Vec<ForwardedEvent>>,
}

#[async_trait::async_trait]
impl goal::RunEventForwarder for RecordingForwarder {
    async fn on_event(
        &self,
        goal_ctx: &goal::RunContext,
        event: &adk_core::Event,
    ) -> AppResult<()> {
        let mut texts = Vec::new();
        if let Some(content) = &event.llm_response.content {
            for part in &content.parts {
                if let Part::Text { text } = part {
                    texts.push(text.clone());
                }
            }
        }
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(ForwardedEvent {
                run_id: goal_ctx.run_id.clone(),
                session_id: goal_ctx.session_id.clone(),
                tool_calls: event.tool_calls().len(),
                tool_results: event.tool_results().len(),
                texts,
            });
        Ok(())
    }
}

#[tokio::test]
async fn worker_forwards_pump_events_to_event_forwarder() {
    // fc(slow_tool) → text 编排：forwarder 应收到工具调用/响应/文本三类事件
    // （user turn 文本事件也转发——全量交实现方筛选，白名单是装配侧 adapter 职责）
    let forwarder = Arc::new(RecordingForwarder::default());
    let rig = Rig::with(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "op": "fwd" })),
            ScriptedResponse::text("转发编排完成"),
        ],
        vec![Arc::new(SlowTool {
            delay: Duration::from_millis(30),
        }) as Arc<dyn Tool>],
        None,
        None,
        false,
    )
    .await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    ensure_session(&rig, &session).await;
    let run_id = enqueue_run(&rig, &session, "带转发的编排").await;

    let cfg = GoalWorkerConfig {
        event_forwarder: Some(forwarder.clone() as Arc<dyn goal::RunEventForwarder>),
        ..fast_cfg("worker-fwd")
    };
    let worker = make_worker(&rig, cfg);
    match worker
        .claim_once(&tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(true) => {}
        other => panic!("claim_once 应执行一轮，实际 {other:?}"),
    }
    assert_state(
        rig.store.get(&run_id).await.unwrap_or_default(),
        &run_id,
        RunState::Completed,
    );

    let captured = forwarder
        .events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if captured.is_empty() {
        panic!("cfg 带 event_forwarder 时 pump 事件应逐个转发，实际零捕获");
    }
    // ① 工具调用事件到达
    if !captured.iter().any(|e| e.tool_calls > 0) {
        panic!("forwarder 应收到带 function_call 的事件，实际 {captured:?}");
    }
    // ② 工具响应事件到达
    if !captured.iter().any(|e| e.tool_results > 0) {
        panic!("forwarder 应收到带 function_response 的事件，实际 {captured:?}");
    }
    // ③ 最终文本事件到达（模型输出全文）
    if !captured
        .iter()
        .any(|e| e.texts.iter().any(|t| t.contains("转发编排完成")))
    {
        panic!("forwarder 应收到最终文本事件，实际 {captured:?}");
    }
    // ④ 全部转发携带 run_id/session_id 定位（装配侧寻址 session 通道的数据源）
    let located = captured
        .iter()
        .all(|e| e.run_id == run_id && e.session_id.as_deref() == Some(session.as_str()));
    if !located {
        panic!("转发事件应携带 run_id/session_id 定位，实际 {captured:?}");
    }
}

// ---------------------------------------------------------------------------
// Task 3.3（组织基座）：Runner 按 run 身份解析——不同租户不同句柄、同租户同
// 会话复用（worker 内 (app_name, session_id) 缓存命中即不重复走 provider）
// ---------------------------------------------------------------------------

/// 记录型 RunnerProvider：记录每次 runner_for 的身份三元组；按 app_name 缓存
/// 句柄（跨 app_name 各建——Runner 绑定单一 app_name；同 app_name 复用）。
struct RecordingProvider {
    calls: Mutex<Vec<(String, String, String)>>,
    runners: Mutex<std::collections::HashMap<String, Arc<Runner>>>,
    store: Arc<SqliteRunStore>,
    sessions: Arc<InMemorySessionService>,
    llm: Arc<ScriptedLlm>,
}

#[async_trait::async_trait]
impl goal::RunnerProvider for RecordingProvider {
    async fn runner_for(&self, run: &goal::RunIdentity<'_>) -> AppResult<Arc<Runner>> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).push((
            run.app_name.to_string(),
            run.user_id.to_string(),
            run.session_id.to_string(),
        ));
        let mut cache = self.runners.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(run.app_name) {
            return Ok(Arc::clone(hit));
        }
        let runner = Arc::new(make_test_runner(
            run.app_name,
            self.store.clone(),
            self.sessions.clone(),
            self.llm.clone(),
            Vec::new(),
            None,
            None,
            None,
        ));
        cache.insert(run.app_name.to_string(), Arc::clone(&runner));
        Ok(runner)
    }
}

#[tokio::test]
async fn runner_is_resolved_per_run_identity() {
    let rig = Rig::new([
        ScriptedResponse::text("租户 A 回答"),
        ScriptedResponse::text("租户 B 回答"),
        ScriptedResponse::text("租户 A 复用回答"),
    ])
    .await;
    let provider = Arc::new(RecordingProvider {
        calls: Mutex::new(Vec::new()),
        runners: Mutex::new(std::collections::HashMap::new()),
        store: rig.store.clone(),
        sessions: rig.sessions.clone(),
        llm: rig.llm.clone(),
    });
    let worker = match GoalWorker::new(
        rig.store.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone() as Arc<dyn adk_session::SessionService>,
        provider.clone() as Arc<dyn goal::RunnerProvider>,
        rig.sink.clone(),
        fast_cfg("identity-worker"),
    ) {
        Ok(w) => w,
        Err(e) => panic!("GoalWorker 构造失败：{e}"),
    };

    // 两个租户（app_name 不同）各一条绑定会话的 run + 同租户 A 的第三条
    let app_a = "tenant-a-uuid";
    let app_b = "tenant-b-uuid";
    // 会话各建一次（第三条 run 复用 session-a1——ensure_session 幂等复用同会话）
    for (app, user, session) in [
        (app_a, "user-a", "session-a1"),
        (app_b, "user-b", "session-b1"),
    ] {
        use adk_session::SessionService as _;
        match rig
            .sessions
            .create(CreateRequest {
                app_name: app.into(),
                user_id: user.into(),
                session_id: Some(session.into()),
                state: Default::default(),
            })
            .await
        {
            Ok(_) => {}
            Err(e) => panic!("预建会话失败：{} {}", e.code, e.message),
        }
    }
    for (app, user, session, text) in [
        (app_a, "user-a", "session-a1", "甲"),
        (app_b, "user-b", "session-b1", "乙"),
        (app_a, "user-a", "session-a1", "丙"),
    ] {
        let run = NewRun::new(QUEUE, app, user, AGENT, json!({ "text": text }))
            .with_session_id(session.to_string());
        match rig.store.enqueue(run).await {
            Ok(Enqueued::Created(_)) => {}
            Ok(other) => panic!("入队应为 Created，实际 {other:?}"),
            Err(e) => panic!("入队失败：{} {}", e.code, e.message),
        }
    }

    // 串行消费三条
    for _ in 0..3 {
        worker
            .claim_once(&tokio_util::sync::CancellationToken::new())
            .await
            .unwrap_or_else(|e| panic!("claim 不应失败: {e}"));
    }

    // 断言：三次解析、identity 透传一致；A/B 句柄不同；A 第三次复用同句柄
    let calls = provider
        .calls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    // 第三条（同租户同会话）缓存命中——worker 内 (app_name, session_id) 复用，
    // 不再走 provider：恰好两次解析
    assert_eq!(
        calls.len(),
        2,
        "同身份应缓存复用、恰好两次 runner_for：{calls:?}"
    );
    assert_eq!(calls[0].0, app_a, "第一条 identity.app_name：{calls:?}");
    assert_eq!(calls[0].1, "user-a", "identity.user_id 透传：{calls:?}");
    assert_eq!(
        calls[0].2, "session-a1",
        "identity.session_id 透传：{calls:?}"
    );
    assert_eq!(calls[1].0, app_b, "第二条租户 B：{calls:?}");
    let runners = provider.runners.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(runners.len(), 2, "两租户两句柄：{:?}", runners.keys());
    let ra = runners
        .get(app_a)
        .unwrap_or_else(|| panic!("租户 A 句柄应在"));
    let rb = runners
        .get(app_b)
        .unwrap_or_else(|| panic!("租户 B 句柄应在"));
    assert!(!Arc::ptr_eq(ra, rb), "不同租户的 Runner 句柄必须不同");
}
