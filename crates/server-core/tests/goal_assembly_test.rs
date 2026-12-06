//! goal 装配接线测试（Task 9）：disabled 全链零装配（capabilities 无 goal）/
//! enabled serve 上报能力位（生产工厂经 DB 模型行解析）/ enabled 函数级装配
//! worker 排空入队轮 + GoalUpdated 经 bus 可订阅（等价路径断言）。
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{DurableRunStore, Llm, RunFilter};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use config::{GoalRunBudget, GoalSection};
use sea_orm::{ActiveModelTrait, Set};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 夹具辅助
// ---------------------------------------------------------------------------

fn solo_cfg(dsn: String, goal: Option<GoalSection>) -> config::AppConfig {
    let mut cfg = config::AppConfig::default();
    cfg.server.listen = "127.0.0.1:0".into();
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    });
    cfg.goal = goal;
    cfg
}

/// 独立临时文件库 DSN（先行造数与 serve 共用同一文件——default_tenant 解析锚点）。
fn temp_dsn(tag: &str) -> String {
    let dir = std::env::temp_dir().join(format!("adk-goal-asm-{tag}-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    format!(
        "sqlite://{}/data.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    )
}

fn goal_enabled_section() -> GoalSection {
    GoalSection {
        enabled: true,
        queue: "goal-asm-q".into(),
        workers: 1,
        lease_ttl_secs: 5,
        poll_interval_ms: 50,
        heartbeat_interval_secs: 1,
        max_attempts: 3,
        approval_mode: config::GoalApprovalMode::Pause,
        wait_expires_secs: 3600,
        run_budget: GoalRunBudget::default(),
        empty_run_blocked_threshold: 3,
    }
}

async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .ok()
        .unwrap_or_else(|| panic!("连接失败"));
    let req = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
    tokio::io::AsyncWriteExt::write_all(&mut stream, req.as_bytes())
        .await
        .ok();
    let mut buf = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut buf)
        .await
        .ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

/// 版式拷贝 serve_test 的 env 惯例（edition 2024 起 env 变更为 unsafe）。
#[allow(unsafe_code)]
fn set_env(k: &str, v: &str) {
    // SAFETY：测试进程内各用例独立进程段串行假设成立，无并发读取同键
    unsafe { std::env::set_var(k, v) }
}

/// run store 数据目录指到临时位置（ADK_DATA_DIR 未设时生产代码落 ./data——
/// 测试 cwd 产物不入仓库目录）。
fn set_temp_data_dir() {
    let dir = std::env::temp_dir().join(format!("adk-goal-asm-data-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    set_env("ADK_DATA_DIR", &dir.to_string_lossy());
}

/// 造 tenants 父行（enabled serve 测试的模型行租户锚点；build_domain_services
/// 的 default_tenant 取首行）。
async fn seed_tenant(db: &db_core::Database) -> Uuid {
    let tenant = Uuid::now_v7();
    let row = db_entities::tenants::ActiveModel {
        id: Set(tenant),
        name: Set("goal-asm-t".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
    };
    row.insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("造租户行失败: {e}"));
    tenant
}

/// 造 llm_providers + llm_models 行（default_chat_model_id 指向自身）——
/// 生产 goal runner 工厂的三级解析数据源（global_default → binding）。
async fn seed_default_model(db: &db_core::Database, tenant: Uuid, master: &[u8; 32]) {
    let provider = Uuid::now_v7();
    let model = Uuid::now_v7();
    let aad = format!("llm_providers:{tenant}:{provider}").into_bytes();
    let sealed = util_crypto::envelope::seal(master, b"sk-goal-test", &aad)
        .unwrap_or_else(|e| panic!("api_key 加密失败: {e}"));
    let p = db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        name: Set("goal-asm-provider".into()),
        protocol: Set(1), // OpenAiCompatible
        base_url: Set("http://127.0.0.1:9".into()),
        api_key_enc: Set(Some(sealed)),
        key_suffix: Set(None),
        enabled: Set(true),
    };
    p.insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("造 provider 行失败: {e}"));
    let m = db_entities::llm_models::ActiveModel {
        id: Set(model),
        tenant_id: Set(tenant),
        provider_id: Set(provider),
        model_key: Set("goal-asm-model".into()),
        display_name: Set("goal 装配测试模型".into()),
        capabilities: Set(Some(serde_json::json!({ "context_window": 100_000 }))),
        default_chat_model_id: Set(Some(model)),
    };
    m.insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("造 model 行失败: {e}"));
}

