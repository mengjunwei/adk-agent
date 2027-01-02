//! 子代理装配接线测试（subagent P3 Task 5）：kill switch 零装配（capabilities 无
//! "subagent"）/ enabled host 就绪 + 能力位上报 / 孤儿 sweeper 清超窗残条 /
//! 装饰器经 goal 装配上线（子 run 终态 → bus SubagentFinished + 父会话 notice
//! run 入队）/ BusSubagentSink started 事件旁路推送。
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    DurableRunStore, Llm, NewRun, OnConflict, RunFilter, SubagentHost, SubagentLaunch,
    SubagentParent, SubagentRecord,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SessionService as _;
use adk_session::SqliteRunStore;
use config::SubagentSection;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use subagent::{SessionSteerer, SteerAttempt, SteerRegistry};

// ---------------------------------------------------------------------------
// 夹具辅助
// ---------------------------------------------------------------------------

/// steering 假实现：恒 NoActiveRun（notice 投递全走 Queued 臂——装配测试的确定性）。
struct NoSteerer;

#[async_trait::async_trait]
impl SessionSteerer for NoSteerer {
    async fn steer_if_active(
        &self,
        _app_name: &str,
        _user_id: &str,
        _session_id: &str,
        _message: &str,
    ) -> SteerAttempt {
        SteerAttempt::NoActiveRun
    }
}

/// 业务库（subagent_launches + sessions 全表迁移 + tenants/users FK 父行——
/// 子会话建行的引用依赖；租户/属主行由调用方按需覆写场景自行 seed）。
async fn business_db() -> db_core::Database {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("业务库迁移失败：{e:?}"));
    db
}

