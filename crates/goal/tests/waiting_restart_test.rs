//! waiting 端到端重启全链组合测试（Q1）：persistence_test 止于 GateImpl 层
//! （同库重建实例的回填/取走），本文件补**编排层重启全链**——spawn（goal worker
//! claim）→ 审批停靠 → **进程重启**（worker/gate/lifecycle 三实例全换新，同库
//! 同租户）→ 重启后实例回填决定 → 停靠轮恢复（not_before 拉到 now）→ 新 worker
//! claim 恢复轮 → 工具重入 take_decision 取走决定 → 完成产出。
//!
//! 与 integration_test 的分界：那边全部单实例形态（gate/worker/lifecycle 终生
//! 同实例），重启跨实例组合（登记项 Q1 缺口）在此锁定：
//! 1. exec 审批臂：slow_tool RequireApproval 停靠 → 重启 → gate B decide_by_call
//!    （Approve）→ 恢复轮重入工具体执行 → 产出；
//! 2. ask 文本臂：ask_user 停靠 → 重启 → gate B decide_by_call
//!    （Approve{answer}）→ 恢复轮 ask_user 重入注入用户文本（模型请求直证）。
//!
//! 重启语义：gate 内存宽视图与 ask 通道清零、等待表/adk 决定镜像在库；
//! lifecycle/goals/sessions/runs 全库事实源。worker A 关停（token cancel）后
//! worker B 以同 queue 起新循环——模拟 server 进程重启后的 worker 重建。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or 系，禁 unwrap/expect（clippy deny）。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    ActionLedger, ApprovalScope, ApprovalStore, DurableRunStore, InMemoryActionLedger, Llm,
    RunFilter, RunRecord, RunState, Tool, ToolContext, ToolPolicy, ToolPolicyRequest,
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
use tools::ApprovalStore as _;
use tools::builtin::ask_user_tool;
use uuid::Uuid;
use wire::dto::GoalSnapshot;

// ---------------------------------------------------------------------------
// 常量与测试替身（形态平移自 integration_test）
// ---------------------------------------------------------------------------

const TENANT: &str = "33333333-3333-3333-3333-333333333333";
const USER: &str = "44444444-4444-4444-4444-444444444444";
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const PROJECT: &str = "76000000-0000-7000-8000-000000000001";
const TEAM: &str = "66666666-6666-6666-6666-666666666666";
const QUEUE: &str = "goal-restart-q";
const AGENT: &str = "goal_restart_agent";

fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// 慢工具：审批 hold 的执行对象（integration_test 同款）。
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

/// 对 slow_tool 一律要求审批（RequireApproval → hold 入口）。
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

/// 记录 GoalUpdated 推送序列。
struct GoalRecorder(std::sync::Mutex<Vec<GoalSnapshot>>);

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
// Rig：与 integration_test 的差异仅两点——db 入字段（重启重建 gate 要同库）、
// 提供 restart()（gate B + lifecycle B 跨实例组装）
// ---------------------------------------------------------------------------

struct Rig {
    db: db_core::Database,
    runs: Arc<SqliteRunStore>,
    sessions: Arc<session_store::DbSessionService>,
    llm: Arc<ScriptedLlm>,
    goals: Arc<GoalStore>,
    lifecycle: Arc<GoalLifecycle>,
    gate: Arc<approval::ApprovalGateImpl>,
    cfg: GoalWorkerConfig,
    tenant: Uuid,
}

impl Rig {
    async fn new(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        let db = match db_core::Database::test_sqlite().await {
            Ok(db) => db,
            Err(e) => panic!("夹具失败：{e:?}"),
        };
        if let Err(e) = db_migration::migrate(&db).await {
            panic!("业务库迁移失败：{e}");
        }
        seed_tenant_user(&db).await;
        let root = std::env::temp_dir().join(format!("goal-restart-{}", Uuid::now_v7().simple()));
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
        let transcript = transcript::TranscriptStore::new(db.clone(), objects);
        let sessions = Arc::new(session_store::DbSessionService::new(db.clone(), transcript));
        let file =
            std::env::temp_dir().join(format!("goal-restart-runs-{}.db", Uuid::now_v7().simple()));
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
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        gate.init_approval_service(Some(runs.clone() as Arc<dyn DurableRunStore>))
            .unwrap_or_else(|e| panic!("原生审批服务组装失败：{e}"));
        let goals = Arc::new(GoalStore::new(db.clone()));
        let updates = Arc::new(GoalRecorder(std::sync::Mutex::new(Vec::new())));
        let cfg = GoalWorkerConfig {
            queue: QUEUE.into(),
            worker_id: "restart-worker".into(),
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
            approval_service: gate.approval_service(),
            audit: None,
            verify_every_rounds: 0, // F1 goal 校验轮（0 = 禁用——测试既有行为）
        };
        let lifecycle = Arc::new(GoalLifecycle::new(
            goals.clone(),
            runs.clone() as Arc<dyn DurableRunStore>,
            sessions.clone(),
            updates.clone() as Arc<dyn GoalEventSink>,
            cfg.clone(),
        ));
        Self {
            db,
            runs,
            sessions,
            llm: Arc::new(ScriptedLlm::new("goal-restart-llm", responses)),
            goals,
            lifecycle,
            gate,
            cfg,
            tenant,
        }
    }

