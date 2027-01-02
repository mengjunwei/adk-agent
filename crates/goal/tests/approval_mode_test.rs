//! goal 审批无人值守档测试（Task 8）：pause 默认档联动既有审批卡语义、
//! wait 可配档控时停靠自然恢复、decide+wake 等价路径恢复闭环、档位→wait 参数
//! 映射。
//!
//! 前置任务节点声明（计划头部执行口径）：http-api 路由层 decide 成功后补
//! `DurableRunStore::wake` 的钩子尚未合入——本文件以「decide + wake 两步显式
//! 串联」的测试内等价路径先行（spike `approve_and_wake` 模式）；钩子合入后
//! Task 10 端到端走真路由，本文件断言语义不变。
//!
//! 契约要点（adk-session SqliteRunStore 锁源码核对）：`wait` 是非阻塞单条
//! UPDATE（置 waiting + not_before=until，None→NULL 无限期）；claim 的 waiting
//! 候选要求 not_before 非空且到期——pause 档只能被 wake 唤醒，wait 档超时后
//! 自然恢复；waiting 的 claim attempt 不增（approval_resume 语义）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
//! 会话走 session-store 真实持久路径（DbSessionService + test_sqlite，
//! app_name/user_id = tenant/owner UUID 字符串）。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    ActionLedger, ApprovalScope, ApprovalStore, DurableRunStore, InMemoryActionLedger,
    InMemoryApprovalStore, Llm, RunCheckpointRef, RunState, Tool, ToolContext, ToolPolicy,
    ToolPolicyRequest,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use chrono::{DateTime, Utc};
use config::{GoalApprovalMode, GoalRunBudget, GoalSection};
use goal::lifecycle::GoalLifecycle;
use goal::store::{GoalEventSink, GoalStore};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunOutcomeSink};
use sea_orm::ConnectionTrait as _;
// 窄面 decide_by_call（匿名导入——与 adk_core::ApprovalStore 宽具名共存，integration_test 同款）
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tools::ApprovalStore as _;
use uuid::Uuid;
use wire::dto::GoalSnapshot;

// ---------------------------------------------------------------------------
// 常量与测试替身（审批链形态平移自 worker_test）
// ---------------------------------------------------------------------------

/// 测试租户（DbSessionService 语义：app_name = tenant UUID 字符串）。
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
/// 测试属主（user_id = owner_user_id UUID 字符串）。
const USER: &str = "22222222-2222-2222-2222-222222222222";
/// 默认团队（会话归属域；session-store fallback_team 的命中行）。
const PROJECT: &str = "70000000-0000-7111-8000-000000000001";
const TEAM: &str = "33333333-3333-3333-3333-333333333333";
const QUEUE: &str = "goal-am-q";
const AGENT: &str = "goal_am_agent";

/// 字符串转 Uuid（测试常量恒合法）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// 慢工具：审批 hold 的执行对象（延迟小——停靠轮不执行工具，无需真实慢速）。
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

/// 全放行策略（delta 回归锁 GatedTool 形态：策略层放行让调用抵达 GatedTool
/// 裁决层，由会话档位 always_confirm 触发 Ask 挂卡——生产内联包装写点真形态）。
#[derive(Debug)]
struct AllowAllPolicy;

#[async_trait::async_trait]
impl ToolPolicy for AllowAllPolicy {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> adk_core::PolicyDecision {
        adk_core::PolicyDecision::Allow
    }
}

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

/// 可拨动测试时钟（带账①消解：真实睡眠换 clock 注入——`SqliteRunStore::
/// with_clock` 官方注入点）。claim 的 waiting 候选判定
/// `not_before_us <= now_us` 全走此 clock，拨针即等价时间推进，零真实等待。
#[derive(Debug)]
struct OffsetClock {
    /// 相对墙钟的毫秒偏移（Atomic 支持测试中段拨针；只前进——与真实时间单调性一致）。
    offset_ms: std::sync::atomic::AtomicI64,
}

impl OffsetClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            offset_ms: std::sync::atomic::AtomicI64::new(0),
        })
    }
    /// 拨针前进 secs 秒。
    fn advance_secs(&self, secs: i64) {
        self.offset_ms.fetch_add(
            secs.saturating_mul(1000),
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

impl adk_core::Clock for OffsetClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
            + chrono::Duration::milliseconds(
                self.offset_ms.load(std::sync::atomic::Ordering::SeqCst),
            )
    }
}

/// 记录 GoalUpdated 推送序列（断言状态链）。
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
// GoalLifecycle 既做编排门面又做 RunOutcomeSink；档位经 wait_until_secs 参数化
// ---------------------------------------------------------------------------

