//! RunActivityHook 契约测试（subagent P3 Task 3 第二段）：RAII 守卫的注册/注销
//! 序列——正常完成轮 [active, inactive] 且 session_id 一致；执行中 shutdown 的
//! Abandoned 路径仍注销（Drop 零遗漏）。断言形态纪律：panic! 宏，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    ActionLedger, DurableRunStore, InMemoryActionLedger, Llm, NewRun, Tool, ToolContext,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use goal::{GoalWorker, GoalWorkerConfig};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// 慢工具（30ms 延迟——完成轮用；Abandoned 测试另配挂起工具）。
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

/// 挂起工具：长睡眠不返回（Abandoned 测试——流等待工具期间 shutdown 触发）。
struct HangingTool;

#[async_trait::async_trait]
impl Tool for HangingTool {
    fn name(&self) -> &str {
        "hanging_tool"
    }
    fn description(&self) -> &str {
        "测试挂起工具：长睡眠不返回"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(json!({ "ok": true }))
    }
}

/// hook 调用记录：(session_id, active?)。
type HookLog = std::sync::Mutex<Vec<(String, bool)>>;

#[derive(Default)]
struct RecordingHook {
    calls: HookLog,
}

impl goal::RunActivityHook for RecordingHook {
    fn on_run_active(&self, session_id: &str, _source: Option<&str>, _runner: Arc<Runner>) {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((session_id.to_string(), true));
    }
    fn on_run_inactive(&self, session_id: &str) {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((session_id.to_string(), false));
    }
}

/// 临时文件 SqliteRunStore（approval_mode_test 同款形态）。
async fn sqlite_runs() -> Arc<SqliteRunStore> {
    let file = std::env::temp_dir().join(format!("hook-wk-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let store = SqliteRunStore::new(&url)
        .await
        .unwrap_or_else(|e| panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message));
    store
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("adk_runs 迁移失败：{} {}", e.code, e.message));
    Arc::new(store)
}