// ---------------------------------------------------------------------------
// 用例 1：disabled → capabilities 无 goal、serve 正常起停（零装配）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_disabled_no_capability_no_worker() {
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    let mut section = goal_enabled_section();
    section.enabled = false;
    let cfg = solo_cfg(temp_dsn("disabled"), Some(section));
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains("\"goal\""),
        "disabled 时 capabilities 不带 goal：{body}"
    );
    assert!(
        body.contains("\"agent\"") && body.contains("\"auth\""),
        "恒开能力保持：{body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server_core::join(handle.addr))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成");
}

// ---------------------------------------------------------------------------
// 用例 2：enabled → capabilities 上报 goal（生产工厂经 DB 模型行解析成功）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_enabled_serve_reports_capability() {
    // 先行连接造模型行（serve 装配的 default_tenant = 首租户行）——同一文件
    // DSN：serve 与先行连接共库，否则 default_tenant 解析落空库降级
    let dsn = temp_dsn("serve-enabled");
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: dsn.clone(),
    })
    .await
    .unwrap_or_else(|e| panic!("测试库连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let master: [u8; 32] = [0x01, 0x02].repeat(16).try_into().unwrap_or([0u8; 32]);
    let tenant = seed_tenant(&db).await;
    seed_default_model(&db, tenant, &master).await;
    drop(db);

    set_env(
        "ADK_MASTER_KEY",
        &master
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
    );
    set_temp_data_dir();
    let cfg = solo_cfg(dsn, Some(goal_enabled_section()));
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("enabled 装配 serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"goal\""),
        "enabled 时 capabilities 上报 goal：{body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server_core::join(handle.addr))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成（worker 随关停退出）");
}

// ---------------------------------------------------------------------------
// 用例 3：enabled 函数级装配 → start_goal → worker 排空 → 记账触顶停链 +
// GoalUpdated 经 bus 可订阅
// ---------------------------------------------------------------------------

/// ScriptedLlm 工厂（单响应带 usage；RunConfig 平台钩子由生产面承担，测试最小态）。
fn scripted_factory(
    llm: Arc<ScriptedLlm>,
    runs: Arc<dyn DurableRunStore>,
    sessions: Arc<session_store::DbSessionService>,
    app_name: String,
) -> Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> {
    Arc::new(move || {
        let agent = LlmAgentBuilder::new("goal_asm_agent")
            .instruction("按脚本回答。")
            .model(llm.clone() as Arc<dyn Llm>)
            .build()
            .map_err(|e| util::AppError::Internal(format!("LlmAgent 构建失败：{e}")))?;
        Runner::builder()
            .app_name(app_name.clone())
            .agent(Arc::new(agent))
            .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
            .durable_run_store(runs.clone())
            .build()
            .map_err(|e| {
                util::AppError::Internal(format!("Runner 构建失败：{} {}", e.code, e.message))
            })
    })
}

