//! goal 装配接线测试（Task 9）：disabled 全链零装配（capabilities 无 goal）/
//! enabled serve 上报能力位（生产工厂经 DB 模型行解析）/ enabled 函数级装配
//! worker 排空入队轮 + GoalUpdated 经 bus 可订阅（等价路径断言）/
//! workers=2 多 worker 并行 claim 互斥（Task 5 装配级验证）。
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{DurableRunStore, Enqueued, Llm, NewRun, RunFilter, RunState, Tool, ToolContext};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use config::{GoalRunBudget, GoalSection};
use sea_orm::{ActiveModelTrait, Set};
use serde_json::{Value, json};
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
        verify_every_rounds: 5,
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

/// serve 全链用例进程内串行锁（P4 默认翻转后 serve_solo 装配 native runs 池——
/// `ADK_DATA_DIR` 是进程级 env，并行 serve 用例的 env 竞争会使两个 serve 的
/// native 池在连接时读到同一目录，同进程双池并发锁同一 `adk-runs.db` →
/// SQLITE_BUSY（`native_kernel/stores.rs:53`）。串行域 = env 写入 → serve →
/// join 收尾；不持锁用例（assemble_goal 直连面，自带独立临时库）不受影响。
static SERVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 造 tenants 父行（enabled serve 测试的模型行租户锚点；build_domain_services
/// 的 default_tenant 取首行）。
async fn seed_tenant(db: &db_core::Database) -> Uuid {
    let tenant = Uuid::now_v7();
    let row = db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(None),
        name: Set("goal-asm-t".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),

        status: Set(1),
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
    let sealed = util::crypto::envelope::seal(master, b"sk-goal-test", &aad)
        .unwrap_or_else(|e| panic!("api_key 加密失败: {e}"));
    // 供应商行自组织基座迁移起挂团队（team_id/owner_user_id NOT NULL FK）——
    // 先补 users / teams 父行，可见性团队共享。
    let owner = Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("goal-asm-u-{owner}"))),
        password_hash: Set("x".into()),
        display_name: Set("goal-asm-owner".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造用户行失败: {e}"));
    let team = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造团队行失败: {e}"));
    let p = db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        name: Set("goal-asm-provider".into()),
        protocol: Set(1), // OpenAiCompatible
        base_url: Set("http://127.0.0.1:9".into()),
        api_key_enc: Set(Some(sealed)),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        owner_user_id: Set(owner),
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
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    // P4 默认翻转后 serve_solo 装配 native runs 池——数据目录必须指到临时位置
    //（未设时落 ./data 固定路径，与本二进制/其他测试二进制的 serve 用例撞同一
    // adk-runs.db；goal_enabled 臂经 set_temp_data_dir 已覆盖，disabled 臂补齐）。
    set_temp_data_dir();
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
    let _serve_guard = SERVE_LOCK.lock().await;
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
fn scripted_provider(
    llm: Arc<ScriptedLlm>,
    runs: Arc<dyn DurableRunStore>,
    sessions: Arc<session::DbSessionService>,
    app_name: String,
) -> Arc<dyn goal::RunnerProvider> {
    let closure = move || {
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
    };
    Arc::new(goal::FactoryRunnerProvider(closure))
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
    // 会话自组织基座迁移起归属团队：start_goal 经 DbSessionService create，
    // fallback_team 需要租户已有未归档 teams 行（teams.created_by FK→users，
    // 置于 users 后）
    let team = Uuid::now_v7();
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
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("goal-asm-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("goal 装配测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(team)),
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
             VALUES (?, ?, ?, 'goal-assembly-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(team)),
                sea_orm::Value::Uuid(Some(owner)),
            ],
        ),
        // 默认项目行（sessions.project_id 必选语义挂点兜底）
        (
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
             created_at, updated_at) \
             VALUES (?, ?, ?, '默认项目', NULL, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(team)),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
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
    let objects = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("对象存储构造失败：{e}"));
    let sessions = Arc::new(session::DbSessionService::new(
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
    let factory = scripted_provider(llm, runs.clone(), sessions.clone(), tenant.to_string());

    // 函数级装配不经 serve 的 db 段（db 显式传入；goal 段仅供 enabled 判定与参数）
    let cfg = config::AppConfig {
        goal: Some(goal_enabled_section()),
        ..config::AppConfig::default()
    };
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));

    // 订阅先于 start_goal（等价路径：断言收到 goal_updated 事件）
    let session = Uuid::now_v7();
    let mut events = bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    let input = server_core::GoalAssemblyInput {
        cfg: &cfg,
        db: Arc::new(db.clone()),
        storage: transcript::storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("测试存储构造失败：{e}")),
        bus: bus.clone(),
        runs: runs.clone(),
        runner_provider: factory,
        approval_service: None,
        audit: None, // 治理审计挂点（对账裁定项二）——测试形态旁路
        subagent: None,
        artifacts: None,     // 产物抄送桥（F3）——测试形态旁路
        root_resolver: None, // item229 P1——测试形态回落固定根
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