struct Rig {
    /// 业务库句柄（delta 二轮：平台 ApprovalGateImpl 同库构造——session_policy
    /// 查同会话行；GoalStore 持有同一句柄的另一 clone）
    db: db_core::Database,
    runs: Arc<SqliteRunStore>,
    sessions: Arc<session::DbSessionService>,
    llm: Arc<ScriptedLlm>,
    goals: Arc<GoalStore>,
    lifecycle: Arc<GoalLifecycle>,
    updates: Arc<GoalRecorder>,
    approvals: Arc<InMemoryApprovalStore>,
    cfg: GoalWorkerConfig,
    tenant: Uuid,
    /// run store 注入的可拨动时钟（测试 4 拨针替代 not_before 到期真实睡眠）。
    clock: Arc<OffsetClock>,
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
        // 真实持久会话路径：local 对象存储 + transcript
        let root = std::env::temp_dir().join(format!("goal-am-{}", Uuid::now_v7().simple()));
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
        let sessions = Arc::new(session::DbSessionService::new(db.clone(), transcript));
        // run store：独立 SQLite 文件（双池裁决，Task 5）；clock 注入（带账①）
        let file =
            std::env::temp_dir().join(format!("goal-am-runs-{}.db", Uuid::now_v7().simple()));
        let url = format!(
            "sqlite://{}?mode=rwc",
            file.to_string_lossy().replace('\\', "/")
        );
        let clock = OffsetClock::new();
        let runs = match SqliteRunStore::new(&url).await {
            Ok(s) => s.with_clock(clock.clone()),
            Err(e) => panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message),
        };
        if let Err(e) = runs.migrate().await {
            panic!("adk_runs 迁移失败：{} {}", e.code, e.message);
        }
        let runs = Arc::new(runs);
        let goals = Arc::new(GoalStore::new(db.clone()));
        let updates = Arc::new(GoalRecorder(std::sync::Mutex::new(Vec::new())));
        let cfg = rig_cfg(wait_until_secs);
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
            llm: Arc::new(ScriptedLlm::new("goal-am-llm", responses)),
            goals,
            lifecycle,
            updates,
            approvals: Arc::new(InMemoryApprovalStore::new()),
            cfg,
            tenant: uid(TENANT),
            clock,
        }
    }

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
            Err(e) => panic!("start_goal 失败：{e} / debug={e:?}"),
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
    async fn run(&self, run_id: &str) -> adk_core::RunRecord {
        match self.runs.get(run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => panic!("run {run_id} 应存在"),
            Err(e) => panic!("runs.get 失败：{} {}", e.code, e.message),
        }
    }

    /// 队列中唯一 run 的 id（start_goal 首轮恰一条）。
    async fn only_run_id(&self) -> String {
        match self
            .runs
            .list(adk_core::RunFilter::default().queue(QUEUE))
            .await
        {
            Ok(list) => {
                let ids: Vec<_> = list.iter().map(|r| r.run_id.clone()).collect();
                if ids.len() != 1 {
                    panic!("队列应恰一条 run，实际 {ids:?}");
                }
                ids[0].clone()
            }
            Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
        }
    }

    /// scope 构造（审批归属口径与 runner 会话上下文一致：tenant/owner/session）。
    fn scope(&self, session: &Uuid) -> ApprovalScope {
        ApprovalScope::new(self.tenant.to_string(), USER, session.to_string())
    }
}

