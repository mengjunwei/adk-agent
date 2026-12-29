//! 原生多节点垂直切片测试共享夹具（仅在 tests/native_kernel_*.rs 内引用，不独立成 target）。
//! 离线脚本假模型，零外部 LLM 调用、零 Redis/Docker。模拟多节点口径：
//! - 每个模拟节点独立的 `AgentDeps` / `SliceRunStore` wrapper / `NativeControlPlane` /
//!   `NativeWorker` 与独立的 SQLite 连接池（各自 `connect_sqlite` 新池指向同一磁盘库文件）；
//! - 每节点独立的 `bus::EventBus` 实例包同一个共享 `MemoryPubSub` broker（topic 广播到
//!   各自独立订阅流），模拟 Redis pubsub 跨节点 publish/subscribe。真 Redis + PG 留 WSL 真验。

#![allow(dead_code)]

use sha2::Digest as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{Content, Llm, LlmResponse, ToolEffect};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_session::SessionService as _;
use agent::native_kernel::{
    NativeControlPlane, NativeExecutor, NativeKernelConfig, NativeModelProvider, NativeModelSpec,
    NativeStores, NativeWorker, SessionFrameBus, SliceRunStore,
};
use agent::{AgentDeps, RunInput, StaticToolset, SubagentSlot};
use bus::EventBus;
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use tokio::sync::mpsc;
use util::AppResult;
use uuid::Uuid;

pub struct FixedKeyProvider(pub [u8; 32]);

impl util::crypto::KeyProvider for FixedKeyProvider {
    fn master_key(&self) -> AppResult<[u8; 32]> {
        Ok(self.0)
    }
}

pub struct TempDirGuard(pub PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct TestFrameBus {
    pub bus: EventBus,
}

impl std::fmt::Debug for TestFrameBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestFrameBus").finish()
    }
}

impl SessionFrameBus for TestFrameBus {
    fn publish_frame<'a>(
        &'a self,
        session_id: Uuid,
        event: wire::SseEvent,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move { self.bus.publish_session_event(session_id, event).await })
    }

    fn subscribe_session<'a>(
        &'a self,
        session_id: Uuid,
    ) -> futures::future::BoxFuture<'a, AppResult<mpsc::Receiver<wire::SseEvent>>> {
        Box::pin(async move { self.bus.subscribe_session(session_id).await })
    }
}

pub struct MapModelProvider {
    pub by_session: dashmap::DashMap<Uuid, Arc<dyn Llm>>,
    pub by_tenant: dashmap::DashMap<Uuid, Arc<dyn Llm>>,
    pub default_model: Arc<dyn Llm>,
}

impl std::fmt::Debug for MapModelProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapModelProvider").finish()
    }
}

impl MapModelProvider {
    pub fn with_default(model: Arc<dyn Llm>) -> Self {
        Self {
            by_session: dashmap::DashMap::new(),
            by_tenant: dashmap::DashMap::new(),
            default_model: model,
        }
    }
}