    /// 模拟进程重启：同库同租户重建 gate（内存宽视图清零，等待表/决定镜像在库）
    /// + 同 runs/goals/sessions 重建 lifecycle（收尾记账面换新实例）。
    ///   返回 (gate B, lifecycle B)。
    fn restart(&self) -> (Arc<approval::ApprovalGateImpl>, Arc<GoalLifecycle>) {
        let gate_b = Arc::new(approval::ApprovalGateImpl::new(self.db.clone()));
        gate_b
            .init_approval_service(Some(self.runs.clone() as Arc<dyn DurableRunStore>))
            .unwrap_or_else(|e| panic!("重启侧审批服务组装失败：{e}"));
        let lifecycle_b = Arc::new(GoalLifecycle::new(
            self.goals.clone(),
            self.runs.clone() as Arc<dyn DurableRunStore>,
            self.sessions.clone(),
            Arc::new(GoalRecorder(std::sync::Mutex::new(Vec::new()))),
            self.cfg.clone(),
        ));
        (gate_b, lifecycle_b)
    }

    async fn start_goal(&self, session: Uuid, objective: &str) -> GoalSnapshot {
        match self
            .lifecycle
            .start_goal(self.tenant, USER, session, objective, None)
            .await
        {
            Ok(snap) => snap,
            Err(e) => panic!("start_goal 失败：{e}"),
        }
    }

    async fn runs_in_queue(&self) -> Vec<RunRecord> {
        match self.runs.list(RunFilter::default().queue(QUEUE)).await {
            Ok(list) => list,
            Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
        }
    }

    async fn only_run_id(&self) -> String {
        let list = self.runs_in_queue().await;
        if list.len() != 1 {
            panic!("队列应恰一条 run，实际 {} 条", list.len());
        }
        list[0].run_id.clone()
    }

    fn scope(&self, session: &Uuid) -> ApprovalScope {
        ApprovalScope::new(self.tenant.to_string(), USER, session.to_string())
    }
}

async fn seed_tenant_user(db: &db_core::Database) {
    let tenant = uid(TENANT);
    let user = uid(USER);
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-restart-test".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("goal-restart-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("重启测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：fallback_team 需要租户已有未归档 teams 行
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
             VALUES (?, ?, ?, 'goal-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uid("goal-provider"))),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(user)),
            ],
        ),
        // 默认项目行（sessions.project_id 必选语义挂点兜底）
        (
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
             created_at, updated_at) \
             VALUES (?, ?, ?, '默认项目', NULL, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uid(PROJECT))),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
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