#[tokio::test]
async fn goal_enabled_worker_drains_enqueued_run() {
    // 测试进程 tracing 落 stderr（流错误/worker 退避路径可观测；重复 init 安全）
    drop(telemetry::init(&telemetry::TelemetryConfig {
        otlp_endpoint: None,
        log_level: "debug".into(),
    }));
    // 业务库（goals/sessions/tenants/users 全表迁移 + 父行造数）
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("业务库迁移失败：{e:?}"));
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-asm".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, tenant_id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-asm-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("goal 装配测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
    ] {
        use sea_orm::ConnectionTrait;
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
    // 对象存储（local 临时目录）+ 真实持久会话路径
    let root = std::env::temp_dir().join(format!("goal-asm-obj-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let objects = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })
    .unwrap_or_else(|e| panic!("对象存储构造失败：{e}"));
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects),
    ));
    // run store：独立 SQLite 文件（双池裁决）
    let file = std::env::temp_dir().join(format!("goal-asm-runs-{}.db", Uuid::now_v7().simple()));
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
    let runs: Arc<dyn DurableRunStore> = Arc::new(store);
    // ScriptedLlm：两轮各 usage=5；goal token_budget=10——首轮记账 5 < 10 续跑，
    // 续跑轮记账 10 ≥ 10 触顶 budget_limited 停链（单轮硬顶即框架 runLimits 预算，
    // 轮内超顶以 Failed{retryable} requeue 收尾——两种收尾状态机终态一致）
    let llm = Arc::new(ScriptedLlm::new(
        "goal-asm-llm",
        [
            ScriptedResponse::text("装配面首轮回答").with_usage(adk_core::UsageMetadata {
                total_token_count: 5,
                ..adk_core::UsageMetadata::default()
            }),
            ScriptedResponse::text("装配面续跑回答").with_usage(adk_core::UsageMetadata {
                total_token_count: 5,
                ..adk_core::UsageMetadata::default()
            }),
        ],
    ));
    let factory = scripted_factory(llm, runs.clone(), sessions.clone(), tenant.to_string());

    // 函数级装配不经 serve 的 db 段（db 显式传入；goal 段仅供 enabled 判定与参数）
    let cfg = config::AppConfig {
        goal: Some(goal_enabled_section()),
        ..config::AppConfig::default()
    };
    let approval_gate = Arc::new(approval::ApprovalGateImpl::new(db.clone(), tenant));
    let bus = bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64)));

    // 订阅先于 start_goal（等价路径：断言收到 goal_updated 事件）
    let session = Uuid::now_v7();
    let mut events = bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    let input = server_core::GoalAssemblyInput {
        cfg: &cfg,
        db: Arc::new(db.clone()),
        storage: storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("测试存储构造失败：{e}")),
        bus: bus.clone(),
        approval_gate,
        runs: runs.clone(),
        runner_factory: factory,
    };
    let shutdown = CancellationToken::new();
    let assembly = server_core::assemble_goal(input, shutdown.clone())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("enabled 装配必须产出 GoalAssembly"));

    // start_goal（经装配面）：goal active + 首轮入队
    let snap = assembly
        .lifecycle
        .start_goal(tenant, &owner.to_string(), session, "装配面目标", Some(10))
        .await
        .unwrap_or_else(|e| panic!("start_goal 失败：{e}"));
    let goal_uid = Uuid::parse_str(&snap.goal_id).unwrap_or_default();

    // worker 排空：轮询 goals 行直到离开 active（记账触顶 budget_limited）
    let drained = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let st = assembly
                .store
                .get(goal_uid)
                .await
                .ok()
                .flatten()
                .map(|g| g.status)
                .unwrap_or_default();
            if st != "active" {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let final_status = match drained {
        Ok(st) => st,
        Err(_) => panic!("15s 内 worker 未排空入队轮"),
    };
    if final_status != "budget_limited" {
        panic!("记账应触发 budget_limited 停链，实际 {final_status}");
    }
    let after = assembly
        .store
        .get(goal_uid)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("goal 行应存在"));
    if after.tokens_used != 10 {
        panic!(
            "tokens_used 应累加两轮 usage 共 10，实际 {}",
            after.tokens_used
        );
    }
    // 触顶停链：无第三轮 enqueue（首轮 + 续跑轮恰两条——续跑轮收尾形态随框架
    // runLimits 判定语义为 Completed 或 Failed{retryable} requeue，状态机终态一致）
    let filter = RunFilter::default().queue("goal-asm-q");
    let all = runs
        .list(filter)
        .await
        .unwrap_or_else(|e| panic!("runs.list 失败：{} {}", e.code, e.message));
    if all.len() != 2 {
        panic!(
            "触顶停链应恰两轮（无第三轮 enqueue），实际 {:?}",
            all.iter()
                .map(|r| (
                    r.state,
                    r.idempotency_key.clone(),
                    r.attempt,
                    r.lease_owner.clone()
                ))
                .collect::<Vec<_>>(),
        );
    }
    let has_third = all.iter().any(|r| {
        r.idempotency_key
            .as_deref()
            .is_some_and(|k| k.ends_with(":3"))
    });
    if has_third {
        panic!(
            "触顶后不得续跑第三轮，实际 {:?}",
            all.iter()
                .map(|r| r.idempotency_key.clone())
                .collect::<Vec<_>>()
        );
    }

    // GoalUpdated 经 bus 可订阅（spawn fire-and-forget 顺序不保证——按帧过滤断言）
    let deadline = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = tokio::time::timeout(Duration::from_millis(800), events.recv()).await;
            let ev = match frame {
                Ok(Some(ev)) => ev,
                _ => panic!("5s 内未收到任何会话事件帧（GoalUpdated 未发布）"),
            };
            if let wire::SseEvent::GoalUpdated { goal } = ev
                && goal.goal_id == snap.goal_id
                && goal.status == "budget_limited"
            {
                return true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        deadline,
        "应收到 goal_id 匹配的 budget_limited GoalUpdated 帧"
    );

    // 关停协作：cancel 后 worker 任务在限期内退出
    shutdown.cancel();
    for handle in assembly.workers {
        let exited = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        assert!(exited, "worker 任务必须随 shutdown 限时退出");
    }
}
