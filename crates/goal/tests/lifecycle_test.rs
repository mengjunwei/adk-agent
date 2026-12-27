//! goal 生命周期编排测试（Task 7 + 审查修复轮 + P2 Task 4）。
//!
//! 覆盖计划 10 个场景：start_goal 首轮入队（snake_case input 键）、单轮预算取窄、
//! 续跑 prompt 纯函数、完成轮续跑链、记账触顶 budget_limited 停链、连击置 blocked、
//! 进展清零不误伤、两段式记账重放安全、审批停靠后 resume 续跑、取消轮记账不续跑；
//! 修复轮追加：记账 Err 回滚 finished 位重试不丢（测试 11）、token_budget ≤ 0
//! 拒绝（测试 12）；P2 Task 4 追加：轮簿 TTL 清扫（测试 14，可拨动轮簿时钟）、
//! blocked 解除续跑专项（测试 15，triage ②-8）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
//! 会话走 session-store 真实持久路径（DbSessionService + test_sqlite）——Task 6
//! 的 InMemory 会话按计划在本任务替换（app_name/user_id 必须是 UUID 字符串）。
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{DurableRunStore, Llm, RunFilter, RunState, UsageMetadata};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use config::GoalRunBudget;
use goal::lifecycle::{GoalLifecycle, continuation_prompt, round_budget};
use goal::store::{GoalEventSink, GoalStore};
use goal::worker::{GoalWorker, GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};
use uuid::Uuid;
use wire::dto::GoalSnapshot;

// ---------------------------------------------------------------------------
// 常量与测试替身
// ---------------------------------------------------------------------------

/// 测试租户（DbSessionService 语义：app_name = tenant UUID 字符串）。
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
/// 测试属主（user_id = owner_user_id UUID 字符串）。
const USER: &str = "22222222-2222-2222-2222-222222222222";
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const PROJECT: &str = "77000000-0000-7000-8000-000000000001";
const TEAM: &str = "66666666-6666-6666-6666-666666666666";
const QUEUE: &str = "goal-lc-q";
const AGENT: &str = "goal_lc_agent";
const TS: &str = "2026-12-06T00:00:00Z";

/// 字符串转 Uuid（测试常量恒合法）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// 记录 GoalUpdated 推送序列（断言状态链）。
struct GoalRecorder(Mutex<Vec<GoalSnapshot>>);

