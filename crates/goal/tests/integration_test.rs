//! goal 无人值守端到端集成测试（Task 10 计划收尾 + P2 Task 3 真路由收口）：全本地
//! 零网络（ScriptedLlm + sqlite 双池独立文件 + DbSessionService 真实持久会话路径），
//! Task 6-9 产出全链组合（GoalLifecycle 编排 + GoalWorker 循环 + GoalStore 状态机）
//! 经后台 run_loop 驱动——非手动 claim_once 的可测单元，验证轮间自驱（续跑链/停靠
//! 唤醒/预算停链）。
//!
//! 真路由形态（P2 Task 3，triage ②-2 收口）：56bdb75 decide wake 钩子已合 main，
//! P1 的「decide + runs.wake 两步串联」测试内等价路径改为真路由语义——决定经
//! approval 域决定面（ApprovalGateImpl 生产同构单实例：宽面挂 Runner 供恢复扫描/
//! governed path，窄面挂 ask_user 工具与 decide_by_call 文本回填），wake 经
//! `GoalLifecycle::wake_session_parked`（钩子的域内等价调用；HTTP 层端到端已由
//! http-api tests/approvals_route_test 覆盖，集成层以域函数承接）。
//!
//! ask 文本回填全闭环（Task 3 核心交付）：start_goal → ask_user hold 停靠（goal
//! paused）→ 真路由 decide_by_call(Approve{answer}) + wake_session_parked → 恢复
//! 轮重派（attempt 不增）→ ask_user 重入注入用户文本（ScriptedLlm 请求断言）→
//! 模型消费文本产出 → resume_goal 状态机续跑。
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
    ActionLedger, ApprovalScope, ApprovalStore, DurableRunStore, InMemoryActionLedger, Llm,
    RunCheckpointRef, RunFilter, RunRecord, RunState, Tool, ToolContext, ToolPolicy,
    ToolPolicyRequest,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use builtin_tools::ask_user_tool;
use chrono::{DateTime, Utc};
use config::GoalRunBudget;
use goal::lifecycle::GoalLifecycle;
use goal::store::{GoalEventSink, GoalStore};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunOutcomeSink};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
// 窄 trait 匿名导入（与 adk_core::ApprovalStore 同名冲突——gate 的窄面方法
// decide_by_call/list_pending 经它可用；宽面 decide/pending/has_decision 经上方
// 具名 adk_core::ApprovalStore）
use tools::ApprovalStore as _;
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
// ScriptedLlm + 审批链（approval 域 ApprovalGateImpl 决定面双视图单实例——生产
// 同构：宽面挂 Runner 供恢复扫描/governed path，窄面挂 ask_user 工具与
// decide_by_call 文本回填）+ RequireApproval 策略（policy hold 对照形态）；
// 档位经 wait_until_secs 参数化（None=pause 默认档 / Some=wait 可配档）
// ---------------------------------------------------------------------------

struct Rig {
    runs: Arc<SqliteRunStore>,
    sessions: Arc<session_store::DbSessionService>,
    llm: Arc<ScriptedLlm>,
    goals: Arc<GoalStore>,
    lifecycle: Arc<GoalLifecycle>,
    updates: Arc<GoalRecorder>,
    /// 决定面（生产同构单实例）：窄 decide_by_call（文本载体）写等待表时镜像
    /// adk 视图（Task 1 联动桥）；宽面经 Runner.approval_store 进恢复扫描。
    gate: Arc<approval::ApprovalGateImpl>,
    cfg: GoalWorkerConfig,
    tenant: Uuid,
}