/// seed 租户与属主父行（sessions FK 依赖；uuid 列参数化绑定 Value::Uuid BLOB）。
async fn seed_tenant_user(db: &db_core::Database) {
    let tenant = uid(TENANT);
    let user = uid(USER);
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-approval-mode-test".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("goal-am-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("approval mode 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：DbSessionService create 的 fallback_team
        // 需要租户已有未归档 teams 行（teams.created_by FK→users，故置于 users 后）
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
             VALUES (?, ?, ?, 'goal-am-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uid("goal-am-provider"))),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(uid(TEAM))),
                sea_orm::Value::Uuid(Some(user)),
            ],
        ),
        // 默认项目行（fallback_project 挂点兜底）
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

/// 审批档测试配置（档位由 `wait_until_secs` 编码：None=pause / Some=wait）。
fn rig_cfg(wait_until_secs: Option<u64>) -> GoalWorkerConfig {
    GoalWorkerConfig {
        queue: QUEUE.into(),
        worker_id: "am-worker".into(),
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
        approval_service: None,
        audit: None,
        verify_every_rounds: 0, // F1 goal 校验轮（0 = 禁用——测试既有行为）
    }
}

/// 经工厂构造 GoalWorker（Runner 挂真实 DbSessionService + 审批链 + ScriptedLlm；
/// worker 与 lifecycle 共用 Rig 的同一档位配置）。
fn make_worker(rig: &Rig) -> GoalWorker {
    make_worker_with_store(
        rig,
        rig.approvals.clone() as Arc<dyn ApprovalStore>,
        Arc::new(SlowTool) as Arc<dyn Tool>,
        Arc::new(ApproveSlowTool) as Arc<dyn ToolPolicy>,
    )
}

/// 审批 store + 工具 + 策略可注入变体（item338 UX336 §4 delta 回归锁：平台
/// ApprovalGateImpl 决定面 + 真 GatedTool 包装写点形态——策略须 Allow 让调用
/// 抵达 GatedTool 裁决层，由档位 always_confirm 触发 Ask 挂卡）。
fn make_worker_with_store(
    rig: &Rig,
    approvals: Arc<dyn ApprovalStore>,
    tool: Arc<dyn Tool>,
    policy: Arc<dyn ToolPolicy>,
) -> GoalWorker {
    let factory: Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> = {
        let runs = rig.runs.clone();
        let sessions = rig.sessions.clone();
        let llm = rig.llm.clone();
        let approvals = approvals.clone();
        let app_name = rig.tenant.to_string();
        Arc::new(move || {
            let ledger: Arc<dyn ActionLedger> = Arc::new(InMemoryActionLedger::new());
            let agent = match LlmAgentBuilder::new(AGENT)
                .description("approval mode 测试 agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .tool(tool.clone())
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
                .tool_policy(policy.clone())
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
        Arc::new(goal::FactoryRunnerProvider(move || factory())),
        rig.lifecycle.clone() as Arc<dyn RunOutcomeSink>,
        rig.cfg.clone(),
    ) {
        Ok(w) => w,
        Err(e) => panic!("GoalWorker 构造失败：{e}"),
    }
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

/// deny 决定 + wake（返工对照 WSL 集成测试发现 #12：审批停靠轮 deny 后不恢复——
/// durable 面 deny 决策注入 + 恢复 claim 的行为锁；与 approve_and_wake 对称）。
async fn deny_and_wake(rig: &Rig, run_id: &str, fingerprint: &str, session: &Uuid) {
    if let Err(e) = rig
        .approvals
        .decide(
            &rig.scope(session),
            fingerprint,
            adk_core::ToolApproval::deny().with_message("用户拒绝"),
        )
        .await
    {
        panic!("decide 失败：{} {}", e.code, e.message);
    }
    if let Err(e) = rig.runs.wake(run_id).await {
        panic!("wake 失败：{} {}", e.code, e.message);
    }
}

/// 断言停靠态：run Waiting + checkpoint=AwaitingApproval（返回指纹与 expires_at）。
fn assert_parked(
    record: &adk_core::RunRecord,
    run_id: &str,
) -> (Vec<String>, Option<DateTime<Utc>>) {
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

// ---------------------------------------------------------------------------
// 测试 1：pause 默认档——hold → goal paused（pause_reason 非空）+ run Waiting +
// checkpoint=AwaitingApproval(expires_at=None)（无时限等人工，联动既有审批卡）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pause_mode_parks_and_marks_goal_paused() {
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
        ScriptedResponse::text("审批后回答"),
    ])
    .await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "pause 档审批目标", None).await;
    let run_id = rig.only_run_id().await;

    // 停靠轮：hold → checkpoint + wait(None)（非阻塞置 Waiting，立即返回）。
    // claim_once 只回报「是否执行了 run」；停靠态断言以 store 记录为准。
    let worker = make_worker(&rig);
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("首轮 run 应被 claim 执行"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }

    // run Waiting + checkpoint=AwaitingApproval(expires_at=None)
    let record = rig.run(&run_id).await;
    let (fps, expires_at) = assert_parked(&record, &run_id);
    if fps.len() != 1 {
        panic!("停靠应恰一条 held 指纹，实际 {fps:?}");
    }
    if expires_at.is_some() {
        panic!("pause 档 checkpoint expires_at 应为 None（无时限等人工），实际 {expires_at:?}");
    }

    // goal paused + pause_reason 非空（等人工语义：用户在场恢复）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "paused" {
        panic!("pause 档审批 hold 应置 paused，实际 {}", goal.status);
    }
    if goal.pause_reason.as_deref().unwrap_or_default().is_empty() {
        panic!("paused 快照应携带触发原因");
    }
    let updates = rig.updates.snapshot();
    if !updates.iter().any(|g| g.status == "paused") {
        panic!(
            "sink 应收到 paused 快照，实际 {:?}",
            updates.iter().map(|g| g.status.clone()).collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 2：pause 档决定闭环——decide+wake（等价路径）→ claim 恢复轮
// （attempt 不增）→ 决定注入完成 → goal 仍 paused → resume_goal 续跑成功
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pause_mode_resume_after_decision() {
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
        ScriptedResponse::text("审批后回答"),
    ])
    .await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "决定后恢复的目标", None).await;
    let run_id = rig.only_run_id().await;
    let worker = make_worker(&rig);

    // 停靠轮（claim_once 只回报是否执行；指纹从 checkpoint 取）
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("首轮 run 应被 claim 执行"),
        Err(e) => panic!("claim_once(停靠轮) 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    let (fps, _) = assert_parked(&record, &run_id);
    let fingerprint = fps[0].clone();

    // decide + wake（等价路径；前置任务节点合入后由 http-api 路由承担）
    approve_and_wake(&rig, &run_id, &fingerprint, &session).await;

    // claim 恢复轮：决定注入 → 工具执行 → 完成（waiting claim attempt 不增）
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("wake 后恢复轮应可 claim"),
        Err(e) => panic!("claim_once(恢复轮) 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    if record.state != RunState::Completed {
        panic!("决定注入后 run 应 Completed，实际 {:?}", record.state);
    }
    let text = record
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "审批后回答" {
        panic!("恢复轮应产出审批后文本，实际 {text:?}");
    }
    if record.attempt != 1 {
        panic!("waiting claim 不增 attempt，实际 {}", record.attempt);
    }
    if record.lease_epoch != 2 {
        panic!(
            "恢复 claim epoch 应 +1（fencing），实际 {}",
            record.lease_epoch
        );
    }

    // goal 仍 paused（Completed 轮在 paused 行：记账不续跑——等人工语义）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "paused" {
        panic!(
            "恢复轮完成且无人恢复时 goal 应保持 paused，实际 {}",
            goal.status
        );
    }

    // resume_goal：解除暂停 + 新 run 入队（goal:{id}:2）
    let resumed = match rig.lifecycle.resume_goal(uid(&snap.goal_id)).await {
        Ok(Some(s)) => s,
        Ok(None) => panic!("resume_goal 应命中既有 goal"),
        Err(e) => panic!("resume_goal 失败：{e}"),
    };
    if resumed.status != "active" {
        panic!("resume 后应 active，实际 {}", resumed.status);
    }
    if resumed.pause_reason.is_some() {
        panic!(
            "resume 后 pause_reason 应清空，实际 {:?}",
            resumed.pause_reason
        );
    }
    let runs = match rig
        .runs
        .list(adk_core::RunFilter::default().queue(QUEUE))
        .await
    {
        Ok(list) => list,
        Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
    };
    let requeued = runs
        .iter()
        .filter(|r| {
            r.state == RunState::Queued
                && r.idempotency_key.as_deref() == Some(format!("goal:{}:2", snap.goal_id).as_str())
        })
        .count();
    if requeued != 1 {
        panic!(
            "resume 应续跑恰一条新 run，实际队列 {:?}",
            runs.iter()
                .map(|r| (r.state, r.idempotency_key.clone()))
                .collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 3：wait 可配档——hold → goal 保持 active + checkpoint expires_at≈
// now+expires + run Waiting（not_before 同步，到期后自然恢复可 claim）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wait_mode_keeps_goal_active_with_expiry() {
    const EXPIRES_SECS: u64 = 3600;
    let rig = Rig::with_mode(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "amount": 7 })),
            ScriptedResponse::text("审批后回答"),
        ],
        Some(EXPIRES_SECS),
    )
    .await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "wait 档控时目标", None).await;
    let run_id = rig.only_run_id().await;
    let before = Utc::now();

    let worker = make_worker(&rig);
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("首轮 run 应被 claim 执行"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }

    // goal 保持 active（wait 档不改状态：差异仅在平台记录）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "active" {
        panic!("wait 档审批 hold 应保持 active，实际 {}", goal.status);
    }
    if goal.pause_reason.is_some() {
        panic!("wait 档不应写 pause_reason，实际 {:?}", goal.pause_reason);
    }

    // checkpoint expires_at ≈ now+expires（窗口 ±5s）
    let record = rig.run(&run_id).await;
    let (_, expires_at) = assert_parked(&record, &run_id);
    let Some(at) = expires_at else {
        panic!("wait 档 checkpoint 应携带 expires_at≈now+{EXPIRES_SECS}s，实际 None");
    };
    let lower = before + chrono::Duration::seconds(i64::try_from(EXPIRES_SECS).unwrap_or(0) - 5);
    let upper =
        Utc::now() + chrono::Duration::seconds(i64::try_from(EXPIRES_SECS).unwrap_or(0) + 5);
    if at < lower || at > upper {
        panic!("expires_at 应 ≈now+{EXPIRES_SECS}s（窗口 [{lower}, {upper}]），实际 {at}");
    }
    // run Waiting 且 not_before 同步（到期后自然成为 claim 候选——框架语义）
    if record.state != RunState::Waiting {
        panic!("wait 档停靠后 run 应 Waiting，实际 {:?}", record.state);
    }
    match record.not_before {
        Some(nb) if (nb - at).num_seconds().abs() <= 5 => {}
        other => panic!("not_before 应与 expires_at 同步（到期可 claim），实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 4：wait 档超时自然恢复——短档不 decide → 到期后 claim（approval_resume）
// → 未决审批重复 hold 幂等（同 fingerprint 保留原 requested_at，record_pending
// or_insert 语义）→ decide 后恢复完成
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wait_mode_expires_then_recovers() {
    // 脚本三条兜两种恢复形态（恢复轮是否消耗模型调用取决于框架注入路径）：
    // [fc, fc, text] 在「决定注入先于模型调用」与「空 user turn 重跑」两种
    // 实现下均收敛到最终文本。
    let rig = Rig::with_mode(
        [
            ScriptedResponse::function_call("slow_tool", json!({ "amount": 9 })),
            ScriptedResponse::function_call("slow_tool", json!({ "amount": 9 })),
            ScriptedResponse::text("审批后回答"),
        ],
        Some(1),
    )
    .await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "超时恢复目标", None).await;
    let run_id = rig.only_run_id().await;
    let worker = make_worker(&rig);

    // 停靠#1（短档 1s；指纹从 checkpoint 取——claim_once 只回报是否执行）
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("首轮 run 应被 claim 执行"),
        Err(e) => panic!("claim_once(停靠#1) 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    let (fps, _) = assert_parked(&record, &run_id);
    let fingerprint = fps[0].clone();
    // 首次 hold 的 pending 与 requested_at（幂等基线）
    let scope = rig.scope(&session);
    let pending = match rig.approvals.pending(&scope).await {
        Ok(p) => p,
        Err(e) => panic!("pending 读取失败：{} {}", e.code, e.message),
    };
    if pending.len() != 1 || pending[0].fingerprint != fingerprint {
        panic!("停靠后应恰一条 pending 且指纹一致，实际 {pending:?}");
    }
    let requested_at = pending[0].requested_at;

    // 不 decide：clock 拨 +2s 使 not_before（1s 档）立即到期（带账①消解——
    // SqliteRunStore::with_clock 注入点，等价时间推进替代 1.5s 真实睡眠）
    rig.clock.advance_secs(2);

    // 恢复轮 claim（approval_resume）→ 未决审批重复 hold → 停靠#2
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("not_before 到期后恢复轮应可 claim"),
        Err(e) => panic!("claim_once(超时恢复轮) 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    let (fps2, _) = assert_parked(&record, &run_id);
    if fps2 != [fingerprint.clone()] {
        panic!("重复 hold 指纹应幂等一致，实际 {fps2:?} vs {fingerprint:?}");
    }
    // record_pending or_insert：同 fingerprint 保留原 requested_at
    let pending = match rig.approvals.pending(&scope).await {
        Ok(p) => p,
        Err(e) => panic!("pending 读取失败：{} {}", e.code, e.message),
    };
    if pending.len() != 1 || pending[0].fingerprint != fingerprint {
        panic!("重复 hold 后 pending 应仍恰一条同指纹，实际 {pending:?}");
    }
    if pending[0].requested_at != requested_at {
        panic!(
            "重复 hold 应保留原 requested_at（or_insert 语义），实际 {:?} vs {:?}",
            pending[0].requested_at, requested_at
        );
    }

    // decide + wake → 恢复完成
    approve_and_wake(&rig, &run_id, &fingerprint, &session).await;
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("wake 后决定恢复轮应可 claim"),
        Err(e) => panic!("claim_once(决定恢复轮) 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    if record.state != RunState::Completed {
        panic!("decide 后恢复轮 run 应 Completed，实际 {:?}", record.state);
    }
    let text = record
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "审批后回答" {
        panic!("恢复完成应产出审批后文本，实际 {text:?}");
    }
    if record.attempt != 1 {
        panic!("全程 waiting claim 不应增 attempt，实际 {}", record.attempt);
    }
    // goal 全程 active（wait 档不改状态）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "active" {
        panic!("wait 档全程应保持 active，实际 {}", goal.status);
    }
}

// ---------------------------------------------------------------------------
// 测试 5：档位→wait 参数映射——from_section 按 approval_mode 换算
// wait_until_secs（Pause→None / Wait→Some），lifecycle.approval_until 同源
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approval_mode_from_section_maps_wait_until() {
    // Pause 默认档：wait_until_secs=None
    let pause_section = GoalSection {
        approval_mode: GoalApprovalMode::Pause,
        ..GoalSection::default()
    };
    let pause_cfg = match GoalWorkerConfig::from_section(&pause_section) {
        Ok(c) => c,
        Err(e) => panic!("Pause section 换算不应报错：{e}"),
    };
    if pause_cfg.wait_until_secs.is_some() {
        panic!(
            "Pause 档应映射 wait_until_secs=None，实际 {:?}",
            pause_cfg.wait_until_secs
        );
    }
    // Wait 档：wait_expires_secs 透传
    let wait_section = GoalSection {
        approval_mode: GoalApprovalMode::Wait,
        wait_expires_secs: 120,
        ..GoalSection::default()
    };
    let wait_cfg = match GoalWorkerConfig::from_section(&wait_section) {
        Ok(c) => c,
        Err(e) => panic!("Wait section 换算不应报错：{e}"),
    };
    if wait_cfg.wait_until_secs != Some(120) {
        panic!(
            "Wait 档应映射 wait_until_secs=Some(120)，实际 {:?}",
            wait_cfg.wait_until_secs
        );
    }

    // lifecycle.approval_until 同源映射（共享 Rig 依赖，仅换 cfg）
    let rig = Rig::new(Vec::new()).await;
    let pause_lc = GoalLifecycle::new(
        rig.goals.clone(),
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone(),
        rig.updates.clone() as Arc<dyn GoalEventSink>,
        pause_cfg,
    );
    if pause_lc.approval_until().is_some() {
        panic!("Pause 档 approval_until 应为 None（无时限等人工）");
    }
    let before = Utc::now();
    let wait_lc = GoalLifecycle::new(
        rig.goals.clone(),
        rig.runs.clone() as Arc<dyn DurableRunStore>,
        rig.sessions.clone(),
        rig.updates.clone() as Arc<dyn GoalEventSink>,
        wait_cfg,
    );
    let after = Utc::now();
    let until = wait_lc.approval_until();
    let lower = before + chrono::Duration::seconds(115);
    let upper = after + chrono::Duration::seconds(125);
    match until {
        Some(at) if at >= lower && at <= upper => {}
        other => {
            panic!("Wait 档 approval_until 应 ≈now+120s（窗口 [{lower}, {upper}]），实际 {other:?}")
        }
    }
}

#[tokio::test]
async fn from_section_rejects_wait_mode_with_zero_expiry() {
    // Wait 档零时限=无界成本循环（停靠即到期→每 poll 一轮恢复+LLM 调用）——装配期拒绝
    let section = config::GoalSection {
        approval_mode: config::GoalApprovalMode::Wait,
        wait_expires_secs: 0,
        ..config::GoalSection::default()
    };
    let err = goal::GoalWorkerConfig::from_section(&section)
        .map(|_| ())
        .err();
    assert!(err.is_some(), "Wait 档零时限必须被拒绝");
}

// ---------------------------------------------------------------------------
// 测试 5：wake_session_parked 钩子（http-api decide 成功补 wake 的 lifecycle
// 公有入口，2026-12-06 主控会话移交任务）——session 并发键寻址停靠轮：
// pause 档停靠轮 wake 后可认领（not_before NULL→now）、返回 wake 数 1；
// 无停靠轮会话/仅 Queued 轮返回 0 不误伤。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wake_session_parked_wakes_parked_run_by_session_key() {
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
        ScriptedResponse::text("审批后回答"),
    ])
    .await;
    let session = Uuid::now_v7();
    let _snap = rig.start_goal(session, "session 键唤醒目标", None).await;
    let run_id = rig.only_run_id().await;
    let worker = make_worker(&rig);

    // 停靠轮：hold → checkpoint + wait(None)（pause 档 not_before=NULL）
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("首轮 run 应被 claim 执行"),
        Err(e) => panic!("claim_once(停靠轮) 失败：{e}"),
    }
    let parked = rig.run(&run_id).await;
    assert_parked(&parked, &run_id);
    if parked.not_before.is_some() {
        panic!(
            "pause 档停靠轮 not_before 应为 NULL（只能被 wake 唤醒），实际 {:?}",
            parked.not_before
        );
    }

    // lifecycle 钩子按 session 键唤醒（http-api 侧 decide 成功后的调用形态）
    let woken = rig
        .lifecycle
        .wake_session_parked(&session.to_string())
        .await
        .unwrap_or_else(|e| panic!("wake_session_parked 不应失败: {e}"));
    if woken != 1 {
        panic!("session 停靠轮应恰 wake 1 个，实际 {woken}");
    }

    // wake 后可认领：not_before 置 now（<= 可拨时钟当前值，claim 候选命中）
    let woken_record = rig.run(&run_id).await;
    if woken_record.state != RunState::Waiting {
        panic!(
            "wake 不改状态（仍 Waiting 等认领），实际 {:?}",
            woken_record.state
        );
    }
    if woken_record.not_before.is_none() {
        panic!("wake 后 not_before 应非空（claim 候选命中前提）");
    }
}