#[async_trait::async_trait]
impl NativeModelProvider for MapModelProvider {
    async fn resolve_model(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        _model_override: Option<Uuid>,
    ) -> AppResult<NativeModelSpec> {
        let model = self
            .by_session
            .get(&session_id)
            .map(|e| Arc::clone(e.value()))
            .or_else(|| {
                self.by_tenant
                    .get(&tenant_id)
                    .map(|e| Arc::clone(e.value()))
            })
            .unwrap_or_else(|| Arc::clone(&self.default_model));
        let mut hasher = sha2::Sha256::new();
        hasher.update(model.name().as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        Ok(NativeModelSpec {
            model,
            model_id: Uuid::nil(),
            context_window: 128_000,
            thinking_effort: None,
            pre_model_guard: None,
            vision: true,
            provider_digest: digest,
        })
    }
}

pub struct ClusterFixture {
    pub dir: PathBuf,
    pub db: db_core::Database,
    pub broker: Arc<kv_core::memory::MemoryPubSub>,
    pub run_url: String,
    pub sessions: Arc<session::DbSessionService>,
    pub tools: Arc<dyn agent::ToolsetSource>,
    // Rust 结构体字段按声明顺序 drop：放末位确保连接句柄先 drop 再删临时目录。
    pub _dir_guard: TempDirGuard,
    pub native_pools: std::sync::Mutex<Vec<sqlx::SqlitePool>>,
}

pub async fn seed_tenant_and_user(db: &db_core::Database, tenant: Uuid, owner: Uuid) -> Uuid {
    db_entities::tenants::ActiveModel {
        created_by: Set(None),
        id: Set(tenant),
        name: Set(format!("tenant-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
        status: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed tenants 失败：{e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("u-{}", owner.simple()))),
        password_hash: Set("test-only".into()),
        display_name: Set("tester".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed users 失败：{e}"));
    let team = db_entities::fixtures::seed_team(db.conn(), tenant, owner).await;
    db_entities::fixtures::seed_provider(db.conn(), tenant, team, owner).await;
    team
}

impl ClusterFixture {
    pub async fn new(toolset: Arc<dyn adk_core::Toolset>) -> Self {
        Self::with_toolset_fn(|_| toolset).await
    }

    /// 工具集工厂形态：夹具建库后回调构造工具集（策略链测试用——GatedTool 的
    /// PolicyGate 需要持夹具同库的 `ApprovalGateImpl`，会话策略解析读同一 sessions 表）。
    pub async fn with_toolset_fn(
        make: impl FnOnce(&db_core::Database) -> Arc<dyn adk_core::Toolset>,
    ) -> Self {
        let dir =
            std::env::temp_dir().join(format!("adk-native-kernel-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("创建临时目录失败：{e}"));
        let guard = TempDirGuard(dir.clone());
        let biz_dsn = format!(
            "sqlite:///{}/biz.db?mode=rwc",
            dir.display().to_string().replace('\\', "/")
        );
        let db = db_core::Database::connect(&config::DatabaseSection {
            backend: "sqlite".into(),
            dsn: biz_dsn,
        })
        .await
        .unwrap_or_else(|e| panic!("biz DB 连接失败：{e}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("biz DB 迁移失败：{e}"));

        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: dir.join("obj").display().to_string(),
            bucket: String::new(),
            ..Default::default()
        };
        let storage = transcript::storage::ObjectStorage::new(&storage_cfg)
            .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
        let sessions = Arc::new(session::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), storage),
        ));
        let tools = make(&db);
        let run_path = dir.join("native-runs.db");
        let run_url = format!(
            "sqlite://{}?mode=rwc",
            run_path.display().to_string().replace('\\', "/")
        );
        Self {
            dir,
            db,
            broker: Arc::new(kv_core::memory::MemoryPubSub::new(4096)),
            run_url,
            sessions,
            tools: Arc::new(StaticToolset::new(tools)),
            _dir_guard: guard,
            native_pools: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub async fn add_tenant(&self) -> (Uuid, Uuid, Uuid) {
        let tenant = Uuid::now_v7();
        let owner = Uuid::now_v7();
        let team = seed_tenant_and_user(&self.db, tenant, owner).await;
        (tenant, team, owner)
    }

    pub async fn session(&self, tenant: Uuid, owner: Uuid) -> Uuid {
        let session = Uuid::now_v7();
        self.sessions
            .create(adk_session::CreateRequest {
                app_name: tenant.to_string(),
                user_id: owner.to_string(),
                session_id: Some(session.to_string()),
                state: Default::default(),
            })
            .await
            .unwrap_or_else(|e| panic!("创建会话失败：{e}"));
        session
    }

    pub fn make_deps(&self) -> Arc<AgentDeps> {
        self.make_deps_full(None)
    }

    /// P2：带审批域（窄表 `approval_pending` 投影 / 决定消费面）的 deps——审批闭环
    /// 测试必须装配 `Some`（工具内确认 `hold_or_take_decision` 与 park 投影都走它）。
    /// 写短锁走进程内 `InMemoryLeaseStore`（`native-tx-write:{id}` 命名空间语义与
    /// 生产一致）；需要 spy/追踪底层租约行的用例走 [`Self::make_deps_with_lease_store`]。
    pub fn make_deps_full(
        &self,
        approvals: Option<Arc<dyn tools::ApprovalStore>>,
    ) -> Arc<AgentDeps> {
        self.make_deps_with_lease_store(
            Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
            approvals,
        )
    }

    /// 自定义写短锁底层 `LeaseStore`（spy/追踪测试；P4 起 guard 桥已退役——直接传
    /// 框架 `LeaseStore`）。
    pub fn make_deps_with_lease_store(
        &self,
        lease_store: Option<Arc<dyn adk_core::LeaseStore>>,
        approvals: Option<Arc<dyn tools::ApprovalStore>>,
    ) -> Arc<AgentDeps> {
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: self.dir.join("obj").display().to_string(),
            bucket: String::new(),
            ..Default::default()
        };
        let st1 = transcript::storage::ObjectStorage::new(&storage_cfg)
            .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
        let st2 = transcript::storage::ObjectStorage::new(&storage_cfg)
            .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
        let source =
            llm::DbModelSource::new(self.db.clone(), Arc::new(FixedKeyProvider([7u8; 32])));
        Arc::new(AgentDeps {
            db: self.db.clone(),
            transcript: Arc::new(transcript::TranscriptStore::new(self.db.clone(), st1)),
            sessions: Arc::new(session::DbSessionService::new(
                self.db.clone(),
                transcript::TranscriptStore::new(self.db.clone(), st2),
            )),
            resolver: Arc::new(llm::ModelResolver::new(Arc::new(source))),
            tools: Arc::clone(&self.tools),
            attachments: Arc::new(attachments::AttachmentNormalizer::new(
                attachments::NormalizeConfig::default(),
            )),
            governor: Arc::new(tools::OutputGovernor::new(
                2048,
                util::redact::Redactor::new(),
            )),
            approvals,
            lease_store,
            approval_timeout: Duration::from_secs(30),
            window_slot: None,
            board: None,
            subagent: Arc::new(SubagentSlot::empty()),
            durable_runs: None,
            memory: None,
            audit: None,
            workspace: None,
        })
    }

    pub fn transcript_reader(&self) -> transcript::TranscriptStore {
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: self.dir.join("obj").display().to_string(),
            bucket: String::new(),
            ..Default::default()
        };
        let st = transcript::storage::ObjectStorage::new(&storage_cfg)
            .unwrap_or_else(|e| panic!("storage: {e}"));
        transcript::TranscriptStore::new(self.db.clone(), st)
    }

    pub fn bus_for_node(&self) -> Arc<dyn SessionFrameBus> {
        Arc::new(TestFrameBus {
            bus: EventBus::new(Arc::clone(&self.broker) as Arc<dyn kv_core::PubSub>),
        })
    }

    pub async fn stores(&self) -> Arc<NativeStores> {
        let st = Arc::new(
            NativeStores::connect_sqlite(&self.run_url)
                .await
                .unwrap_or_else(|e| panic!("connect stores: {e}")),
        );
        if let Some(p) = st.steer.sqlite_pool() {
            self.native_pools
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(p.clone());
        }
        st
    }

    pub fn node_control(
        &self,
        cfg: &NativeKernelConfig,
        stores: Arc<NativeStores>,
    ) -> Arc<NativeControlPlane> {
        self.node_control_full(cfg, stores, None)
    }

    /// P2：带审批域 deps 的控制面（`approve_by_call` 的窄表回填面需要它）。
    pub fn node_control_full(
        &self,
        cfg: &NativeKernelConfig,
        stores: Arc<NativeStores>,
        approvals: Option<Arc<dyn tools::ApprovalStore>>,
    ) -> Arc<NativeControlPlane> {
        Arc::new(NativeControlPlane::new(
            cfg.clone(),
            self.make_deps_full(approvals),
            Arc::new(SliceRunStore::new(stores.inner_runs.clone())),
            stores,
            self.bus_for_node(),
        ))
    }

    pub fn spawn_node(
        &self,
        cfg: &NativeKernelConfig,
        stores: Arc<NativeStores>,
        models: Arc<dyn NativeModelProvider>,
        start_worker: bool,
        custom_worker_cfg: Option<adk_server::background::DurableWorkerConfig>,
    ) -> Arc<SimNode> {
        self.spawn_node_full(cfg, stores, models, start_worker, custom_worker_cfg, None)
    }

    /// P2：带审批域 deps 的节点（审批闭环测试用）。
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_node_full(
        &self,
        cfg: &NativeKernelConfig,
        stores: Arc<NativeStores>,
        models: Arc<dyn NativeModelProvider>,
        start_worker: bool,
        custom_worker_cfg: Option<adk_server::background::DurableWorkerConfig>,
        approvals: Option<Arc<dyn tools::ApprovalStore>>,
    ) -> Arc<SimNode> {
        let deps = self.make_deps_full(approvals);
        let slice_runs = Arc::new(SliceRunStore::new(stores.inner_runs.clone()));
        let executor = Arc::new(NativeExecutor::new(
            cfg.clone(),
            Arc::clone(&deps),
            models,
            Arc::clone(&stores),
            Arc::clone(&slice_runs),
            self.bus_for_node(),
        ));
        let worker = if start_worker {
            Some(Arc::new(match custom_worker_cfg {
                Some(wc) => NativeWorker::spawn_with_config(&executor, wc),
                None => NativeWorker::spawn(&executor),
            }))
        } else {
            None
        };
        let mut control =
            NativeControlPlane::new(cfg.clone(), deps, slice_runs, stores, self.bus_for_node());
        if let Some(w) = &worker {
            control = control.with_local_worker(w);
        }
        Arc::new(SimNode {
            control: Arc::new(control),
            executor,
            worker,
        })
    }

    pub async fn cleanup(self) {
        // 显式关闭共享池（SeaORM 与 sqlx 关闭对全部克隆句柄生效），再短重试删临时目录——
        // 最后一个 fixture 也无残留（评审 §三.3 卫生项收口）。
        let pools: Vec<sqlx::SqlitePool> = self
            .native_pools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for p in pools {
            p.close().await;
        }
        self.db.close().await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        for _ in 0..30 {
            if std::fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

pub struct SimNode {
    pub control: Arc<NativeControlPlane>,
    pub executor: Arc<NativeExecutor>,
    pub worker: Option<Arc<NativeWorker>>,
}

pub fn run_input(run_id: &str, text: &str) -> RunInput {
    RunInput {
        run_id: run_id.into(),
        trace_id: format!("trace-{run_id}"),
        messages: vec![wire::dto::RunMessage {
            role: "user".into(),
            text: text.into(),
        }],
        attachments: Vec::new(),
        model_override: None,
        thinking: false,
    }
}

pub fn partial_text(text: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content::new("model").with_text(text));
    r.partial = true;
    r.turn_complete = false;
    r
}

pub fn final_text(text: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content::new("model").with_text(text));
    r.turn_complete = true;
    r
}

pub fn is_terminal_ev(ev: &wire::SseEvent) -> bool {
    matches!(
        ev,
        wire::SseEvent::RunFinished { .. }
            | wire::SseEvent::RunError { .. }
            | wire::SseEvent::RunInterrupted { .. }
    )
}

pub async fn wait_until<F, Fut>(label: &str, timeout: Duration, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if f().await {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "等待超时：{label}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub async fn collect_until_terminal(
    rx: &mut mpsc::Receiver<wire::SseEvent>,
    timeout: Duration,
) -> Vec<wire::SseEvent> {
    let mut out = Vec::new();
    let _ = tokio::time::timeout(timeout, async {
        while let Some(ev) = rx.recv().await {
            let term = is_terminal_ev(&ev);
            out.push(ev);
            if term {
                break;
            }
        }
    })
    .await;
    out
}

pub struct SlowEchoTool {
    pub delay: Duration,
    pub started: Arc<AtomicBool>,
    pub active: Arc<AtomicUsize>,
    pub max_active: Arc<AtomicUsize>,
}

impl std::fmt::Debug for SlowEchoTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlowEchoTool").finish()
    }
}

#[async_trait::async_trait]
impl adk_core::Tool for SlowEchoTool {
    fn name(&self) -> &str {
        "slow_echo"
    }
    fn description(&self) -> &str {
        "延时回显测试工具"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        self.started.store(true, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(serde_json::json!({ "echo": args }))
    }
}

pub struct CountedApprovalTool {
    pub name: String,
    pub require_confirm: bool,
    pub calls: Arc<AtomicUsize>,
}

impl std::fmt::Debug for CountedApprovalTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CountedApprovalTool")
            .field("name", &self.name)
            .finish()
    }
}

#[async_trait::async_trait]
impl adk_core::Tool for CountedApprovalTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "计数测试工具"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::NonIdempotent
    }
    fn requires_confirmation(&self, _args: &serde_json::Value) -> bool {
        self.require_confirm
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({ "ok": true, "args": args }))
    }
}

pub fn build_registry(tools: Vec<Arc<dyn adk_core::Tool>>) -> Arc<dyn adk_core::Toolset> {
    let mut reg = tools::ToolRegistry::new().with_name("native-test-tools");
    for t in tools {
        reg.register(t);
    }
    Arc::new(reg)
}

pub fn scripted_provider(
    script: Vec<ScriptedResponse>,
) -> (Arc<ScriptedLlm>, Arc<dyn NativeModelProvider>) {
    let llm = Arc::new(ScriptedLlm::new("scripted-test", script));
    let provider = MapModelProvider::with_default(llm.clone());
    (llm, Arc::new(provider) as Arc<dyn NativeModelProvider>)
}

pub fn simple_cfg() -> NativeKernelConfig {
    NativeKernelConfig {
        queue: format!("native-test-{}", Uuid::now_v7().simple()),
        lease_ttl: Duration::from_secs(6),
        poll_interval: Duration::from_millis(40),
        max_concurrent_runs: 4,
        max_attempts: 3,
        retry_initial: Duration::from_millis(40),
        ..NativeKernelConfig::default()
    }
}