// ---------------------------------------------------------------------------
// 用例 4（P2 Task 5）：多 worker 装配验证——workers=2 装配 → 4 条 consume run
// 并行 claim 互斥执行（无同 (run_id, epoch) 重复执行）+ 运行中租约 owner 两值
// 区分（worker_id 后缀 -0/-1 唯一；终态记录 owner 清 NULL——运行态采样观测）。
// ---------------------------------------------------------------------------

/// 慢工具：拉长单 run 执行窗（300ms，远大于对方 poll 间隔 50ms 的两轮），保证
/// 两 worker 执行期重叠、队列剩余 run 由空闲方认领——lease_owner 两值区分的
/// 确定性来源。
struct AsmSlowTool;

#[async_trait::async_trait]
impl Tool for AsmSlowTool {
    fn name(&self) -> &str {
        "slow_tool"
    }
    fn description(&self) -> &str {
        "Test slow tool: delay before returning"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(json!({ "ok": true, "echo": args }))
    }
}

#[tokio::test]
async fn two_workers_claim_concurrently_single_winner() {
    const ASM_QUEUE: &str = "goal-asm-multi-q";
    // 业务库（goals/sessions/tenants/users 全表迁移 + 父行造数）
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("业务库迁移失败：{e:?}"));
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    // 会话自组织基座迁移起归属团队：fallback_team 需要租户默认团队行
    let multi_team = Uuid::now_v7();
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-asm-multi".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("goal-asm-multi-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("goal 多 worker 测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(multi_team)),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("默认团队".into())),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 供应商行 + 默认项目行（provider_id/project_id 必选语义 FK 父行）
        (
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES (?, ?, ?, 'goal-asm-multi-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(multi_team)),
                sea_orm::Value::Uuid(Some(owner)),
            ],
        ),
        (
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
             created_at, updated_at) \
             VALUES (?, ?, ?, '默认项目', NULL, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(multi_team)),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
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
    let root = std::env::temp_dir().join(format!("goal-asm-multi-obj-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let objects = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("对象存储构造失败：{e}"));
    let sessions = Arc::new(session::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects),
    ));
    // run store：独立 SQLite 文件（双池裁决）
    let file = std::env::temp_dir().join(format!(
        "goal-asm-multi-runs-{}.db",
        Uuid::now_v7().simple()
    ));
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
    // ScriptedLlm：4 run × [fc(slow_tool) → text]，每 run 恰两次模型调用——
    // 请求总数是「无重复执行」的次级观测面
    let mut responses = Vec::new();
    for i in 1..=4 {
        responses.push(ScriptedResponse::function_call(
            "slow_tool",
            json!({ "n": i }),
        ));
        responses.push(ScriptedResponse::text(format!("consume done {i}")));
    }
    let llm = Arc::new(ScriptedLlm::new("goal-asm-multi-llm", responses));
    // 工厂：挂慢工具（执行窗拉长的确定性来源）；每 worker 独建 Runner 共享 llm
    let factory: Arc<dyn goal::RunnerProvider> = Arc::new(goal::FactoryRunnerProvider({
        let runs = runs.clone();
        let sessions = sessions.clone();
        let llm = llm.clone();
        let app_name = tenant.to_string();
        move || {
            let agent = LlmAgentBuilder::new("goal_asm_agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .tool(Arc::new(AsmSlowTool) as Arc<dyn Tool>)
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
        }
    }));

    // workers=2 装配
    let mut section = goal_enabled_section();
    section.queue = ASM_QUEUE.into();
    section.workers = 2;
    let cfg = config::AppConfig {
        goal: Some(section),
        ..config::AppConfig::default()
    };
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    let input = server_core::GoalAssemblyInput {
        cfg: &cfg,
        db: Arc::new(db.clone()),
        storage: transcript::storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("测试存储构造失败：{e}")),
        bus,
        runs: runs.clone(),
        runner_provider: factory,
        approval_service: None,
        audit: None, // 治理审计挂点（对账裁定项二）——测试形态旁路
        subagent: None,
        artifacts: None,     // 产物抄送桥（F3）——测试形态旁路
        root_resolver: None, // item229 P1——测试形态回落固定根
    };
    let shutdown = CancellationToken::new();
    let assembly = server_core::assemble_goal(input, shutdown.clone())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("enabled 装配必须产出 GoalAssembly"));
    if assembly.workers.len() != 2 {
        panic!(
            "workers=2 装配应产出两个 worker 任务，实际 {}",
            assembly.workers.len()
        );
    }

    // 运行中租约 owner 采样（FINISH 清空终态 owner——Running 态是唯一观测窗口）
    let owners: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sampler = {
        let owners = owners.clone();
        let runs = runs.clone();
        tokio::spawn(async move {
            loop {
                let running = runs
                    .list(
                        RunFilter::default()
                            .queue(ASM_QUEUE)
                            .states([RunState::Running]),
                    )
                    .await
                    .unwrap_or_default();
                {
                    let mut held = owners.lock().unwrap_or_else(|e| e.into_inner());
                    for record in running {
                        if let Some(o) = record.lease_owner {
                            held.push(o);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    };

    // enqueue 4 条 consume run（board 形态 input；各自独立会话——无同会话串行干扰）
    let mut run_ids = Vec::new();
    for i in 1..=4 {
        let run = NewRun::new(
            ASM_QUEUE,
            tenant.to_string(),
            owner.to_string(),
            "goal",
            json!({ "source": "board", "text": format!("drain {i}"), "chain_depth": 1 }),
        )
        .with_session_id(Uuid::now_v7().to_string());
        match runs.enqueue(run).await {
            Ok(Enqueued::Created(record)) | Ok(Enqueued::Existing(record)) => {
                run_ids.push(record.run_id);
            }
            other => panic!("enqueue 应 Created/Existing，实际 {other:?}"),
        }
    }
    if run_ids.len() != 4 {
        panic!("应入队 4 条 run，实际 {}", run_ids.len());
    }

    // 等 4 run 全部 Completed（15s；慢工具执行窗 ~300ms/run，两 worker 并行充裕）
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let all = runs
            .list(RunFilter::default().queue(ASM_QUEUE))
            .await
            .unwrap_or_else(|e| panic!("runs.list 失败：{} {}", e.code, e.message));
        let done = all
            .iter()
            .filter(|r| r.state == RunState::Completed)
            .count();
        if done == 4 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "15s 内 4 run 未全部完成，实际 {:?}",
                all.iter()
                    .map(|r| (r.run_id.clone(), r.state, r.attempt))
                    .collect::<Vec<_>>()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sampler.abort();

    // 无同 (run_id, epoch) 重复执行：每 run 恰一次 claim（fencing epoch=1）
    let all = runs
        .list(RunFilter::default().queue(ASM_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("runs.list 失败：{} {}", e.code, e.message));
    for record in &all {
        if record.lease_epoch != 1 {
            panic!(
                "run {} 应恰 claim 一次（epoch=1），实际 {}",
                record.run_id, record.lease_epoch
            );
        }
    }
    // 次级观测面：模型请求总数 = 4 run × 2 调用（重复执行会推高）
    let calls = llm.requests().len();
    if calls != 8 {
        panic!("4 run × 2 调用应恰 8 次模型请求，实际 {calls}");
    }

    // 租约 owner 两值区分（worker_id 后缀 -0/-1 唯一、同一 base）
    let held = owners.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let distinct: HashSet<String> = held.into_iter().collect();
    if distinct.len() != 2 {
        panic!("运行中 lease_owner 应恰两个 worker 标识，实际 {distinct:?}");
    }
    let mut bases: Vec<&str> = Vec::new();
    let mut suffixes: Vec<&str> = Vec::new();
    for owner_id in &distinct {
        match owner_id.rsplit_once('-') {
            Some((base, suffix @ ("0" | "1"))) => {
                bases.push(base);
                suffixes.push(suffix);
            }
            other => panic!("owner {owner_id} 应形如 base-0/-1，实际 {other:?}"),
        }
    }
    if bases.len() != 2 || bases[0] != bases[1] {
        panic!("两 owner 应为同一 base worker_id 的两实例，实际 {bases:?}");
    }
    let kinds: HashSet<&&str> = suffixes.iter().collect();
    if kinds.len() != 2 {
        panic!("worker_id 后缀应 -0/-1 各一，实际 {suffixes:?}");
    }

    // 关停协作：cancel 后两个 worker 任务在限期内退出
    shutdown.cancel();
    for handle in assembly.workers {
        let exited = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        assert!(exited, "worker 任务必须随 shutdown 限时退出");
    }
}

// ---------------------------------------------------------------------------
// 用例 5（登记项 5）：无人值守轮事件 SSE 转发——装配注入 BusRunEventForwarder，
// fc(slow_tool) → text 编排的工具过程事件经 bus session 通道可达
// （ToolCallStarted/ToolCallFinished），文本增量类变体不过滤泄漏（TextDelta
// 不出现——adapter 三类白名单语义）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_unattended_run_forwards_tool_events_to_bus() {
    // 业务库（goals/sessions/tenants/users 全表迁移 + 父行造数）——形态平移用例 3
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("业务库迁移失败：{e:?}"));
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    // 会话自组织基座迁移起归属团队：fallback_team 需要租户默认团队行
    let fwd_team = Uuid::now_v7();
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-asm-fwd".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("goal-asm-fwd-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("goal 转发测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(fwd_team)),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("默认团队".into())),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 供应商行 + 默认项目行（provider_id/project_id 必选语义 FK 父行）
        (
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES (?, ?, ?, 'goal-asm-fwd-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(fwd_team)),
                sea_orm::Value::Uuid(Some(owner)),
            ],
        ),
        (
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
             created_at, updated_at) \
             VALUES (?, ?, ?, '默认项目', NULL, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(fwd_team)),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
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
    let root = std::env::temp_dir().join(format!("goal-asm-fwd-obj-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let objects = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("对象存储构造失败：{e}"));
    let sessions = Arc::new(session::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects),
    ));
    // run store：独立 SQLite 文件（双池裁决）
    let file =
        std::env::temp_dir().join(format!("goal-asm-fwd-runs-{}.db", Uuid::now_v7().simple()));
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
    // ScriptedLlm：fc(slow_tool) → text，两轮各 usage=5；goal token_budget=10——
    // 首轮工具编排后记账 5 < 10 续跑，续跑轮记账 10 ≥ 10 触顶 budget_limited 停链
    // （用例 3 同款收敛设计）
    let llm = Arc::new(ScriptedLlm::new(
        "goal-asm-fwd-llm",
        [
            ScriptedResponse::function_call("slow_tool", json!({ "n": 1 })).with_usage(
                adk_core::UsageMetadata {
                    total_token_count: 5,
                    ..adk_core::UsageMetadata::default()
                },
            ),
            ScriptedResponse::text("转发面续跑回答").with_usage(adk_core::UsageMetadata {
                total_token_count: 5,
                ..adk_core::UsageMetadata::default()
            }),
        ],
    ));
    // 工厂：挂慢工具（复用用例 4 的 AsmSlowTool）——fc 后工具有执行窗，工具过程
    // 事件在 pump 内实时转发
    let factory: Arc<dyn goal::RunnerProvider> = Arc::new(goal::FactoryRunnerProvider({
        let runs = runs.clone();
        let sessions = sessions.clone();
        let llm = llm.clone();
        let app_name = tenant.to_string();
        move || {
            let agent = LlmAgentBuilder::new("goal_asm_agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .tool(Arc::new(AsmSlowTool) as Arc<dyn Tool>)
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
        }
    }));

    let cfg = config::AppConfig {
        goal: Some(goal_enabled_section()),
        ..config::AppConfig::default()
    };
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    // 订阅先于装配（等价路径：断言无人值守轮的工具过程帧经 bus 可达）
    let session = Uuid::now_v7();
    let mut events = bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    let input = server_core::GoalAssemblyInput {
        cfg: &cfg,
        db: Arc::new(db.clone()),
        storage: transcript::storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("测试存储构造失败：{e}")),
        bus: bus.clone(),
        runs: runs.clone(),
        runner_provider: factory,
        approval_service: None,
        audit: None, // 治理审计挂点（对账裁定项二）——测试形态旁路
        subagent: None,
        artifacts: None,     // 产物抄送桥（F3）——测试形态旁路
        root_resolver: None, // item229 P1——测试形态回落固定根
    };
    let shutdown = CancellationToken::new();
    let assembly = server_core::assemble_goal(input, shutdown.clone())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("enabled 装配必须产出 GoalAssembly"));

    let snap = assembly
        .lifecycle
        .start_goal(tenant, &owner.to_string(), session, "转发面目标", Some(10))
        .await
        .unwrap_or_else(|e| panic!("start_goal 失败：{e}"));
    let goal_uid = Uuid::parse_str(&snap.goal_id).unwrap_or_default();

    // 等 goal 触顶停链（收敛条件——两轮脚本耗尽 + budget_limited；无审批策略
    // 不会停靠，paused 不在合法收敛集）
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
            if st == "budget_limited" {
                return st;
            }
            if st != "active" {
                panic!("goal 应走 budget_limited 停链，实际 {st}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    if drained.is_err() {
        panic!("15s 内 goal 未收敛到 budget_limited");
    }

    // 转发断言：工具过程两帧（ToolCallStarted/ToolCallFinished）经 bus 到达；
    // 文本增量类变体不过滤泄漏（TextDelta 不出现——adapter 三类白名单语义）。
    // 帧 spawn 顺序不保证——按帧匹配集齐即止。
    let mut saw_call = false;
    let mut saw_finish = false;
    let mut saw_text_delta = false;
    let collected = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let frame = tokio::time::timeout(Duration::from_millis(800), events.recv()).await;
            match frame {
                Ok(Some(wire::SseEvent::ToolCallStarted { tool, .. })) if tool == "slow_tool" => {
                    saw_call = true;
                }
                Ok(Some(wire::SseEvent::ToolCallFinished { tool, is_error, .. }))
                    if tool == "slow_tool" =>
                {
                    if is_error {
                        panic!("slow_tool 转发帧不应失败");
                    }
                    saw_finish = true;
                }
                Ok(Some(wire::SseEvent::TextDelta { .. })) => saw_text_delta = true,
                Ok(Some(_)) => {}
                _ => panic!("8s 内未集齐转发帧（call={saw_call} finish={saw_finish}）"),
            }
            if saw_call && saw_finish {
                return true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        collected,
        "应收到 slow_tool 的 ToolCallStarted/ToolCallFinished 转发帧"
    );
    assert!(
        !saw_text_delta,
        "文本增量不应经无人值守转发通道泄漏（adapter 三类白名单）"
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
