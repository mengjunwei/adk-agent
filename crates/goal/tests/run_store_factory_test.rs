//! run store 工厂与 DurableRunStore 装配挂点测试（Task 5）。
//!
//! 覆盖三面：
//! 1. 工厂连接与 adk_runs 迁移（trait 面 enqueue/get 往返）；
//! 2. build_runner 挂点装配面（`durable_runs` 缺省 None 不挂 / Some 构造成功；
//!    request_cancel 位可经 store 读出——interrupt 直通语义由 adk 内建不重复测）；
//! 3. 双池并发写结论（§12.6）：同一 SQLite 文件上 sea_orm 池（goals 表 UPDATE）
//!    与 SqliteRunStore sqlx 池（adk_runs enqueue）交错并发各 50 次，全部成功
//!    无 busy 冲突错误——solo 独立文件裁决的结论落点。
//!
//! 断言形态纪律：panic! 宏 / is_ok / is_err，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, NewRun, RunState};
use adk_model::{ScriptedLlm, ScriptedResponse};
use goal::run_store_factory::{RunStoreKind, connect_run_store};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value};
use serde_json::json;
use uuid::Uuid;

/// 临时 SQLite 独立文件 URL（Windows 反斜杠会破坏 sqlite URL 解析，统一转正斜杠）。
fn temp_file_url(tag: &str) -> String {
    let file =
        std::env::temp_dir().join(format!("goal-factory-{tag}-{}.db", Uuid::now_v7().simple()));
    format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    )
}

/// 测试固定租户/属主（双池测试 seed 父行用）。
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const USER: &str = "22222222-2222-2222-2222-222222222222";
/// 默认团队（会话归属域；sessions.team_id NOT NULL FK→teams）。
const PROJECT: &str = "70000000-0000-7000-8000-000000000001";
const TEAM: &str = "33333333-3333-3333-3333-333333333333";
const TS: &str = "2026-12-06T00:00:00Z";

/// 字符串转 Uuid（测试常量恒合法；失败返回 nil uuid 让后续断言可见地失败）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// seed 一条 goal 业务行（父行链 tenants → users → sessions → goals），
/// 供双池并发测试的 sea_orm 侧 UPDATE 目标；返回 goal_id。
async fn seed_goal_row(conn: &sea_orm::DatabaseConnection, session: Uuid) -> Uuid {
    let tenant = uid(TENANT);
    let user = uid(USER);
    let goal_id = Uuid::now_v7();
    let stmts = [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                Value::Uuid(Some(tenant)),
                Value::String(Some("dual-pool-test".into())),
                Value::String(Some(TS.into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                Value::Uuid(Some(user)),
                Value::String(Some("dual-pool-tester".into())),
                Value::String(Some("hash".into())),
                Value::String(Some("双池测试用户".into())),
                Value::String(Some(TS.into())),
            ],
        ),
        (
            // 会话自组织基座迁移起归属团队：teams.created_by FK→users，置于 users 后
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(tenant)),
                Value::String(Some("默认团队".into())),
                Value::Uuid(Some(user)),
                Value::String(Some(TS.into())),
            ],
        ),
        (
            // 默认项目行（sessions.project_id 必选语义 FK 父行——NOT EXISTS 幂等）
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
             created_at, updated_at) \
             VALUES (?, ?, ?, '默认项目', NULL, ?, ?, ?)",
            vec![
                Value::Uuid(Some(uid(PROJECT))),
                Value::Uuid(Some(tenant)),
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(user)),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
            ],
        ),
        (
            // 供应商行（sessions.provider_id 必选语义 FK 父行）
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES (?, ?, ?, 'factory-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                Value::Uuid(Some(uid("factory-provider"))),
                Value::Uuid(Some(tenant)),
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(user)),
            ],
        ),
        (
            "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, source, last_active_at, created_at, updated_at, project_id, provider_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, (SELECT p.id FROM projects p WHERE p.team_id = ? AND p.name = '默认项目'), \
             (SELECT lp.id FROM llm_providers lp WHERE lp.team_id = ? AND lp.name = 'factory-provider'))",
            vec![
                Value::Uuid(Some(session)),
                Value::Uuid(Some(tenant)),
                Value::Uuid(Some(user)),
                Value::Uuid(Some(uid(TEAM))),
                Value::SmallInt(Some(2)), // VISIBILITY_PRIVATE
                Value::SmallInt(Some(1)),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(uid(TEAM))),
            ],
        ),
        (
            "INSERT INTO goals (goal_id, tenant_id, session_id, objective, status, pause_reason, \
             token_budget, tokens_used, run_seq, consecutive_empty_runs, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 1, NULL, 1000, 0, 0, 0, ?, ?)",
            vec![
                Value::Uuid(Some(goal_id)),
                Value::Uuid(Some(tenant)),
                Value::Uuid(Some(session)),
                Value::String(Some("双池并发写目标行".into())),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
            ],
        ),
    ];
    for (sql, values) in stmts {
        let result = conn
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                sql,
                values,
            ))
            .await;
        if let Err(e) = result {
            panic!("seed goal 行失败：{e}");
        }
    }
    goal_id
}