#[tokio::test]
async fn wake_session_parked_ignores_sessions_without_parked_runs() {
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
        ScriptedResponse::text("审批后回答"),
    ])
    .await;

    // ① 无任何 run 的会话：返回 0（交互域会话天然形态）
    let empty_session = Uuid::now_v7();
    let woken = rig
        .lifecycle
        .wake_session_parked(&empty_session.to_string())
        .await
        .unwrap_or_else(|e| panic!("无 run 会话不应失败: {e}"));
    if woken != 0 {
        panic!("无停靠轮会话应返回 0，实际 {woken}");
    }

    // ② 仅 Queued 轮的会话（start_goal 后不 claim）：不 wake、run 原样 Queued
    let queued_session = Uuid::now_v7();
    let _snap = rig.start_goal(queued_session, "排队中目标", None).await;
    let run_id = rig.only_run_id().await;
    let woken = rig
        .lifecycle
        .wake_session_parked(&queued_session.to_string())
        .await
        .unwrap_or_else(|e| panic!("仅 Queued 轮会话不应失败: {e}"));
    if woken != 0 {
        panic!("Queued 轮不应被 wake（本就待认领），实际 {woken}");
    }
    let record = rig.run(&run_id).await;
    if record.state != RunState::Queued {
        panic!("Queued 轮应原样保持，实际 {:?}", record.state);
    }
    if record.not_before.is_some() {
        panic!(
            "Queued 轮不应被 wake 写 not_before，实际 {:?}",
            record.not_before
        );
    }
}

