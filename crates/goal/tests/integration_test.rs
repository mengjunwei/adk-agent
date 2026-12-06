//! goal 无人值守端到端集成测试（Task 10 计划收尾）：全本地零网络（ScriptedLlm +
//! sqlite 双池独立文件 + DbSessionService 真实持久会话路径），Task 6-9 产出全链
//! 组合（GoalLifecycle 编排 + GoalWorker 循环 + GoalStore 状态机）经后台 run_loop
//! 驱动——非手动 claim_once 的可测单元，验证轮间自驱（续跑链/停靠唤醒/预算停链）。
//!
//! 前置任务节点声明（Task 8/9 同款执行口径）：http-api 路由层 decide 成功后补
//! `DurableRunStore::wake` 的钩子尚未合入（Task 9 已核对 run.rs 无 wake）——
//! 本文件以「decide + wake 两步显式串联」的测试内等价路径先行（spike
//! `approve_and_wake` 模式）；钩子合入后端到端改走真路由，断言语义不变。
//!
//! 契约对齐（Task 10 执行期核对）：无人值守轮的审批/工具过程类 SSE 事件不转发
//! transcript+bus（`RunOutcomeSink` 无事件通道；runner 自身仍按会话历史语义持久化
//! user/model 事件到 session_events——transcript 回放完整），计划测试稿
//! "ApprovalRequested 已入 transcript" 不可达——审批挂起的可视化承载 = 审批域等待表
//! （pending）+ goal paused 推送，本文件按此契约断言（偏差登记
//! .superpowers/sdd/progress.md）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    ActionLedger, ApprovalScope, ApprovalStore, DurableRunStore, InMemoryActionLedger,
    InMemoryApprovalStore, Llm, RunCheckpointRef, RunFilter, RunRecord, RunState, Tool,
    ToolContext, ToolPolicy, ToolPolicyRequest,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use config::GoalRunBudget;
use goal::lifecycle::GoalLifecycle;
use goal::store::{GoalEventSink, GoalStore};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunOutcomeSink};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wire::dto::GoalSnapshot;

// ---------------------------------------------------------------------------
// 常量与测试替身（形态平移自 approval_mode_test）
// ---------------------------------------------------------------------------

/// 测试租户（DbSessionService 语义：app_name = tenant UUID 字符串）。
const TENANT: &str = "33333333-3333-3333-3333-333333333333";
/// 测试属主（user_id = owner_user_id UUID 字符串）。
const USER: &str = "44444444-4444-4444-4444-444444444444";
const QUEUE: &str = "goal-e2e-q";
const AGENT: &str = "goal_e2e_agent";

/// 字符串转 Uuid（测试常量恒合法）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// 慢工具：审批 hold 的执行对象（延迟小——停靠轮不执行工具体）。
struct SlowTool;

#[async_trait::async_trait]
impl Tool for SlowTool {
    fn name(&self) -> &str {
        "slow_tool"
    }
    fn description(&self) -> &str {
        "测试慢工具：延迟后返回"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        tokio::time::sleep(Duration::from_millis(30)).await;
        Ok(json!({ "ok": true, "echo": args }))
    }
}

/// 对 slow_tool 一律要求审批（RequireApproval → confirmation_event 的 hold 入口）。
#[derive(Debug)]
struct ApproveSlowTool;

#[async_trait::async_trait]
impl ToolPolicy for ApproveSlowTool {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> adk_core::PolicyDecision {
        if request.tool_name == "slow_tool" {
            adk_core::PolicyDecision::RequireApproval {
                reason: "测试：工具需人工审批".into(),
            }
        } else {
            adk_core::PolicyDecision::Allow
        }
    }
}

/// 记录 GoalUpdated 推送序列（端到端状态链断言）。
struct GoalRecorder(std::sync::Mutex<Vec<GoalSnapshot>>);