/// seed 租户/属主父行（sessions FK 引用依赖——子会话 get-or-create 的前置；
/// goal_assembly_test 夹具同款 raw SQL 形态）。
async fn seed_tenant_owner(db: &db_core::Database, tenant: Uuid, owner: Uuid) {
    use sea_orm::ConnectionTrait;
    let asm_team = uuid::Uuid::now_v7();
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("sa-asm".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("sa-asm-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("装配测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话自组织基座迁移起归属团队：子会话 get-or-create 经 DbSessionService
        // create，无显式 team 时 fallback_team 需要租户已有未归档 teams 行
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(asm_team)),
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
             VALUES (?, ?, ?, 'subagent-asm-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                sea_orm::Value::Uuid(Some(uuid::Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(asm_team)),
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
                sea_orm::Value::Uuid(Some(asm_team)),
                sea_orm::Value::Uuid(Some(owner)),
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

/// run store：独立 SQLite 文件（双池裁决——goal_assembly_test 同款）。
async fn runs_store() -> Arc<dyn DurableRunStore> {
    let file = std::env::temp_dir().join(format!("sa-asm-runs-{}.db", Uuid::now_v7().simple()));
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

/// 持久会话路径（DbSessionService + local 对象存储——goal 装配同款）。
async fn sessions_of(db: &db_core::Database) -> Arc<session::DbSessionService> {
    let root = std::env::temp_dir().join(format!("sa-asm-obj-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let objects = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("对象存储构造失败：{e}"));
    Arc::new(session::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects),
    ))
}

/// kill switch 段（enabled 形态；测试按需覆写 enabled）。
fn subagent_section() -> SubagentSection {
    SubagentSection {
        enabled: true,
        ..SubagentSection::default()
    }
}

/// 装配输入组装（假 steerer + 真 store——host 五方法与 sweeper 全真链）。
async fn assembly_input<'a>(
    section: &'a SubagentSection,
    db: &db_core::Database,
    runs: Arc<dyn DurableRunStore>,
    bus: &bus::EventBus,
    sessions: Arc<session::DbSessionService>,
    registry: Arc<SteerRegistry>,
) -> server_core::SubagentAssemblyInput<'a> {
    // fork 复制臂 transcript 源（TranscriptStore 不可 Clone 惯例——独立构造 local
    // 后端实例；装配测试不触发 fork 复制，blob root 隔离无影响）
    let root = std::env::temp_dir().join(format!("sa-asm-host-obj-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let host_storage = transcript::storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    })
    .unwrap_or_else(|e| panic!("host 对象存储构造失败：{e}"));
    server_core::SubagentAssemblyInput {
        section,
        db: Arc::new(db.clone()),
        runs,
        bus: bus.clone(),
        sessions,
        storage: host_storage,
        registry,
        steerer: Arc::new(NoSteerer),
        parent_run_timeout_secs: 600,
    }
}

/// launch 直构（SubagentLaunch::new 默认 Fresh/depth=1/notify=true）。
fn launch(id: &str, tenant: Uuid, owner: Uuid, parent_session: Uuid) -> SubagentLaunch {
    SubagentLaunch::new(
        id,
        "tri",
        "root",
        SubagentParent::new(
            tenant.to_string(),
            owner.to_string(),
            parent_session.to_string(),
            "root",
        ),
        "装配面调研任务",
    )
}

async fn register_launch(launches: &subagent::LaunchStore, l: &SubagentLaunch, tenant: Uuid) {
    let row =
        subagent::launch_to_row(l, tenant).unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
    launches
        .insert(&row)
        .await
        .unwrap_or_else(|e| panic!("launch 入库失败：{e}"));
}

/// 版式拷贝 goal_assembly_test 的 env 惯例（edition 2024 起 env 变更为 unsafe）。
#[allow(unsafe_code)]
fn set_env(k: &str, v: &str) {
    // SAFETY：测试进程内各用例独立进程段串行假设成立，无并发读取同键
    unsafe { std::env::set_var(k, v) }
}

/// serve 全链用例进程内串行锁（P4 默认翻转后 serve_solo 装配 native runs 池——
/// `ADK_DATA_DIR` 是进程级 env，两个 serve 用例并行时 env 竞争会使两个 serve 的
/// native 池在**连接时**（`native_setup.rs` `solo_run_store_url` 读 env）解析到
/// 同一目录，同进程双池并发锁同一 `adk-runs.db` → SQLITE_BUSY（
/// `native_kernel/stores.rs:53`）。串行域 = env 写入 → serve → join 收尾；
/// 不持锁的用例（assemble_subagent 直连面，自带独立临时库）并行不受影响。
/// 新增 serve 全链用例必须入此锁。
static SERVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

// ---------------------------------------------------------------------------
// 用例 1：kill switch（enabled=false）→ 函数级零装配 + capabilities 不带 "subagent"
// ---------------------------------------------------------------------------

#[tokio::test]
async fn disabled_section_zero_assembly() {
    let db = business_db().await;
    let runs = runs_store().await;
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    let sessions = sessions_of(&db).await;
    let mut section = subagent_section();
    section.enabled = false;
    let input = assembly_input(
        &section,
        &db,
        runs.clone(),
        &bus,
        sessions.clone(),
        Arc::new(SteerRegistry::new()),
    )
    .await;
    let assembly = server_core::assemble_subagent(input, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("disabled 装配不应报错：{e}"));
    assert!(
        assembly.is_none(),
        "kill switch（enabled=false）必须零装配返回 None"
    );
}

/// run store 数据目录指到临时位置（ADK_DATA_DIR 未设时生产代码落 ./data——
/// serve 全链用例防 cwd 产物入库，goal_assembly_test 同款惯例）。
fn set_temp_data_dir() {
    let dir = std::env::temp_dir().join(format!("sa-asm-data-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    set_env("ADK_DATA_DIR", &dir.to_string_lossy());
}

/// serve 全链：enabled=false → /api/health capabilities 不带 "subagent"。
#[tokio::test]
async fn disabled_section_reports_no_capability() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    let dir = std::env::temp_dir().join(format!("sa-asm-disabled-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    let dsn = format!(
        "sqlite://{}/data.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    );
    let mut cfg = config::AppConfig::default();
    cfg.server.listen = "127.0.0.1:0".into();
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    });
    let mut section = subagent_section();
    section.enabled = false;
    cfg.subagent = section;
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains("\"subagent\""),
        "kill switch 时 capabilities 不带 subagent：{body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server_core::join(handle.addr))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成");
}

// ---------------------------------------------------------------------------
// 用例 2：enabled → host 就绪 + serve capabilities 上报 "subagent"
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enabled_section_wires_host_and_capabilities() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    let dir = std::env::temp_dir().join(format!("sa-asm-enabled-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    let dsn = format!(
        "sqlite://{}/data.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    );
    let mut cfg = config::AppConfig::default();
    cfg.server.listen = "127.0.0.1:0".into();
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    });
    cfg.subagent = subagent_section();
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("enabled 装配 serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"subagent\""),
        "enabled 时 capabilities 上报 subagent：{body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server_core::join(handle.addr))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成（sweeper 随关停退出）");

    // 函数级：enabled → host 就绪（scope 空列表回读——五方法链路活着）
    let db = business_db().await;
    let runs = runs_store().await;
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    let sessions = sessions_of(&db).await;
    let section = subagent_section();
    let input = assembly_input(
        &section,
        &db,
        runs.clone(),
        &bus,
        sessions.clone(),
        Arc::new(SteerRegistry::new()),
    )
    .await;
    let assembly = server_core::assemble_subagent(input, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("enabled 装配不应报错：{e}"))
        .unwrap_or_else(|| panic!("enabled 装配必须产出 SubagentAssembly"));
    let scope = adk_core::SubagentScope::new(
        Uuid::now_v7().to_string(),
        Uuid::now_v7().to_string(),
        Uuid::now_v7().to_string(),
    );
    let listed = assembly
        .host
        .list(&scope)
        .await
        .unwrap_or_else(|e| panic!("host.list 不应报错：{} {}", e.code, e.message));
    assert!(listed.is_empty(), "空 scope 应列空：{listed:?}");
}

// ---------------------------------------------------------------------------
// 用例 3：孤儿 sweeper——超窗残条清登记（幂等键释放）；未超窗保留
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sweeper_removes_orphan_launches() {
    let db = business_db().await;
    let runs = runs_store().await;
    let launches = subagent::LaunchStore::new(db.clone());
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    // 超窗残条：created_at 手工置过去（orphan_ttl_secs 窗外 + 无任何 runs）
    let orphan = launch("sa-orphan", tenant, owner, session);
    let mut orphan_row = subagent::launch_to_row(&orphan, tenant)
        .unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
    orphan_row.created_at = chrono::Utc::now() - chrono::Duration::seconds(3600);
    launches
        .insert(&orphan_row)
        .await
        .unwrap_or_else(|e| panic!("残条入库失败：{e}"));
    // 未超窗残条：同残条形态但时间窗内
    let fresh = launch("sa-fresh", tenant, owner, session);
    register_launch(&launches, &fresh, tenant).await;

    let swept = server_core::sweep_orphan_launches(&launches, runs.as_ref(), 600)
        .await
        .unwrap_or_else(|e| panic!("sweep 不应报错：{e}"));
    assert_eq!(swept, 1, "应恰清理 1 条超窗残条，实际 {swept}");
    let gone = launches
        .get("sa-orphan")
        .await
        .unwrap_or_else(|e| panic!("get 不应报错：{e}"));
    assert!(gone.is_none(), "超窗残条应被清理释放幂等键");
    let kept = launches
        .get("sa-fresh")
        .await
        .unwrap_or_else(|e| panic!("get 不应报错：{e}"));
    assert!(kept.is_some(), "未超窗登记应保留");
}

// ---------------------------------------------------------------------------
// 用例 4：装饰器经 goal 装配上线——子 run finish → bus SubagentFinished +
// 父会话 notice run 入队（Steered 臂 NoActiveRun → Queued 兜底全真链）
// ---------------------------------------------------------------------------

/// ScriptedLlm 工厂（goal_assembly_test scripted_provider 同款最小形态——
/// 组织基座 Task 3.3：GoalAssemblyInput.runner_provider 契约）。
fn scripted_provider(
    llm: Arc<ScriptedLlm>,
    runs: Arc<dyn DurableRunStore>,
    sessions: Arc<session::DbSessionService>,
    app_name: String,
) -> Arc<dyn goal::RunnerProvider> {
    let closure = move || {
        let agent = LlmAgentBuilder::new("root")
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
async fn outcome_sink_wrapped_notifies_parent_session() {
    let db = business_db().await;
    let runs = runs_store().await;
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    let sessions = sessions_of(&db).await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let parent_session = Uuid::now_v7();
    // 子会话建行的 FK 前置（tenants/users 父行）
    seed_tenant_owner(&db, tenant, owner).await;
    let section = subagent_section();
    let registry = Arc::new(SteerRegistry::new());
    let sa_shutdown = CancellationToken::new();
    let input = assembly_input(
        &section,
        &db,
        runs.clone(),
        &bus,
        sessions.clone(),
        registry.clone(),
    )
    .await;
    let assembly = server_core::assemble_subagent(input, sa_shutdown.clone())
        .await
        .unwrap_or_else(|e| panic!("装配不应报错：{e}"))
        .unwrap_or_else(|| panic!("enabled 装配必须产出 SubagentAssembly"));
    // launch 登记（notify_parent=true）+ 子会话建行（真实 host.start 的 ensure_session
    // 等价路径——手工 enqueue 前置）；launch id 用 UUID 串（子会话 id 形态校验
    // subagent-{uuid}——DbSessionService 既有约束）
    let sa_id = Uuid::now_v7().to_string();
    let l = launch(&sa_id, tenant, owner, parent_session);
    register_launch(assembly.launches.as_ref(), &l, tenant).await;
    let child_session = l.session_id().to_string();
    sessions
        .create(adk_session::CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: Some(child_session.clone()),
            state: Default::default(),
        })
        .await
        .map(|_| ())
        .unwrap_or_else(|error| panic!("子会话创建失败：{} {}", error.code, error.message));
    // 订阅先于子 run 驱动（bus 事件不丢帧前提）
    let mut events = bus
        .subscribe_session(parent_session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));
    // 子 run 入队（共享 goal 队列；input 内嵌 launch serde——真实首轮形态）
    let launch_value = serde_json::to_value(&l).unwrap_or_default();
    let child_run = NewRun::new(
        "tasks",
        tenant.to_string(),
        owner.to_string(),
        "root",
        json!({ "text": "装配面调研任务", "subagent": launch_value }),
    )
    .with_session_id(child_session.clone())
    .with_concurrency_key(l.concurrency_key(), OnConflict::Enqueue);
    runs.enqueue(child_run)
        .await
        .ok()
        .unwrap_or_else(|| panic!("子 run 入队失败"));

    // goal 装配（wiring 注入——worker 带 activity hook + outcome sink 装饰器）
    let goal_section = config::GoalSection {
        enabled: true,
        queue: "tasks".into(),
        workers: 1,
        lease_ttl_secs: 5,
        poll_interval_ms: 50,
        heartbeat_interval_secs: 1,
        max_attempts: 3,
        approval_mode: config::GoalApprovalMode::Pause,
        wait_expires_secs: 3600,
        run_budget: config::GoalRunBudget::default(),
        empty_run_blocked_threshold: 3,
        verify_every_rounds: 5,
    };
    let cfg = config::AppConfig {
        goal: Some(goal_section),
        subagent: section,
        ..config::AppConfig::default()
    };
    // ScriptedLlm：子 run 应答 1 次 + notice run 应答 1 次 + 余量
    let llm = Arc::new(ScriptedLlm::new(
        "sa-asm-llm",
        [
            ScriptedResponse::text("子代理调研结论"),
            ScriptedResponse::text("notice 已知悉"),
            ScriptedResponse::text("余量"),
        ],
    ));
    let factory = scripted_provider(llm, runs.clone(), sessions.clone(), tenant.to_string());
    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("测试存储构造失败：{e}"));
    let goal_shutdown = CancellationToken::new();
    let goal_assembly = server_core::assemble_goal(
        server_core::GoalAssemblyInput {
            cfg: &cfg,
            db: Arc::new(db.clone()),
            storage,
            bus: bus.clone(),
            runs: assembly.runs.clone(),
            runner_provider: factory,
            approval_service: None,
            audit: None, // 治理审计挂点（对账裁定项二）——测试形态旁路
            subagent: Some(assembly.wiring()),
            artifacts: None,     // 产物抄送桥（F3）——测试形态旁路
            root_resolver: None, // item229 P1——测试形态回落固定根
        },
        goal_shutdown.clone(),
    )
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| panic!("goal 装配必须成功（wiring 上线）"));

    // 父会话 notice run 出现（Queued 臂入队——Steered 臂假 steerer 恒 NoActiveRun）
    let notice_arrived = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let found = runs
                .list(RunFilter::default().session_id(parent_session.to_string()))
                .await
                .unwrap_or_default();
            if let Some(notice) = found.iter().find(|r| {
                r.input
                    .get("source")
                    .and_then(|s| s.as_str())
                    .is_some_and(|s| s.starts_with("subagent-notice"))
            }) {
                return notice.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let notice_run = match notice_arrived {
        Ok(run) => run,
        Err(_) => panic!("15s 内父会话未出现 notice run（装饰器 Queued 臂未生效）"),
    };
    assert_eq!(
        notice_run.input.get("subagent_id").and_then(|v| v.as_str()),
        Some(sa_id.as_str()),
        "notice run 携带 subagent_id 来源"
    );

    // bus 先收 SubagentRunning（协议 v6 状态链：worker claim 子 run → 装饰器
    // on_started 后置臂 → running 转换事件——排队卡跳"运行中"的转换断言，
    // 时序必然先于 finished：on_started 在流开跑前、on_finished 在流终）
    let running_seen = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = tokio::time::timeout(Duration::from_millis(800), events.recv()).await;
            let ev = match frame {
                Ok(Some(ev)) => ev,
                _ => panic!("5s 内未收到任何父会话事件帧（SubagentRunning 未发布）"),
            };
            if let wire::SseEvent::SubagentRunning { subagent } = ev {
                return subagent;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("SubagentRunning 等待超时");
    });
    assert_eq!(running_seen.id, sa_id);
    assert_eq!(
        running_seen.status, "running",
        "claim 后快照派生自 runs Running 态"
    );
    assert_eq!(running_seen.parent_session_id, parent_session.to_string());

    // bus 收 SubagentFinished（父会话频道——快照字段断言）
    let finished_seen = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = tokio::time::timeout(Duration::from_millis(800), events.recv()).await;
            let ev = match frame {
                Ok(Some(ev)) => ev,
                _ => panic!("5s 内未收到任何父会话事件帧（SubagentFinished 未发布）"),
            };
            if let wire::SseEvent::SubagentFinished { subagent } = ev {
                return subagent;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("SubagentFinished 等待超时");
    });
    assert_eq!(finished_seen.id, sa_id);
    assert_eq!(finished_seen.status, "completed", "终态快照派生自 runs");
    assert_eq!(finished_seen.parent_session_id, parent_session.to_string());
    // mode 透出断言（fork Task 5 转移项）：SubagentLaunch::new 默认 Fresh——
    // 快照经 subagent_snapshot 单一映射源透出 launch.mode（fresh 直构形态）
    assert_eq!(finished_seen.mode, "fresh", "终态快照应透出 launch.mode");

    // 关停协作：worker/sweeper 任务随取消限时退出
    goal_shutdown.cancel();
    for handle in goal_assembly.workers {
        let exited = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        assert!(exited, "goal worker 必须随 shutdown 限时退出");
    }
    sa_shutdown.cancel();
    let sweeper_exited = tokio::time::timeout(Duration::from_secs(3), assembly.sweeper)
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false);
    assert!(sweeper_exited, "孤儿 sweeper 必须随 shutdown 限时退出");
}

