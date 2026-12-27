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
//! 契约对齐（Task 10 执行期核对；登记项 5 修订）：无人值守轮的审批/工具过程类
//! SSE 转发原先缺失（`RunOutcomeSink` 无事件通道），登记项 5 已补
//! `RunEventForwarder` 通道——cfg 带 forwarder 时 pump 逐事件旁路转发（装配侧
//! server-core adapter 翻译成 SSE 推 session 通道；本文件 rig 直构 None = 不转发，
//! 转发断言在 worker_test 与 server-core goal_assembly_test）。runner 自身仍按
//! 会话历史语义持久化 user/model 事件到 session_events——transcript 回放完整。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    ActionLedger, ApprovalScope, ApprovalStore, DurableRunStore, Enqueued, InMemoryActionLedger,
    Llm, MissedFirePolicy, NewRun, RunCheckpointRef, RunFilter, RunRecord, RunState, Schedule,
    ScheduleSpec, ScheduleStore, Tool, ToolContext, ToolPolicy, ToolPolicyRequest,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{SqliteRunStore, SqliteScheduleStore};
use chrono::{DateTime, Utc};
use config::GoalRunBudget;
use goal::lifecycle::GoalLifecycle;
use goal::scheduler::{SchedulerDriver, SchedulerDriverConfig};
use goal::store::{GoalEventSink, GoalStore};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tools::builtin::ask_user_tool;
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
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const PROJECT: &str = "75000000-0000-7000-8000-000000000001";
const TEAM: &str = "55555555-5555-5555-5555-555555555555";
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
            ..Default::default()
        };
        let objects = match transcript::storage::ObjectStorage::new(&storage_cfg) {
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
        // 决定面：ApprovalGateImpl（等待表内存态，规则查询走 db——migrate 已建全表）。
        // 原生审批服务同构装配（审批链原生化批，serve 流程同款）：gate init（带 run
        // store——决策 apply 自动唤醒停靠轮）→ worker cfg 接入（每轮 RunConfig 经
        // RunConfigBuilder::approval_service 一并装 store）
        let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
        gate.init_approval_service(Some(runs.clone() as Arc<dyn DurableRunStore>))
            .unwrap_or_else(|e| panic!("原生审批服务组装失败：{e}"));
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
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("goal-e2e-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("e2e 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：start_goal 经 DbSessionService create，
        // fallback_team 需要租户已有未归档 teams 行（teams.created_by FK→users，
        // 置于 users 后）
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
             VALUES (?, ?, ?, 'goal-int-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uid("goal-int-provider"))),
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

/// make_worker 家族共用的 Runner 工厂（Runner 挂真实 DbSessionService + 审批链 +
/// ScriptedLlm；决定面单实例双面：宽面 approval_store 进恢复扫描，窄面进
/// ask_user 工具）。
fn runner_factory(rig: &Rig) -> Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> {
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
}

/// 经工厂构造 GoalWorker（装配注释见 runner_factory）。
fn make_worker(rig: &Rig) -> GoalWorker {
    make_worker_with_sink(rig, rig.lifecycle.clone() as Arc<dyn RunOutcomeSink>)
}

/// make_worker 的 sink 参数化变体（consume run 容忍断言以 CtxRecorder 替换
/// lifecycle 分派面——RunContext 判别字段可观测）。
fn make_worker_with_sink(rig: &Rig, sink: Arc<dyn RunOutcomeSink>) -> GoalWorker {
    make_worker_with_sink_on(rig, &rig.cfg.queue, sink)
}

/// make_worker_with_sink 的队列参数化变体（scheduler 消费侧：触发 run 落中性
/// "tasks" 队列——装配同构仅 claim 队列名对齐 SchedulerDriverConfig.queue）。
fn make_worker_with_sink_on(rig: &Rig, queue: &str, sink: Arc<dyn RunOutcomeSink>) -> GoalWorker {
    let mut cfg = rig.cfg.clone();
    cfg.queue = queue.into();
    match GoalWorker::new(
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone() as Arc<dyn adk_session::SessionService>,
        Arc::new(goal::FactoryRunnerProvider({
            let factory = runner_factory(rig);
            move || factory()
        })),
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
    // 停靠态断言走 wait_run 轮询（822/1041 同款手法——goal paused 与 run
    // Waiting 写入窗口拉开 + 毫秒级库往返的瞬态 Running 快照；直取单点读在
    // 并行跑批时 flaky）
    let record = wait_run(&rig, |r| r.run_id == run_id && r.state == RunState::Waiting).await;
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
    // 判定放宽为幂等键存在（任意状态）：worker run_loop 与 50ms 轮询竞速，
    // 续跑轮可能已 claim 越过 Queued 直达 Running/Completed——Queued 窗口不可
    // 观测（flaky 根因）；入队证据 = 行存在即幂等键在簿
    let queued = wait_run(&rig, |r| {
        r.idempotency_key.as_deref() == Some(format!("goal:{}:2", snap.goal_id).as_str())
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
    // run Waiting 轮询到位（等待表落库批注：工具挂起路径经库登记后 goal paused 与
    // run Waiting 的写入窗口拉开——直取记录的既有形态在机器负载下偶见非 Waiting
    // 快照，改 wait_run 轮询等 Waiting 再断言 checkpoint，语义等价消时序脆弱）
    let record = wait_run(&rig, |r| r.run_id == run_id && r.state == RunState::Waiting).await;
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

    // ③ wake 后立即成为 claim 候选：not_before 拉到 now（远早于自然到期
    // expires_at）。状态断言竞速放宽（flaky 根因）：worker 与本读竞速，已被
    // claim（非 Waiting）即 wake 生效的直接证据——提前唤醒已进入恢复轮；仍
    // Waiting 时才断言 not_before 拉前
    let woken_record = rig.run(&run_id).await;
    if woken_record.state == RunState::Waiting {
        match woken_record.not_before {
            Some(nb) if nb < at => {}
            other => {
                panic!("wake 应把 not_before 拉到 now（提前于自然到期 {at}），实际 {other:?}")
            }
        }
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

// ---------------------------------------------------------------------------
// 端到端 4b（审批链原生化对齐）：原生收件箱决策自动唤醒——decide_native(Respond)
// 主路径（REST ask-answer 生产同构），**零显式 wake 调用**：停靠轮的唤醒由原生
// apply（决策落 store + run_store.wake）承担——wake_session_parked 钩子在原生
// 主路径退役的等价性证据（goal durable 路径端到端）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn native_decide_wakes_parked_run_without_wake_hook() {
    let rig = Rig::new([
        ScriptedResponse::function_call("ask_user", json!({ "question": "原生路径确认一下？" })),
        ScriptedResponse::text("原生路径已完成"),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());

    // ① start_goal → ask_user hold 停靠（pause 档：goal paused + run Waiting）
    let snap = rig.start_goal(session, "原生唤醒目标", None).await;
    let run_id = rig.only_run_id().await;
    wait_goal_status(&rig, &snap.goal_id, "paused").await;
    // 停靠态断言走 wait_run 轮询（并行负载下毫秒级库往返的瞬态抖动容错——
    // 等待表批评审 R7/R8 同款手法；直取单点读在合成跑批时观测到瞬态 Running）
    let record = wait_run(&rig, |r| r.state == RunState::Waiting).await;
    let (_fingerprints, expires_at) = assert_parked(&record, &run_id);
    if expires_at.is_some() {
        panic!("pause 档 checkpoint expires_at 应为 None，实际 {expires_at:?}");
    }

    // ② 原生决策（decide_native Respond——REST ask-answer 生产同构路径），零 wake
    let pending = match rig.gate.list_pending(rig.tenant, Some(session)).await {
        Ok(p) => p,
        Err(e) => panic!("list_pending 失败：{e}"),
    };
    if pending.len() != 1 {
        panic!("停靠后窄等待表应恰一条（hold ②登记），实际 {pending:?}");
    }
    let call_id = pending[0].function_call_id.clone();
    let resolved = rig
        .gate
        .decide_native(
            &call_id,
            approval::NativeAction::Respond {
                text: "原生回复文本".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("decide_native 失败：{e}"))
        .unwrap_or_else(|| panic!("原生收件箱应有 open 请求（hold ②b 已入箱）"));
    if resolved.state != adk_core::ApprovalState::Responded {
        panic!("Respond 决策应转 Responded，实际 {:?}", resolved.state);
    }
    // REST ask-answer 同构窄联动（恢复轮工具 take_decision 消费的文本通道——
    // decide_native 自身只落宽视图，联动是 REST 端点的职责）
    let linked = rig
        .gate
        .decide_by_call(
            &call_id,
            tools::ApprovalDecision::Approve {
                answer: Some("原生回复文本".into()),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("窄联动失败：{e}"));
    if !linked {
        panic!("窄联动必须命中等待表（恢复轮文本注入的事实源）");
    }

    // ③ 零显式 wake：原生 apply 已把停靠轮 not_before 拉到 now（可认领）。
    // 竞速放宽（flaky 根因）：worker 认领后 not_before 被消费置空——若行已
    // 离开 Waiting（恢复轮 claim/完成中）即 wake 生效的直接证据，not_before
    // 断言仅在仍 Waiting 时有意义
    let woken_record = rig.run(&run_id).await;
    if woken_record.state == RunState::Waiting {
        match woken_record.not_before {
            Some(_) => {}
            other => panic!("原生 apply 必须唤醒停靠轮（not_before NULL→now），实际 {other:?}"),
        }
    }

    // ④ 恢复轮自驱完成：attempt 不增 + 注入文本产出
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
    if text != "原生路径已完成" {
        panic!("恢复轮应产出注入文本后的回答，实际 {text:?}");
    }

    shutdown.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

// ---------------------------------------------------------------------------
// 端到端 5（P2 Task 5）：runLimits 全链断言（L3-4 收口）——enqueue 侧写入
// （`round_budget` 产物）→ worker `of_input` 读取 → runner `narrowed` 预算
// tracker 断流（超量轮 `Failed{retryable}` requeue → attempt 消耗）→ attempt
// 耗尽判死 Failed。P1 Task 9 实测发现（progress.md：超剩余预算 →
// resource_exhausted requeue——双端取窄设计一环非缺陷）产品化为套件断言。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_limits_full_chain_runner_enforces() {
    // 三轮超限脚本：token_budget=5（enqueue 侧 round_budget 折算
    // maxTotalTokens=5），每轮 usage=10 > 5 → budget tracker 断流
    //（budget.total_tokens 流错误）。重试轮 budget tracker 每轮新建，逐轮超限。
    let over_usage = adk_core::UsageMetadata {
        total_token_count: 10,
        ..adk_core::UsageMetadata::default()
    };
    let rig = Rig::new([
        ScriptedResponse::text("超限一").with_usage(over_usage.clone()),
        ScriptedResponse::text("超限二").with_usage(over_usage.clone()),
        ScriptedResponse::text("超限三").with_usage(over_usage),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    spawn_loop(make_worker(&rig), shutdown.clone());

    let snap = rig.start_goal(session, "runLimits 全链目标", Some(5)).await;
    let run_id = rig.only_run_id().await;

    // 链头断言：enqueue 侧写入 runLimits（round_budget 产物，camelCase 序列化）
    let queued = rig.run(&run_id).await;
    let max_tokens = queued
        .input
        .get("runLimits")
        .and_then(|limits| limits.get("budget"))
        .and_then(|budget| budget.get("maxTotalTokens"))
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if max_tokens != 5 {
        panic!("enqueue 侧 runLimits.budget.maxTotalTokens 应为剩余预算 5，实际 {max_tokens}");
    }

    // 全链中段：断流 → finish(Failed{retryable}) → requeue → attempt 2/3 恢复轮
    // 再断流 → attempt 耗尽（3 不小于 max_attempts 3）判死 Failed 终态
    let dead = wait_run(&rig, |r| r.run_id == run_id && r.state == RunState::Failed).await;
    if dead.attempt != 3 {
        panic!("attempt 应耗尽 3 次后判死，实际 {}", dead.attempt);
    }
    if dead.lease_epoch != 3 {
        panic!(
            "每次尝试恰一次 claim（fencing epoch 应随 attempt 同为 3），实际 {}",
            dead.lease_epoch
        );
    }
    let error = dead.error.as_deref().unwrap_or_default();
    if !error.contains("budget exhausted") {
        panic!("判死错误应携带预算断流原因（budget exhausted），实际 {error:?}");
    }
    if dead.result.is_some() {
        panic!("超限断流轮不应产出 Completed 结果，实际 {:?}", dead.result);
    }

    // 记账累计：3 次尝试各消费 usage 10（恢复轮簿重置后从本轮实际用量重新
    // 出发——每次尝试的模型调用都是真实消耗，跨轮累计 tokens_used=30 不重不漏）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.tokens_used != 30 {
        panic!(
            "tokens_used 应为三次尝试的真实消耗累计 30，实际 {}",
            goal.tokens_used
        );
    }
    // 记账触顶终态与判死收敛一致：首轮记账 tokens_used=10 ≥ token_budget=5
    // 即迁移 budget_limited（P1 既有语义——轮内超顶 Failed{retryable} requeue
    // 与记账触顶 budget_limited 双路径同终点）；budget_limited 属 Stopped 段
    // 仍记账，后续恢复轮消耗继续累计
    if goal.status != "budget_limited" {
        panic!("记账触顶应迁移 budget_limited 停链，实际 {}", goal.status);
    }
    // 每 attempt 恰一次模型调用（3 条脚本消费尽，无额外重入）
    let calls = rig.llm.requests().len();
    if calls != 3 {
        panic!("三次尝试应恰三次模型调用，实际 {calls}");
    }

    shutdown.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

// ---------------------------------------------------------------------------
// 端到端 6（P2 Task 5）：board consume run 容忍（互审对齐节的 goal worker 侧
// 落地）——board 形态 input（source=board 判别键 + 消费指令 text + chain_depth
// 内嵌，无 goal_id/tenant_id/runLimits）经同一 claim 队列正常执行
// finish(Completed)，sink 五回调 goal_id=None 全跳过业务分派（无记账无续跑
// 无推送）——两域同一消费语义的回归锁。
// ---------------------------------------------------------------------------

/// 记录五回调的 RunContext 快照（consume run 判别断言：goal_id=None /
/// source=Some("board")；毒锁取回守卫，禁 unwrap）。
#[derive(Default)]
struct CtxRecorder {
    started: std::sync::Mutex<Vec<RunContext>>,
    usage: std::sync::Mutex<Vec<(RunContext, i64)>>,
    progress: std::sync::Mutex<Vec<(RunContext, bool)>>,
    approvals: std::sync::Mutex<Vec<(RunContext, Vec<String>)>>,
    finished: std::sync::Mutex<Vec<(RunContext, RunEnd)>>,
}

impl CtxRecorder {
    fn snapshot_started(&self) -> Vec<RunContext> {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn snapshot_usage(&self) -> Vec<(RunContext, i64)> {
        self.usage.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn snapshot_progress(&self) -> Vec<(RunContext, bool)> {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn snapshot_approvals(&self) -> Vec<(RunContext, Vec<String>)> {
        self.approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn snapshot_finished(&self) -> Vec<(RunContext, RunEnd)> {
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl RunOutcomeSink for CtxRecorder {
    async fn on_started(&self, goal_ctx: &RunContext) -> util::AppResult<()> {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(goal_ctx.clone());
        Ok(())
    }
    async fn on_usage(&self, goal_ctx: &RunContext, total_tokens: i64) -> util::AppResult<()> {
        self.usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.clone(), total_tokens));
        Ok(())
    }
    async fn on_progress(&self, goal_ctx: &RunContext, made_progress: bool) -> util::AppResult<()> {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.clone(), made_progress));
        Ok(())
    }
    async fn on_approval_held(
        &self,
        goal_ctx: &RunContext,
        fingerprints: Vec<String>,
    ) -> util::AppResult<()> {
        self.approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.clone(), fingerprints));
        Ok(())
    }
    async fn on_finished(
        &self,
        goal_ctx: &RunContext,
        end: &RunEnd,
        _usage: i64,
    ) -> util::AppResult<()> {
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((goal_ctx.clone(), end.clone()));
        Ok(())
    }
}

/// 裸 enqueue board 形态 consume run（互审对齐节 envelope 契约：顶层 snake_case
/// `source`/`text`/`chain_depth`；无 goal_id/tenant_id/runLimits——runner 级
/// 预算兜底）。返回 run_id。
async fn enqueue_consume_run(rig: &Rig, session: Uuid, text: &str) -> String {
    let run = NewRun::new(
        QUEUE,
        TENANT,
        USER,
        AGENT,
        json!({ "source": "board", "text": text, "chain_depth": 1 }),
    )
    .with_session_id(session.to_string());
    match rig.runs.enqueue(run).await {
        Ok(Enqueued::Created(record)) | Ok(Enqueued::Existing(record)) => record.run_id,
        Ok(Enqueued::Rejected { blocking_run_id }) => {
            panic!("裸 enqueue 不应被并发拒绝，实际 blocked by {blocking_run_id}")
        }
        Err(e) => panic!("裸 enqueue 失败：{} {}", e.code, e.message),
    }
}

#[tokio::test]
async fn board_consume_run_tolerated_without_goal_dispatch() {
    // 两条脚本：consume run 两段各消费一条（段 1 CtxRecorder 判别面 /
    // 段 2 lifecycle 生产同构面）
    let rig = Rig::new([
        ScriptedResponse::text("board 消费完成"),
        ScriptedResponse::text("board 消费完成二"),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();

    // 段 1：CtxRecorder sink（RunContext 判别可观测）——claim_once 执行到终态
    let recorder = Arc::new(CtxRecorder::default());
    let worker = make_worker_with_sink(&rig, recorder.clone() as Arc<dyn RunOutcomeSink>);
    let run_id = enqueue_consume_run(&rig, session, "drain").await;
    let claimed = match worker.claim_once(&shutdown).await {
        Ok(v) => v,
        Err(e) => panic!("claim_once 失败：{e}"),
    };
    if !claimed {
        panic!("队列应有 consume run 可认领");
    }

    // run 正常执行 finish(Completed)——与 goal 轮同一停靠/finish 原语，无 goal 特判
    let record = rig.run(&run_id).await;
    if record.state != RunState::Completed {
        panic!("consume run 应正常完成，实际 {:?}", record.state);
    }
    let text = record
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "board 消费完成" {
        panic!("consume run 应产出脚本响应文本，实际 {text:?}");
    }

    // sink 五回调断言：on_started/on_finished 恰一次且 goal_id=None + source=board
    let started = recorder.snapshot_started();
    if started.len() != 1 {
        panic!("on_started 应恰一次，实际 {}", started.len());
    }
    if started[0].goal_id.is_some() || started[0].source.as_deref() != Some("board") {
        panic!(
            "consume run ctx 应 goal_id=None + source=board，实际 goal_id={:?} source={:?}",
            started[0].goal_id, started[0].source
        );
    }
    let finished = recorder.snapshot_finished();
    if finished.len() != 1 {
        panic!("on_finished 应恰一次，实际 {}", finished.len());
    }
    if finished[0].0.goal_id.is_some() || finished[0].0.source.as_deref() != Some("board") {
        panic!(
            "on_finished ctx 应同构 goal_id=None + source=board，实际 goal_id={:?} source={:?}",
            finished[0].0.goal_id, finished[0].0.source
        );
    }
    match &finished[0].1 {
        RunEnd::Completed(v) if v.get("text").and_then(Value::as_str) == Some("board 消费完成") =>
            {}
        other => panic!("on_finished 应为 Completed 且携带脚本文本，实际 {other:?}"),
    }
    // on_usage 零回调（text 响应无 usage）；on_progress 恰一次（text 计进展）；
    // on_approval_held 零回调（无审批停靠）
    if !recorder.snapshot_usage().is_empty() {
        panic!(
            "无 usage 响应不应回调 on_usage，实际 {:?}",
            recorder.snapshot_usage()
        );
    }
    let progress = recorder.snapshot_progress();
    if progress.len() != 1 || !progress[0].1 {
        panic!("on_progress 应恰一次且计进展，实际 {progress:?}");
    }
    if !recorder.snapshot_approvals().is_empty() {
        panic!(
            "consume run 不应触发审批停靠回调，实际 {:?}",
            recorder.snapshot_approvals()
        );
    }

    // 段 2：lifecycle sink（生产同构）——on_finished 的 goal_id=None 分支回归
    //（无记账无推送无续跑）
    let worker = make_worker(&rig);
    let run_id2 = enqueue_consume_run(&rig, session, "drain-2").await;
    let claimed = match worker.claim_once(&shutdown).await {
        Ok(v) => v,
        Err(e) => panic!("claim_once 失败：{e}"),
    };
    if !claimed {
        panic!("队列应有第二条 consume run 可认领");
    }
    let record2 = rig.run(&run_id2).await;
    if record2.state != RunState::Completed {
        panic!(
            "lifecycle 面 consume run 应正常完成，实际 {:?}",
            record2.state
        );
    }
    // 无推送：goal_id=None 分支跳过全部业务分派（updates 记录面恒空）
    if !rig.updates.snapshot().is_empty() {
        panic!(
            "consume run 不得触发 GoalUpdated 推送，实际 {:?}",
            rig.updates.snapshot()
        );
    }
    // 无续跑无重排：队列恰两条 run 且全部 Completed
    let all = rig.runs_in_queue().await;
    if all.len() != 2 || all.iter().any(|r| r.state != RunState::Completed) {
        panic!(
            "consume run 后队列应恰两条 Completed（无续跑），实际 {:?}",
            all.iter()
                .map(|r| (r.run_id.clone(), r.state))
                .collect::<Vec<_>>()
        );
    }

    shutdown.cancel();
}

// ---------------------------------------------------------------------------
// 端到端 7（登记项 7）：scheduler 消费侧规范化——SqliteScheduleStore due →
// SchedulerDriver 单轮 tick（plan_fires → enqueue 中性 "tasks" 队列 → advance
// CAS）→ goal worker claim 同一队列 → source=Some("scheduler") 容忍
//（goal_id=None 全跳过业务分派）→ finish(Completed) 全链闭环。board consume
// run 之外的第二个触发源经同一消费原语的回归锁。
// ---------------------------------------------------------------------------

/// scheduler 触发 run 落的队列（SchedulerDriverConfig.queue 生产对齐值；中性
/// "tasks"——goal worker 与 scheduler driver 的队列契约交汇点）。
const SCHEDULER_QUEUE: &str = "tasks";

/// 测试 schedule id（advance 断言寻址）。
const SCHED_ID: &str = "s-goal-e2e";

/// scheduler 侧 SqliteScheduleStore 夹具（独立 SQLite 文件——生产
/// cfg.scheduler.dsn 挂数据目录同构；与 run store 双池独立文件）。
async fn scheduler_store() -> Arc<SqliteScheduleStore> {
    let file = std::env::temp_dir().join(format!("goal-e2e-sched-{}.db", Uuid::now_v7().simple()));
    let dsn = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let store = match SqliteScheduleStore::new(&dsn).await {
        Ok(s) => s,
        Err(e) => panic!("SqliteScheduleStore 连接失败：{e}"),
    };
    if let Err(e) = store.migrate().await {
        panic!("adk_schedules 迁移失败：{e}");
    }
    Arc::new(store)
}

/// 一条 due 的 interval schedule（run 模板与生产 http parse_body 同构：顶层
/// `source=scheduler` 判别键 + 注入 text；session 绑定为无人值守消费前提——
/// worker execute_run ① 无 session 即 reject，target 位形态亦对齐生产）。
fn scheduler_schedule(session: &Uuid, next_fire_at: DateTime<Utc>) -> Schedule {
    Schedule::new(
        SCHED_ID,
        ScheduleSpec::Every(Duration::from_secs(5)),
        NewRun::new(
            SCHEDULER_QUEUE,
            TENANT,
            USER,
            session.to_string(),
            json!({ "text": "定时巡检", "source": "scheduler" }),
        )
        .with_session_id(session.to_string()),
        MissedFirePolicy::FireOnce,
    )
    .with_next_fire_at(next_fire_at)
}

#[tokio::test]
async fn scheduler_consume_run_tolerated_without_goal_dispatch() {
    // 两条脚本：scheduler run 两段各消费一条（段 1 CtxRecorder 判别面 /
    // 段 2 lifecycle 生产同构面）；FireOnce 每 tick 追补最新一条（5s 周期
    // 短于两轮 tick 间隔 11s，第二轮必再 due）
    let rig = Rig::new([
        ScriptedResponse::text("scheduler 消费完成"),
        ScriptedResponse::text("scheduler 消费完成二"),
    ])
    .await;
    let session = Uuid::now_v7();
    let shutdown = CancellationToken::new();
    let schedules = scheduler_store().await;

    // schedule 造数：next_fire_at = 过去 → 首轮 tick 必 due
    let now = Utc::now();
    let stored = match schedules
        .upsert(scheduler_schedule(
            &session,
            now - chrono::Duration::seconds(1),
        ))
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("schedule upsert 失败：{e}"),
    };
    if stored.revision != 1 {
        panic!("首插 schedule 应 revision=1，实际 {}", stored.revision);
    }

    // driver 单轮驱动：due → plan_fires → enqueue("tasks") → advance CAS
    let drv = SchedulerDriver::new(
        schedules.clone() as Arc<dyn ScheduleStore>,
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        SchedulerDriverConfig::new(SCHEDULER_QUEUE, Duration::from_millis(50), 3),
    );
    let report = match drv.tick(now).await {
        Ok(r) => r,
        Err(e) => panic!("driver tick 失败：{e}"),
    };
    if report.due_count != 1 || report.enqueued < 1 {
        panic!("单 schedule 首轮应 due=1 且 enqueue≥1，实际 {report:?}");
    }
    if report.advance_lost != 0 {
        panic!("单副本 advance CAS 不应失守，实际 {report:?}");
    }

    // advance 生效：revision+1（1→2）+ next_fire_at 推进（离开过去时点）
    let advanced = match schedules.get(SCHED_ID).await {
        Ok(Some(s)) => s,
        Ok(None) => panic!("schedule {SCHED_ID} 行应存在"),
        Err(e) => panic!("schedules.get 失败：{e}"),
    };
    if advanced.revision != stored.revision + 1 {
        panic!(
            "advance 应 revision+1（{}→{}），实际 {}",
            stored.revision,
            stored.revision + 1,
            advanced.revision
        );
    }
    let moved = advanced
        .next_fire_at
        .map(|t| t > now - chrono::Duration::seconds(1))
        .unwrap_or(false);
    if !moved {
        panic!(
            "advance 应推进 next_fire_at 离开 due 点，实际 {:?}",
            advanced.next_fire_at
        );
    }

    // tasks 队列恰一条 scheduler run：source 透传 + 会话绑定 + 幂等键契约
    let queued = match rig
        .runs
        .list(RunFilter::default().queue(SCHEDULER_QUEUE))
        .await
    {
        Ok(l) => l,
        Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
    };
    if queued.len() != 1 {
        panic!("tasks 队列应恰一条 scheduler run，实际 {}", queued.len());
    }
    let run_id = queued[0].run_id.clone();
    if queued[0].input.get("source").and_then(Value::as_str) != Some("scheduler") {
        panic!(
            "scheduler run input 顶层应透传 source=scheduler，实际 {:?}",
            queued[0].input.get("source")
        );
    }
    if queued[0].session_id.as_deref() != Some(session.to_string().as_str()) {
        panic!(
            "scheduler run 应绑定目标会话，实际 {:?}",
            queued[0].session_id
        );
    }
    let idem_ok = queued[0]
        .idempotency_key
        .as_deref()
        .map(|k| k.starts_with(&format!("schedule:{SCHED_ID}:")))
        .unwrap_or(false);
    if !idem_ok {
        panic!(
            "scheduler run 应携带 firing 幂等键（schedule:{SCHED_ID}:<RFC3339>），实际 {:?}",
            queued[0].idempotency_key
        );
    }

    // 段 1：CtxRecorder sink（RunContext 判别可观测）——claim_once 执行到终态
    let recorder = Arc::new(CtxRecorder::default());
    let worker = make_worker_with_sink_on(
        &rig,
        SCHEDULER_QUEUE,
        recorder.clone() as Arc<dyn RunOutcomeSink>,
    );
    let claimed = match worker.claim_once(&shutdown).await {
        Ok(v) => v,
        Err(e) => panic!("claim_once 失败：{e}"),
    };
    if !claimed {
        panic!("tasks 队列应有 scheduler 触发 run 可认领");
    }

    // run 正常 finish(Completed)——scheduler 触发 run 与 goal 轮同一停靠/finish
    // 原语，无 scheduler 特判
    let record = rig.run(&run_id).await;
    if record.state != RunState::Completed {
        panic!("scheduler 触发 run 应正常完成，实际 {:?}", record.state);
    }
    let text = record
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "scheduler 消费完成" {
        panic!("scheduler run 应产出脚本响应文本，实际 {text:?}");
    }

    // sink 五回调断言：on_started/on_finished 恰一次且 goal_id=None +
    // source=scheduler（source 容忍机制透传）
    let started = recorder.snapshot_started();
    if started.len() != 1 {
        panic!("on_started 应恰一次，实际 {}", started.len());
    }
    if started[0].goal_id.is_some() || started[0].source.as_deref() != Some("scheduler") {
        panic!(
            "scheduler run ctx 应 goal_id=None + source=scheduler，实际 goal_id={:?} source={:?}",
            started[0].goal_id, started[0].source
        );
    }
    if started[0].session_id.as_deref() != Some(session.to_string().as_str()) {
        panic!(
            "scheduler run ctx 应携带目标会话，实际 {:?}",
            started[0].session_id
        );
    }
    let finished = recorder.snapshot_finished();
    if finished.len() != 1 {
        panic!("on_finished 应恰一次，实际 {}", finished.len());
    }
    if finished[0].0.goal_id.is_some() || finished[0].0.source.as_deref() != Some("scheduler") {
        panic!(
            "on_finished ctx 应同构 goal_id=None + source=scheduler，实际 goal_id={:?} source={:?}",
            finished[0].0.goal_id, finished[0].0.source
        );
    }
    match &finished[0].1 {
        RunEnd::Completed(v)
            if v.get("text").and_then(Value::as_str) == Some("scheduler 消费完成") => {}
        other => panic!("on_finished 应为 Completed 且携带脚本文本，实际 {other:?}"),
    }
    // on_usage 零回调（text 响应无 usage）；on_progress 恰一次（text 计进展）；
    // on_approval_held 零回调（无审批停靠）——五回调面即全跳过 goal 业务分派
    if !recorder.snapshot_usage().is_empty() {
        panic!(
            "无 usage 响应不应回调 on_usage，实际 {:?}",
            recorder.snapshot_usage()
        );
    }
    let progress = recorder.snapshot_progress();
    if progress.len() != 1 || !progress[0].1 {
        panic!("on_progress 应恰一次且计进展，实际 {progress:?}");
    }
    if !recorder.snapshot_approvals().is_empty() {
        panic!(
            "scheduler run 不应触发审批停靠回调，实际 {:?}",
            recorder.snapshot_approvals()
        );
    }

    // 段 2：lifecycle 生产同构面——第二轮 tick（FireOnce 追补节奏）产出第二条
    // scheduler run 经 lifecycle sink 消费：on_finished goal_id=None 分支
    //（无记账无推送无续跑）回归
    let now2 = now + chrono::Duration::seconds(10);
    let report2 = match drv.tick(now2).await {
        Ok(r) => r,
        Err(e) => panic!("第二轮 driver tick 失败：{e}"),
    };
    if report2.enqueued < 1 {
        panic!("第二轮 FireOnce 应追补一条（5s 周期短于 11s 轮距），实际 {report2:?}");
    }
    // advance 连续推进：revision 2→3（CAS 在多轮驱动下单调）
    let advanced2 = match schedules.get(SCHED_ID).await {
        Ok(Some(s)) => s,
        Ok(None) => panic!("schedule {SCHED_ID} 行应存在（第二轮）"),
        Err(e) => panic!("schedules.get 失败：{e}"),
    };
    if advanced2.revision != advanced.revision + 1 {
        panic!(
            "第二轮 advance 应 revision+1（{}→{}），实际 {}",
            advanced.revision,
            advanced.revision + 1,
            advanced2.revision
        );
    }
    let worker = make_worker_with_sink_on(
        &rig,
        SCHEDULER_QUEUE,
        rig.lifecycle.clone() as Arc<dyn RunOutcomeSink>,
    );
    let claimed = match worker.claim_once(&shutdown).await {
        Ok(v) => v,
        Err(e) => panic!("claim_once 失败：{e}"),
    };
    if !claimed {
        panic!("tasks 队列应有第二条 scheduler run 可认领");
    }
    // 第二条 run id：队列中 state=Completed 之外唯一在飞的条目
    let all = match rig
        .runs
        .list(RunFilter::default().queue(SCHEDULER_QUEUE))
        .await
    {
        Ok(l) => l,
        Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
    };
    let run_id2 = match all.iter().find(|r| r.run_id != run_id) {
        Some(r) => r.run_id.clone(),
        None => panic!("tasks 队列应能定位第二条 scheduler run"),
    };
    let record2 = rig.run(&run_id2).await;
    if record2.state != RunState::Completed {
        panic!(
            "lifecycle 面 scheduler run 应正常完成，实际 {:?}",
            record2.state
        );
    }
    // 无推送：goal_id=None 分支跳过全部业务分派（updates 记录面恒空）
    if !rig.updates.snapshot().is_empty() {
        panic!(
            "scheduler run 不得触发 GoalUpdated 推送，实际 {:?}",
            rig.updates.snapshot()
        );
    }
    // 无续跑无重排：队列恰两条 run 且全部 Completed
    let all = match rig
        .runs
        .list(RunFilter::default().queue(SCHEDULER_QUEUE))
        .await
    {
        Ok(l) => l,
        Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
    };
    if all.len() != 2 || all.iter().any(|r| r.state != RunState::Completed) {
        panic!(
            "scheduler run 后队列应恰两条 Completed（无续跑），实际 {:?}",
            all.iter()
                .map(|r| (r.run_id.clone(), r.state))
                .collect::<Vec<_>>()
        );
    }

    shutdown.cancel();
}