// ---------------------------------------------------------------------------
// 测试（返工对照 WSL 集成测试发现 #12）：deny 决策闭环——停靠轮 deny + wake →
// claim 恢复轮消费拒绝（工具不执行、拒绝理由回模型）→ run Completed。deny 后
// 静默终局/二次停靠 = 回归。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pause_mode_resume_after_denial() {
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
        ScriptedResponse::text("拒绝后回答"),
    ])
    .await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "决定后恢复的目标", None).await;
    let run_id = rig.only_run_id().await;
    let worker = make_worker(&rig);

    // 停靠轮
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("首轮 run 应被 claim 执行"),
        Err(e) => panic!("claim_once(停靠轮) 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    let (fps, _) = assert_parked(&record, &run_id);
    let fingerprint = fps[0].clone();

    // deny + wake（与 approve_and_wake 对称）
    deny_and_wake(&rig, &run_id, &fingerprint, &session).await;

    // claim 恢复轮：拒绝注入 → 模型接续 → Completed
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("deny wake 后恢复轮应可 claim（不恢复 = 发现 #12 回归）"),
        Err(e) => panic!("claim_once(恢复轮) 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    if record.state != RunState::Completed {
        panic!(
            "deny 决策注入后 run 应 Completed（静默终局 = 发现 #12 回归），实际 {:?}",
            record.state
        );
    }
    let text = record
        .result
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text != "拒绝后回答" {
        panic!("deny 恢复轮应产出接续文本，实际 {text:?}");
    }
    if record.attempt != 1 {
        panic!("waiting claim 不增 attempt，实际 {}", record.attempt);
    }
    // goal 保持 paused（等人工语义与 approve 面同口径——Completed 轮不自动续跑）
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "paused" {
        panic!("deny 恢复轮完成后 goal 应保持 paused，实际 {}", goal.status);
    }
}