/// 会话服务夹具（DbSessionService + test_sqlite 业务库）。
async fn sessions_fixture() -> Arc<session_store::DbSessionService> {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let root = std::env::temp_dir().join(format!("hook-wk-ss-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("临时目录创建失败：{e:?}"));
    let store = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("对象存储构造失败：{e}"));
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    seed_identity(&db).await;
    Arc::new(session_store::DbSessionService::new(db, transcript))
}

/// worker 夹具：工厂（工具集可变）+ cfg（activity_hook 注入）。
fn make_worker(
    runs: &Arc<SqliteRunStore>,
    sessions: &Arc<session_store::DbSessionService>,
    llm: &Arc<ScriptedLlm>,
    tools: Vec<Arc<dyn Tool>>,
    hook: Arc<RecordingHook>,
) -> GoalWorker {
    let factory: Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> = {
        let runs = runs.clone();
        let sessions = sessions.clone();
        let llm = llm.clone();
        let tools = tools.clone();
        Arc::new(move || {
            let ledger: Arc<dyn ActionLedger> = Arc::new(InMemoryActionLedger::new());
            let mut builder = adk_agent::LlmAgentBuilder::new("hook-agent")
                .description("hook 契约测试 agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .max_iterations(4)
                .tool_timeout(Duration::from_secs(10));
            for t in &tools {
                builder = builder.tool(t.clone());
            }
            let agent = builder
                .build()
                .map_err(|e| util::AppError::Internal(format!("agent 构造失败：{}", e.message)))?;
            let runner = Runner::builder()
                .app_name("hook-test-app")
                .agent(Arc::new(agent))
                .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
                .durable_run_store(runs.clone() as Arc<dyn DurableRunStore>)
                .action_ledger(ledger)
                .build()
                .map_err(|e| util::AppError::Internal(format!("Runner 构造失败：{}", e.message)))?;
            Ok(runner)
        })
    };
    let cfg = GoalWorkerConfig {
        queue: "tasks".into(),
        worker_id: "hook-test-worker".into(),
        lease_ttl: Duration::from_secs(30),
        poll_interval: Duration::from_millis(20),
        heartbeat_interval: Duration::from_secs(10),
        max_attempts: 2,
        empty_run_blocked_threshold: 3,
        run_budget: config::GoalRunBudget::default(),
        target: "hook-agent".into(),
        wait_until_secs: None,
        activity_hook: Some(hook),
        event_forwarder: None,
        approval_service: None,
        audit: None,
        verify_every_rounds: 0, // F1 goal 校验轮（0 = 禁用——测试既有行为）
    };
    GoalWorker::new(
        runs.clone() as Arc<dyn DurableRunStore>,
        sessions.clone() as Arc<dyn adk_session::SessionService>,
        Arc::new(goal::FactoryRunnerProvider(move || factory())),
        Arc::new(NoopSink),
        cfg,
    )
    .unwrap_or_else(|e| panic!("GoalWorker 构造失败：{e}"))
}

/// no-op sink（hook 契约测试不关心记账/分派——五回调空实现）。
struct NoopSink;

#[async_trait::async_trait]
impl goal::RunOutcomeSink for NoopSink {
    async fn on_started(&self, _ctx: &goal::RunContext) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_usage(&self, _ctx: &goal::RunContext, _total_tokens: i64) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_progress(
        &self,
        _ctx: &goal::RunContext,
        _made_progress: bool,
    ) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_approval_held(
        &self,
        _ctx: &goal::RunContext,
        _fingerprints: Vec<String>,
    ) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_finished(
        &self,
        _ctx: &goal::RunContext,
        _end: &goal::RunEnd,
        _usage: i64,
    ) -> util::AppResult<()> {
        Ok(())
    }
}

/// 固定身份 UUID（FK 父行 tenants/users 由 `seed_identity` 预置——每次测试独立
/// test_sqlite，固定值不跨测试冲突）。
const HOOK_TENANT: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const HOOK_USER: &str = "1a2b3c4d-5e6f-4a5b-8c9d-0e1f2a3b4c5d";
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const HOOK_TEAM: &str = "2b3c4d5e-6f7a-4b8c-9d0e-1f2a3b4c5d6e";

/// seed 身份父行（ensure_session 的 sessions 外键依赖；裸 SQL 形态——
/// approval_mode_test seed_tenant_user 同款，goal 测试面不依赖 db-entities）。
async fn seed_identity(db: &db_core::Database) {
    let tenant =
        uuid::Uuid::parse_str(HOOK_TENANT).unwrap_or_else(|e| panic!("身份 UUID 非法: {e}"));
    let owner = uuid::Uuid::parse_str(HOOK_USER).unwrap_or_else(|e| panic!("身份 UUID 非法: {e}"));
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("hook-test-tenant".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("hook-test-user".into())),
                sea_orm::Value::String(Some("test-hash".into())),
                sea_orm::Value::String(Some("hook 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：fallback_team 需要租户已有未归档 teams 行
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::parse_str(HOOK_TEAM).unwrap_or_default())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("默认团队".into())),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 供应商行（sessions.provider_id 必选语义 FK 父行）
        (
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES (?, ?, ?, 'hook-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(uuid::Uuid::parse_str(HOOK_TEAM).unwrap_or_default())),
                sea_orm::Value::Uuid(Some(owner)),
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
            panic!("身份父行 seed 失败");
        }
    }
}

/// 入队一条带会话绑定的 goal run（默认队列 tasks；app_name/user_id 需 UUID
/// 形态——worker ensure_session 经 DbSessionService create 会话行，租约/租户
/// 外键按 UUID 解析，身份父行由 `seed_identity` 预置）。
async fn enqueue_run(runs: &SqliteRunStore, session: &str, text: &str) {
    let run = NewRun::new(
        "tasks",
        HOOK_TENANT,
        HOOK_USER,
        "hook-agent",
        json!({ "text": text }),
    )
    .with_session_id(session.to_string())
    .with_concurrency_key(format!("session:{session}"), adk_core::OnConflict::Enqueue);
    runs.enqueue(run)
        .await
        .unwrap_or_else(|e| panic!("enqueue 失败：{} {}", e.code, e.message));
}

/// 用例 1：正常完成轮——hook 序列恰 [active, inactive] 且 session_id 一致
///（RAII 守卫两臂配对）。
#[tokio::test]
async fn activity_hook_active_and_inactive_fired() {
    let runs = sqlite_runs().await;
    let sessions = sessions_fixture().await;
    let waker = Arc::new(RecordingHook::default());
    let llm = Arc::new(ScriptedLlm::new(
        "hook-llm",
        [
            ScriptedResponse::function_call("slow_tool", json!({ "x": 1 })),
            ScriptedResponse::text("完成"),
        ],
    ));
    let worker = make_worker(
        &runs,
        &sessions,
        &llm,
        vec![Arc::new(SlowTool)],
        waker.clone(),
    );
    let session = Uuid::now_v7();
    enqueue_run(&runs, &session.to_string(), "正常轮").await;

    match worker.claim_once(&CancellationToken::new()).await {
        Ok(true) => {}
        Ok(false) => panic!("run 应被 claim 执行"),
        Err(e) => panic!("claim_once 失败：{e:?}"),
    }

    let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(
        calls.len(),
        2,
        "hook 应恰 [active, inactive] 两臂，实际 {calls:?}"
    );
    assert_eq!(calls[0], (session.to_string(), true), "先 active");
    assert_eq!(calls[1], (session.to_string(), false), "后 inactive");
    assert_eq!(calls[0].0, calls[1].0, "两臂 session_id 一致");
}

/// 用例 2：执行中 shutdown → Abandoned 路径仍注销（RAII Drop 零遗漏——挂起工具
/// 期间 token.cancel 触发流中断，守卫 Drop 在 return 时触发）。
#[tokio::test]
async fn activity_hook_inactive_on_abandoned() {
    let runs = sqlite_runs().await;
    let sessions = sessions_fixture().await;
    let waker = Arc::new(RecordingHook::default());
    let llm = Arc::new(ScriptedLlm::new(
        "hook-llm-abandon",
        [ScriptedResponse::function_call("hanging_tool", json!({}))],
    ));
    let worker = make_worker(
        &runs,
        &sessions,
        &llm,
        vec![Arc::new(HangingTool)],
        waker.clone(),
    );
    let session = Uuid::now_v7();
    enqueue_run(&runs, &session.to_string(), "弃置轮").await;

    // claim 后台执行（流等待挂起工具）→ 300ms 后 shutdown → Abandoned 臂
    let token = CancellationToken::new();
    let worker_token = token.clone();
    let worker_task = tokio::spawn(async move { worker.claim_once(&worker_token).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    token.cancel();
    let claimed = tokio::time::timeout(Duration::from_secs(5), worker_task)
        .await
        .unwrap_or_else(|_| panic!("Abandoned 后 claim_once 应退出"))
        .unwrap_or_else(|e| panic!("任务 join 失败: {e}"));
    // claim_once 返回 bool（Abandoned 臂=已执行=true）——弃置语义断言在 hook 记录
    if let Ok(false) = claimed {
        panic!("弃置轮应记为已执行（claim 成功）");
    }

    let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        calls.iter().any(|(_, active)| !active),
        "Abandoned 路径必须触发 on_run_inactive（Drop 零遗漏），实际 {calls:?}"
    );
}