/// gate 参数化 Runner 工厂（重启面关键：worker B 的 Runner 恢复扫描宽面与
/// ask_user 工具窄面都指向 gate B 新实例——跨实例工具重入的取走路径）。
fn runner_factory_on(
    rig: &Rig,
    gate: Arc<approval::ApprovalGateImpl>,
) -> Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> {
    let runs = rig.runs.clone();
    let sessions = rig.sessions.clone();
    let llm = rig.llm.clone();
    let app_name = rig.tenant.to_string();
    Arc::new(move || {
        let ledger: Arc<dyn ActionLedger> = Arc::new(InMemoryActionLedger::new());
        let ask = ask_user_tool(Some(gate.clone() as Arc<dyn tools::ApprovalStore>));
        let agent = match LlmAgentBuilder::new(AGENT)
            .description("重启 e2e 测试 agent")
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
}

/// 指定 gate/lifecycle 的 worker 构造（重启面：worker B 挂 gate B + lifecycle B
/// + **cfg.approval_service 同步换 gate B 的 service**——生产重启后 worker 装配
///   从新 gate 实例取 service；service 内部持有 gate 的内存 Tables，残留旧 gate
///   的 service 会让恢复扫描 has_decision 读到已死实例的宽 pending）。
fn make_worker_on(
    rig: &Rig,
    gate: Arc<approval::ApprovalGateImpl>,
    sink: Arc<dyn RunOutcomeSink>,
) -> GoalWorker {
    let mut cfg = rig.cfg.clone();
    cfg.approval_service = gate.approval_service();
    match GoalWorker::new(
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone() as Arc<dyn adk_session::SessionService>,
        Arc::new(goal::FactoryRunnerProvider({
            let factory = runner_factory_on(rig, gate);
            move || factory()
        })),
        sink,
        cfg,
    ) {
        Ok(w) => w,
        Err(e) => panic!("GoalWorker 构建失败：{e}"),
    }
}

fn spawn_loop(worker: GoalWorker, shutdown: CancellationToken) {
    tokio::spawn(async move {
        let _ = worker.run_loop(shutdown).await;
    });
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

/// 轮询 goal 状态到位。
async fn wait_goal_paused(rig: &Rig, goal_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let g = match rig.goals.get(uid(goal_id)).await {
            Ok(Some(s)) => s,
            Ok(None) => panic!("goal {goal_id} 行应存在"),
            Err(e) => panic!("goals.get 失败：{e}"),
        };
        if g.status == "paused" {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("15s 内 goal 未到 paused，当前 {}", g.status);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------------------
// 用例 1：exec 审批臂重启全链——slow_tool 停靠 → 三实例重启 → gate B 回填 →
// 恢复轮重入工具体执行 → 产出
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restart_full_chain_exec_approval_recovery() {
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 7 })),
        ScriptedResponse::text("重启后审批放行"),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown_a = CancellationToken::new();
    spawn_loop(
        make_worker_on(
            &rig,
            rig.gate.clone(),
            rig.lifecycle.clone() as Arc<dyn RunOutcomeSink>,
        ),
        shutdown_a.clone(),
    );

    // ① 首轮 claim → slow_tool 策略 hold（RequireApproval 走框架宽视图——窄等待
    //    表无条目，指纹经宽面 pending 读取）：goal paused + run Waiting
    let snap = rig.start_goal(session, "重启审批恢复目标").await;
    let run_id = rig.only_run_id().await;
    wait_goal_paused(&rig, &snap.goal_id).await;
    let parked = wait_run(&rig, |r| r.run_id == run_id && r.state == RunState::Waiting).await;
    if parked.attempt != 1 {
        panic!("停靠轮 attempt 应为 1，实际 {}", parked.attempt);
    }
    let fingerprints = match parked.checkpoint {
        Some(adk_core::RunCheckpointRef::AwaitingApproval { fingerprints, .. }) => fingerprints,
        other => panic!("停靠轮 checkpoint 应为 AwaitingApproval，实际 {other:?}"),
    };
    if fingerprints.is_empty() {
        panic!("停靠轮 checkpoint 指纹应非空");
    }

    // ② 进程重启：worker A 关停 + gate/lifecycle/worker 三实例重建（同库同租户）
    shutdown_a.cancel();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (gate_b, lifecycle_b) = rig.restart();

    // ③ 重启后回填（policy hold 形态 = 宽面指纹寻址 decide——approve_and_wake
    //    同款；决定落 gate B 内存宽视图，恢复扫描/取走均在本实例内闭环）
    if let Err(e) = ApprovalStore::decide(
        gate_b.as_ref(),
        &rig.scope(&session),
        &fingerprints[0],
        adk_core::ToolApproval::approve(),
    )
    .await
    {
        panic!("重启侧宽面 decide 失败：{} {}", e.code, e.message);
    }
    // 宽视图恢复扫描门槛真阳性（决定可用——worker B Runner 的重派判定）
    let has = match gate_b
        .has_decision(&rig.scope(&session), &fingerprints[0])
        .await
    {
        Ok(v) => v,
        Err(e) => panic!("has_decision 失败：{} {}", e.code, e.message),
    };
    if !has {
        panic!("重启实例宽视图决定应真阳性（恢复扫描门槛）");
    }
    // 唤醒停靠轮（REST 端点装配同构：decide wake 钩子的域内等价调用）
    let woken = lifecycle_b
        .wake_session_parked(&session.to_string())
        .await
        .unwrap_or_else(|e| panic!("wake_session_parked 不应失败: {e}"));
    if woken != 1 {
        panic!("重启侧唤醒应恰 wake 1 个停靠轮，实际 {woken}");
    }

    // ④ worker B 起循环 → 恢复轮 claim → slow_tool 重入（governed path 从 gate B
    //    宽视图 take_approval 取走重启后回填的决定）→ 工具体执行 → 产出
    let shutdown_b = CancellationToken::new();
    spawn_loop(
        make_worker_on(
            &rig,
            gate_b.clone(),
            lifecycle_b.clone() as Arc<dyn RunOutcomeSink>,
        ),
        shutdown_b.clone(),
    );
    let resumed = wait_run(&rig, |r| {
        r.run_id == run_id && r.state == RunState::Completed
    })
    .await;
    if resumed.attempt != 1 {
        panic!(
            "重启恢复轮 waiting claim 不增 attempt，实际 {}",
            resumed.attempt
        );
    }
    let text = resumed
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "重启后审批放行" {
        panic!("重启恢复轮应产出放行后文本，实际 {text:?}");
    }
    // 决定已被恢复轮消费：同指纹二次取走 None（消费幂等）
    let drained =
        ApprovalStore::take_decision(gate_b.as_ref(), &rig.scope(&session), &fingerprints[0])
            .await
            .ok()
            .flatten();
    if drained.is_some() {
        panic!("恢复轮已取走决定，二次取走应 None，实际 {drained:?}");
    }

    shutdown_b.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

// ---------------------------------------------------------------------------
// 用例 2：ask 文本臂重启全链——ask_user 停靠 → 三实例重启 → gate B 文本回填 →
// 恢复轮 ask_user 重入注入用户文本（模型请求直证）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restart_full_chain_ask_answer_text_injection() {
    let rig = Rig::new([
        ScriptedResponse::function_call("ask_user", json!({ "question": "重启后几点发版？" })),
        ScriptedResponse::text("已确认 22:00 发版"),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown_a = CancellationToken::new();
    spawn_loop(
        make_worker_on(
            &rig,
            rig.gate.clone(),
            rig.lifecycle.clone() as Arc<dyn RunOutcomeSink>,
        ),
        shutdown_a.clone(),
    );

    // ① ask_user 停靠（工具内窄登记）
    let snap = rig.start_goal(session, "重启问答恢复目标").await;
    let run_id = rig.only_run_id().await;
    wait_goal_paused(&rig, &snap.goal_id).await;
    let _ = wait_run(&rig, |r| r.run_id == run_id && r.state == RunState::Waiting).await;
    let pending = match rig.gate.list_pending(rig.tenant, Some(session)).await {
        Ok(p) => p,
        Err(e) => panic!("list_pending 失败：{e}"),
    };
    if pending.len() != 1 || pending[0].tool != "ask_user" {
        panic!("ask_user 停靠后等待表应恰一条 ask_user 项，实际 {pending:?}");
    }
    let call_id = pending[0].function_call_id.clone();
    let request_id = pending[0].request_id;

    // ② 重启：三实例重建。重启后 ask 通道必失联（内存态）——文本回填只能走
    //    决定通道停靠路径（decide_by_call Approve{answer}）
    shutdown_a.cancel();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (gate_b, lifecycle_b) = rig.restart();
    let delivered = gate_b
        .submit_ask_answer(request_id, "失联通道文本".into())
        .await
        .ok()
        .unwrap_or(true);
    if delivered {
        panic!("重启后 ask 通道应失联（submit_ask_answer 对任意 id 均 false）");
    }
    let wrote = gate_b
        .decide_by_call(
            &call_id,
            tools::ApprovalDecision::Approve {
                answer: Some("22:00 发版，灰度先行".into()),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("重启侧文本回填失败：{e}"));
    if !wrote {
        panic!("重启侧文本回填必须命中重启前登记项");
    }
    // 唤醒停靠轮（answer_and_wake 同构：文本回填后 wake 恢复）
    let woken = lifecycle_b
        .wake_session_parked(&session.to_string())
        .await
        .unwrap_or_else(|e| panic!("wake_session_parked 不应失败: {e}"));
    if woken != 1 {
        panic!("重启侧唤醒应恰 wake 1 个停靠轮，实际 {woken}");
    }

    // ③ worker B 恢复轮：ask_user 重入注入文本 → 模型消费产出
    let shutdown_b = CancellationToken::new();
    spawn_loop(
        make_worker_on(
            &rig,
            gate_b.clone(),
            lifecycle_b.clone() as Arc<dyn RunOutcomeSink>,
        ),
        shutdown_b.clone(),
    );
    let resumed = wait_run(&rig, |r| {
        r.run_id == run_id && r.state == RunState::Completed
    })
    .await;
    if resumed.attempt != 1 {
        panic!(
            "重启恢复轮 waiting claim 不增 attempt，实际 {}",
            resumed.attempt
        );
    }
    let text = resumed
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "已确认 22:00 发版" {
        panic!("重启恢复轮应产出消费用户文本后的回答，实际 {text:?}");
    }
    // 文本注入直接证据：恢复轮模型请求 contents 含用户文本（FunctionResponse
    // 携带 answer 原文——跨实例决定通道送达）
    let requests = rig.llm.requests();
    if requests.len() < 2 {
        panic!("应有首轮 + 重启恢复轮两次模型调用，实际 {}", requests.len());
    }
    let resumed_request = serde_json::to_string(&requests[1].contents).unwrap_or_default();
    if !resumed_request.contains("22:00 发版，灰度先行") {
        panic!("重启恢复轮模型请求应携带用户文本，实际 {resumed_request}");
    }
    if !resumed_request.contains("重启后几点发版") {
        panic!("重启恢复轮请求应含 ask_user 问题参数，实际 {resumed_request}");
    }

    shutdown_b.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
}