// ---------------------------------------------------------------------------
// 测试 N（item338 UX336 §4 delta 回归锁）：goal-worker 停靠 → 平台窄面
// decide_by_call 单步（无显式 wake）→ run 恢复 → 完成。
//
// QA FAIL（High）形态：goal-worker 停靠轮不在 native 控制面——HTTP approve 的
// approve_by_call/approve_sql_backfill 双 miss，决定经窄面 decide_by_call 落库
// 后无人 wake → run 永久 waitingForHuman（120s+ 采样、工具不执行、零回报）。
// 窄面 decide→wake 闭环（approval/src/lib.rs wake_parked_run，Inner.runs 经
// init_approval_service 留存）落地后本测试单步收敛。delta 二轮按评审 W-1 判别
// 要求重写：窄行走**真 GatedTool 写点**（tools::pending_run_id → ctx.run_config
// ().durable_run_id），并断言窄行 run_id == durable run id（旧 inv-<uuid> 形态
// 本断言即红）——禁止手工直构 ApprovalRequest 掩盖 ID 错配。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn decide_by_call_alone_resumes_parked_goal_round() {
    let rig = Rig::new([
        ScriptedResponse::function_call("slow_tool", json!({ "amount": 42 })),
        ScriptedResponse::text("审批后回答"),
    ])
    .await;
    let session = Uuid::now_v7();
    let _snap = rig.start_goal(session, "窄闭环审批目标", None).await;
    let run_id = rig.only_run_id().await;

    // 平台决定面（生产同构 ApprovalGateImpl）：挂 rig 同一业务库（session_policy
    // 查同会话行）+ runs 注入（Inner.runs——decide_by_call 落库后唤醒停靠 run 的
    // 窄面副本）
    let gate = Arc::new(approval::ApprovalGateImpl::new(rig.db.clone()));
    gate.init_approval_service(Some(rig.runs.clone() as Arc<dyn DurableRunStore>))
        .unwrap_or_else(|e| panic!("init_approval_service(runs): {e}"));

    // 会话审批档 always_confirm：GatedTool 裁决恒 Ask（挂卡形态；settings 经
    // wire::dto::resolve_approval_policy 解析 approvalPolicy 键）
    gate.db_for_test()
        .conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            gate.db_for_test().backend(),
            "UPDATE sessions SET settings = ? WHERE id = ?",
            [
                sea_orm::Value::String(Some(
                    serde_json::json!({ "approvalPolicy": "always_confirm" }).to_string(),
                )),
                sea_orm::Value::Uuid(Some(session)),
            ],
        ))
        .await
        .unwrap_or_else(|e| panic!("会话档位写入失败：{e}"));

    // 真 GatedTool 包装（评审 W-1 判别要求：窄行走生产内联写点——run_id 经
    // tools::pending_run_id 落 ctx.run_config().durable_run_id=goal worker 注入的
    // durable run id；杜绝手工直构 ApprovalRequest 掩盖 ID 错配）
    let gated = tools::gating::GatedTool::new(
        Arc::new(SlowTool) as Arc<dyn Tool>,
        gate.clone() as Arc<dyn tools::gating::PolicyGate>,
        tools::gating::GatingDomain::Subagent,
    );
    let worker = make_worker_with_store(
        &rig,
        gate.clone() as Arc<dyn ApprovalStore>,
        Arc::new(gated) as Arc<dyn Tool>,
        Arc::new(AllowAllPolicy) as Arc<dyn ToolPolicy>,
    );

    // 停靠：GatedTool Ask → 窄行登记（真写点）→ hold → checkpoint + wait(None)
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("首轮 run 应被 claim 执行"),
        Err(e) => panic!("claim_once 失败：{e}"),
    }
    let record = rig.run(&run_id).await;
    let (fingerprints, _) = assert_parked(&record, &run_id);
    assert!(!fingerprints.is_empty(), "停靠 checkpoint 应带指纹");

    // W-1 判别断言：窄行 run_id == durable run_id（旧 invocation 形态恒 inv-<uuid>
    // ≠ 裸 UUID——本断言即红），行随真 GatedTool Ask 写点落库
    let gate_db = gate.db_for_test();
    let row = gate_db
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            gate_db.backend(),
            "SELECT function_call_id, run_id FROM approval_pending WHERE session_id = ?",
            [sea_orm::Value::Uuid(Some(session))],
        ))
        .await
        .unwrap_or_else(|e| panic!("窄表行查询失败：{e}"));
    let row = row.unwrap_or_else(|| panic!("停靠后窄表行应存在（GatedTool Ask 写点）"));
    let call_id: String = row
        .try_get("", "function_call_id")
        .unwrap_or_else(|e| panic!("function_call_id 读取失败：{e}"));
    assert!(!call_id.is_empty(), "窄表行应带 function_call_id");
    let row_run_id: String = row
        .try_get("", "run_id")
        .unwrap_or_else(|e| panic!("run_id 读取失败：{e}"));
    assert_eq!(
        row_run_id, run_id,
        "窄表行 run_id 必须是 durable run id（裸 UUID）——inv- 形态即 W-1 回归"
    );

    // 关键单步：仅 decide_by_call（HTTP approve 窄路径真形态——无显式 wake）。
    // 修复前：决定落窄表后 run 恒 Waiting（claimable 判据 not_before 到期——
    // pause 档 NULL 恒不满足），后续 claim_once 永远取不到。
    let decided = gate
        .decide_by_call(&call_id, tools::ApprovalDecision::Approve { answer: None })
        .await;
    match decided {
        Ok(true) => {}
        other => panic!("decide_by_call 应命中未决行：{other:?}"),
    }

    // run 恢复（wake 已由窄闭环触发）→ 重入消费窄决定 → 完成
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("批准后 run 应可 claim（decide→wake 闭环失效回归）"),
        Err(e) => panic!("恢复 claim_once 失败：{e}"),
    }
    let done = rig.run(&run_id).await;
    assert_eq!(done.state, RunState::Completed, "批准后停靠轮应完成");
    let text = done
        .result
        .as_ref()
        .and_then(|r| r.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        text.contains("审批后回答"),
        "恢复轮应产出终答（工具重入消费窄决定），实际 {text}"
    );
}