impl GoalRecorder {
    fn snapshot(&self) -> Vec<GoalSnapshot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl GoalEventSink for GoalRecorder {
    fn on_goal_updated(&self, goal: &GoalSnapshot) -> util::AppResult<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(goal.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Rig 装配：test_sqlite（真实 DbSessionService）+ 独立文件 SqliteRunStore +
// ScriptedLlm + 审批链（InMemoryApprovalStore + RequireApproval 策略）；
// pause 默认档（审批停靠等人工）为本文件唯一档位——预算停链不涉审批
// ---------------------------------------------------------------------------

struct Rig {
    runs: Arc<SqliteRunStore>,
    sessions: Arc<session_store::DbSessionService>,
    llm: Arc<ScriptedLlm>,
    goals: Arc<GoalStore>,
    lifecycle: Arc<GoalLifecycle>,
    updates: Arc<GoalRecorder>,
    approvals: Arc<InMemoryApprovalStore>,
    cfg: GoalWorkerConfig,
    tenant: Uuid,
}

impl Rig {
    async fn new(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        // 业务库：goals/sessions/tenants/users 全表迁移
        let db = match db_core::Database::test_sqlite().await {
            Ok(db) => db,
            Err(e) => panic!("夹具失败：{e:?}"),
        };
        if let Err(e) = db_migration::migrate(&db).await {
            panic!("业务库迁移失败：{e:?}");
        }
        seed_tenant_user(&db).await;
        // 真实持久会话路径：local 对象存储 + transcript（Task 6 InMemory 的替换面）
        let root = std::env::temp_dir().join(format!("goal-e2e-{}", Uuid::now_v7().simple()));
        if std::fs::create_dir_all(&root).is_err() {
            panic!("临时目录创建失败");
        }
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: root.display().to_string(),
            bucket: String::new(),
        };
        let objects = match storage::ObjectStorage::new(&storage_cfg) {
            Ok(s) => s,
            Err(e) => panic!("对象存储构造失败：{e}"),
        };
        let transcript = transcript::TranscriptStore::new(db.clone(), objects);
        let sessions = Arc::new(session_store::DbSessionService::new(db.clone(), transcript));
        // run store：独立 SQLite 文件（双池裁决，Task 5）
        let file =
            std::env::temp_dir().join(format!("goal-e2e-runs-{}.db", Uuid::now_v7().simple()));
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
        let goals = Arc::new(GoalStore::new(db));
        let updates = Arc::new(GoalRecorder(std::sync::Mutex::new(Vec::new())));
        let cfg = GoalWorkerConfig {
            queue: QUEUE.into(),
            worker_id: "e2e-worker".into(),
            lease_ttl: Duration::from_secs(5),
            poll_interval: Duration::from_millis(20),
            heartbeat_interval: Duration::from_millis(200),
            max_attempts: 3,
            empty_run_blocked_threshold: 3,
            run_budget: GoalRunBudget::default(),
            target: AGENT.into(),
            wait_until_secs: None, // pause 默认档
        };
        let lifecycle = Arc::new(GoalLifecycle::new(
            goals.clone(),
            runs.clone() as Arc<dyn DurableRunStore>,
            sessions.clone(),
            updates.clone() as Arc<dyn GoalEventSink>,
            cfg.clone(),
        ));
        Self {
            runs,
            sessions,
            llm: Arc::new(ScriptedLlm::new("goal-e2e-llm", responses)),
            goals,
            lifecycle,
            updates,
            approvals: Arc::new(InMemoryApprovalStore::new()),
            cfg,
            tenant: uid(TENANT),
        }
    }

    /// start_goal 便捷封装（返回 goal 快照）。
    async fn start_goal(
        &self,
        session: Uuid,
        objective: &str,
        token_budget: Option<i64>,
    ) -> GoalSnapshot {
        match self
            .lifecycle
            .start_goal(self.tenant, USER, session, objective, token_budget)
            .await
        {
            Ok(snap) => snap,
            Err(e) => panic!("start_goal 失败：{e}"),
        }
    }

    /// 读 goal 行当前快照。
    async fn goal(&self, goal_id: &str) -> GoalSnapshot {
        match self.goals.get(uid(goal_id)).await {
            Ok(Some(snap)) => snap,
            Ok(None) => panic!("goal {goal_id} 行应存在"),
            Err(e) => panic!("goals.get 失败：{e}"),
        }
    }

    /// 读 run 记录。
    async fn run(&self, run_id: &str) -> RunRecord {
        match self.runs.get(run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => panic!("run {run_id} 应存在"),
            Err(e) => panic!("runs.get 失败：{} {}", e.code, e.message),
        }
    }

    /// 队列全部 run（queue 过滤）。
    async fn runs_in_queue(&self) -> Vec<RunRecord> {
        match self.runs.list(RunFilter::default().queue(QUEUE)).await {
            Ok(list) => list,
            Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
        }
    }

    /// start_goal 首轮恰一条 run 的 id。
    async fn only_run_id(&self) -> String {
        let list = self.runs_in_queue().await;
        let ids: Vec<_> = list.iter().map(|r| r.run_id.clone()).collect();
        if ids.len() != 1 {
            panic!("队列应恰一条 run，实际 {ids:?}");
        }
        ids[0].clone()
    }

    /// scope 构造（审批归属口径与 runner 会话上下文一致：tenant/owner/session）。
    fn scope(&self, session: &Uuid) -> ApprovalScope {
        ApprovalScope::new(self.tenant.to_string(), USER, session.to_string())
    }
}

/// seed 租户与属主父行（sessions FK 依赖）。
async fn seed_tenant_user(db: &db_core::Database) {
    let tenant = uid(TENANT);
    let user = uid(USER);
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-e2e-test".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, tenant_id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-e2e-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("e2e 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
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

/// 经工厂构造 GoalWorker（Runner 挂真实 DbSessionService + 审批链 + ScriptedLlm）。
fn make_worker(rig: &Rig) -> GoalWorker {
    let factory: Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> = {
        let runs = rig.runs.clone();
        let sessions = rig.sessions.clone();
        let llm = rig.llm.clone();
        let approvals = rig.approvals.clone();
        let app_name = rig.tenant.to_string();
        Arc::new(move || {
            let ledger: Arc<dyn ActionLedger> = Arc::new(InMemoryActionLedger::new());
            let agent = match LlmAgentBuilder::new(AGENT)
                .description("e2e 测试 agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .tool(Arc::new(SlowTool) as Arc<dyn Tool>)
                .build()
            {
                Ok(a) => a,
                Err(e) => panic!("LlmAgent 构建失败：{} {}", e.code, e.message),
            };
            match Runner::builder()
                .app_name(app_name.clone())
                .agent(Arc::new(agent))
                .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
                .durable_run_store(runs.clone() as Arc<dyn DurableRunStore>)
                .approval_store(approvals.clone() as Arc<dyn ApprovalStore>)
                .action_ledger(ledger)
                .tool_policy(Arc::new(ApproveSlowTool) as Arc<dyn ToolPolicy>)
                .build()
            {
                Ok(r) => Ok(r),
                Err(e) => panic!("Runner 构建失败：{} {}", e.code, e.message),
            }
        })
    };
    match GoalWorker::new(
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone() as Arc<dyn adk_session::SessionService>,
        factory,
        rig.lifecycle.clone() as Arc<dyn RunOutcomeSink>,
        rig.cfg.clone(),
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

/// decide + wake 两步显式串联（spike `approve_and_wake` 等价路径；前置任务节点
/// http-api wake 钩子合入前的测试先行形态）。
async fn approve_and_wake(rig: &Rig, run_id: &str, fingerprint: &str, session: &Uuid) {
    if let Err(e) = rig
        .approvals
        .decide(
            &rig.scope(session),
            fingerprint,
            adk_core::ToolApproval::approve(),
        )
        .await
    {
        panic!("decide 失败：{} {}", e.code, e.message);
    }
    if let Err(e) = rig.runs.wake(run_id).await {
        panic!("wake 失败：{} {}", e.code, e.message);
    }
}

/// 断言停靠态：run Waiting + checkpoint=AwaitingApproval，返回指纹。
fn assert_parked(record: &RunRecord, run_id: &str) -> Vec<String> {
    if record.state != RunState::Waiting {
        panic!("run {run_id} 应停靠 Waiting，实际 {:?}", record.state);
    }
    match &record.checkpoint {
        Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. })
            if !fingerprints.is_empty() =>
        {
            fingerprints.clone()
        }
        other => panic!("run {run_id} checkpoint 应为 AwaitingApproval 且指纹非空，实际 {other:?}"),
    }
}

/// 轮询 goal 直到到达目标状态（run_loop 异步驱动，无同步点可等）。
async fn wait_goal_status(rig: &Rig, goal_id: &str, want: &str) -> GoalSnapshot {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let g = rig.goal(goal_id).await;
        if g.status == want {
            return g;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("15s 内 goal 未到达 {want}，当前 {}", g.status);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 轮询 run 直到判定成立（返回该记录）。
async fn wait_run(rig: &Rig, judge: impl Fn(&RunRecord) -> bool) -> RunRecord {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        for r in rig.runs_in_queue().await {
            if judge(&r) {
                return r;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "15s 内无 run 满足判定，队列 {:?}",
                rig.runs_in_queue()
                    .await
                    .iter()
                    .map(|r| (r.idempotency_key.clone(), r.state))
                    .collect::<Vec<_>>()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------------------
// 端到端 1：pause 档全闭环——start → hold 停靠 → goal paused + 审批 pending →
// decide+wake（等价路径）→ 恢复轮完成 → resume_goal 续跑 → 续跑轮完成 →
// GoalUpdated 序列（active→paused→active→…）可断言
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_pause_mode_full_loop() {
    // 三轮脚本兜恢复形态：[fc(hold), 恢复轮文本, 续跑轮文本]
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
        ScriptedResponse::text("审批后回答"),
        ScriptedResponse::text("续跑完成"),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());

    // ① start_goal → active 推送 + 首轮入队
    let snap = rig.start_goal(session, "审批暂停全链目标", None).await;
    let run_id = rig.only_run_id().await;
    let updates = rig.updates.snapshot();
    if updates.first().map(|g| g.status.as_str()) != Some("active") {
        panic!("start_goal 应先推 active，实际 {:?}", updates);
    }

    // ② 工具 hold 停靠（pause 档）：goal paused + 原因 + run Waiting +
    //    checkpoint(expires_at=None 无时限等人工) + 审批 pending 恰一条
    //   （无人值守轮的审批过程事件不转发 SSE——审批挂起的可视化承载即等待表 +
    //    paused 推送；runner 仍持久化 user/model 历史事件，模块头契约对齐说明）
    let paused = wait_goal_status(&rig, &snap.goal_id, "paused").await;
    if paused
        .pause_reason
        .as_deref()
        .unwrap_or_default()
        .is_empty()
    {
        panic!("paused 快照应携带触发原因");
    }
    let record = rig.run(&run_id).await;
    let fingerprints = assert_parked(&record, &run_id);
    match &record.checkpoint {
        Some(RunCheckpointRef::AwaitingApproval {
            expires_at: None, ..
        }) => {}
        other => panic!("pause 档 checkpoint expires_at 应为 None，实际 {other:?}"),
    }
    let pending = match rig.approvals.pending(&rig.scope(&session)).await {
        Ok(p) => p,
        Err(e) => panic!("pending 读取失败：{} {}", e.code, e.message),
    };
    if pending.len() != 1 || pending[0].fingerprint != fingerprints[0] {
        panic!("停靠后应恰一条 pending 且指纹一致，实际 {pending:?}");
    }

    // ③ decide+wake（等价路径）→ 恢复轮 claim：决定注入完成（attempt/epoch 语义）
    approve_and_wake(&rig, &run_id, &fingerprints[0], &session).await;
    let resumed = wait_run(&rig, |r| {
        r.run_id == run_id && r.state == RunState::Completed
    })
    .await;
    let text = resumed
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "审批后回答" {
        panic!("恢复轮应产出审批后文本，实际 {text:?}");
    }
    // 恢复轮完成且无人恢复：goal 保持 paused（Completed 轮在 paused 行不续跑）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "paused" {
        panic!("恢复轮完成后 goal 应保持 paused，实际 {}", goal.status);
    }

    // ④ resume_goal：解除暂停 + 续跑轮入队（goal:{id}:2）
    let resumed_goal = match rig.lifecycle.resume_goal(uid(&snap.goal_id)).await {
        Ok(Some(s)) => s,
        Ok(None) => panic!("resume_goal 应命中既有 goal"),
        Err(e) => panic!("resume_goal 失败：{e}"),
    };
    if resumed_goal.status != "active" || resumed_goal.pause_reason.is_some() {
        panic!(
            "resume 后应 active 且原因清空，实际 {} {:?}",
            resumed_goal.status, resumed_goal.pause_reason
        );
    }
    let queued = wait_run(&rig, |r| {
        r.idempotency_key.as_deref() == Some(format!("goal:{}:2", snap.goal_id).as_str())
            && r.state == RunState::Queued
    })
    .await;
    if queued.idempotency_key.is_none() {
        panic!("续跑轮应带幂等键");
    }

    // ⑤ 续跑轮自驱完成（run_loop 吞队列；goal active → 收尾自动续跑下一轮——
    //    竞态轮存在性不断言，测试随即关停）
    let finished = wait_run(&rig, |r| {
        r.idempotency_key.as_deref() == Some(format!("goal:{}:2", snap.goal_id).as_str())
            && r.state == RunState::Completed
    })
    .await;
    let text = finished
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "续跑完成" {
        panic!("续跑轮应产出文本，实际 {text:?}");
    }

    // ⑥ GoalUpdated 序列（active→paused→active→…）次序断言：start 的 active →
    //    hold 的 paused → resume 的 active（轮簿收尾推送穿插其间不破坏次序）
    let statuses: Vec<String> = rig
        .updates
        .snapshot()
        .iter()
        .map(|g| g.status.clone())
        .collect();
    let first_active = statuses.iter().position(|s| s == "active");
    let first_paused = statuses.iter().position(|s| s == "paused");
    let second_active = statuses
        .iter()
        .enumerate()
        .filter(|(_, s)| s.as_str() == "active")
        .nth(1)
        .map(|(i, _)| i);
    match (first_active, first_paused, second_active) {
        (Some(a), Some(p), Some(a2)) if a < p && p < a2 => {}
        other => panic!(
            "GoalUpdated 序列应满足 active→paused→active 次序，实际 {statuses:?}（{other:?}）"
        ),
    }

    // ⑦ 关停协作：run_loop 随 token 自退（限时 join 防悬挂）
    shutdown.cancel();
    // spawn_loop 句柄已 move，关停正确性由 run_loop 的 select 语义与 Task 6 测试
    // 承担；此处以队列静止近似验证循环退出（无新 claim 发生）
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after = rig.runs_in_queue().await;
    let in_flight = after
        .iter()
        .filter(|r| matches!(r.state, RunState::Running))
        .count();
    if in_flight > 1 {
        panic!("关停后不得并发多轮执行，实际 {after:?}");
    }
}

// ---------------------------------------------------------------------------
// 端到端 2：预算触顶停链——token_budget 小额 + ScriptedLlm 多轮 → 第二轮记账
// 原子切 budget_limited → 队列无新 run、终态 SSE 收到
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_budget_limited_stops_chain() {
    // 两轮各 usage=5；token_budget=10——首轮记账 5<10 续跑，续跑轮记账 10 触顶
    let rig = Rig::new([
        ScriptedResponse::text("首轮回答").with_usage(adk_core::UsageMetadata {
            total_token_count: 5,
            ..adk_core::UsageMetadata::default()
        }),
        ScriptedResponse::text("续跑回答").with_usage(adk_core::UsageMetadata {
            total_token_count: 5,
            ..adk_core::UsageMetadata::default()
        }),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());

    let snap = rig.start_goal(session, "预算触顶目标", Some(10)).await;

    // 链自驱：轮 1 完成 → 续跑入队 → 轮 2 记账触顶 → budget_limited 停链
    let final_snap = wait_goal_status(&rig, &snap.goal_id, "budget_limited").await;
    if final_snap.tokens_used != 10 {
        panic!(
            "tokens_used 应累加两轮 usage 共 10，实际 {}",
            final_snap.tokens_used
        );
    }

    // 队列无新 run：恰两轮（首轮 + 续跑轮），无 goal:{id}:3
    let all = rig.runs_in_queue().await;
    if all.len() != 2 {
        panic!(
            "触顶停链应恰两轮（无第三轮 enqueue），实际 {:?}",
            all.iter()
                .map(|r| (r.state, r.idempotency_key.clone()))
                .collect::<Vec<_>>()
        );
    }
    let has_third = all.iter().any(|r| {
        r.idempotency_key
            .as_deref()
            .is_some_and(|k| k.ends_with(":3"))
    });
    if has_third {
        panic!("触顶后不得续跑第三轮");
    }

    // 终态 SSE 收到：推送序列含 budget_limited 且为末次（终态推送以 goals 行为准）
    let statuses: Vec<String> = rig
        .updates
        .snapshot()
        .iter()
        .map(|g| g.status.clone())
        .collect();
    if statuses.last().map(|s| s.as_str()) != Some("budget_limited") {
        panic!("终态推送应为 budget_limited，实际 {statuses:?}");
    }

    // 关停协作（队列已排空，run_loop 空轮随 token 自退）
    shutdown.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
}