// ---------------------------------------------------------------------------
// 用例 5：BusSubagentSink started 事件——sink.on_started → bus 会话频道
// subagent_started（payload 快照字段断言）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bus_sink_publishes_started_event() {
    let db = business_db().await;
    let runs = runs_store().await;
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    let sessions = sessions_of(&db).await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let parent_session = Uuid::now_v7();
    let section = subagent_section();
    let input = assembly_input(
        &section,
        &db,
        runs.clone(),
        &bus,
        sessions.clone(),
        Arc::new(SteerRegistry::new()),
    )
    .await;
    let assembly = server_core::assemble_subagent(input, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("装配不应报错：{e}"))
        .unwrap_or_else(|| panic!("enabled 装配必须产出 SubagentAssembly"));
    // launch 登记 + 首轮 run 入队（Queued）→ from_runs 派生 record（id 用 UUID 串
    // ——子会话 id 形态校验的真实形态）
    let sa_id = Uuid::now_v7().to_string();
    let l = launch(&sa_id, tenant, owner, parent_session);
    register_launch(assembly.launches.as_ref(), &l, tenant).await;
    let child_session = l.session_id().to_string();
    let launch_value = serde_json::to_value(&l).unwrap_or_default();
    runs.enqueue(
        NewRun::new(
            "tasks",
            tenant.to_string(),
            owner.to_string(),
            "root",
            json!({ "text": "装配面调研任务", "subagent": launch_value }),
        )
        .with_session_id(child_session.clone())
        .with_concurrency_key(l.concurrency_key(), OnConflict::Enqueue),
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("首轮入队失败"));
    let child_runs = runs
        .list(RunFilter::default().session_id(child_session.clone()))
        .await
        .unwrap_or_else(|e| panic!("runs.list 失败：{} {}", e.code, e.message));
    let record = SubagentRecord::from_runs(&l, &child_runs)
        .unwrap_or_else(|| panic!("from_runs 应产出记录（首轮在位）"));

    // 订阅先于驱动（bus 事件不丢帧前提）
    let mut events = bus
        .subscribe_session(parent_session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));
    assembly.sink.on_started(&record);
    let seen = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = tokio::time::timeout(Duration::from_millis(800), events.recv()).await;
            let ev = match frame {
                Ok(Some(ev)) => ev,
                _ => panic!("5s 内未收到 started 事件帧"),
            };
            if let wire::SseEvent::SubagentStarted { subagent } = ev {
                return subagent;
            }
        }
    })
    .await;
    let snap = match seen {
        Ok(snap) => snap,
        Err(_) => panic!("subagent_started 等待超时"),
    };
    assert_eq!(snap.id, sa_id);
    assert_eq!(snap.name, "tri");
    assert_eq!(snap.status, "queued", "首轮入队后派生态");
    assert_eq!(snap.parent_session_id, parent_session.to_string());
    assert_eq!(snap.task, "装配面调研任务");
    // mode 透出断言（fork Task 5 转移项）：BusSubagentSink 与 REST GET 同一
    // subagent_snapshot 单一映射源——started 快照同样携带 launch.mode
    assert_eq!(snap.mode, "fresh", "started 快照应透出 launch.mode");
}