impl GoalRecorder {
    fn snapshot(&self) -> Vec<GoalSnapshot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl GoalEventSink for GoalRecorder {
    fn on_goal_updated(&self, goal: &GoalSnapshot) -> AppResult<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(goal.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Rig 装配：test_sqlite（真实 DbSessionService）+ 独立文件 SqliteRunStore +
// ScriptedLlm 工厂 Runner；GoalLifecycle 既做编排门面又做 RunOutcomeSink
// ---------------------------------------------------------------------------

struct Rig {
    /// 业务库门面（raw SQL 注入出口：记账故障注入用，L2-1 测试）。
    db: db_core::Database,
    runs: Arc<SqliteRunStore>,
    sessions: Arc<session_store::DbSessionService>,
    llm: Arc<ScriptedLlm>,
    goals: Arc<GoalStore>,
    lifecycle: Arc<GoalLifecycle>,
    updates: Arc<GoalRecorder>,
    tenant: Uuid,
}

impl Rig {
    async fn new(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        Self::assemble(responses, None).await
    }

    /// 可拨动轮簿时钟形态（books 清扫测试用；生产恒 `Instant::now`——清扫只在
    /// 活跃 run 的 on_started 驱动，测试拨针替代真实等待 TTL）。
    async fn new_with_book_clock(
        responses: impl IntoIterator<Item = ScriptedResponse>,
        book_clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
    ) -> Self {
        Self::assemble(responses, Some(book_clock)).await
    }

    async fn assemble(
        responses: impl IntoIterator<Item = ScriptedResponse>,
        book_clock: Option<Arc<dyn Fn() -> std::time::Instant + Send + Sync>>,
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
        // 真实持久会话路径（Task 6 InMemory 的计划内替换）：local 对象存储 + transcript
        let root = std::env::temp_dir().join(format!("goal-lc-{}", Uuid::now_v7().simple()));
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
            std::env::temp_dir().join(format!("goal-lc-runs-{}.db", Uuid::now_v7().simple()));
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
        let goals = Arc::new(GoalStore::new(db.clone()));
        let updates = Arc::new(GoalRecorder(Mutex::new(Vec::new())));
        let lifecycle = Arc::new(match book_clock {
            Some(clock) => GoalLifecycle::new(
                goals.clone(),
                runs.clone() as Arc<dyn DurableRunStore>,
                sessions.clone(),
                updates.clone() as Arc<dyn GoalEventSink>,
                lc_cfg(),
            )
            .with_book_clock(clock),
            None => GoalLifecycle::new(
                goals.clone(),
                runs.clone() as Arc<dyn DurableRunStore>,
                sessions.clone(),
                updates.clone() as Arc<dyn GoalEventSink>,
                lc_cfg(),
            ),
        });
        Self {
            db,
            runs,
            sessions,
            llm: Arc::new(ScriptedLlm::new("goal-lc-llm", responses)),
            goals,
            lifecycle,
            updates,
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

    /// 列出队列内全部 run（时间序，最老在前）。
    async fn queue_runs(&self) -> Vec<adk_core::RunRecord> {
        match self.runs.list(RunFilter::default().queue(QUEUE)).await {
            Ok(list) => list,
            Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
        }
    }

    /// 按状态过滤队列 run（断言用）。
    async fn runs_in_state(&self, want: RunState) -> Vec<adk_core::RunRecord> {
        self.queue_runs()
            .await
            .into_iter()
            .filter(|r| r.state == want)
            .collect()
    }

    /// raw SQL 注入出口（绕过 CASE 状态机直改库——记账故障注入用）。
    async fn raw_exec(&self, sql: &str, values: Vec<sea_orm::Value>) {
        if self
            .db
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                sql,
                values,
            ))
            .await
            .is_err()
        {
            panic!("注入 raw SQL 执行失败：{sql}");
        }
    }
}

/// seed 租户与属主父行（sessions FK 依赖；uuid 列参数化绑定 Value::Uuid BLOB
/// 形态——Task 4 审查纪律）。
async fn seed_tenant_user(db: &db_core::Database) {
    let tenant = uid(TENANT);
    let user = uid(USER);
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-lifecycle-test".into())),
                sea_orm::Value::String(Some(TS.into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("goal-lc-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("goal lifecycle 测试用户".into())),
                sea_orm::Value::String(Some(TS.into())),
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
                sea_orm::Value::String(Some(TS.into())),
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
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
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

/// 生命周期测试配置（threshold=3 锁连击置 blocked 断言；target 装配覆写；
/// wait_until_secs=None = pause 默认档——Task 8 档位分派的基线形态）。
fn lc_cfg() -> GoalWorkerConfig {
    GoalWorkerConfig {
        queue: QUEUE.into(),
        worker_id: "lc-worker".into(),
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

/// 经工厂构造 GoalWorker（Runner 挂真实 DbSessionService + Rig 的 ScriptedLlm）。
fn make_worker(rig: &Rig) -> GoalWorker {
    let factory: Arc<dyn Fn() -> AppResult<Runner> + Send + Sync> = {
        let runs = rig.runs.clone();
        let sessions = rig.sessions.clone();
        let llm = rig.llm.clone();
        let app_name = rig.tenant.to_string();
        Arc::new(move || {
            let agent = match LlmAgentBuilder::new(AGENT)
                .description("lifecycle 测试 agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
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
        lc_cfg(),
    ) {
        Ok(w) => w,
        Err(e) => panic!("GoalWorker 构造失败：{e}"),
    }
}

/// 手工构造 RunContext（sink 回调单测入口；goal_id 由 enqueue 侧写入）。
fn ctx(run_id: &str, goal_id: &str, session: &str) -> RunContext {
    RunContext {
        run_id: run_id.into(),
        goal_id: Some(goal_id.into()),
        tenant_id: Some(TENANT.into()),
        user_id: USER.into(),
        session_id: Some(session.into()),
        // goal 形态（lifecycle enqueue）不带 source 判别键——缺省 None 兼容
        source: None,
    }
}

/// 手工构造 goal 快照（round_budget / continuation_prompt 纯函数入参）。
fn snap_of(token_budget: Option<i64>, tokens_used: i64) -> GoalSnapshot {
    GoalSnapshot {
        goal_id: "3f000000-0000-7000-8000-000000000001".into(),
        session_id: "3f000000-0000-7000-8000-000000000002".into(),
        objective: "把仓库 issue 清理完".into(),
        status: "active".into(),
        pause_reason: None,
        token_budget,
        tokens_used,
        run_seq: 0,
        consecutive_empty_runs: 0,
        time_used_seconds: 0,
        created_at: TS.into(),
        updated_at: TS.into(),
    }
}

// ---------------------------------------------------------------------------
// 测试 1：start_goal 后 goals 行 active、adk_runs 恰一条 Queued、
// record.session_id == 传入会话、幂等/并发键、input 带.goal_id/tenant_id/text
// （snake_case 键——Task 6 RunContext 解析已定稿口径）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_goal_enqueues_first_round_with_session() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "清理仓库 issue", None).await;

    // goals 行 active
    let goal = rig.goal(&snap.goal_id).await;
    if goal.status != "active" {
        panic!("新建 goal 应 active，实际 {}", goal.status);
    }
    if goal.session_id != session.to_string() {
        panic!("goal 会话绑定应一致，实际 {}", goal.session_id);
    }

    // adk_runs 恰一条 Queued
    let queued = rig.runs_in_state(RunState::Queued).await;
    if queued.len() != 1 {
        panic!("首轮应恰入队一条 run，实际 {}", queued.len());
    }
    let record = &queued[0];
    if record.session_id.as_deref() != Some(session.to_string().as_str()) {
        panic!("run 应绑定传入会话，实际 {:?}", record.session_id);
    }
    if record.idempotency_key.as_deref() != Some(format!("goal:{}:1", snap.goal_id).as_str()) {
        panic!(
            "幂等键应为 goal:{{id}}:1，实际 {:?}",
            record.idempotency_key
        );
    }
    if record.concurrency_key.as_deref() != Some(format!("session:{}", session).as_str()) {
        panic!(
            "并发键应为 session:{{id}}，实际 {:?}",
            record.concurrency_key
        );
    }
    if record.target != AGENT {
        panic!("run.target 应为装配 target，实际 {}", record.target);
    }
    if record.max_attempts != 3 {
        panic!(
            "run.max_attempts 应取配置值 3，实际 {}",
            record.max_attempts
        );
    }
    if record.app_name != TENANT {
        panic!(
            "run.app_name 应为租户 UUID（DbSessionService 定位口径），实际 {}",
            record.app_name
        );
    }
    if record.user_id != USER {
        panic!("run.user_id 应为属主，实际 {}", record.user_id);
    }
    // input：snake_case 键 + 文本含目标
    let input = &record.input;
    if input.get("goal_id").and_then(Value::as_str) != Some(snap.goal_id.as_str()) {
        panic!("input.goal_id 应为 snake_case 键且指向 goal，实际 {input}");
    }
    if input.get("tenant_id").and_then(Value::as_str) != Some(TENANT) {
        panic!("input.tenant_id 应为 snake_case 键且指向租户，实际 {input}");
    }
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !text.contains("清理仓库 issue") {
        panic!("首轮 prompt 应携带 objective 文本，实际 {text}");
    }
    // 模板段英文锚（fff7bf5 口径 / 0a6f902 落地——防中文模板回归）
    if !text.contains("Objective:") {
        panic!("首轮 prompt 应以 Objective: 前缀携带目标段，实际 {text}");
    }
    // 推送面：start_goal 推一次 active 快照
    let updates = rig.updates.snapshot();
    match updates.first() {
        Some(g) if g.goal_id == snap.goal_id && g.status == "active" => {}
        other => panic!("start_goal 应推送 active 快照，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 2：round_budget——goal 剩余预算折算与配置档取窄（只窄不宽）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn round_budget_narrows_by_remaining_tokens() {
    // goal 剩余 60（token_budget=100、tokens_used=40），配置档 1000 → 取窄 60
    let goal = snap_of(Some(100), 40);
    let mut cfg = lc_cfg();
    cfg.run_budget = GoalRunBudget {
        max_model_calls: None,
        max_total_tokens: Some(1000),
        max_wall_time_secs: None,
    };
    let budget = round_budget(&goal, &cfg);
    if budget.max_total_tokens != Some(60) {
        panic!(
            "剩余预算应折算为 60（取窄），实际 {:?}",
            budget.max_total_tokens
        );
    }
    // 配置档更小 → 取配置档
    cfg.run_budget.max_total_tokens = Some(30);
    let budget = round_budget(&goal, &cfg);
    if budget.max_total_tokens != Some(30) {
        panic!("配置档更小时应取 30，实际 {:?}", budget.max_total_tokens);
    }
    // 其余字段透传（goal 侧不约束）
    cfg.run_budget = GoalRunBudget {
        max_model_calls: Some(5),
        max_total_tokens: None,
        max_wall_time_secs: Some(120),
    };
    let budget = round_budget(&goal, &cfg);
    if budget.max_model_calls != Some(5) {
        panic!("max_model_calls 应透传，实际 {:?}", budget.max_model_calls);
    }
    if budget.max_wall_time != Some(Duration::from_secs(120)) {
        panic!("max_wall_time 应换算透传，实际 {:?}", budget.max_wall_time);
    }
    if budget.max_total_tokens != Some(60) {
        panic!(
            "无配置档时仅剩 goal 剩余约束 60，实际 {:?}",
            budget.max_total_tokens
        );
    }
    // 双侧全无预算 → unlimited
    let goal = snap_of(None, 0);
    let cfg = lc_cfg();
    if !round_budget(&goal, &cfg).is_unlimited() {
        panic!("双侧全无预算应为 unlimited");
    }
}

// ---------------------------------------------------------------------------
// 测试 3：continuation_prompt 携带 objective 与剩余预算提示（纯函数）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn continuation_prompt_carries_objective_and_state() {
    let goal = snap_of(Some(100), 40);
    // last_result 为系统组装进续跑 prompt 的模型可见摘要——英文锚对齐
    // 模型可见文本英文口径（fff7bf5 拍板 / 0a6f902 goal 链落地）
    let with_last = continuation_prompt(&goal, Some("Finished 3 issues in the previous round"));
    // 模板指令段（英文口径锚——防中文模板回归）
    if !with_last.contains("Unattended continuation") {
        panic!("续跑 prompt 应以无人值守续跑指令开头，实际 {with_last}");
    }
    if !with_last.contains("do not invent new tasks") {
        panic!("续跑 prompt 应携带不新增任务约束，实际 {with_last}");
    }
    // objective 是用户输入数据（语言跟随用户）——模板段英文、数据原样
    if !with_last.contains("Objective: 把仓库 issue 清理完") {
        panic!("续跑 prompt 应以 Objective: 前缀携带 objective，实际 {with_last}");
    }
    if !with_last.contains("60 tokens of budget remaining") {
        panic!("续跑 prompt 应携带剩余预算提示（60），实际 {with_last}");
    }
    if !with_last.contains("Previous round result: Finished 3 issues in the previous round") {
        panic!("续跑 prompt 应携带上一轮摘要段，实际 {with_last}");
    }
    if !with_last.contains("Continue executing.") {
        panic!("续跑 prompt 应以继续执行指令收尾，实际 {with_last}");
    }
    let without_last = continuation_prompt(&goal, None);
    if !without_last.contains("Objective: 把仓库 issue 清理完") {
        panic!("首轮 prompt 也应携带 objective，实际 {without_last}");
    }
    if without_last.contains("Previous round result") {
        panic!("无上一轮结果时不应出现摘要段，实际 {without_last}");
    }
}

// ---------------------------------------------------------------------------
// 测试 4：一轮完成且 goal 仍 active → on_finished 后出现第二条 run
// （run_seq=2）且 usage 已累加
// ---------------------------------------------------------------------------

#[tokio::test]
async fn finish_completes_then_enqueues_next_round() {
    let rig = Rig::new([
        ScriptedResponse::text("First round result").with_usage(UsageMetadata {
            total_token_count: 50,
            ..UsageMetadata::default()
        }),
    ])
    .await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "多轮推进的目标", None).await;

    let worker = make_worker(&rig);
    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        other => panic!("首轮应被 claim 执行，实际 {other:?}"),
    }

    // 记账落库
    let goal = rig.goal(&snap.goal_id).await;
    if goal.tokens_used != 50 {
        panic!("tokens_used 应累加本轮 usage=50，实际 {}", goal.tokens_used);
    }
    if goal.status != "active" {
        panic!("记账未触顶应保持 active，实际 {}", goal.status);
    }
    // 第二条 run 入队（run_seq=2）
    let queued = rig.runs_in_state(RunState::Queued).await;
    if queued.len() != 1 {
        panic!("完成轮应续跑恰一条新 run，实际 {}", queued.len());
    }
    if queued[0].idempotency_key.as_deref() != Some(format!("goal:{}:2", snap.goal_id).as_str()) {
        panic!(
            "续跑轮幂等键应为 goal:{{id}}:2，实际 {:?}",
            queued[0].idempotency_key
        );
    }
    let text = queued[0]
        .input
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // 续跑 prompt：objective（用户数据）+ 英文摘要段（系统组装面锚）
    if !text.contains("多轮推进的目标") {
        panic!("续跑 prompt 应携带 objective，实际 {text}");
    }
    if !text.contains("Previous round result: First round result") {
        panic!("续跑 prompt 应以 Previous round result: 摘要段携带上一轮结果，实际 {text}");
    }
    // 推送面：记账后快照推送
    let updates = rig.updates.snapshot();
    if !updates
        .iter()
        .any(|g| g.status == "active" && g.tokens_used == 50)
    {
        panic!(
            "完成轮收尾应推送含累计用量的 active 快照，实际 {:?}",
            updates
                .iter()
                .map(|g| (g.status.clone(), g.tokens_used))
                .collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 5：account_usage 触发 budget_limited → 不再 enqueue、sink 收到
// GoalUpdated(status=budget_limited)
// （手工回调形态：不走 worker——单轮硬顶会被 runner 预算 tracker 强制执行，
// 超限即断流走 Failed{retryable} 路径，与「正常完成轮收尾记账触顶」的
// 被测语义不同；worker 完整链路由测试 4 锁定）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn finish_stops_when_budget_limited() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "预算受限目标", Some(50)).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-over", &goal_id, &session.to_string());

    // 轮内 usage 暂存 → 正常完成收尾记账 80 ≥ 跨轮预算 50 → CASE ③ 触顶
    if let Err(e) = rig.lifecycle.on_usage(&c, 80).await {
        panic!("on_usage 失败：{e}");
    }
    if let Err(e) = rig
        .lifecycle
        .on_finished(
            &c,
            &RunEnd::Completed(json!({ "text": "超预算的一轮" })),
            80,
        )
        .await
    {
        panic!("on_finished 失败：{e}");
    }

    // 单轮记账 80 ≥ 预算 50 → budget_limited
    let goal = rig.goal(&goal_id).await;
    if goal.status != "budget_limited" {
        panic!("记账触顶应切换 budget_limited，实际 {}", goal.status);
    }
    if goal.tokens_used != 80 {
        panic!("触顶快照应已含本轮增量，实际 {}", goal.tokens_used);
    }
    // 停链：除首轮外无新 run
    if rig.queue_runs().await.len() != 1 {
        panic!(
            "budget_limited 后不应续跑，实际队列 {:?}",
            rig.queue_runs().await.len()
        );
    }
    // sink 收到 budget_limited 快照
    let updates = rig.updates.snapshot();
    if !updates.iter().any(|g| g.status == "budget_limited") {
        panic!(
            "sink 应收到 budget_limited 快照，实际 {:?}",
            updates.iter().map(|g| g.status.clone()).collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 6：连续 3 轮零进展（threshold=3）→ goal blocked、停止续跑
// ---------------------------------------------------------------------------

#[tokio::test]
async fn empty_rounds_threshold_blocks_goal() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "容易空转的目标", None).await;
    let goal_id = snap.goal_id.clone();

    // 手工驱动 on_progress（worker 流终每轮恰发一次的结构性保证）
    for round in 0..3 {
        let c = ctx(&format!("run-{round}"), &goal_id, &session.to_string());
        if let Err(e) = rig.lifecycle.on_progress(&c, false).await {
            panic!("on_progress 失败：{e}");
        }
    }
    let goal = rig.goal(&goal_id).await;
    if goal.status != "blocked" {
        panic!("连击达阈值应置 blocked，实际 {}", goal.status);
    }
    if goal.consecutive_empty_runs < 3 {
        panic!(
            "blocked 快照应保留连击计数，实际 {}",
            goal.consecutive_empty_runs
        );
    }
    let updates = rig.updates.snapshot();
    if !updates.iter().any(|g| g.status == "blocked") {
        panic!(
            "sink 应收到 blocked 快照，实际 {:?}",
            updates.iter().map(|g| g.status.clone()).collect::<Vec<_>>()
        );
    }

    // blocked 后完成轮不再续跑（零进展轮的 on_finished：记账 0 + 停链）
    let c = ctx("run-final", &goal_id, &session.to_string());
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "空转轮" })), 0)
        .await
    {
        panic!("on_finished 失败：{e}");
    }
    // 队列仍只有首轮 run（blocked 后无新轮入队）
    if rig.queue_runs().await.len() != 1 {
        panic!(
            "blocked 后不应续跑，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 7：+1 后有进展轮清零（不误伤）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn progress_resets_counter() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "有进展的目标", None).await;
    let goal_id = snap.goal_id.clone();

    let c = ctx("run-a", &goal_id, &session.to_string());
    if let Err(e) = rig.lifecycle.on_progress(&c, false).await {
        panic!("on_progress 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.consecutive_empty_runs != 1 {
        panic!("零进展轮连击应 +1，实际 {}", goal.consecutive_empty_runs);
    }
    // 有进展轮清零（换 run_id 模拟下一轮）
    let c = ctx("run-b", &goal_id, &session.to_string());
    if let Err(e) = rig.lifecycle.on_progress(&c, true).await {
        panic!("on_progress 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.consecutive_empty_runs != 0 {
        panic!(
            "有进展轮应清零（不误伤），实际 {}",
            goal.consecutive_empty_runs
        );
    }
    if goal.status != "active" {
        panic!("未达阈值应保持 active，实际 {}", goal.status);
    }
}

// ---------------------------------------------------------------------------
// 测试 8：模拟 on_finished 重放（同 usage 二次调用）→ tokens_used 不双计
// （commit 基线拦截 + 每 run 终态一次性处理）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_phase_accounting_replay_safe() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "重放安全目标", None).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-replay", &goal_id, &session.to_string());

    // 第一遍：轮内 usage 暂存 → 终态收尾记账 + 续跑
    if let Err(e) = rig.lifecycle.on_usage(&c, 100).await {
        panic!("on_usage 失败：{e}");
    }
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "完成" })), 100)
        .await
    {
        panic!("on_finished 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 100 {
        panic!("首次收尾应记账 100，实际 {}", goal.tokens_used);
    }
    // 队列：首轮 + 续跑轮
    if rig.queue_runs().await.len() != 2 {
        panic!(
            "完成轮应续跑一条新 run，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }

    // 重放（同 usage 二次调用）：不双计、不重复续跑
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "完成" })), 100)
        .await
    {
        panic!("重放调用不应报错：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 100 {
        panic!("重放不得双计（commit 基线拦截），实际 {}", goal.tokens_used);
    }
    if rig.queue_runs().await.len() != 2 {
        panic!(
            "重放不得重复续跑，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 9：审批停靠（on_approval_held 默认 pause 档）后 resume_goal →
// update active + pause_reason 清空 + 新 run 入队
// ---------------------------------------------------------------------------

#[tokio::test]
async fn resume_goal_reenqueues_after_pause() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "审批后恢复的目标", None).await;
    let goal_id = snap.goal_id.clone();

    // 模拟审批停靠回调（本任务默认 pause 档：置 paused 记原因 + 停靠前记账 0）
    let c = ctx("run-hold", &goal_id, &session.to_string());
    if let Err(e) = rig
        .lifecycle
        .on_approval_held(&c, vec!["fp-1".into()])
        .await
    {
        panic!("on_approval_held 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.status != "paused" {
        panic!("审批停靠应置 paused，实际 {}", goal.status);
    }
    if goal.pause_reason.as_deref().unwrap_or_default().is_empty() {
        panic!("审批停靠应记录触发原因");
    }
    let updates = rig.updates.snapshot();
    if !updates.iter().any(|g| g.status == "paused") {
        panic!("sink 应收到 paused 快照");
    }

    // resume_goal：解除暂停 + 续跑入队
    let resumed = match rig.lifecycle.resume_goal(uid(&goal_id)).await {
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
    let goal = rig.goal(&goal_id).await;
    if goal.pause_reason.is_some() {
        panic!(
            "resume 后落库 pause_reason 应清空，实际 {:?}",
            goal.pause_reason
        );
    }
    // 队列：首轮 + resume 续跑轮（首轮保持 Queued——测试不 claim）
    let runs = rig.queue_runs().await;
    if runs.len() != 2 {
        panic!("resume 应续跑恰一条新 run，实际队列 {} 条", runs.len());
    }
    let queued: Vec<_> = runs
        .iter()
        .filter(|r| {
            r.state == RunState::Queued
                && r.idempotency_key.as_deref() == Some(format!("goal:{goal_id}:2").as_str())
        })
        .collect();
    if queued.len() != 1 {
        panic!(
            "resume 续跑轮幂等键应为 goal:{{id}}:2，实际 {:?}",
            runs.iter()
                .map(|r| (r.state, r.idempotency_key.clone()))
                .collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 10：RunEnd::Cancelled → 记账但不续跑
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_round_accounts_usage_no_reenqueue() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "被取消的目标", None).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-cancel", &goal_id, &session.to_string());

    if let Err(e) = rig.lifecycle.on_usage(&c, 50).await {
        panic!("on_usage 失败：{e}");
    }
    if let Err(e) = rig.lifecycle.on_finished(&c, &RunEnd::Cancelled, 50).await {
        panic!("on_finished 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 50 {
        panic!("取消轮应记账本轮 usage，实际 {}", goal.tokens_used);
    }
    if goal.status != "active" {
        panic!("取消轮不应改状态，实际 {}", goal.status);
    }
    // 队列仍只有首轮 run（取消轮不续跑）
    if rig.queue_runs().await.len() != 1 {
        panic!(
            "取消轮不应续跑，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 13（Task 9 硬要求②）：resume 对 active 补 enqueue——死链恢复入口。
// 场景：goal active 但队列无任何未完结 run（on_finished 续跑入队失败的残局），
// resume_goal 必须补 enqueue 一轮；队列仍有在途 run 时 resume 不得双发。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn resume_active_dead_chain_reenqueues_run() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "死链恢复目标", None).await;
    let goal_id = snap.goal_id.clone();

    // 造死链：goal 保持 active，首轮 run 被 claim 后 finish(Completed) 模拟
    // "已消费但续跑入队失败"的残局——队列无 Queued/Running/Waiting
    //（finish 需 claim 后的有效 epoch，claim 空转 worker id 不影响断言）。
    let claimed = match rig
        .runs
        .claim(QUEUE, "dead-chain-sim", Duration::from_secs(5))
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => panic!("首轮 run 应可 claim"),
        Err(e) => panic!("claim 失败：{} {}", e.code, e.message),
    };
    if let Err(e) = rig
        .runs
        .finish(
            &claimed.record.run_id,
            claimed.epoch,
            adk_core::RunOutcome::Completed(json!({ "text": "dead" })),
        )
        .await
    {
        panic!("模拟首轮完成失败：{} {}", e.code, e.message);
    }
    let in_flight = rig.runs_in_state(RunState::Queued).await.len();
    if in_flight != 0 {
        panic!("死链前置：队列不应有 Queued run，实际 {in_flight} 条");
    }

    // resume_goal 对 active 死链补 enqueue
    let resumed = match rig.lifecycle.resume_goal(uid(&goal_id)).await {
        Ok(Some(s)) => s,
        Ok(None) => panic!("resume_goal 应命中既有 goal"),
        Err(e) => panic!("resume_goal 失败：{e}"),
    };
    if resumed.status != "active" {
        panic!("死链恢复不改状态，实际 {}", resumed.status);
    }
    let queued = rig.runs_in_state(RunState::Queued).await;
    if queued.len() != 1 {
        panic!(
            "active 死链 resume 必须补 enqueue 恰一轮，实际 Queued {} 条",
            queued.len()
        );
    }
    // 死链恢复轮：快照 run_seq 是补 enqueue 前的值（首轮=1），bump 后新轮幂等键 +1
    let expected_seq = resumed.run_seq + 1;
    let key = queued[0]
        .idempotency_key
        .clone()
        .unwrap_or_else(|| panic!("续跑轮幂等键应存在"));
    if key != format!("goal:{goal_id}:{expected_seq}") {
        panic!("死链恢复轮幂等键应为 goal:{{id}}:{expected_seq}，实际 {key}");
    }

    // 幂等回归：队列已有在途 run 时 resume 不得双发（重试安全的死链入口）
    match rig.lifecycle.resume_goal(uid(&goal_id)).await {
        Ok(Some(s)) => {
            if s.status != "active" {
                panic!("二次 resume 不改状态，实际 {}", s.status);
            }
        }
        Ok(None) => panic!("二次 resume 应命中既有 goal"),
        Err(e) => panic!("二次 resume 失败：{e}"),
    }
    let queued = rig.runs_in_state(RunState::Queued).await;
    if queued.len() != 1 {
        panic!(
            "在途 run 存在时二次 resume 不得双发，实际 Queued {} 条",
            queued.len()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 11：收尾记账 Err 回滚 finished 位（L2-1 修复）——account_usage 注入
// 失败后重试路径重放 on_finished，usage 最终累计成功不丢；成功后同 usage
// 重放仍被拦截（回滚不破坏既有重放安全语义）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn accounting_failure_rolls_back_finished_bit_for_retry() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "记账故障重试目标", None).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-acc-fail", &goal_id, &session.to_string());

    if let Err(e) = rig.lifecycle.on_usage(&c, 70).await {
        panic!("on_usage 失败：{e}");
    }
    // 注入 account_usage Err：BEFORE UPDATE 触发器 RAISE(ABORT) 让记账 UPDATE
    // 语句级失败并原子回滚（与 DB 瞬时故障同走 Err 出口且无半落库），注入后拆除恢复
    rig.raw_exec(
        "CREATE TRIGGER goal_update_fail BEFORE UPDATE ON goals \
         BEGIN SELECT RAISE(ABORT, 'injected accounting failure'); END",
        Vec::new(),
    )
    .await;
    if rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "故障轮" })), 70)
        .await
        .is_ok()
    {
        panic!("注入记账故障后 on_finished 应返回 Err");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 0 {
        panic!("记账失败时 usage 不应落库，实际 {}", goal.tokens_used);
    }

    // 拆除注入后重试（重试路径重放 on_finished）：回滚后的 finished 位
    // 不拦截重入，delta 相对未推进基线重算 → usage 最终累计成功不丢
    rig.raw_exec("DROP TRIGGER goal_update_fail", Vec::new())
        .await;
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "故障轮" })), 70)
        .await
    {
        panic!("重试路径 on_finished 不应报错：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 70 {
        panic!(
            "重试路径应补记本轮 usage=70（增量不丢），实际 {}",
            goal.tokens_used
        );
    }
    if goal.status != "active" {
        panic!("重试记账未触顶应保持 active，实际 {}", goal.status);
    }
    // 重试完整走通续跑判定：首轮 + 重试轮续跑
    if rig.queue_runs().await.len() != 2 {
        panic!(
            "重试收尾应完成续跑入队，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }

    // 成功后同 usage 重放仍被拦截（回滚修复不破坏既有重放安全）
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "故障轮" })), 70)
        .await
    {
        panic!("重放调用不应报错：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 70 {
        panic!("重放不得双计，实际 {}", goal.tokens_used);
    }
    if rig.queue_runs().await.len() != 2 {
        panic!(
            "重放不得重复续跑，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 12：token_budget ≤ 0 拒绝（L3-2 修复）——create 与 start_goal 双入口
// 一致 Invalid（零/负预算 goal 剩余预算恒 0，首轮即触顶 budget_limited 死链）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rejects_non_positive_token_budget() {
    let rig = Rig::new(Vec::new()).await;
    // store.create 入口：0 与负值均拒绝且报错指明字段
    for bad in [0, -5] {
        match rig
            .goals
            .create(rig.tenant, Uuid::now_v7(), "零预算目标", Some(bad))
            .await
        {
            Err(AppError::Invalid(msg)) => {
                if !msg.contains("token_budget") {
                    panic!("报错应指明 token_budget 约束，实际 {msg}");
                }
            }
            Ok(_) => panic!("token_budget={bad} 必须被拒绝"),
            Err(e) => panic!("应返回 Invalid 错误，实际 {e:?}"),
        }
    }
    // start_goal 入口：透传 create 校验；拒绝时不入队任何 run
    let session = Uuid::now_v7();
    match rig
        .lifecycle
        .start_goal(rig.tenant, USER, session, "零预算目标", Some(0))
        .await
    {
        Err(AppError::Invalid(msg)) => {
            if !msg.contains("token_budget") {
                panic!("start_goal 报错应指明 token_budget 约束，实际 {msg}");
            }
        }
        Ok(_) => panic!("start_goal token_budget=0 必须被拒绝"),
        Err(e) => panic!("应返回 Invalid 错误，实际 {e:?}"),
    }
    if !rig.queue_runs().await.is_empty() {
        panic!(
            "被拒绝的 start_goal 不应入队任何 run，实际 {} 条",
            rig.queue_runs().await.len()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 14（Task 4 轮簿清扫）：终态条目超 TTL 后由下一次 on_started 清扫移除
// ——TTL 即重放保护窗口：窗口内 on_finished 重放仍被 finished 位拦截（既有
// two_phase 语义回归）；窗口外迟到重放视为异常路径（旧条目已清，重新记账）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn books_sweep_after_ttl() {
    // 可拨动轮簿时钟（base+毫秒偏移，只前进——与真实时间单调性一致）
    let offset_ms = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let base = std::time::Instant::now();
    let off = offset_ms.clone();
    let clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync> = Arc::new(move || {
        base + std::time::Duration::from_millis(
            u64::try_from(off.load(std::sync::atomic::Ordering::SeqCst).max(0)).unwrap_or(0),
        )
    });
    let rig = Rig::new_with_book_clock(Vec::new(), clock).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "轮簿清扫目标", None).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-sweep", &goal_id, &session.to_string());

    // 第一遍收尾：记账 100 + 续跑入队（finished 置位 + 基线 commit 推进）
    if let Err(e) = rig.lifecycle.on_usage(&c, 100).await {
        panic!("on_usage 失败：{e}");
    }
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "完成" })), 100)
        .await
    {
        panic!("on_finished 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 100 {
        panic!("首次收尾应记账 100，实际 {}", goal.tokens_used);
    }
    if rig.queue_runs().await.len() != 2 {
        panic!(
            "完成轮应续跑一条新 run，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }

    // TTL 内重放拦截（清扫不得破坏重放保护——two_phase 语义回归）
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "完成" })), 100)
        .await
    {
        panic!("TTL 内重放调用不应报错：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 100 {
        panic!("TTL 内重放不得双计，实际 {}", goal.tokens_used);
    }
    if rig.queue_runs().await.len() != 2 {
        panic!(
            "TTL 内重放不得重复续跑，实际队列 {} 条",
            rig.queue_runs().await.len()
        );
    }

    // 拨针超 TTL（BOOK_TTL=10 分钟 → 拨 11 分钟）后下一次 on_started 触发清扫
    //（框架 requeue 走新 attempt 的 on_started 重置路径——清扫的驱动点）
    offset_ms.store(11 * 60 * 1000, std::sync::atomic::Ordering::SeqCst);
    if let Err(e) = rig.lifecycle.on_started(&c).await {
        panic!("on_started 失败：{e}");
    }
    // 清扫生效的可观察面：旧条目（finished 位）已移除，迟到重放不被拦截——
    // 异常路径语义：重新记账（delta 相对零基线重算）
    if let Err(e) = rig
        .lifecycle
        .on_finished(&c, &RunEnd::Completed(json!({ "text": "完成" })), 100)
        .await
    {
        panic!("窗口外迟到重放调用不应报错：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.tokens_used != 200 {
        panic!(
            "清扫后迟到重放应证明旧条目已移除（重新记账 → tokens_used=200），实际 {}",
            goal.tokens_used
        );
    }
    if rig.queue_runs().await.len() != 3 {
        panic!(
            "清扫后迟到重放应证明旧条目已移除（续跑再触发 → 队列 3 条），实际 {} 条",
            rig.queue_runs().await.len()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 15（Task 4 / triage ②-8）：blocked 解除路径专项——连击置 blocked 后
// resume_goal 解除（update active）+ 续跑轮入队（预算回落兜底复用 resume_goal
// 既有断言形态：无预算 goal 解除后恒 active）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn resume_blocked_goal_reenqueues() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "连击解除目标", None).await;
    let goal_id = snap.goal_id.clone();

    // 连击置 blocked（threshold=3：三轮零进展，测试 6 同款手工驱动形态）
    for round in 0..3 {
        let c = ctx(&format!("run-blk-{round}"), &goal_id, &session.to_string());
        if let Err(e) = rig.lifecycle.on_progress(&c, false).await {
            panic!("on_progress 失败：{e}");
        }
    }
    let goal = rig.goal(&goal_id).await;
    if goal.status != "blocked" {
        panic!("连击达阈值应置 blocked，实际 {}", goal.status);
    }
    if rig.queue_runs().await.len() != 1 {
        panic!(
            "blocked 前置：队列应只有首轮 run，实际 {} 条",
            rig.queue_runs().await.len()
        );
    }

    // resume_goal 解除 blocked：update active + 续跑轮入队（triage ②-8 专项）
    let resumed = match rig.lifecycle.resume_goal(uid(&goal_id)).await {
        Ok(Some(s)) => s,
        Ok(None) => panic!("resume_goal 应命中既有 goal"),
        Err(e) => panic!("resume_goal 失败：{e}"),
    };
    if resumed.status != "active" {
        panic!(
            "resume 后应 active（blocked 解除），实际 {}",
            resumed.status
        );
    }
    if resumed.pause_reason.is_some() {
        panic!(
            "blocked 无 pause_reason，resume 后也不应出现，实际 {:?}",
            resumed.pause_reason
        );
    }
    let goal = rig.goal(&goal_id).await;
    if goal.status != "active" {
        panic!("解除应落库 active，实际 {}", goal.status);
    }
    // 续跑轮：幂等键 goal:{{id}}:2（bump_run_seq 仅 active——解除后才可 bump）
    let runs = rig.queue_runs().await;
    let queued: Vec<_> = runs
        .iter()
        .filter(|r| {
            r.state == RunState::Queued
                && r.idempotency_key.as_deref() == Some(format!("goal:{goal_id}:2").as_str())
        })
        .collect();
    if queued.len() != 1 {
        panic!(
            "blocked 解除应续跑恰一条新 run（幂等键 goal:{{id}}:2），实际队列 {:?}",
            runs.iter()
                .map(|r| (r.state, r.idempotency_key.clone()))
                .collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 16（追加批 A）：GOAL_COMPLETE 显式完成协议——模型宣告完成置 complete
// 停链（无完成判据目标的空转循环根治：此前模型每轮回答"Complete — no action
// needed"类文本判不出完成 → 每轮续跑烧 token 到预算耗尽）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_complete_prefix_stops_chain() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "测试目标文本", None).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-done", &goal_id, &session.to_string());

    // 正常完成收尾：final text 以 GOAL_COMPLETE: 开头（模型宣告完成）
    if let Err(e) = rig.lifecycle.on_usage(&c, 30).await {
        panic!("on_usage 失败：{e}");
    }
    if let Err(e) = rig
        .lifecycle
        .on_finished(
            &c,
            &RunEnd::Completed(json!({ "text": "GOAL_COMPLETE: 目标已达成，无待办事项" })),
            30,
        )
        .await
    {
        panic!("on_finished 失败：{e}");
    }

    // goal 落 complete（终态冻结）+ 不再续跑入队（首轮 run 未 claim 仍在队列——
    // 手工回调形态无 worker，断言只锚定无新入队）
    let goal = rig.goal(&goal_id).await;
    if goal.status != "complete" {
        panic!("GOAL_COMPLETE 宣告后应落 complete，实际 {}", goal.status);
    }
    let queued = rig.runs_in_state(RunState::Queued).await;
    let extra = queued
        .iter()
        .filter(|r| r.idempotency_key.as_deref() != Some(format!("goal:{goal_id}:1").as_str()))
        .count();
    if extra != 0 {
        panic!("GOAL_COMPLETE 宣告后不应续跑入队，实际 {} 条新 run", extra);
    }
    // 推送面：complete 快照推送（GoalBar 收敛红条之外的正常终态）
    let updates = rig.updates.snapshot();
    if !updates.iter().any(|g| g.status == "complete") {
        panic!(
            "GOAL_COMPLETE 收尾应推送 complete 快照，实际 {:?}",
            updates.iter().map(|g| g.status.clone()).collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// 测试 16b（Q4 放宽）：GOAL_COMPLETE 检测的大小写/markdown 加粗变体——
// 纯函数锚（goal_complete_summary）+ 链路锚（**goal_complete:** 宣告置 complete）
// ---------------------------------------------------------------------------

#[test]
fn goal_complete_summary_detects_lenient_variants() {
    use goal::lifecycle::goal_complete_summary;
    // 标准形态
    assert_eq!(
        goal_complete_summary("GOAL_COMPLETE: 目标已达成"),
        Some("目标已达成")
    );
    // 纯前缀（无摘要）
    assert_eq!(goal_complete_summary("GOAL_COMPLETE:"), Some(""));
    // 小写变体
    assert_eq!(
        goal_complete_summary("goal_complete: 目标完成"),
        Some("目标完成")
    );
    // 加粗包裹（**GOAL_COMPLETE:** 开闭两侧）
    assert_eq!(
        goal_complete_summary("**GOAL_COMPLETE:** 目标已达成"),
        Some("目标已达成")
    );
    // 加粗 + 小写 + 前导空白组合
    assert_eq!(
        goal_complete_summary("  **goal_complete:** 完成"),
        Some("完成")
    );
    // 保守边界：非开头的提及不触发（正文锚定不外扩）
    assert_eq!(
        goal_complete_summary("结论：**GOAL_COMPLETE:** 非开头"),
        None
    );
    // 普通加粗正文（非协议）不误判
    assert_eq!(goal_complete_summary("**重要通知**：内容"), None);
    // 空文本/无关文本
    assert_eq!(goal_complete_summary(""), None);
    assert_eq!(goal_complete_summary("普通完成回答"), None);
}

#[tokio::test]
async fn goal_complete_bold_lowercase_variant_stops_chain() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "放宽变体宣告目标", None).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-done-variant", &goal_id, &session.to_string());

    if let Err(e) = rig.lifecycle.on_usage(&c, 10).await {
        panic!("on_usage 失败：{e}");
    }
    // 模型不守指令形态：加粗 + 小写前缀（Q4 放宽识别面）
    if let Err(e) = rig
        .lifecycle
        .on_finished(
            &c,
            &RunEnd::Completed(json!({ "text": "**goal_complete:** 变体宣告完成" })),
            10,
        )
        .await
    {
        panic!("on_finished 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.status != "complete" {
        panic!("加粗小写变体宣告后应落 complete，实际 {}", goal.status);
    }
}

// ---------------------------------------------------------------------------
// 测试 17（追加批 A）：GOAL_COMPLETE 协议句进续跑 prompt（纯函数锚）+
// 普通完成文本不触发停链（前缀判定收敛——只有协议前缀才置 complete）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn continuation_prompt_carries_complete_protocol() {
    let goal = snap_of(Some(100), 40);
    let prompt = continuation_prompt(&goal, None);
    if !prompt.contains("GOAL_COMPLETE:") {
        panic!("续跑 prompt 应携带 GOAL_COMPLETE 显式完成协议，实际 {prompt}");
    }
    // 普通文本提及 complete 不含前缀协议的原文锚（协议句以引号包裹前缀出现）
    if !prompt.contains("\"GOAL_COMPLETE:\"") {
        panic!("协议前缀应以引号原文形式出现，实际 {prompt}");
    }
}

// ---------------------------------------------------------------------------
// 测试 18（2026-12-20 对标批）：被中断回合逐项判定规则进续跑 prompt（纯函数锚）
// ——已完成部分逐项点名、在已有工作上续建、勿假设全部丢失
// ---------------------------------------------------------------------------

#[tokio::test]
async fn continuation_prompt_carries_interrupted_turn_rule() {
    let goal = snap_of(Some(100), 40);
    let prompt = continuation_prompt(&goal, None);
    if !prompt.contains("was interrupted") {
        panic!("续跑 prompt 应携带被中断回合判定规则，实际 {prompt}");
    }
    if !prompt.contains("itemize what it already") {
        panic!("应含逐项点名已完成部分锚点，实际 {prompt}");
    }
    if !prompt.contains("do not assume it was all lost") {
        panic!("应含勿假设全丢锚点，实际 {prompt}");
    }
}

#[tokio::test]
async fn ordinary_completion_text_does_not_stop_chain() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "持续推进的目标", None).await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-normal", &goal_id, &session.to_string());

    // 模型回答含 "complete" 字样但无 GOAL_COMPLETE: 前缀——照常续跑
    if let Err(e) = rig.lifecycle.on_usage(&c, 10).await {
        panic!("on_usage 失败：{e}");
    }
    if let Err(e) = rig
        .lifecycle
        .on_finished(
            &c,
            &RunEnd::Completed(json!({ "text": "All tasks complete — no action needed." })),
            10,
        )
        .await
    {
        panic!("on_finished 失败：{e}");
    }
    let goal = rig.goal(&goal_id).await;
    if goal.status != "active" {
        panic!("无协议前缀的完成文本不应停链，实际 {}", goal.status);
    }
    let queued = rig.runs_in_state(RunState::Queued).await;
    let next = queued
        .iter()
        .filter(|r| r.idempotency_key.as_deref() == Some(format!("goal:{goal_id}:2").as_str()))
        .count();
    if next != 1 {
        panic!("无协议前缀应照常续跑恰一条（goal:{{id}}:2），实际 {}", next);
    }
}

// ---------------------------------------------------------------------------
// 测试 18（后端联动批 3）：clear_goal 清除目标——行删除（含 complete 终态）
// + 在途轮 request_cancel（GoalBar 清除按钮后端）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn clear_goal_deletes_row_and_cancels_in_flight_runs() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig.start_goal(session, "待清除目标", None).await;
    let goal_id = snap.goal_id.clone();

    // 首轮 Queued 在途：清除后行消亡 + 在途轮带 cancel_requested
    let deleted = match rig.lifecycle.clear_goal(rig.tenant, session).await {
        Ok(d) => d,
        Err(e) => panic!("clear_goal 失败：{e}"),
    };
    let deleted = deleted.unwrap_or_else(|| panic!("clear_goal 应返回被删快照"));
    if deleted.goal_id != goal_id {
        panic!("被删快照应同 goal，实际 {}", deleted.goal_id);
    }
    // 行消亡（GET 归空——前端"未设置"语义）
    let gone = rig.goals.get(uid(&goal_id)).await.unwrap_or_default();
    if gone.is_some() {
        panic!("清除后 goal 行应消亡");
    }
    // 在途轮取消收敛（store 语义：Queued/Waiting 直接置 cancelled 终态——claim
    // 短路；Running 置 cancel_requested 由心跳感知 → finish(Cancelled) 记账收尾）
    let runs = rig.queue_runs().await;
    if runs.is_empty() {
        panic!("首轮 run 应仍在（取消非删除——终态记账面保留）");
    }
    let pending = runs
        .iter()
        .filter(|r| r.state == RunState::Queued || r.state == RunState::Waiting)
        .count();
    if pending != 0 {
        panic!(
            "在途轮应全部取消收敛（cancelled 终态或 cancel_requested 标记），实际 {:?}",
            runs.iter()
                .map(|r| (r.state, r.cancel_requested))
                .collect::<Vec<_>>()
        );
    }
    // 幂等：重复清除 Ok(None)
    let again = rig.lifecycle.clear_goal(rig.tenant, session).await;
    match again {
        Ok(None) => {}
        other => panic!("重复清除应幂等 None，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 18（评审 I-3）：GOAL_COMPLETE 置 complete 的 store Err 分支不停链——
// fall through 续跑入队（下轮模型再宣告重试置 complete），store 瞬时故障不产生
// active 无排队轮死链。Err 注入：BEFORE UPDATE OF objective 触发器 RAISE(ABORT)
// ——SQLite UPDATE OF 语义按 SET 列表命中：update 语句恒 SET objective → Err；
// account_usage/bump_run_seq/record_run_outcome 的 SET 不含该列 → 全链其余写
// 正常（精准只断 update 一环；DROP COLUMN 不可用——RETURNING {COLS} 全列投影
// 会连带打断 account_usage）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_complete_store_error_falls_through_to_continuation() {
    let rig = Rig::new(Vec::new()).await;
    let session = Uuid::now_v7();
    let snap = rig
        .start_goal(session, "Err 注入下的完成宣告目标", None)
        .await;
    let goal_id = snap.goal_id.clone();
    let c = ctx("run-err-complete", &goal_id, &session.to_string());

    // 精准故障注入：仅 update 一环 Err（其 SET 列表含 objective）。
    // execute_unprepared 直发 DDL（execute_raw 的 prepare 路径对触发器体内分号
    // 不落库——sqlite_master 诊断实证）
    if rig
        .db
        .conn()
        .execute_unprepared(
            "CREATE TRIGGER goal_update_err_inject BEFORE UPDATE OF objective ON goals \
             BEGIN SELECT RAISE(ABORT, 'inject: update err'); END;",
        )
        .await
        .is_err()
    {
        panic!("注入触发器创建失败");
    }
    // 注入自检：触发器在位 + SET objective 形态必 Err、记账形态必通过
    let trig: Option<Option<String>> = rig
        .db
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND name = 'goal_update_err_inject'",
        ))
        .await
        .ok()
        .and_then(|r| r.and_then(|row| row.try_get("", "name").ok()));
    if trig.flatten().is_none() {
        panic!("注入触发器不在位（sqlite_master 无 goal_update_err_inject）");
    }
    let probe_update = rig
        .db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "UPDATE goals SET objective = objective WHERE goal_id = ?",
            vec![sea_orm::Value::Uuid(Some(uid(&goal_id)))],
        ))
        .await;
    if probe_update.is_ok() {
        panic!("注入触发器未生效：SET objective 形态语句应 Err");
    }
    let probe_accounting = rig
        .db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "UPDATE goals SET tokens_used = tokens_used, updated_at = updated_at \
             WHERE goal_id = ?",
            vec![sea_orm::Value::Uuid(Some(uid(&goal_id)))],
        ))
        .await;
    if probe_accounting.is_err() {
        panic!("注入越界：记账形态语句不应 Err");
    }

    // 模型宣告完成：on_finished 内 account_usage 成功 → update Err → fall through
    if let Err(e) = rig.lifecycle.on_usage(&c, 30).await {
        panic!("on_usage 失败：{e}");
    }
    if let Err(e) = rig
        .lifecycle
        .on_finished(
            &c,
            &RunEnd::Completed(json!({ "text": "GOAL_COMPLETE: 已完成（首次宣告遇 store 故障）" })),
            30,
        )
        .await
    {
        panic!("on_finished 失败：{e}");
    }

    // 核心：Err 不停链——续跑轮已入队（幂等键 goal:{id}:2），active 无排队轮死链
    // 不复现
    let runs = rig.queue_runs().await;
    let next: Vec<_> = runs
        .iter()
        .filter(|r| {
            r.state == RunState::Queued
                && r.idempotency_key.as_deref() == Some(format!("goal:{goal_id}:2").as_str())
        })
        .collect();
    if next.len() != 1 {
        panic!(
            "update Err 后应 fall through 续跑恰入队 goal:{{id}}:2 一条，实际 {:?}",
            runs.iter()
                .map(|r| (r.state, r.idempotency_key.clone()))
                .collect::<Vec<_>>()
        );
    }
    // goal 未被置 complete（update 已 Err）——仍 active（raw SQL 直读：get 投影
    // 列清单含被 drop 列，改走列名直查）
    let row = rig
        .db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT status FROM goals WHERE goal_id = ?",
            vec![sea_orm::Value::Uuid(Some(uid(&goal_id)))],
        ))
        .await;
    let status: Option<i16> = match row {
        Ok(Some(r)) => r.try_get("", "status").unwrap_or_default(),
        _ => None,
    };
    if status != Some(1) {
        panic!("update Err 后 goal 应保持 active（未置 complete），实际 {status:?}");
    }
    // 推送面：无 complete 快照（置 complete 未成功）；fall-through 尾部 emit 的
    // 是 active 快照（续跑进行时语义）
    let updates = rig.updates.snapshot();
    if updates.iter().any(|g| g.status == "complete") {
        panic!("update Err 后不应推送 complete 快照");
    }
}