/// 构造一次装配输入（CompactionConfig 传 None 走 runner 兜底；durable_runs 透传挂点）。
fn make_ctx(
    llm: Arc<dyn Llm>,
    durable_runs: Option<Arc<dyn adk_core::DurableRunStore>>,
) -> agent::AgentBuildContext {
    agent::AgentBuildContext {
        thinking_effort: None,
        vision: true,
        pre_model_guard: None,
        app_name: "factory-app".into(),
        agent_name: "root".into(),
        instruction: "你是助手".into(),
        model: llm,
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs,
        // 记忆挂点（[memory] 域）：本测试不装配，恒 None（零泄漏缺省）
        memory: None,
        // 反思注入挂点（[retry_reflect] 域）：本测试不装配，恒 None（kill switch 缺省）
        retry_reflect: None,
    }
}

// ---------------------------------------------------------------------------
// 测试 1：工厂连接与迁移（trait 面可用——enqueue/get 往返）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sqlite_factory_connect_and_migrate() {
    let url = temp_file_url("connect");
    let store = match connect_run_store(&url, RunStoreKind::Sqlite).await {
        Ok(s) => s,
        Err(e) => panic!("工厂连接临时文件失败：{e:?}"),
    };
    let run = NewRun::new(
        "goals",
        "factory-app",
        "user-1",
        "root",
        json!({ "text": "第一问" }),
    );
    let run_id = match store.enqueue(run).await {
        Ok(enq) => match enq.record() {
            Some(rec) => rec.run_id.clone(),
            None => panic!("无并发键的入队不应被拒绝"),
        },
        Err(e) => panic!("enqueue 失败（adk_runs 迁移应已由工厂执行）：{e:?}"),
    };
    match store.get(&run_id).await {
        Ok(Some(rec)) => {
            if rec.state != RunState::Queued {
                panic!("新入队 run 应为 Queued，实际 {:?}", rec.state);
            }
        }
        Ok(None) => panic!("get 未读到刚入队的 run {run_id}"),
        Err(e) => panic!("get 失败：{e:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 2：build_runner 挂点装配面（Some 构造成功 / None 缺省不挂亦构造成功）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn runner_with_durable_store_interrupt_cancels_run() {
    let url = temp_file_url("runner");
    let store = match connect_run_store(&url, RunStoreKind::Sqlite).await {
        Ok(s) => s,
        Err(e) => panic!("工厂连接失败：{e:?}"),
    };
    let llm: Arc<dyn Llm> = Arc::new(ScriptedLlm::new(
        "factory-llm",
        [ScriptedResponse::text("答")],
    ));
    let sessions = Arc::new(adk_session::InMemorySessionService::default());

    // 装配面锁定①：AgentBuildContext.durable_runs = Some → build_runner 成功（挂点生效）
    let agent = match agent::build_agent(make_ctx(llm.clone(), None)).await {
        Ok(a) => a,
        Err(e) => panic!("build_agent 失败：{e}"),
    };
    let runner_with_store = agent::build_runner(
        Arc::new(agent),
        sessions.clone(),
        make_ctx(llm.clone(), Some(store.clone())),
    )
    .await;
    if let Err(e) = runner_with_store {
        panic!("带 durable store 的 build_runner 应成功：{e}");
    }

    // 装配面锁定②：durable_runs 缺省 None → 不挂，构造同样成功（attended 路径语义不变）
    let agent2 = match agent::build_agent(make_ctx(llm.clone(), None)).await {
        Ok(a) => a,
        Err(e) => panic!("build_agent 失败：{e}"),
    };
    let runner_plain = agent::build_runner(Arc::new(agent2), sessions, make_ctx(llm, None)).await;
    if let Err(e) = runner_plain {
        panic!("缺省（None）的 build_runner 应成功：{e}");
    }

    // request_cancel 可经 trait 面触达并持久（用户在线 cancel 打断无人值守轮的前置：
    // Runner::interrupt 直通 request_cancel 的语义由 adk 内建，装配面只锁 store 可达）。
    // 上游语义（adk-session run_store.rs REQUEST_CANCEL）：Queued/Waiting run 直接置
    // Cancelled 终态；cancel_requested 位仅 Running 态保留（worker 心跳感知）——
    // 此处 run 未被认领，断言 Cancelled 终态。
    let run = NewRun::new(
        "goals",
        "factory-app",
        "user-1",
        "root",
        json!({ "text": "待取消" }),
    );
    let run_id = match store.enqueue(run).await {
        Ok(enq) => match enq.record() {
            Some(rec) => rec.run_id.clone(),
            None => panic!("入队被拒绝，不应发生"),
        },
        Err(e) => panic!("enqueue 失败：{e:?}"),
    };
    if let Err(e) = store.request_cancel(&run_id).await {
        panic!("request_cancel 失败：{e:?}");
    }
    match store.get(&run_id).await {
        Ok(Some(rec)) => {
            if rec.state != RunState::Cancelled {
                panic!(
                    "未认领 run 被 request_cancel 后应为 Cancelled 终态，实际 {:?}",
                    rec.state
                );
            }
        }
        Ok(None) => panic!("run 应存在"),
        Err(e) => panic!("get 失败：{e:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试 3：双池并发写结论（§12.6 落点）——同一 SQLite 文件上 sea_orm 池与
// SqliteRunStore sqlx 池交错并发各 50 次，全部成功无 busy 冲突
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dual_pool_concurrent_writes_no_busy_failure() {
    // 同一临时文件：sea_orm 业务池（db-core 装配形态：WAL + busy_timeout=5000）
    // 与 SqliteRunStore sqlx 池（sqlx 默认 busy_timeout=5s）各自连接。
    let file = std::env::temp_dir().join(format!("goal-dual-pool-{}.db", Uuid::now_v7().simple()));
    let path = file.to_string_lossy().replace('\\', "/");
    let dsn = format!("sqlite:///{path}?mode=rwc");
    let cfg = config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: dsn.clone(),
    };
    let db = match db_core::Database::connect(&cfg).await {
        Ok(db) => db,
        Err(e) => panic!("sea_orm 业务池连接失败：{e:?}"),
    };
    if let Err(e) = db_migration::migrate(&db).await {
        panic!("业务库迁移失败：{e:?}");
    }
    let runs = match connect_run_store(&dsn, RunStoreKind::Sqlite).await {
        Ok(s) => s,
        Err(e) => panic!("run store 工厂连接失败：{e:?}"),
    };
    let goal_id = seed_goal_row(db.conn(), Uuid::now_v7()).await;

    // 50×2 交错并发：sea_orm 写池 UPDATE goals.tokens_used × 50 + sqlx 池 enqueue × 50
    // （两侧错误统一字符串化，收割臂同型判定）
    const ROUNDS: u64 = 50;
    let mut handles = Vec::new();
    for i in 0..ROUNDS {
        let db = db.clone();
        handles.push(tokio::spawn(async move {
            match db
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "UPDATE goals SET tokens_used = tokens_used + 1 WHERE goal_id = ?",
                    vec![Value::Uuid(Some(goal_id))],
                ))
                .await
            {
                Ok(_) => Ok(()),
                Err(e) => Err(format!("goals UPDATE 失败：{e}")),
            }
        }));
        let runs = runs.clone();
        handles.push(tokio::spawn(async move {
            match runs
                .enqueue(NewRun::new(
                    "goals",
                    "dual-pool",
                    "user-1",
                    "root",
                    json!({ "seq": i }),
                ))
                .await
            {
                Ok(_) => Ok(()),
                Err(e) => Err(format!("adk_runs enqueue 失败：{e:?}")),
            }
        }));
    }
    // 收割：任一 Err（含 SQLITE_BUSY）即结论失败；busy 语义以错误信息含 "busy" 显式区分
    for handle in handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                if msg.to_lowercase().contains("busy") {
                    panic!("双池并发出现 busy 冲突（§12.6 结论被推翻）：{msg}");
                }
                panic!("双池并发写失败：{msg}");
            }
            Err(e) => panic!("并发任务 join 失败：{e}"),
        }
    }
    // 业务侧记账落库校验：50 次 UPDATE 后 tokens_used 应恰为 50（无丢写）
    let row = db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT tokens_used FROM goals WHERE goal_id = ?",
            vec![Value::Uuid(Some(goal_id))],
        ))
        .await;
    match row {
        Ok(Some(r)) => {
            let tokens_used = r.try_get::<i64>("", "tokens_used").unwrap_or_default();
            if tokens_used != ROUNDS as i64 {
                panic!("goals 记账应有 {ROUNDS} 次落库，实际 {tokens_used}");
            }
        }
        Ok(None) => panic!("goal 行应存在"),
        Err(e) => panic!("读回 tokens_used 失败：{e}"),
    }
}
