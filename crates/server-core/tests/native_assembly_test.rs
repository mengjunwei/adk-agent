//! server-core 原生内核装配开关测试：默认关闭时零连接/零迁移/零 worker；开启时同一装配产出
//! 原生 DurableWorker、SQL 迁移与总线 SSE 执行链，且随 server shutdown token 优雅停机。

use std::sync::Arc;
use std::time::Duration;

use agent::{AgentDeps, StaticToolset};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Kp;
impl util_crypto::KeyProvider for Kp {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

async fn test_deps(db: db_core::Database, dir: &std::path::Path) -> Arc<AgentDeps> {
    let scfg = config::StorageSection {
        backend: "local".into(),
        endpoint: dir.join("obj").display().to_string(),
        bucket: String::new(),
    };
    let s1 = storage::ObjectStorage::new(&scfg).unwrap_or_else(|e| panic!("s1: {e}"));
    let s2 = storage::ObjectStorage::new(&scfg).unwrap_or_else(|e| panic!("s2: {e}"));
    let source = llm::DbModelSource::new(db.clone(), Arc::new(Kp));
    Arc::new(AgentDeps {
        db: db.clone(),
        transcript: Arc::new(transcript::TranscriptStore::new(db.clone(), s1)),
        sessions: Arc::new(session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), s2),
        )),
        resolver: Arc::new(llm::ModelResolver::new(Arc::new(source))),
        tools: Arc::new(StaticToolset::new(Arc::new(tools::ToolRegistry::new()))),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            2048,
            util_redact::Redactor::new(),
        )),
        approvals: None,
        leases: Arc::new(agent::StoreSessionLease::new(Arc::new(
            adk_core::InMemoryLeaseStore::new(),
        ))),
        native_cross_guard: None,
        approval_timeout: Duration::from_secs(30),
        lease_ttl: Duration::from_secs(600),
        window_slot: None,
        board: None,
        subagent: Arc::new(agent::SubagentSlot::empty()),
        durable_runs: None,
        memory: None,
        attended_runs: None,
        audit: None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_kernel_explicit_disabled_assembly_creates_no_db_file_and_no_worker() {
    // P4 双态装配测试（逃生口态）：显式 `native_kernel_enabled=false` 时
    // `assemble_native_kernel` 返回 None——不连库、不迁移、零 worker。注意 P4 起
    // 该显式关态在生产 serve 装配段会拒绝启动（逃生口 = 回滚部署 P3- 旧二进制，
    // 见蓝图开关口径声明）；本测试锁定的是装配函数自身的关态语义。
    let dir = std::env::temp_dir().join(format!("adk-native-asm-off-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("db: {e}"));
    let deps = test_deps(db.clone(), &dir).await;
    let bus = bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64)));
    let mut cfg = config::AppConfig::default();
    // P4 默认已翻转 true——逃生口态必须显式置 false 才能观察关态装配。
    cfg.ha.native_kernel_enabled = false;

    let db_file = dir.join("should-not-be-created-runs.db");
    let url = format!(
        "sqlite://{}?mode=rwc",
        db_file.display().to_string().replace('\\', "/")
    );
    let rt = server_core::native_setup::assemble_native_kernel(
        &cfg,
        &bus,
        deps,
        Some(&url),
        CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|e| panic!("disabled assemble 不应报错：{e}"));
    assert!(rt.is_none(), "显式关闭返回 None");
    assert!(
        !db_file.exists(),
        "显式关闭绝不连库/建文件/执行 native 专属迁移"
    );
    db.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_kernel_enabled_assembly_runs_worker_and_stops_on_shutdown_token() {
    let dir = std::env::temp_dir().join(format!("adk-native-asm-on-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("db: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("migrate: {e}"));

    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        name: Set("native-asm".into()),
        created_by: Set(None),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
        status: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("tenant: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("asm-{}", owner.simple()))),
        password_hash: Set("test".into()),
        display_name: Set("asm".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("user: {e}"));
    let team = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("asm-team".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("team: {e}"));
    let provider_id = Uuid::now_v7();
    let sealed = util_crypto::envelope::seal(
        &[7u8; 32],
        b"sk-test",
        &llm::api_key_aad(tenant, provider_id),
    )
    .unwrap_or_else(|e| panic!("seal: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(provider_id),
        tenant_id: Set(tenant),
        name: Set("asm-prov".into()),
        protocol: Set(1),
        base_url: Set("http://127.0.0.1:1".into()),
        api_key_enc: Set(Some(sealed)),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(team),
        visibility: Set(1),
        owner_user_id: Set(owner),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("prov: {e}"));
    let model_id = Uuid::now_v7();
    db_entities::llm_models::ActiveModel {
        id: Set(model_id),
        tenant_id: Set(tenant),
        provider_id: Set(provider_id),
        model_key: Set("mock-asm".into()),
        display_name: Set("mock".into()),
        capabilities: Set(Some(serde_json::json!({"context_window": 128_000u64}))),
        default_chat_model_id: Set(Some(model_id)),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("model: {e}"));
    let session = Uuid::now_v7();
    adk_session::SessionService::create(
        &session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(
                db.clone(),
                storage::ObjectStorage::new(&config::StorageSection {
                    backend: "local".into(),
                    endpoint: dir.join("obj").display().to_string(),
                    bucket: String::new(),
                })
                .unwrap_or_else(|e| panic!("os: {e}")),
            ),
        ),
        adk_session::CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: Some(session.to_string()),
            state: Default::default(),
        },
    )
    .await
    .unwrap_or_else(|e| panic!("session: {e}"));
    // 设免确认策略使 gate 准入成立。
    let mut m: db_entities::sessions::ActiveModel =
        db_entities::sessions::Entity::find_by_id(session)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("q: {e}"))
            .unwrap_or_else(|| panic!("row"))
            .into();
    m.settings = Set(Some(serde_json::json!({"approvalPolicy": "auto_approve"})));
    m.update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("upd: {e}"));

    let mock = Arc::new(llm::test_support::MockLlm::new(
        "asm-mock",
        vec![vec![{
            let mut r =
                adk_core::LlmResponse::new(adk_core::Content::new("model").with_text("asm-ok"));
            r.turn_complete = true;
            r
        }]],
    ));
    llm::test_support::install_default(mock);
    let deps = test_deps(db.clone(), &dir).await;
    let bus = bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(1024)));
    // P4 双态装配测试（默认态）：**零显式配置**——`AppConfig::default()` 即
    // native 全量态（enabled=true / rollout=100），证明默认装配产出 worker + gate。
    let cfg = config::AppConfig::default();
    assert!(
        cfg.ha.native_kernel_enabled && cfg.ha.native_kernel_rollout_percent == 100,
        "P4：默认配置必须已是 native 全量态"
    );

    let run_file = dir.join("asm-runs.db");
    let url = format!(
        "sqlite://{}?mode=rwc",
        run_file.display().to_string().replace('\\', "/")
    );
    let shutdown = CancellationToken::new();
    let rt = server_core::native_setup::assemble_native_kernel(
        &cfg,
        &bus,
        deps,
        Some(&url),
        shutdown.clone(),
    )
    .await
    .unwrap_or_else(|e| panic!("enabled assemble: {e}"))
    .unwrap_or_else(|| panic!("开关开启必须返回 Some(NativeRuntime)"));
    assert!(run_file.exists(), "开启时迁移已执行建库");
    assert!(rt.gate.use_native(session).await, "准入 gate 工作");
    let w_handle = rt
        .worker
        .as_ref()
        .unwrap_or_else(|| panic!("worker present"));
    assert!(!w_handle.is_finished(), "原生 DurableWorker 已启动");

    let mut rx = bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let input = agent::RunInput {
        run_id: Uuid::now_v7().to_string(),
        trace_id: "t-asm".into(),
        messages: vec![wire::dto::RunMessage {
            role: "user".into(),
            text: "hi".into(),
        }],
        attachments: Vec::new(),
        model_override: None,
        thinking: false,
    };
    rt.control
        .submit(
            tenant,
            team,
            owner,
            session,
            &input,
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let mut got_finished = false;
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(ev) = rx.recv().await {
            if matches!(ev, wire::SseEvent::RunFinished { .. }) {
                got_finished = true;
                break;
            }
            if matches!(ev, wire::SseEvent::RunError { .. }) {
                panic!("原生装配执行意外报错：{ev:?}");
            }
        }
    })
    .await;
    assert!(
        got_finished,
        "原生 worker 完成模型执行并经共享 bus 发 RunFinished"
    );
    llm::test_support::reset_default();

    shutdown.cancel();
    let mut stopped = false;
    for _ in 0..60 {
        if w_handle.is_finished() {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(stopped, "server shutdown token 触发原生 worker 优雅停机");
    drop(rx);
    drop(rt);
    db.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = std::fs::remove_dir_all(&dir);
}