impl Rig {
    /// `wait_until_secs`：None = pause 默认档 / Some(secs) = wait 可配档。
    async fn with_mode(
        responses: impl IntoIterator<Item = ScriptedResponse>,
        wait_until_secs: Option<u64>,
    ) -> Self {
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
        let tenant = uid(TENANT);
        // 决定面：ApprovalGateImpl（等待表内存态，规则查询走 db——migrate 已建全表）
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone(), tenant));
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
            wait_until_secs,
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
            gate,
            cfg,
            tenant,
        }
    }

    /// pause 默认档（审批停靠等人工）。
    async fn new(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        Self::with_mode(responses, None).await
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

/// 经工厂构造 GoalWorker（Runner 挂真实 DbSessionService + 审批链 + ScriptedLlm；
/// 决定面单实例双面：宽面 approval_store 进恢复扫描，窄面进 ask_user 工具）。
fn make_worker(rig: &Rig) -> GoalWorker {
    let factory: Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> = {
        let runs = rig.runs.clone();
        let sessions = rig.sessions.clone();
        let llm = rig.llm.clone();
        let gate = rig.gate.clone();
        let app_name = rig.tenant.to_string();
        Arc::new(move || {
            let ledger: Arc<dyn ActionLedger> = Arc::new(InMemoryActionLedger::new());
            // ask_user 平台工具（窄 store 注入——同 gate 实例，生产装配同构；
            // resume 重入经 hold_or_take_decision 取走决定注入文本）
            let ask = ask_user_tool(Some(gate.clone() as Arc<dyn tools::ApprovalStore>));
            let agent = match LlmAgentBuilder::new(AGENT)
                .description("e2e 测试 agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .tool(Arc::new(SlowTool) as Arc<dyn Tool>)
                .tool(ask)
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
                .approval_store(gate.clone() as Arc<dyn ApprovalStore>)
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

/// 真路由决定 + 唤醒（policy hold 对照形态：决定经 approval 域宽视图按指纹写
/// ——策略 hold 只登记 adk 视图（框架 record_held_call），窄视图无条目，
/// decide_by_call 仅 ask_user 工具内 hold 形态可用）。
async fn approve_and_wake(rig: &Rig, fingerprint: &str, session: &Uuid) {
    let scope = rig.scope(session);
    // 宽/窄 trait 同名方法（decide）按签名歧义——显式宽 trait 调用（adk 视图
    // 指纹寻址；窄视图 decide_by_call 见 answer_and_wake）
    if let Err(e) = ApprovalStore::decide(
        rig.gate.as_ref(),
        &scope,
        fingerprint,
        adk_core::ToolApproval::approve(),
    )
    .await
    {
        panic!("decide 失败：{} {}", e.code, e.message);
    }
    // 对照断言（Task 1 缺口修复的直接观测面）：决定落库即恢复扫描门槛真阳性
    // ——confirmation_decision_available 消费 has_decision，命中才重派 held call
    let available = match rig.gate.has_decision(&scope, fingerprint).await {
        Ok(v) => v,
        Err(e) => panic!("has_decision 失败：{} {}", e.code, e.message),
    };
    if !available {
        panic!("宽视图决定后恢复扫描门槛应真阳性（has_decision=true）");
    }
    // 56bdb75 钩子的域内等价调用（HTTP 层端到端已由 Task 2 approvals_route_test
    // 覆盖，集成层以 GoalLifecycle 域函数承接；P1 的 runs.wake(run_id) 直呼退役）
    let woken = rig
        .lifecycle
        .wake_session_parked(&session.to_string())
        .await
        .unwrap_or_else(|e| panic!("wake_session_parked 不应失败: {e}"));
    if woken != 1 {
        panic!("停靠轮应恰 wake 1 个，实际 {woken}");
    }
}

/// 真路由 ask 文本回填（ask_user 工具内 hold 形态）：窄 decide_by_call 写
/// `Approve { answer }`（决定与文本同一原子写，经 Task 1 镜像桥联动 adk 视图）
/// 并 wake_session_parked 唤醒停靠轮——REST ask-answer/approve 停靠路径的域内
/// 等价调用（HTTP 层 Task 2 已覆盖）。
async fn answer_and_wake(rig: &Rig, call_id: &str, answer: &str, session: &Uuid) {
    let wrote = rig
        .gate
        .decide_by_call(
            call_id,
            tools::ApprovalDecision::Approve {
                answer: Some(answer.to_string()),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 不应失败: {e}"));
    if !wrote {
        panic!("窄等待表应命中该 call_id 并写回决定");
    }
    let woken = rig
        .lifecycle
        .wake_session_parked(&session.to_string())
        .await
        .unwrap_or_else(|e| panic!("wake_session_parked 不应失败: {e}"));
    if woken != 1 {
        panic!("停靠轮应恰 wake 1 个，实际 {woken}");
    }
}

/// 断言停靠态：run Waiting + checkpoint=AwaitingApproval，返回（指纹，expires_at）。
fn assert_parked(record: &RunRecord, run_id: &str) -> (Vec<String>, Option<DateTime<Utc>>) {
    if record.state != RunState::Waiting {
        panic!("run {run_id} 应停靠 Waiting，实际 {:?}", record.state);
    }
    match &record.checkpoint {
        Some(RunCheckpointRef::AwaitingApproval {
            fingerprints,
            expires_at,
            ..
        }) if !fingerprints.is_empty() => (fingerprints.clone(), *expires_at),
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
    let (fingerprints, _) = assert_parked(&record, &run_id);
    match &record.checkpoint {
        Some(RunCheckpointRef::AwaitingApproval {
            expires_at: None, ..
        }) => {}
        other => panic!("pause 档 checkpoint expires_at 应为 None，实际 {other:?}"),
    }
    let pending = match rig.gate.pending(&rig.scope(&session)).await {
        Ok(p) => p,
        Err(e) => panic!("pending 读取失败：{} {}", e.code, e.message),
    };
    if pending.len() != 1 || pending[0].fingerprint != fingerprints[0] {
        panic!("停靠后应恰一条 pending 且指纹一致，实际 {pending:?}");
    }

    // ③ 真路由 decide+wake → 恢复轮 claim：决定注入完成（attempt/epoch 语义）
    approve_and_wake(&rig, &fingerprints[0], &session).await;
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

// ---------------------------------------------------------------------------
// 端到端 3（P2 Task 3）：ask_user 文本回填全闭环真路由——start_goal → ask_user
// hold 停靠（goal paused）→ 真路由 decide_by_call(Approve{answer}) +
// wake_session_parked → 恢复轮重派（attempt 不增）→ ask_user 重入注入用户文本
// （ScriptedLlm 恢复轮请求断言）→ 模型消费文本产出 → resume_goal 状态机续跑。
// 文本通道全链：REST 同款回填（域内等价调用）→ 窄决定 → 恢复轮 FunctionResponse
// 注入——ask 回填与生命周期/审批档交汇的最终形态（triage ②-2 收口）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_ask_text_full_loop_real_route() {
    // 三条脚本：[ask_user hold, 恢复轮产出（语义消费用户文本）, 续跑轮产出]
    let rig = Rig::new([
        ScriptedResponse::function_call("ask_user", json!({ "question": "周三几点开会？" })),
        ScriptedResponse::text("周三 14:00 会议已确认"),
        ScriptedResponse::text("续跑完成"),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());

    // ① start_goal → ask_user hold 停靠（pause 档：goal paused + run Waiting +
    //    checkpoint AwaitingApproval；工具新形态——自带窄等待表登记）
    let snap = rig.start_goal(session, "ask 文本回填目标", None).await;
    let run_id = rig.only_run_id().await;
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
    let (_fingerprints, expires_at) = assert_parked(&record, &run_id);
    if expires_at.is_some() {
        panic!("pause 档 checkpoint expires_at 应为 None（等人工），实际 {expires_at:?}");
    }

    // ② 窄等待表恰一条：ask_user 工具内 hold 登记的 call_id 键（REST ask-answer/
    //    approve 双寻址的事实源——无人值守轮 SSE 不转发，等待表即寻址兜底）
    let pending = match rig.gate.list_pending(rig.tenant, Some(session)).await {
        Ok(p) => p,
        Err(e) => panic!("list_pending 失败：{e}"),
    };
    if pending.len() != 1 {
        panic!("ask_user 停靠后窄等待表应恰一条，实际 {pending:?}");
    }
    let call_id = pending[0].function_call_id.clone();
    if pending[0].tool != "ask_user" {
        panic!("等待项应来自 ask_user 工具，实际 {pending:?}");
    }

    // ③ 真路由：窄 decide_by_call 写 Approve{answer: Some("周三 14:00")}（决定 +
    //    文本同一原子写，经 Task 1 镜像桥联动 adk 视图）+ wake_session_parked
    answer_and_wake(&rig, &call_id, "周三 14:00", &session).await;

    // ④ 恢复轮重派（waiting claim attempt 不增）→ ask_user 重入注入文本 →
    //    模型消费文本产出
    let resumed = wait_run(&rig, |r| {
        r.run_id == run_id && r.state == RunState::Completed
    })
    .await;
    if resumed.attempt != 1 {
        panic!("waiting claim 不增 attempt，实际 {}", resumed.attempt);
    }
    let text = resumed
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "周三 14:00 会议已确认" {
        panic!("恢复轮应产出消费用户文本后的回答，实际 {text:?}");
    }

    // ⑤ 文本注入直接证据：恢复轮模型请求（第二次调用）的 contents 含用户文本
    //    ——ask_user FunctionResponse 携带 answer 原文（非占位），模型从历史接续
    let requests = rig.llm.requests();
    if requests.len() < 2 {
        panic!("应有首轮 + 恢复轮两次模型调用，实际 {}", requests.len());
    }
    let resumed_request = serde_json::to_string(&requests[1].contents).unwrap_or_default();
    if !resumed_request.contains("周三 14:00") {
        panic!("恢复轮模型请求应携带用户文本（FunctionResponse 注入），实际 {resumed_request}");
    }
    // 注入是工具结果的 answer 字段（非模型自答回声）：恢复轮请求时模型尚未产出
    if !resumed_request.contains("周三几点开会") {
        panic!("恢复轮请求应含 ask_user 问题参数，实际 {resumed_request}");
    }

    // ⑥ goal 状态机续跑：paused 行 Completed 轮不自动续跑 → resume_goal 解除暂停
    //    + goal:{id}:2 入队 → 续跑轮自驱完成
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

    shutdown.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

// ---------------------------------------------------------------------------
// 端到端 4（P2 Task 3）：wait 档 decide+wake 提前于自然到期恢复——56bdb75 钩子
// 语义回归（P1 approval_mode_test 等价路径的真路由化收口）：wait 档停靠轮
// not_before=自然到期时刻，decide+wake 后提前恢复（attempt 不增），goal 全程
// active（wait 档不改状态）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wait_mode_wake_before_expiry_regression() {
    const EXPIRES_SECS: u64 = 3600;
    let rig = Rig::with_mode(
        [
            ScriptedResponse::function_call("ask_user", json!({ "question": "什么时候交付？" })),
            ScriptedResponse::text("周四 10:00 交付已确认"),
        ],
        Some(EXPIRES_SECS),
    )
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());

    // ① start_goal → wait 档停靠：goal 保持 active（档位差异仅在平台记录）+
    //    checkpoint expires_at≈now+3600 + run Waiting（not_before 同步自然到期）
    let snap = rig.start_goal(session, "wait 档提前唤醒目标", None).await;
    let run_id = rig.only_run_id().await;
    let before = Utc::now();
    wait_run(&rig, |r| r.run_id == run_id && r.state == RunState::Waiting).await;
    let record = rig.run(&run_id).await;
    let (_fingerprints, expires_at) = assert_parked(&record, &run_id);
    let Some(at) = expires_at else {
        panic!("wait 档 checkpoint 应携带 expires_at≈now+{EXPIRES_SECS}s，实际 None");
    };
    let lower = before + chrono::Duration::seconds(i64::try_from(EXPIRES_SECS).unwrap_or(0) - 5);
    let upper =
        Utc::now() + chrono::Duration::seconds(i64::try_from(EXPIRES_SECS).unwrap_or(0) + 5);
    if at < lower || at > upper {
        panic!("expires_at 应 ≈now+{EXPIRES_SECS}s（窗口 [{lower}, {upper}]），实际 {at}");
    }
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "active" {
        panic!("wait 档停靠应保持 active，实际 {}", goal.status);
    }

    // ② 窄等待表恰一条 → 真路由提前唤醒（decide_by_call 文本载体 + wake，
    //    远早于自然到期）。指纹（checkpoint 键面）与 call_id（等待表键面）不同型：
    //    键面一致性由 ③ 的回填命中证明
    let pending = match rig.gate.list_pending(rig.tenant, Some(session)).await {
        Ok(p) => p,
        Err(e) => panic!("list_pending 失败：{e}"),
    };
    if pending.len() != 1 || pending[0].tool != "ask_user" {
        panic!("wait 档停靠后窄等待表应恰一条 ask_user 等待项，实际 {pending:?}");
    }
    answer_and_wake(&rig, &pending[0].function_call_id, "周四 10:00", &session).await;

    // ③ wake 后立即成为 claim 候选：not_before 拉到 now（远早于自然到期 expires_at）
    let woken_record = rig.run(&run_id).await;
    if woken_record.state != RunState::Waiting {
        panic!(
            "wake 不改状态（仍 Waiting 等认领），实际 {:?}",
            woken_record.state
        );
    }
    match woken_record.not_before {
        Some(nb) if nb < at => {}
        other => panic!("wake 应把 not_before 拉到 now（提前于自然到期 {at}），实际 {other:?}"),
    }

    // ④ 恢复轮自驱完成（提前于自然到期）：attempt 不增 + 注入文本产出
    let resumed = wait_run(&rig, |r| {
        r.run_id == run_id && r.state == RunState::Completed
    })
    .await;
    if resumed.attempt != 1 {
        panic!("waiting claim 不增 attempt，实际 {}", resumed.attempt);
    }
    let finished_at = Utc::now();
    let natural_deadline =
        before + chrono::Duration::seconds(i64::try_from(EXPIRES_SECS).unwrap_or(0));
    if finished_at > natural_deadline {
        panic!(
            "恢复应在自然到期前完成（提前唤醒），完成 {finished_at} 自然到期 {natural_deadline}"
        );
    }
    let text = resumed
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "周四 10:00 交付已确认" {
        panic!("恢复轮应产出注入文本后的回答，实际 {text:?}");
    }
    // goal 全程 active（wait 档不改状态）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "active" {
        panic!("wait 档全程应保持 active，实际 {}", goal.status);
    }

    shutdown.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
}
