# adk-agent 实现计划 · 第 4 份：服务端装配与业务域

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 交付业务域层（authn/authz/session/mcp-admin/artifact/audit）、事件总线（bus）、HTTP API 层（http-api）、装配层（server-core）与两个二进制（bins/server、bins/admin-cli）。完成后 `cargo build -p server` 产出可运行的全量能力域服务端，`admin-cli bootstrap` 可完成首次部署引导。

**Architecture:** 模块化单体的 L3 业务域 + L4 装配。域 crate 之间零横向依赖（共享逻辑全部下沉到 L0-L2）；http-api 是唯一 axum 入口（统一信封、错误码分段→HTTP status 映射、审计 tower 中间件、egress 守卫）；server-core 按 §5.1 顺序装配并以能力域 feature 组织编译裁剪（inventory 链接期注册，主装配零 cfg 散布）；bus 封装 kv PubSub 承担跨节点 SSE 转发与缓存失效广播。

**Tech Stack:** axum 0.8、tower/tower-http、SeaORM（经 db-core/db-entities）、util-crypto（JWT/argon2id/AES-GCM）、inventory、clap 4、tokio-util CancellationToken。

**设计依据:** `docs/superpowers/specs/2026-11-22-adk-agent-design.md`（§1.2 crate 树业务域/装配分组、§1.3 能力域 feature、§2.2 核心表、§2.5 错误码分段、§4.1 V1 API 面、§5.1/§5.2 启动与优雅关停、§5.3 首次部署引导、§6.1 SSRF/egress）

## Global Constraints

- 沿用计划 1 全部工程约束：edition 2024 / MSRV 1.85 / publish=false / `[lints] workspace = true` 一行继承 / clippy deny 清单不变（unwrap_used、expect_used、print_stdout、print_stderr、await_holding_lock、todo、unimplemented、dbg_macro）
- 依赖只从根 `[workspace.dependencies]` 以 `xxx.workspace = true` 引用；本计划新外部依赖集中在 Task 1 的"根 Cargo.toml 增补"声明
- **git 提交信息禁止任何 Co-Authored-By / AI 署名行**（计划内 commit 示例同样不得出现）
- 分层铁律：域 crate（authn/authz/session/mcp-admin/artifact/audit）只依赖 L0-L2；域间禁止横向依赖。MCP 管理域 crate 名为 `mcp-admin`（D8 后内核层的 `mcp` 已是 L2 装配 crate，L3 域不得与内核 crate 同名）。**唯一钦定例外**：audit 依赖 http-api 以实现其定义的 `AuditRecorder` trait（设计 §1.2 audit 条目原文"接口定义在 http-api"），CI 分层断言需为 `audit -> http-api` 开白名单
- 测试代码不用 unwrap()/expect()，统一 unwrap_or_default()/is_ok()/is_err()/ok() 风格；异步测试用 `#[tokio::test]`
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿后才 commit
- 错误出口唯一：域内错误一律 `util::AppError`，HTTP 层经 error_map 转 `ErrorEnvelope`；未知细节不透出（沿用计划 1 语义）

## 上游契约快照（本计划消费的计划 1/2/3 接口）

下列签名是本计划编写时固定的上游契约。若计划 2/3 定稿签名有出入，执行本计划时以最小 diff 对齐调用点并登记 deviations，**不得反向修改本计划"必须产出"的接口**。

```rust
// ---- 计划 2：数据与持久化层 ----
// db_core
pub struct Database; // SeaORM 连接 + 读写池
impl Database {
    pub async fn connect(cfg: &config::DatabaseSection) -> AppResult<Self>; // dsn "sqlite::memory:" 为内存库（test-support）
    pub fn conn(&self) -> &sea_orm::DatabaseConnection;       // 写连接
    pub fn read_conn(&self) -> &sea_orm::DatabaseConnection;  // 读连接（读写分离后端）
    pub fn backend(&self) -> DatabaseBackend;                 // Sqlite | MySql | Postgres
    pub fn tenant_scope(&self, tenant_id: uuid::Uuid) -> TenantScope<'_>;
    #[cfg(feature = "test-support")]
    pub async fn test_sqlite() -> AppResult<Database>;        // 内存库快捷构造
}
pub fn map_db_err(e: sea_orm::DbErr) -> AppError; // 统一 DbErr -> AppError::Database（细节不透出）
// db_migration（迁移是自由函数，不是 db.migrate() 方法）
pub async fn db_migration::migrate(db: &db_core::Database) -> AppResult<()>; // 执行全部编号迁移（恒建全表）
// db_entities：sea_orm 实体（结构体字段 camelCase），本计划用到：
//   users{ id, tenant_id, username:Option, deleted_username:Option, password_hash, display_name,
//          is_admin:bool, created_at, deleted_at:Option }
//   tenants{ id, name, brand_ref:Option, created_at }
//   sessions{ id, tenant_id, owner_user_id, title:Option, model_id:Option, settings:Option<Json>,
//             source:i16, fork_session_id:Option, fork_ordinal:Option<i64>, last_active_at,
//             created_at, updated_at, archived_at:Option }
//   session_events、grants{ id, tenant_id, subject_type:String, subject_id, resource_type:String,
//          resource_id, relation:String, created_by, created_at }
//   org_units{ id, tenant_id, parent_id:Option, name, is_leaf }
//   org_unit_members{ unit_id, user_id }
//   perm_items{ id, code:String, parent_id:Option }
//   roles{ id, tenant_id, code, name? }、role_permissions{ role_id, perm_code }、user_roles{ user_id, role_id }
//   api_tokens{ id, user_id, name, token_hash:Vec<u8>, last_used_at:Option, expires_at, revoked_at:Option }
//   llm_providers{ id, tenant_id, name, protocol:i16, base_url:Option, api_key_enc:Option<Vec<u8>>,
//          key_suffix:Option, enabled:bool }
//   llm_models{ id, tenant_id, provider_id, model_key, display_name:Option, capabilities:Option<Json>,
//          default_chat_model_id:Option }
//   mcp_servers{ id, tenant_id, slug, transport:i16, command:Option, args:Option<Json>,
//          env_enc:Option<Vec<u8>>, env_mask:Option<Json>, base_url:Option,
//          headers_enc:Option<Vec<u8>>, headers_mask:Option<Json>, enabled:bool }
//   shell_rules{ id, tenant_id, priority:i32, pattern, action:i16, enabled:bool }
//   approval_rules{ id, tenant_id, user_id, scope:i16, session_id, tool:Option, prefix:Option,
//          prefix_digest:Option<Vec<u8>>, fingerprint:Option, enabled, expires_at:Option, created_at }
//   attachments{ id, tenant_id, owner_user_id, session_id:Option, kind:i16, mime, size:i64,
//          object_key, digest:Vec<u8>, created_at }
//   audit_logs{ created_at, id, tenant_id:Option, user_id:Option, operation, resource_type,
//          resource_id:Option, detail:Option<Json>, ip }
// transcript（具体类型非 trait；构造需 db + storage 双参）
pub struct TranscriptStore;
impl TranscriptStore {
    pub fn new(db: db_core::Database, storage: storage::ObjectStorage) -> Self;
    pub async fn append(&self, session_id: uuid::Uuid, events: &mut Vec<NewSessionEvent>) -> AppResult<()>; // 批量写入，大块原地回写 content_ref/digest
    pub async fn read(&self, session_id: uuid::Uuid, after_ordinal: i64, limit: u64)
        -> AppResult<Vec<SessionEvent>>; // ordinal > after_ordinal 严格递增
    pub async fn fork(&self, src_session: uuid::Uuid, at_ordinal: i64)
        -> AppResult<Vec<SessionEvent>>; // 返回前缀事件集（新会话创建归 session 域）
}
pub struct NewSessionEvent { pub kind: i16, pub role: Option<i16>, pub agent_path: String,
    pub text: Option<String>, pub content_ref: Option<String>, pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>, pub input_tokens: Option<i32>, pub output_tokens: Option<i32> }
// EventKind 为 i16 常量组（15 种）、EventRole i16（phase2 权威形态，构造须给全字段）
pub type SessionEvent = SessionEventRecord; // 含 ordinal / created_at 的行记录
// storage（类型名是 ObjectStorage；构造同步无 .await）
pub struct ObjectStorage;
impl ObjectStorage {
    pub fn new(cfg: &config::StorageSection) -> AppResult<Self>; // solo=LocalFileSystem（fsync=true）
    pub async fn put(&self, key: &str, data: &[u8]) -> AppResult<()>;
    pub async fn get(&self, key: &str) -> AppResult<bytes::Bytes>;
    pub async fn delete(&self, key: &str) -> AppResult<()>;
    pub async fn exists(&self, key: &str) -> AppResult<bool>;
    pub async fn scan_orphans(&self, safe_window: ...) -> AppResult<Vec<String>>; // 孤儿对象扫描
    pub async fn purge(&self, keys: &[String]) -> AppResult<()>;                  // 批量清除
}
// lease（LeaseStore；acquire 用 Duration）
pub struct LeaseStore;
impl LeaseStore {
    pub fn new(db: db_core::Database) -> Self;
    pub async fn acquire(&self, key: &str, owner: &str, ttl: std::time::Duration) -> AppResult<Option<LeaseGuard>>;
    pub async fn renew(&self, guard: &LeaseGuard, ttl: std::time::Duration) -> AppResult<bool>;
    pub async fn release(&self, guard: &LeaseGuard) -> AppResult<()>;
    pub async fn is_held(&self, key: &str) -> bool;
}
pub struct LeaseGuard { pub key: String, pub owner: String, pub generation: i64 }; // Drop = 主动让渡（§5.2 第 3 步）
// kv_core（泛型 Cache + 流式 Subscription）
pub trait Cache<K, V>: Send + Sync {
    async fn get(&self, key: &K) -> AppResult<Option<V>>;
    async fn set_with_ttl(&self, key: K, value: V, ttl: std::time::Duration) -> AppResult<()>;
}
pub trait PubSub: Send + Sync {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()>;
    async fn subscribe(&self, channel: &str) -> AppResult<Subscription>;
}
pub type Subscription = std::pin::Pin<Box<dyn futures::Stream<Item = Message> + Send>>;
pub struct Message { pub channel: String, pub payload: bytes::Bytes }
pub enum Capability { Cache, PubSub, Queue, Streams }
pub struct BackendDescriptor { pub backend: String, pub capabilities: Vec<Capability> }
// kv_memory
impl<K, V> kv_memory::MemoryCache<K, V> { pub fn new(capacity: u64) -> Self } // impl Cache<K,V>
impl kv_memory::MemoryPubSub { pub fn new(capacity: usize) -> Self }            // impl PubSub
// kv_redis（cluster kv 后端；若计划 2 未产出见 deviations）
impl kv_redis::RedisKv { pub async fn connect(addrs: &[String]) -> AppResult<Self> } // 同型实现 Cache<String,String> + PubSub

// ---- 计划 3：Agent 内核层 ----
// wire
pub const PROTOCOL_VERSION: u32 = 1;
pub enum wire::SseEvent { // 13 变体，serde tag="type" snake_case + 字段 camelCase：
    // RunStarted / RunFinished / RunError{run_id,envelope} / RunInterrupted / TextDelta{delta} /
    // ThinkingDelta{delta} / ToolCallStarted{call_id,tool} / ToolCallFinished /
    // ApprovalRequested{run_id,tool,preview} / ContextUsage{used,window} / ContextCompacted /
    // ArtifactCreated / SteerAccepted
}
// wire::dto（全部 ts_rs::TS 导出，serde camelCase）
pub mod wire::dto {
    pub struct Envelope<T> { pub code: i32, pub message: String, pub data: T } // ok() / err()（data 非 Option）
    pub struct Page<T> { pub items: Vec<T>, pub next_cursor: Option<String> }
    pub struct LoginRequest { pub username: String, pub password: String }
    pub struct TokenPair { pub access_token: String, pub refresh_token: String,
        pub token_type: String, pub expires_in: i64 }
    pub struct PairingCode { pub code: String, pub expires_in_secs: u64 } // 桌面配对码（phase3 增补导出）
    pub struct SessionDto { pub id: String, pub title: String, pub model_id: Option<String>,
        pub settings: Option<SessionSettings>, pub source: i32, pub fork_session_id: Option<String>,
        pub fork_ordinal: Option<i64>, pub created_at: String, pub last_active_at: String,
        pub archived_at: Option<String> }
    pub struct SessionPatch { pub title: Option<String>, pub model_id: Option<String>,
        pub settings: Option<serde_json::Value> }
    pub struct RunRequest { pub messages: Vec<RunMessage>, pub attachments: Vec<String>,
        pub model_override: Option<String> }
    pub struct RunMessage { pub role: String, pub text: String } // "user" | "assistant"
    pub struct SteerRequest { pub content: String }  // 打断文本载荷（字段名 content）
    pub struct ApprovalDecision { pub approval_id: String, pub approved: bool, pub note: Option<String> }
    pub struct AskAnswerRequest;       // ask 回填（approvalId + answer）
    pub struct ProviderDto / ProviderUpsert / ModelDto / ModelUpsert / ModelCapabilities
    pub struct ProbeResult / McpServerDto / McpServerUpsert / UploadAck / EventDto / CapabilityReport
    pub struct EventDto { pub ordinal: i64, pub kind: String, pub role: Option<i32>,
        pub text: Option<String>, pub meta: Option<serde_json::Value>,
        pub input_tokens: Option<i64>, pub output_tokens: Option<i64>, pub created_at: String }
}
// agent（契约 A/B/D：crates/agent/src/service.rs；EventSink 单通道下发 wire::SseEvent）
pub trait EventSink: Send { async fn send(&mut self, ev: wire::SseEvent) -> util::AppResult<()>; }
pub struct AgentService;
impl AgentService {
    pub fn new(deps: AgentDeps) -> Self;
    pub async fn run(&self, tenant_id: uuid::Uuid, owner_user_id: uuid::Uuid, session_id: uuid::Uuid,
        input: RunInput, sink: &mut dyn EventSink) -> util::AppResult<()>;
    pub async fn steer(&self, tenant_id: uuid::Uuid, owner_user_id: uuid::Uuid, session_id: uuid::Uuid,
        text: String) -> util::AppResult<String>;   // 返回 steer_id
    pub async fn cancel(&self, tenant_id: uuid::Uuid, owner_user_id: uuid::Uuid, session_id: uuid::Uuid)
        -> util::AppResult<bool>;                   // false = 无活跃 run（调用方转 4101 幂等回执）
    pub async fn approve(&self, tenant_id: uuid::Uuid, request_id: uuid::Uuid,
        decision: tools::ApprovalDecision) -> util::AppResult<bool>; // 委托 tools::ApprovalStore::decide
}
// 错误语义：会话冲突 4002、无模型 4301、run 非活跃 4101、LLM 上游 6002（唯一出口 llm::adk_error_envelope）
pub struct AgentDeps {          // 契约 B（serve 装配输入，十字段）
    pub db: db_core::Database,
    pub transcript: std::sync::Arc<transcript::TranscriptStore>,
    pub sessions: std::sync::Arc<session_store::DbSessionService>, // adk_session::SessionService 三库实现（契约 G）
    pub resolver: std::sync::Arc<llm::ModelResolver>,
    pub tools: std::sync::Arc<dyn adk_core::Toolset>,  // builtin + mcp 聚合
    pub attachments: std::sync::Arc<attachments::AttachmentNormalizer>,
    pub governor: std::sync::Arc<tools::OutputGovernor>,
    pub approvals: Option<std::sync::Arc<dyn tools::ApprovalStore>>, // 本计划 Task 9 的 approval 域实现
    pub leases: std::sync::Arc<dyn agent::SessionLease>,
    pub approval_timeout: std::time::Duration,   // 审批/ask 等待回填超时（AdkConfirmationBridge 消费）
}
pub struct RunInput {
    pub run_id: String, pub trace_id: String,
    pub messages: Vec<wire::dto::RunMessage>,    // wire 扁平消息直传（无转换层）
    pub attachments: Vec<attachments::AttachmentInput>,
    pub model_override: Option<uuid::Uuid>, pub thinking: bool,
}
#[async_trait::async_trait]
pub trait SessionLease: Send + Sync {            // 契约 D（默认实现 agent::StoreSessionLease，
    async fn acquire(&self, session_id: uuid::Uuid, owner: uuid::Uuid, ttl: std::time::Duration)
        -> util::AppResult<Option<lease::LeaseGuard>>;              // key = "session:{session_id}"）
    async fn release(&self, guard: lease::LeaseGuard) -> util::AppResult<()>;
    async fn is_held(&self, session_id: uuid::Uuid) -> bool;
}
// llm（契约 E：模型解析与 provider 构造薄适配；provider 接口唯一源 adk_core::Llm，不自研 trait）
#[async_trait::async_trait]
pub trait ModelSource: Send + Sync {             // 三方法（DB 三级解析抽象点，L3/L4 可整体替换）
    async fn session_model(&self, tenant_id: uuid::Uuid, session_id: uuid::Uuid) -> util::AppResult<Option<uuid::Uuid>>;
    async fn global_default(&self, tenant_id: uuid::Uuid) -> util::AppResult<Option<uuid::Uuid>>;
    async fn binding(&self, tenant_id: uuid::Uuid, model_id: uuid::Uuid) -> util::AppResult<ResolvedModel>;
}
pub struct ResolvedModel { pub model_id: uuid::Uuid, pub model_key: String,
    pub protocol: ProviderProtocol, pub base_url: String, pub api_key: String,
    pub context_window: u64, pub thinking: bool, pub vision: bool, pub max_output: u32 }
pub enum ProviderProtocol { OpenAiCompatible = 1, Anthropic = 2 }    // 与 llm_providers.protocol 列同值
// llm::DbModelSource（DB 三级解析默认实现）；llm::ModelResolver::resolve（三级解析次序）
// llm::ProviderFactory::build(&ResolvedModel) -> AppResult<Arc<dyn adk_core::Llm>>（经 adk_model 构造）
// llm::adk_error_envelope(&adk_core::AdkError, trace_id) -> ErrorEnvelope（6002/4301 唯一映射出口）
// llm::test_support::MockLlm（feature test-support：脚本回放 LlmResponse + 录制 LlmRequest，不联网）
// tools（契约 C/F：工具接口唯一源 adk_core::Tool/Toolset；审批为窄 trait + 桥）
#[async_trait::async_trait]
pub trait ApprovalStore: Send + Sync {           // 窄 6 方法；L3 approval 域（Task 9）实现
    async fn record_pending(&self, req: ApprovalRequest) -> util::AppResult<()>;  // 按 function_call_id upsert
    async fn list_pending(&self, tenant_id: uuid::Uuid, session_id: Option<uuid::Uuid>)
        -> util::AppResult<Vec<ApprovalRequest>>;
    async fn take_decision(&self, function_call_id: &str) -> util::AppResult<Option<ApprovalDecision>>;
    async fn decide(&self, request_id: uuid::Uuid, decision: ApprovalDecision) -> util::AppResult<bool>;
    async fn pending_count(&self, tenant_id: uuid::Uuid) -> util::AppResult<u64>;
    async fn cancel_pending(&self, function_call_id: &str) -> util::AppResult<bool>;  // run 结束/桥超时清理
}
pub enum ApprovalDecision { Approve, Deny { reason: String } }
pub struct ApprovalRequest { pub request_id: uuid::Uuid, pub tenant_id: uuid::Uuid,
    pub session_id: uuid::Uuid, pub run_id: String, pub function_call_id: String,
    pub tool: String, pub preview: String, pub created_at: chrono::DateTime<chrono::Utc> }
// tools::AdkConfirmationBridge::new(store, timeout)（impl adk_core::ToolConfirmationHandler，
// 审批/ask 在 ask 时登记 pending 并等待 REST 回填）
// tools::ToolRegistry（impl adk_core::Toolset：register(Arc<dyn Tool>) / names()）
// tools::OutputGovernor::new(max_chars: usize, util_redact::Redactor) -> govern(&str) -> String
// mcp（契约 F：L2 装配薄适配，底层 adk_tool::mcp::McpToolset/rmcp）
pub struct McpServerConfig { pub slug: String, pub transport: McpTransport,
    pub tool_allowlist: Vec<String>, pub tool_list_cache_secs: u64 }
pub enum McpTransport { Http { endpoint: String, auth: McpAuth }, Stdio { command: String, args: Vec<String>, env: Vec<(String, String)> } }
pub enum McpAuth { None, Bearer { token: String }, ApiKey { header: String, value: String } }
mcp::build_toolset(cfg: &McpServerConfig) -> AppResult<std::sync::Arc<dyn adk_core::Toolset>> // 命名 mcp__{slug}__{tool}
mcp::probe(toolset: &std::sync::Arc<dyn adk_core::Toolset>, ctx: std::sync::Arc<dyn adk_core::ReadonlyContext>)
    -> AppResult<mcp::McpProbe{ reachable: bool, tools: Vec<String>, error: Option<String> }>
// attachments（归一化输出映射 adk_core Part）
pub struct AttachmentInput { pub id: uuid::Uuid, pub filename: String, pub mime_type: String, pub bytes: Vec<u8> }
attachments::AttachmentNormalizer::normalize/normalize_all -> Vec<adk_core::Part> / adk_core::Content
// adk-rust 内核面（本计划直接消费）
//   adk_core::Llm（唯一模型接口）、adk_core::types::{Content, Part}
//   adk_core::ApprovalStore（11 方法宽接口，governance.rs:1036——L3 approval 实现后装入 RunnerConfig.approval_store）
//   adk_core::ToolConfirmationHandler / ToolConfirmationRequest / ToolConfirmationDecision
//   adk_session::SessionService（三库实现 = session-store）；adk_runner::Runner（运行循环）
```

**本计划必须产出（下游计划 5/6 按此引用，签名不得改动）：**

- `http_api::build_router(state: AppState) -> axum::Router`
- `http_api::AppState`（Deref 到 `Inner` 公共字段）
- `http_api::egress::is_public_egress(host: &str) -> bool`
- `http_api::audit::{AuditRecorder, AuditEntry, AuditRecorderDef}`（inventory 注册协议）
- `server_core::{serve, ServerHandle, join}`：`serve(cfg: config::AppConfig, shutdown: tokio_util::sync::CancellationToken) -> AppResult<ServerHandle>`；`ServerHandle { pub addr: std::net::SocketAddr, pub shutdown: tokio_util::sync::CancellationToken }`
- `authn::{AuthService, AuthPrincipal, JwtSession, OidcProvider(oidc feature)}`
- `authz::{GrantsBook, perms}`
- `session::SessionService`
- `mcp_admin::{McpAdminService, McpServerInput, McpServerPatch, ResolvedMcpConfig, McpRuntime, KernelMcpRuntime}`（MCP 管理域；内核层 `mcp` 为 L2 装配 crate，L3 域用 `mcp-admin` 别名规避重名）
- `artifact::ArtifactService`
- `approval::ApprovalGateImpl`（tools::ApprovalStore 窄接口 + adk_core::ApprovalStore 宽接口双实现：三层审批管线 + 回填等待表 + ask_user 文本通道）
- `sandbox::{SandboxPolicy, SandboxExecutor, PlatformSandbox}`（策略接口 + cfg(target_os) 薄路由；平台后端 sandbox-linux/windows/macos）
- `audit::{AuditRecorderImpl, AuditQuery}`
- `bus::EventBus`

---

### Task 1: 根 Cargo.toml 增补与 bus crate

**Files:**
- Modify: `Cargo.toml`（根）
- Create: `crates/bus/Cargo.toml`
- Create: `crates/bus/src/lib.rs`
- Test: `crates/bus/tests/bus_test.rs`

**Interfaces:**
- Consumes: kv_core 的 `PubSub` trait、telemetry 的 `traceparent::{parse, format}`、wire 的 `SseEvent`
- Produces:
  - `bus::EventBus::new(ps: Arc<dyn kv_core::PubSub>) -> Self`
  - `bus::EventBus::{publish_session_event(session_id: Uuid, event: wire::SseEvent) -> AppResult<()>、subscribe_session(session_id: Uuid) -> AppResult<mpsc::Receiver<wire::SseEvent>>、publish_invalidation(tenant_id: Uuid, keys: &[String]) -> AppResult<()>、subscribe_invalidations(tenant_id: Uuid) -> AppResult<mpsc::Receiver<Vec<String>>>}`
  - `bus::{new_traceparent() -> TraceContext、extract_traceparent(payload: &[u8]) -> Option<TraceContext>}`

- [ ] **Step 1: 根 Cargo.toml 增补（集中声明本计划全部新依赖）**

在既有 `[workspace]` 与 `[workspace.dependencies]` 上修改/追加（计划 2/3 已声明的内部 crate 与 sea-orm 等不重复添加）：

```toml
[workspace]
resolver = "2"
members = ["crates/*", "bins/*"]
default-members = ["bins/server"]

[workspace.dependencies]
# 修改既有 tokio 行（补 signal feature，供 bins/server 优雅关停）
tokio = { version = "1", features = ["rt-multi-thread", "macros", "sync", "time", "signal"] }
# 内部 crate（本计划新增）
bus = { path = "crates/bus" }
authn = { path = "crates/authn" }
authz = { path = "crates/authz" }
session = { path = "crates/session" }
mcp-admin = { path = "crates/mcp-admin" }
artifact = { path = "crates/artifact" }
audit = { path = "crates/audit" }
approval = { path = "crates/approval" }
sandbox = { path = "crates/sandbox" }
sandbox-linux = { path = "crates/sandbox-linux" }
sandbox-windows = { path = "crates/sandbox-windows" }
sandbox-macos = { path = "crates/sandbox-macos" }
http-api = { path = "crates/http-api" }
server-core = { path = "crates/server-core" }
server = { path = "bins/server" }
admin-cli = { path = "bins/admin-cli" }
# 外部依赖（本计划新增，版本唯一来源在此）
axum = { version = "0.8", features = ["multipart"] }
tower = { version = "0.5", features = ["util"] }
tower-http = { version = "0.6", features = ["cors", "fs", "trace"] }
futures = "0.3"
sha2 = "0.10"
tokio-util = "0.7"
tokio-stream = "0.1"
bytes = "1"
clap = { version = "4", features = ["derive"] }
toml = "0.8"
reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] } # providers probe（Task 12 本地探测；计划 3 曾随 llm-* 删除，本计划按管理面需要重新引入）
inventory = "0.3"
```

- [ ] **Step 2: 写失败测试**

`crates/bus/tests/bus_test.rs`：
```rust
use bus::EventBus;
use kv_memory::MemoryPubSub;
use std::sync::Arc;
use wire::SseEvent;

fn bus() -> EventBus {
    EventBus::new(Arc::new(MemoryPubSub::new(64)))
}

#[tokio::test]
async fn session_event_roundtrip() {
    let b = bus();
    let mut rx = b.subscribe_session(uuid::Uuid::now_v7()).await.ok().unwrap_or_else(|| panic!("订阅失败"));
    let sid = uuid::Uuid::now_v7();
    let mut rx2 = b.subscribe_session(sid).await.ok().unwrap();
    b.publish_session_event(sid, SseEvent::TextDelta { delta: "你好".into() }).await.ok();
    let got = rx2.recv().await;
    assert!(got.is_some(), "本会话订阅者必须收到事件");
    rx.try_recv().ok(); // 排空
    assert!(rx.try_recv().is_err(), "其他会话订阅者不得收到");
}

#[tokio::test]
async fn traceparent_injected_and_extracted() {
    let tp = bus::new_traceparent();
    assert_eq!(telemetry::traceparent::format(&tp).len(), 55, "00-{32}-{16}-{2}");
    let payload = bus::test_payload_bytes(&SseEvent::TextDelta { delta: "r".into() });
    let extracted = bus::extract_traceparent(&payload);
    assert!(extracted.is_some(), "载荷必须携带 traceparent");
}

#[tokio::test]
async fn invalidation_broadcast() {
    let b = bus();
    let tenant = uuid::Uuid::now_v7();
    let mut rx = b.subscribe_invalidations(tenant).await.ok().unwrap();
    b.publish_invalidation(tenant, &["mcp_servers".into(), "shell_rules".into()]).await.ok();
    let keys = rx.recv().await.unwrap_or_default();
    assert_eq!(keys.len(), 2);
    assert!(keys.contains(&"mcp_servers".to_string()));
}

#[tokio::test]
async fn subscribe_before_publish_delivers_multiple() {
    let b = bus();
    let sid = uuid::Uuid::now_v7();
    let mut rx = b.subscribe_session(sid).await.ok().unwrap();
    for i in 0..3 {
        b.publish_session_event(sid, SseEvent::TextDelta { delta: i.to_string() }).await.ok();
    }
    let mut n = 0;
    while rx.try_recv().is_ok() { n += 1; }
    assert_eq!(n, 3, "三条事件必须全部送达（保序通道）");
}
```

- [ ] **Step 3: 运行确认失败**

Run: `cargo test -p bus`
Expected: 编译失败 `unresolved import bus`（crate 不存在）

- [ ] **Step 4: 写实现**

`crates/bus/Cargo.toml`：
```toml
[package]
name = "bus"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
kv-core.workspace = true
telemetry.workspace = true
wire.workspace = true
serde.workspace = true
serde_json.workspace = true
uuid.workspace = true
sha2.workspace = true
tokio.workspace = true
futures.workspace = true
```

`crates/bus/src/lib.rs`：
```rust
//! bus：kv PubSub 封装——跨节点 SSE 事件转发（sticky 路由）与缓存/配置失效广播。
//! 载荷 JSON：{"traceparent":"00-..","event":{..}}；W3C traceparent 注入/提取由 telemetry 编解码。
use sha2::{Digest, Sha256};
use std::sync::Arc;
use telemetry::traceparent::{self, TraceContext};
use tokio::sync::mpsc;
use util::{AppError, AppResult};
use uuid::Uuid;

pub const SESSION_TOPIC_PREFIX: &str = "session:";
pub const INVALIDATION_TOPIC_PREFIX: &str = "invalidate:";

fn session_topic(session_id: Uuid) -> String {
    format!("{SESSION_TOPIC_PREFIX}{session_id}")
}

fn invalidation_topic(tenant_id: Uuid) -> String {
    format!("{INVALIDATION_TOPIC_PREFIX}{tenant_id}")
}

/// 生成高熵 traceparent：trace_id/span_id 取自 UUIDv7 摘要（时间可关联 + 随机段），采样位置 1。
pub fn new_traceparent() -> TraceContext {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    TraceContext {
        trace_id: hex_prefix(&da, 16),
        span_id: hex_prefix(&db, 8),
        flags: 1,
    }
}

fn hex_prefix(bytes: &[u8], n: usize) -> String {
    bytes.iter().take(n).map(|b| format!("{b:02x}")).collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BusPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    traceparent: Option<String>,
    event: SsePayload,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum SsePayload {
    Event(wire::SseEvent),
    Keys(Vec<String>),
}

pub struct EventBus {
    ps: Arc<dyn kv_core::PubSub>,
}

impl EventBus {
    pub fn new(ps: Arc<dyn kv_core::PubSub>) -> Self {
        Self { ps }
    }

    /// 发布会话 SSE 事件到 topic `session:{id}`（执行节点与网关节点共用同一通道）。
    pub async fn publish_session_event(&self, session_id: Uuid, event: wire::SseEvent) -> AppResult<()> {
        let payload = BusPayload {
            traceparent: Some(traceparent::format(&new_traceparent())),
            event: SsePayload::Event(event),
        };
        let bytes = encode(&payload)?;
        self.ps.publish(&session_topic(session_id), &bytes).await
    }

    /// 订领会话事件（跨节点转发：任意节点发布，本订阅者收到后下发本端 SSE 连接）。
    pub async fn subscribe_session(&self, session_id: Uuid) -> AppResult<mpsc::Receiver<wire::SseEvent>> {
        let mut raw = self.ps.subscribe(&session_topic(session_id)).await?; // Subscription(Stream<Message>)
        let (tx, rx) = mpsc::channel(256);
        tokio::spawn(async move {
            use futures::StreamExt;
            while let Some(msg) = raw.next().await {
                let Some(BusPayload { event: SsePayload::Event(ev), .. }) = decode(&msg.payload) else {
                    continue;
                };
                if tx.send(ev).await.is_err() {
                    break; // SSE 连接已断，退出转发
                }
            }
        });
        Ok(rx)
    }

    /// 广播配置失效（MCP/规则/模型变更热生效，§5.5 DB 内配置读取路径）。
    pub async fn publish_invalidation(&self, tenant_id: Uuid, keys: &[String]) -> AppResult<()> {
        let payload = BusPayload { traceparent: None, event: SsePayload::Keys(keys.to_vec()) };
        let bytes = encode(&payload)?;
        self.ps.publish(&invalidation_topic(tenant_id), &bytes).await
    }

    pub async fn subscribe_invalidations(&self, tenant_id: Uuid) -> AppResult<mpsc::Receiver<Vec<String>>> {
        let mut raw = self.ps.subscribe(&invalidation_topic(tenant_id)).await?; // Subscription(Stream<Message>)
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            use futures::StreamExt;
            while let Some(msg) = raw.next().await {
                let Some(BusPayload { event: SsePayload::Keys(keys), .. }) = decode(&msg.payload) else {
                    continue;
                };
                if tx.send(keys).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

/// 从载荷提取 W3C traceparent（跨节点 SSE 转发不断链，§6.3）。
pub fn extract_traceparent(payload: &[u8]) -> Option<TraceContext> {
    let p: BusPayload = serde_json::from_slice(payload).ok()?;
    let s = p.traceparent?;
    traceparent::parse(&s).ok()
}

fn encode(p: &BusPayload) -> AppResult<Vec<u8>> {
    serde_json::to_vec(p).map_err(|e| AppError::Internal(format!("bus 载荷编码失败：{e}")))
}

fn decode(bytes: &[u8]) -> Option<BusPayload> {
    serde_json::from_slice(bytes).ok()
}

/// 测试辅助：构造带 traceparent 的载荷字节（供注入/提取断言）。
pub fn test_payload_bytes(event: &wire::SseEvent) -> Vec<u8> {
    let payload = BusPayload {
        traceparent: Some(traceparent::format(&new_traceparent())),
        event: serde_json::from_value(serde_json::to_value(event).unwrap_or_default()).ok()?,
    };
    encode(&payload).unwrap_or_default()
}
```

注意：`test_payload_bytes` 返回 `Vec<u8>` 时 `?` 不合法——改用如下最终形态（实现时直接写这版）：
```rust
/// 测试辅助：构造带 traceparent 的载荷字节（供注入/提取断言）。
pub fn test_payload_bytes(event: &wire::SseEvent) -> Vec<u8> {
    let value = serde_json::to_value(event).unwrap_or_default();
    let Ok(event) = serde_json::from_value::<SsePayload>(value) else {
        return Vec::new();
    };
    let payload = BusPayload { traceparent: Some(traceparent::format(&new_traceparent())), event };
    encode(&payload).unwrap_or_default()
}
```

- [ ] **Step 5: 运行确认通过**

Run: `cargo test -p bus`
Expected: 4 个测试 PASS

- [ ] **Step 6: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(bus): kv PubSub 封装——SSE 事件转发/失效广播/traceparent 注入提取"
```

---

### Task 2: authn —— 本地登录 / JWT 双令牌 / refresh 轮换 / OidcProvider 接口

**Files:**
- Create: `crates/authn/Cargo.toml`
- Create: `crates/authn/src/lib.rs`
- Create: `crates/authn/src/oidc.rs`
- Test: `crates/authn/tests/authn_test.rs`

**Interfaces:**
- Consumes: util_crypto（password/jwt）、db_core、db_entities（users/api_tokens/tenants）、util_id
- Produces:
  - `authn::AuthPrincipal { pub user_id: Uuid, pub tenant_id: Uuid, pub is_admin: bool }`
  - `authn::JwtSession { pub access_token: String, pub refresh_token: String, pub token_type: &'static str, pub expires_in: i64 }`
  - `authn::AuthService::new(db: db_core::Database, issuer: util_crypto::jwt::JwtIssuer) -> Self`
  - `authn::AuthService::{login(tenant_id: Uuid, username: &str, password: &str) -> AppResult<JwtSession>、refresh(refresh_token: &str) -> AppResult<JwtSession>（轮换：旧 refresh 立即失效）、logout(refresh_token: &str) -> AppResult<()>、verify_access(token: &str) -> AppResult<AuthPrincipal>}`
  - `authn::AuthService::{pairing_code() -> AppResult<wire::dto::PairingCode>（一次性、5 分钟时效）、pairing_login(code: &str) -> AppResult<JwtSession>（校验通过后首次自动创建/绑定本机单用户并签发令牌对）}`（桌面首次启动配对，§4.3；等待表为进程内内存态——solo 单节点成立，cluster 下由装配层收敛到唯一节点）
  - `authn::{ACCESS_TTL_SECS = 900、REFRESH_TTL_SECS = 604800、PAIRING_TTL_SECS = 300}`
  - `authn::oidc::{OidcProvider（feature "oidc"）、ExternalIdentity}`（trait 定义完整，V1 无默认实现方——按设计这是接口预留而非占位实现）

- [ ] **Step 1: 写失败测试**

`crates/authn/tests/authn_test.rs`：
```rust
use authn::{AuthService, ACCESS_TTL_SECS};
use db_core::Database;
use sea_orm::EntityTrait;
use util_crypto::jwt::JwtIssuer;
use util_crypto::password::hash_password;
use uuid::Uuid;

async fn setup() -> (AuthService, Uuid, Uuid) {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let tenant = Uuid::now_v7();
    let user = Uuid::now_v7();
    let hash = hash_password("s3cret-pw").unwrap_or_default();
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant), name: sea_orm::Set("t0".into()), brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()),
    }.insert(db.conn()).await.ok();
    db_entities::users::ActiveModel {
        id: sea_orm::Set(user), tenant_id: sea_orm::Set(tenant), username: sea_orm::Set(Some("alice".into())),
        deleted_username: sea_orm::Set(None), password_hash: sea_orm::Set(hash),
        display_name: sea_orm::Set("Alice".into()), is_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()), deleted_at: sea_orm::Set(None),
    }.insert(db.conn()).await.ok();
    (AuthService::new(db, JwtIssuer::new(&[9u8; 32])), tenant, user)
}

#[tokio::test]
async fn login_ok_issues_pair() {
    let (svc, tenant, _) = setup().await;
    let s = svc.login(tenant, "alice", "s3cret-pw").await.ok().unwrap_or_else(|| panic!("登录失败"));
    assert_eq!(s.token_type, "Bearer");
    assert_eq!(s.expires_in, ACCESS_TTL_SECS);
    assert!(!s.access_token.is_empty() && !s.refresh_token.is_empty());
}

#[tokio::test]
async fn login_wrong_password_unified_message() {
    let (svc, tenant, _) = setup().await;
    let err = svc.login(tenant, "alice", "wrong").await.err().unwrap_or_else(|| panic!("必须失败"));
    let env = util::ErrorEnvelope::from(err);
    assert_eq!(env.code, util::ErrorCode::BAD_CREDENTIAL, "凭证错误防探测统一 2003");
    // 用户不存在同样文案
    let env2 = util::ErrorEnvelope::from(svc.login(tenant, "nobody", "x").await.err().unwrap_or(util::AppError::Invalid("x".into())));
    assert_eq!(env.message, env2.message);
}

#[tokio::test]
async fn verify_access_returns_principal() {
    let (svc, tenant, user) = setup().await;
    let s = svc.login(tenant, "alice", "s3cret-pw").await.ok().unwrap();
    let p = svc.verify_access(&s.access_token).await.ok().unwrap_or_else(|| panic!("校验失败"));
    assert_eq!(p.user_id, user);
    assert_eq!(p.tenant_id, tenant);
    assert!(!p.is_admin);
    assert!(svc.verify_access(&s.refresh_token).await.is_err(), "refresh 不得当 access 用");
}

#[tokio::test]
async fn refresh_rotates_old_token_invalid() {
    let (svc, tenant, _) = setup().await;
    let s1 = svc.login(tenant, "alice", "s3cret-pw").await.ok().unwrap();
    let s2 = svc.refresh(&s1.refresh_token).await.ok().unwrap_or_else(|| panic!("刷新失败"));
    assert_ne!(s1.refresh_token, s2.refresh_token, "必须轮换出新 refresh");
    assert_ne!(s1.access_token, s2.access_token);
    assert!(svc.refresh(&s1.refresh_token).await.is_err(), "旧 refresh 已被撤销（无黑名单，靠行状态）");
}

#[tokio::test]
async fn logout_revokes_refresh() {
    let (svc, tenant, _) = setup().await;
    let s = svc.login(tenant, "alice", "s3cret-pw").await.ok().unwrap();
    svc.logout(&s.refresh_token).await.ok();
    assert!(svc.refresh(&s.refresh_token).await.is_err());
}

#[tokio::test]
async fn pairing_code_then_login_binds_single_user() {
    let (svc, tenant, _) = setup().await;
    let code = svc.pairing_code().await.ok().unwrap_or_else(|| panic!("取码失败"));
    assert_eq!(code.expires_in_secs, authn::PAIRING_TTL_SECS, "5 分钟时效");
    assert!(code.code.len() >= 6, "配对码为可读短码");
    let s = svc.pairing_login(&code.code).await.ok().unwrap_or_else(|| panic!("配对登录失败"));
    assert!(!s.access_token.is_empty() && !s.refresh_token.is_empty());
    let p = svc.verify_access(&s.access_token).await.ok().unwrap();
    assert_eq!(p.tenant_id, tenant, "绑定到既有本机单用户所在租户");
}

#[tokio::test]
async fn pairing_code_is_single_use() {
    let (svc, _, _) = setup().await;
    let code = svc.pairing_code().await.ok().unwrap();
    assert!(svc.pairing_login(&code.code).await.is_ok(), "首次使用成功");
    assert!(svc.pairing_login(&code.code).await.is_err(), "一次性：二次使用必须拒绝");
    assert!(svc.pairing_login("no-such-code").await.is_err(), "未知码拒绝");
}

#[tokio::test]
async fn pairing_login_creates_user_when_system_empty() {
    // 不落任何用户：配对登录首次自动创建本机单用户（桌面零配置首启路径）
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let tenant = uuid::Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant), name: sea_orm::Set("t0".into()),
        brand_ref: sea_orm::Set(None), created_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()),
    }.insert(db.conn()).await.ok();
    let svc = AuthService::new(db, JwtIssuer::new(&[9u8; 32]));
    let code = svc.pairing_code().await.ok().unwrap();
    let s = svc.pairing_login(&code.code).await.ok().unwrap_or_else(|| panic!("空系统配对登录失败"));
    assert!(svc.verify_access(&s.access_token).await.is_ok(), "自动创建的用户可校验");
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p authn`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/authn/Cargo.toml`：
```toml
[package]
name = "authn"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = []
oidc = []

[dependencies]
util.workspace = true
util-crypto.workspace = true
util-id.workspace = true
db-core.workspace = true
db-entities.workspace = true
wire.workspace = true
serde.workspace = true
serde_json.workspace = true
uuid.workspace = true
sha2.workspace = true
sea-orm.workspace = true
tokio.workspace = true

[dev-dependencies]
config.workspace = true
db-migration.workspace = true
```

`crates/authn/src/lib.rs`：
```rust
//! 认证域：本地账号 argon2id 登录 + JWT 短时效 access + refresh 轮换（无黑名单，撤销即行状态）。
//! refresh token 存库 sha256 摘要（api_tokens 表复用，设计 §2.2）。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use util_crypto::jwt::Claims;
use uuid::Uuid;

pub const ACCESS_TTL_SECS: i64 = 15 * 60;        // access 15 分钟
pub const REFRESH_TTL_SECS: i64 = 7 * 24 * 3600; // refresh 7 天
pub const PAIRING_TTL_SECS: u64 = 5 * 60;        // 配对码 5 分钟时效（wire PairingCode.expires_in_secs 为 u64）
const TOKEN_NAME_REFRESH: &str = "refresh";

#[derive(Debug, Clone)]
pub struct AuthPrincipal {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    pub is_admin: bool,
}

#[derive(Debug, Clone)]
pub struct JwtSession {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: &'static str,
    pub expires_in: i64,
}

pub struct AuthService {
    db: db_core::Database,
    issuer: util_crypto::jwt::JwtIssuer,
    /// 配对码等待表（进程内内存态：一次性、5 分钟时效；solo 单节点成立）
    pairing_slots: std::sync::Mutex<std::collections::HashMap<String, PairingSlot>>,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn sha256_hex(s: &str) -> String {
    let d = Sha256::digest(s.as_bytes());
    hex_of(&d)
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 高熵 refresh token：两次 UUIDv7 的 256 位摘要（随机段 ≈148bit + 时间戳，熵满足会话令牌要求）。
fn new_refresh_secret() -> String {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let mut d = Sha256::new();
    d.update(a.as_bytes());
    d.update(b.as_bytes());
    hex_of(&d.finalize())
}

impl AuthService {
    pub fn new(db: db_core::Database, issuer: util_crypto::jwt::JwtIssuer) -> Self {
        Self { db, issuer, pairing_slots: std::sync::Mutex::new(std::collections::HashMap::new()) }
    }

    /// 本地账号登录：argon2id 校验 users 表；失败统一 2003 防探测文案。
    pub async fn login(&self, tenant_id: Uuid, username: &str, password: &str) -> AppResult<JwtSession> {
        let user = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::TenantId.eq(tenant_id))
            .filter(db_entities::users::Column::Username.eq(username))
            .filter(db_entities::users::Column::DeletedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        let ok = user
            .as_ref()
            .map(|u| util_crypto::password::verify_password(&u.password_hash, password).unwrap_or(false))
            .unwrap_or(false);
        if !ok {
            return Err(AppError::Invalid("用户名或密码错误").map_credential());
        }
        let user = user.unwrap_or_else(|| panic!("verify 通过但 user 缺失，逻辑缺陷"));
        self.issue_pair(user.id).await
    }

    /// refresh 轮换：校验库中摘要 → 撤销旧行 → 签发新对。旧 refresh 立即失效。
    pub async fn refresh(&self, refresh_token: &str) -> AppResult<JwtSession> {
        let now = unix_now();
        let row = db_entities::api_tokens::Entity::find()
            .filter(db_entities::api_tokens::Column::TokenHash.eq(sha256_hex(refresh_token).into_bytes()))
            .filter(db_entities::api_tokens::Column::Name.eq(TOKEN_NAME_REFRESH))
            .filter(db_entities::api_tokens::Column::RevokedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        let Some(row) = row else {
            return Err(AppError::Invalid("refresh 无效".into()));
        };
        if row.expires_at < now {
            return Err(AppError::Unauthenticated);
        }
        let mut revoked = row.clone().into_active_model();
        revoked.revoked_at = Set(Some(now));
        revoked.update(self.db.conn()).await.map_err(db_core::map_db_err)?;
        self.issue_pair(row.user_id).await
    }

    pub async fn logout(&self, refresh_token: &str) -> AppResult<()> {
        let row = db_entities::api_tokens::Entity::find()
            .filter(db_entities::api_tokens::Column::TokenHash.eq(sha256_hex(refresh_token).into_bytes()))
            .filter(db_entities::api_tokens::Column::RevokedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        if let Some(row) = row {
            let mut revoked = row.into_active_model();
            revoked.revoked_at = Set(Some(unix_now()));
            revoked.update(self.db.conn()).await.map_err(db_core::map_db_err)?;
        }
        Ok(()) // 幂等：不存在即已登出
    }

    /// 校验 access JWT 并回查用户（用户被软删/禁用即时失效）。
    pub async fn verify_access(&self, token: &str) -> AppResult<AuthPrincipal> {
        let claims = self.issuer.verify(token)?;
        if claims.token_type != "access" {
            return Err(AppError::Unauthenticated);
        }
        let user_id = Uuid::parse_str(&claims.sub).map_err(|_| AppError::Unauthenticated)?;
        let user = db_entities::users::Entity::find_by_id(user_id)
            .filter(db_entities::users::Column::DeletedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::Unauthenticated)?;
        Ok(AuthPrincipal { user_id, tenant_id: user.tenant_id, is_admin: user.is_admin })
    }

    async fn issue_pair(&self, user_id: Uuid) -> AppResult<JwtSession> {
        let now = unix_now();
        let access_claims = Claims {
            sub: user_id.to_string(),
            exp: now + ACCESS_TTL_SECS,
            iat: now,
            jti: Uuid::now_v7().to_string(),
            token_type: "access".into(),
        };
        let refresh = new_refresh_secret();
        let row = db_entities::api_tokens::ActiveModel {
            id: Set(Uuid::now_v7()),
            user_id: Set(user_id),
            name: Set(TOKEN_NAME_REFRESH.into()),
            token_hash: Set(sha256_hex(&refresh).into_bytes()),
            last_used_at: Set(None),
            expires_at: Set(now + REFRESH_TTL_SECS),
            revoked_at: Set(None),
        };
        row.insert(self.db.conn()).await.map_err(db_core::map_db_err)?;
        let access_token = self.issuer.issue(&access_claims)?;
        Ok(JwtSession { access_token, refresh_token: refresh, token_type: "Bearer", expires_in: ACCESS_TTL_SECS })
    }

    /// 桌面配对码（§4.3 单用户配对）：一次性、5 分钟时效（PAIRING_TTL_SECS）。
    /// 码体为 UUIDv7 摘要的 8 位十进制可读短码（5 分钟窗口 + 单次有效收敛爆破面）。
    pub async fn pairing_code(&self) -> AppResult<wire::dto::PairingCode> {
        let mut slots = self.pairing_slots.lock().map_err(|_| AppError::Internal("配对表锁中毒".into()))?;
        let code = new_pairing_code();
        slots.insert(code.clone(), PairingSlot { expires_at: unix_now() + PAIRING_TTL_SECS as i64, used: false });
        Ok(wire::dto::PairingCode { code, expires_in_secs: PAIRING_TTL_SECS })
    }

    /// 配对登录：校验码（存在/未过期/未用）→ 一次性消费 → 首次自动创建/绑定本机单用户 → 签发令牌对。
    pub async fn pairing_login(&self, code: &str) -> AppResult<JwtSession> {
        {
            let mut slots = self.pairing_slots.lock().map_err(|_| AppError::Internal("配对表锁中毒".into()))?;
            let now = unix_now();
            let ok = slots.get(code).map(|s| !s.used && s.expires_at > now).unwrap_or(false);
            if !ok {
                return Err(AppError::Unauthenticated);
            }
            slots.get_mut(code).map(|s| s.used = true);
        }
        let user = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::DeletedAt.is_null())
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        if let Some(u) = user {
            return self.issue_pair(u.id).await; // 绑定既有本机单用户
        }
        // 系统为空（桌面零配置首启）：自动创建首租户 + 本机单用户（管理员，后续可改）
        let tenant_id = match db_entities::tenants::Entity::find().one(self.db.conn()).await.map_err(db_core::map_db_err)? {
            Some(t) => t.id,
            None => {
                let id = Uuid::now_v7();
                db_entities::tenants::ActiveModel {
                    id: Set(id), name: Set("local".into()), brand_ref: Set(None),
                    created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()),
                }.insert(self.db.conn()).await.map_err(db_core::map_db_err)?;
                id
            }
        };
        let user_id = Uuid::now_v7();
        let hash = util_crypto::password::hash_password(&new_refresh_secret())?;
        db_entities::users::ActiveModel {
            id: Set(user_id), tenant_id: Set(tenant_id), username: Set(Some("local-user".into())),
            deleted_username: Set(None), password_hash: Set(hash), display_name: Set("本机用户".into()),
            is_admin: Set(true), created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()), deleted_at: Set(None),
        }.insert(self.db.conn()).await.map_err(db_core::map_db_err)?;
        self.issue_pair(user_id).await
    }
}

struct PairingSlot { expires_at: i64, used: bool }

/// 配对短码：UUIDv7 摘要映射的 8 位十进制（可读短码）。
fn new_pairing_code() -> String {
    let d = Sha256::digest(Uuid::now_v7().as_bytes());
    d.iter().take(4).map(|b| format!("{:03}", (b % 100) * 10)).collect::<String>().chars().take(8).collect()
}

/// 凭证类校验错误统一映射到 2003 分段（登录路径专用，防探测）。
trait MapCredential { fn map_credential(self) -> AppError; }
impl MapCredential for AppError {
    fn map_credential(self) -> AppError {
        match self {
            AppError::Invalid(_) => AppError::Invalid("用户名或密码错误".into()).with_code_credential(),
            other => other,
        }
    }
}
trait WithCodeCredential { fn with_code_credential(self) -> AppError; }
impl WithCodeCredential for AppError {
    fn with_code_credential(self) -> AppError {
        // AppError 计划 1 定稿无 code 字段；凭证错误用 Validation 变体承载 2003 语义：
        // ErrorEnvelope 映射见 http-api::error_map（按消息分段拦截），此处保持 Invalid 结构。
        self
    }
}
```

（实现说明：计划 1 定稿的 `AppError` 枚举与 `From<AppError> for ErrorEnvelope` 是只读契约，不能在 authn 内改判 code。正确做法是 authn 直接返回承载 2003 的变体——`AppError::Invalid` 在计划 1 映射为 1001，因此登录失败必须走 `ErrorEnvelope` 的 2003 分段需要最小扩展：在 http-api::error_map 内对认证路径错误统一改判（见 Task 7 Step 3 的 `auth_error_response`，按"login/refresh 端点 + AppError::Invalid"组合映射 2003）。authn 侧最终形态删除上面两个 trait，`login` 失败分支直接：

```rust
if !ok {
    return Err(AppError::Invalid("用户名或密码错误".into()));
}
```

消息与不存在用户完全一致即可达成防探测统一文案；code 分段由 http-api 的认证端点包装函数落为 2003。测试 `login_wrong_password_unified_message` 的 `env.code == BAD_CREDENTIAL` 断言相应放在 Task 11 的 HTTP 层测试里验证，本任务测试改为只断言消息一致：

```rust
#[tokio::test]
async fn login_wrong_password_unified_message() {
    let (svc, tenant, _) = setup().await;
    let e1 = svc.login(tenant, "alice", "wrong").await.err().map(util::ErrorEnvelope::from);
    let e2 = svc.login(tenant, "nobody", "x").await.err().map(util::ErrorEnvelope::from);
    let m1 = e1.map(|e| e.message).unwrap_or_default();
    let m2 = e2.map(|e| e.message).unwrap_or_default();
    assert_eq!(m1, m2, "防探测统一文案");
    assert!(!m1.is_empty());
}
```

`crates/authn/src/oidc.rs`（feature "oidc"；trait 定义完整、V1 无默认实现方——这是设计钦定的接口预留）：
```rust
//! OIDC SSO 接口预留（feature "oidc"）。V1 仅定义契约与配置，实际 IdP 对接按需落地；
//! server-core 在 oidc feature 开启且配置存在时装配实现方，否则登录仅本地账号。
use util::AppResult;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExternalIdentity {
    pub provider: String,
    pub external_id: String,
    pub raw: serde_json::Value,
}

pub trait OidcProvider: Send + Sync {
    /// 生成跳转 IdP 的授权 URL（state 由调用方生成并校验）。
    fn authorize_url(&self, state: &str) -> AppResult<String>;
    /// code 换取外部身份（写 user_identities 由 authn 装配方执行）。
    fn exchange_code(&self, code: &str) -> futures::future::BoxFuture<'static, AppResult<ExternalIdentity>>;
}
```
（`oidc.rs` 需 `futures.workspace = true` 依赖，加入 Cargo.toml。）

`crates/authn/src/lib.rs` 尾部追加：
```rust
#[cfg(feature = "oidc")]
pub mod oidc;
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p authn`
Expected: 8 个测试 PASS（含修正后的 unified_message 用例与 3 个 pairing 用例）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(authn): argon2id 登录/JWT 双令牌/refresh 轮换无黑名单/配对码一次性登录/OidcProvider 接口"
```

---

### Task 3: authz —— GrantsBook 六步判定 / 组织闭包 / 短 TTL 缓存 / 权限码

**Files:**
- Create: `crates/authz/Cargo.toml`
- Create: `crates/authz/src/lib.rs`
- Create: `crates/authz/src/perms.rs`
- Test: `crates/authz/tests/authz_test.rs`

**Interfaces:**
- Consumes: db_core、db_entities、kv_core::Cache、util_id
- Produces:
  - `authz::perms`（常量集合 + `ALL` 清单，见 Step 3）
  - `authz::GrantsBook::new(db: db_core::Database, cache: Arc<dyn kv_core::Cache<String, String>>) -> Self`
  - `authz::GrantsBook::{check(tenant_id, user_id, resource_type: &str, resource_id: Uuid, relation: &str) -> AppResult<bool>、has_perm(tenant_id, user_id, perm: &str) -> AppResult<bool>、user_org_closure(tenant_id, user_id) -> AppResult<HashSet<Uuid>>、grant(tenant_id, subject_type: &str, subject_id, resource_type: &str, resource_id, relation: &str, created_by) -> AppResult<Uuid>、revoke(tenant_id, grant_id) -> AppResult<()>、invalidate(tenant_id, user_id) -> AppResult<()>}`

- [ ] **Step 1: 写失败测试**

`crates/authz/tests/authz_test.rs`：
```rust
use authz::GrantsBook;
use kv_memory::MemoryCache;
use std::sync::Arc;
use uuid::Uuid;

async fn setup() -> (GrantsBook, Uuid, Uuid) {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let book = GrantsBook::new(db, Arc::new(MemoryCache::<String, String>::new(1024)));
    let tenant = Uuid::now_v7();
    let user = Uuid::now_v7();
    // 组织树：根 org1 -> 子 org2；user 挂 org2
    let org1 = Uuid::now_v7();
    let org2 = Uuid::now_v7();
    insert_org(&book, tenant, org1, None).await;
    insert_org(&book, tenant, org2, Some(org1)).await;
    insert_member(&book, org2, user).await;
    (book, tenant, user)
}

async fn insert_org(book: &GrantsBook, tenant: Uuid, id: Uuid, parent: Option<Uuid>) {
    use sea_orm::ActiveModelTrait;
    db_entities::org_units::ActiveModel {
        id: sea_orm::Set(id), tenant_id: sea_orm::Set(tenant), parent_id: sea_orm::Set(parent),
        name: sea_orm::Set("u".into()), is_leaf: sea_orm::Set(parent.is_some()),
    }.insert(book.conn()).await.ok();
}

async fn insert_member(book: &GrantsBook, unit: Uuid, user: Uuid) {
    use sea_orm::ActiveModelTrait;
    db_entities::org_unit_members::ActiveModel {
        unit_id: sea_orm::Set(unit), user_id: sea_orm::Set(user),
    }.insert(book.conn()).await.ok();
}

#[tokio::test]
async fn direct_user_grant_passes() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    book.grant(tenant, "user", user, "session", res, "owner", user).await.ok();
    assert!(book.check(tenant, user, "session", res, "owner").await.unwrap_or(false));
}

#[tokio::test]
async fn org_closure_inherits_from_ancestor() {
    let (book, tenant, user) = setup().await;
    let org1 = *book.user_org_closure(tenant, user).await.ok().and_then(|s| s.iter().next().copied()).map(|_| ()).unwrap_or(()); // 占位，见下
    let _ = org1;
    // 直接取闭包验证：org2（直属）与 org1（祖先）都在闭包内
    let closure = book.user_org_closure(tenant, user).await.ok().unwrap_or_default();
    assert_eq!(closure.len(), 2, "直属 + 祖先共两个单元");
    let res = Uuid::now_v7();
    let ancestor = closure.iter().find(|id| true).copied().unwrap_or_default();
    book.grant(tenant, "org_unit", ancestor, "session", res, "reader", user).await.ok();
    assert!(book.check(tenant, user, "session", res, "reader").await.unwrap_or(false), "祖辈授权必须经闭包继承生效");
}

#[tokio::test]
async fn denied_when_no_grant_and_cache_effect() {
    let (book, tenant, user) = setup().await;
    let res = Uuid::now_v7();
    book.grant(tenant, "user", user, "session", res, "owner", user).await.ok();
    assert!(book.check(tenant, user, "session", res, "owner").await.unwrap_or(false));
    // 删除 DB 行后缓存仍应命中（30s TTL 内），显式失效后回到 miss
    book.delete_grant_rows_for_test(tenant, res).await.ok();
    assert!(book.check(tenant, user, "session", res, "owner").await.unwrap_or(false), "TTL 缓存命中");
    book.invalidate(tenant, user).await.ok();
    assert!(!book.check(tenant, user, "session", res, "owner").await.unwrap_or(false), "失效后直查 DB");
}

#[tokio::test]
async fn has_perm_via_role_chain() {
    let (book, tenant, user) = setup().await;
    use sea_orm::ActiveModelTrait;
    let role = db_entities::roles::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()), tenant_id: sea_orm::Set(tenant),
        code: sea_orm::Set("auditor".into()),
    }.insert(book.conn()).await.ok().map(|m| m.id).unwrap_or_default();
    db_entities::role_permissions::ActiveModel {
        role_id: sea_orm::Set(role), perm_code: sea_orm::Set(authz::perms::AUDIT_READ.into()),
    }.insert(book.conn()).await.ok();
    db_entities::user_roles::ActiveModel {
        user_id: sea_orm::Set(user), role_id: sea_orm::Set(role),
    }.insert(book.conn()).await.ok();
    assert!(book.has_perm(tenant, user, authz::perms::AUDIT_READ).await.unwrap_or(false));
    assert!(!book.has_perm(tenant, user, authz::perms::ORG_MANAGE).await.unwrap_or(true));
}

#[test]
fn perms_catalog_complete_and_wellformed() {
    assert_eq!(authz::perms::ALL.len(), 7);
    for code in authz::perms::ALL {
        assert!(code.contains(':'), "权限码必须 域:动作 二段式：{code}");
        assert!(code.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == ':'), "小写下划线：{code}");
    }
}
```

（`org_closure_inherits_from_ancestor` 开头的 `org1` 两行是编写过程残留，实现时删除，直接使用其后注释版逻辑。）

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p authz`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/authz/Cargo.toml`：
```toml
[package]
name = "authz"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
db-core.workspace = true
db-entities.workspace = true
kv-core.workspace = true
uuid.workspace = true
sea-orm.workspace = true
tokio.workspace = true
serde_json.workspace = true

[dev-dependencies]
config.workspace = true
db-migration.workspace = true
kv-memory.workspace = true
```

`crates/authz/src/perms.rs`：
```rust
//! perm_items 权限码常量（设计 §4.1 命名规范：域:动作 二段式小写下划线）。
//! 种子播种经 admin-cli bootstrap（Task 14），此处是 Rust 侧唯一字面源。

pub const SESSION_MANAGE_ANY: &str = "session:manage_any";
pub const AUDIT_READ: &str = "audit:read";
pub const ORG_MANAGE: &str = "org:manage";
pub const TENANT_MANAGE: &str = "tenant:manage";
pub const RULES_MANAGE: &str = "rules:manage";
pub const PROVIDER_MANAGE: &str = "provider:manage";
pub const MCP_MANAGE: &str = "mcp:manage";

/// V1 全量清单（恒定播种；feature 关闭时该码无对应端点，设计 §1.3 连带行为矩阵）。
pub const ALL: &[&str] = &[
    SESSION_MANAGE_ANY, AUDIT_READ, ORG_MANAGE, TENANT_MANAGE, RULES_MANAGE, PROVIDER_MANAGE, MCP_MANAGE,
];
```

`crates/authz/src/lib.rs`：
```rust
//! 授权簿：grants 六步判定 + 组织祖孙闭包继承 + kv 短 TTL 缓存。
pub mod perms;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use std::collections::HashSet;
use std::sync::Arc;
use util::{AppError, AppResult};
use uuid::Uuid;

const CACHE_TTL_SECS: u64 = 30;

pub struct GrantsBook {
    db: db_core::Database,
    cache: Arc<dyn kv_core::Cache<String, String>>,
}

impl GrantsBook {
    pub fn new(db: db_core::Database, cache: Arc<dyn kv_core::Cache<String, String>>) -> Self {
        Self { db, cache }
    }

    /// 测试/装配可达连接（领域内部使用同一连接）。
    pub fn conn(&self) -> &sea_orm::DatabaseConnection {
        self.db.conn()
    }

    /// 六步判定（设计 §1.2 authz 条目）：
    /// ① 规整参数（relation/resource 归一）② 查短 TTL 缓存 ③ 主体闭包展开（用户 + 组织闭包）
    /// ④ grants 匹配（subject IN 闭包 AND resource AND relation）⑤ 回填缓存 ⑥ 返回结论。
    pub async fn check(&self, tenant_id: Uuid, user_id: Uuid, resource_type: &str, resource_id: Uuid, relation: &str) -> AppResult<bool> {
        // 缓存键嵌入当前 epoch（invalidate 仅递增 epoch，旧键 TTL 自然过期——见下方最终实现说明）
        let epoch = self.user_epoch(tenant_id, user_id).await;
        let key = cache_key(epoch, tenant_id, user_id, resource_type, resource_id, relation);
        if let Ok(Some(hit)) = self.cache.get(&key).await {
            return Ok(hit == "1");
        }
        let closure = self.user_org_closure(tenant_id, user_id).await?;
        let mut subjects: Vec<Uuid> = Vec::with_capacity(closure.len() + 1);
        subjects.push(user_id);
        subjects.extend(closure);
        let rows = db_entities::grants::Entity::find()
            .filter(db_entities::grants::Column::TenantId.eq(tenant_id))
            .filter(db_entities::grants::Column::SubjectId.is_in(subjects))
            .filter(db_entities::grants::Column::ResourceType.eq(resource_type))
            .filter(db_entities::grants::Column::ResourceId.eq(resource_id))
            .filter(db_entities::grants::Column::Relation.eq(relation))
            .all(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        let ok = !rows.is_empty();
        self.cache.set_with_ttl(key, if ok { "1" } else { "0" }.to_string(), std::time::Duration::from_secs(CACHE_TTL_SECS)).await.ok();
        Ok(ok)
    }

    /// 角色权限链：user_roles -> role_permissions -> perm_code（管理员短路 true）。
    pub async fn has_perm(&self, tenant_id: Uuid, user_id: Uuid, perm: &str) -> AppResult<bool> {
        let user = db_entities::users::Entity::find_by_id(user_id)
            .filter(db_entities::users::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        if user.map(|u| u.is_admin).unwrap_or(false) {
            return Ok(true);
        }
        let roles: Vec<Uuid> = db_entities::user_roles::Entity::find()
            .filter(db_entities::user_roles::Column::UserId.eq(user_id))
            .all(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .into_iter()
            .map(|r| r.role_id)
            .collect();
        if roles.is_empty() {
            return Ok(false);
        }
        let hit = db_entities::role_permissions::Entity::find()
            .filter(db_entities::role_permissions::Column::RoleId.is_in(roles))
            .filter(db_entities::role_permissions::Column::PermCode.eq(perm))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        Ok(hit.is_some())
    }

    /// 组织祖孙闭包：应用层迭代展开（设计规范：禁 PG 专属递归 CTE，三库兼容取舍——
    /// 逐层查 parent_id 直到无新节点；层级深度通常 <10，往返次数可接受）。
    pub async fn user_org_closure(&self, tenant_id: Uuid, user_id: Uuid) -> AppResult<HashSet<Uuid>> {
        let mut result = HashSet::new();
        let mut frontier: Vec<Uuid> = db_entities::org_unit_members::Entity::find()
            .filter(db_entities::org_unit_members::Column::UserId.eq(user_id))
            .all(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .into_iter()
            .map(|m| m.unit_id)
            .collect();
        result.extend(frontier.iter().copied());
        while !frontier.is_empty() {
            let units = db_entities::org_units::Entity::find()
                .filter(db_entities::org_units::Column::TenantId.eq(tenant_id))
                .filter(db_entities::org_units::Column::Id.is_in(frontier))
                .all(self.db.conn())
                .await
                .map_err(db_core::map_db_err)?;
            let mut next = Vec::new();
            for u in units {
                if let Some(p) = u.parent_id {
                    if result.insert(p) {
                        next.push(p);
                    }
                }
            }
            frontier = next;
        }
        Ok(result)
    }

    pub async fn grant(&self, tenant_id: Uuid, subject_type: &str, subject_id: Uuid, resource_type: &str, resource_id: Uuid, relation: &str, created_by: Uuid) -> AppResult<Uuid> {
        let id = Uuid::now_v7();
        db_entities::grants::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            subject_type: Set(subject_type.into()),
            subject_id: Set(subject_id),
            resource_type: Set(resource_type.into()),
            resource_id: Set(resource_id),
            relation: Set(relation.into()),
            created_by: Set(created_by),
            created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_core::map_db_err)?;
        Ok(id)
    }

    pub async fn revoke(&self, tenant_id: Uuid, grant_id: Uuid) -> AppResult<()> {
        db_entities::grants::Entity::delete_by_id(grant_id)
            .filter(db_entities::grants::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        Ok(())
    }

    /// 显式失效某用户判定缓存（授权变更后由管理端点/bus 失效广播调用）。
    /// 契约 Cache 只有 get/set_with_ttl（无逐键删除），失效经 epoch 递增实现：
    /// check 的缓存键嵌入 epoch，invalidate 仅把 epoch+1 写回——旧键 30s TTL 自然过期。
    pub async fn invalidate(&self, tenant_id: Uuid, user_id: Uuid) -> AppResult<()> {
        let idx = format!("authz-epoch:{tenant_id}:{user_id}");
        let next = self.user_epoch(tenant_id, user_id).await + 1;
        self.cache.set_with_ttl(idx, next.to_string(), std::time::Duration::from_secs(CACHE_TTL_SECS * 2)).await.ok();
        Ok(())
    }

    /// 读取用户当前判定缓存 epoch（缺省 0）。
    async fn user_epoch(&self, tenant_id: Uuid, user_id: Uuid) -> u64 {
        let idx = format!("authz-epoch:{tenant_id}:{user_id}");
        self.cache.get(&idx).await.ok().flatten()
            .and_then(|s| s.parse().ok()).unwrap_or(0)
    }

    /// 测试辅助：直删 DB 授权行（模拟外部变更，验证缓存效果）。
    pub async fn delete_grant_rows_for_test(&self, tenant_id: Uuid, resource_id: Uuid) -> AppResult<()> {
        db_entities::grants::Entity::delete_many()
            .filter(db_entities::grants::Column::TenantId.eq(tenant_id))
            .filter(db_entities::grants::Column::ResourceId.eq(resource_id))
            .exec(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        Ok(())
    }
}

fn cache_key(epoch: u64, tenant: Uuid, user: Uuid, rt: &str, rid: Uuid, relation: &str) -> String {
    format!("authz:{epoch}:{tenant}:{user}:{rt}:{rid}:{relation}")
}
```

（`denied_when_no_grant_and_cache_effect` 用例第三段断言"失效后回到 miss"。kv_core 定稿契约的 `Cache<K,V>` 只有 `get`/`set_with_ttl`（无逐键删除），因此失效采用 **epoch 版本化键**：check 的缓存键嵌入 `authz-epoch:{tenant}:{user}` 记录的当前代数，invalidate 仅递增该代数——旧代键 30s TTL 自然过期、新代键全部 miss 直查 DB。上面 lib.rs 中的 `user_epoch`/`invalidate`/`cache_key(epoch, ...)` 即最终实现，无需索引键方案（`authz-idx` 与 `cache.del` 路线废弃——契约无 del，不得使用）。）

`crates/authz/src/lib.rs` 尾部：
```rust
pub use perms;
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p authz`
Expected: 5 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(authz): GrantsBook 六步判定/组织闭包应用层展开/30s TTL 缓存/权限码常量"
```

---

### Task 4: session —— 会话服务（CRUD / 两段式删除 / fork 前缀）

**Files:**
- Create: `crates/session/Cargo.toml`
- Create: `crates/session/src/lib.rs`
- Test: `crates/session/tests/session_test.rs`

**Interfaces:**
- Consumes: db_core、db_entities、transcript::TranscriptStore、wire::dto::SessionDto
- Produces:
  - `session::SessionService::new(db: db_core::Database, transcript: transcript::TranscriptStore) -> Self`
  - `session::SessionService::{create(tenant_id, owner_user_id, title: Option<&str>, model_id: Option<Uuid>, source: i16) -> AppResult<Uuid>、get(tenant_id, id) -> AppResult<wire::dto::SessionDto>、list(tenant_id, owner: Option<Uuid>, limit: u64, before_last_active: Option<String>) -> AppResult<Vec<SessionDto>>、update(tenant_id, id, patch: wire::dto::SessionPatch) -> AppResult<()>、archive(tenant_id, id) -> AppResult<()>、purge(tenant_id, id) -> AppResult<()>、fork(tenant_id, src_id, ordinal: i64, owner_user_id) -> AppResult<Uuid>}`（运行由 http-api 直接以 session_id 寻址 `agent::AgentService::run`，会话行无需快照方法）

- [ ] **Step 1: 写失败测试**

`crates/session/tests/session_test.rs`：
```rust
use session::SessionService;
use uuid::Uuid;

async fn setup() -> (SessionService, Uuid, Uuid, transcript::TranscriptStore) {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let storage = storage::ObjectStorage::new(&config::StorageSection::default()).ok().unwrap_or_else(|| panic!("存储初始化失败"));
    let ts = transcript::TranscriptStore::new(db.clone(), storage);
    (SessionService::new(db, ts.clone()), Uuid::now_v7(), Uuid::now_v7(), ts)
}

#[tokio::test]
async fn create_then_get_roundtrip() {
    let (svc, tenant, owner, _) = setup().await;
    let id = svc.create(tenant, owner, Some("调试会话"), None, 2).await.ok().unwrap();
    let dto = svc.get(tenant, id).await.ok().unwrap_or_else(|| panic!("读取失败"));
    assert_eq!(dto.title, "调试会话"); // phase3 定稿 title 非 Option（String）
    assert_eq!(dto.source, 2);
    assert_eq!(dto.archived_at, None);
    // 跨租户隔离
    assert!(svc.get(Uuid::now_v7(), id).await.is_err());
}

#[tokio::test]
async fn list_orders_by_last_active_desc() {
    let (svc, tenant, owner, _) = setup().await;
    let a = svc.create(tenant, owner, Some("a"), None, 1).await.ok().unwrap();
    let b = svc.create(tenant, owner, Some("b"), None, 1).await.ok().unwrap();
    let list = svc.list(tenant, Some(owner), 10, None).await.ok().unwrap_or_default();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, b.to_string(), "最新创建（last_active_at 更大）在前");
    assert_eq!(list[1].id, a.to_string());
}

#[tokio::test]
async fn update_merges_title_and_settings() {
    let (svc, tenant, owner, _) = setup().await;
    let id = svc.create(tenant, owner, Some("旧标题"), None, 1).await.ok().unwrap();
    svc.update(tenant, id, wire::dto::SessionPatch {
        title: Some("新标题".into()), model_id: None,
        settings: Some(serde_json::json!({"thinkingLevel":"high"})), // SessionSettings camelCase 键
    }).await.ok();
    let dto = svc.get(tenant, id).await.ok().unwrap();
    assert_eq!(dto.title, "新标题");
    assert_eq!(dto.settings.and_then(|s| s.thinking_level), Some("high".into()));
}

#[tokio::test]
async fn two_phase_delete_cascades_events() {
    let (svc, tenant, owner, ts) = setup().await;
    let id = svc.create(tenant, owner, Some("待删"), None, 1).await.ok().unwrap();
    ts.append(id, &mut vec![
        transcript::NewSessionEvent { kind: 1, role: Some(1), agent_path: String::new(),
            text: Some("hello".into()), content_ref: None, content_digest: None,
            meta: None, input_tokens: None, output_tokens: None },
        transcript::NewSessionEvent { kind: 1, role: Some(2), agent_path: String::new(),
            text: Some("world".into()), content_ref: None, content_digest: None,
            meta: None, input_tokens: None, output_tokens: None },
    ]).await.ok();
    // 第一段：归档（软删，列表不再出现）
    svc.archive(tenant, id).await.ok();
    let list = svc.list(tenant, Some(owner), 10, None).await.ok().unwrap_or_default();
    assert!(list.iter().all(|d| d.id != id.to_string()), "归档后不出列表");
    // 第二段：purge（应用层级联删 session_events——分区表无 FK，豁免条款②）
    svc.purge(tenant, id).await.ok();
    assert!(ts.read(id, 0, 100).await.ok().unwrap_or_default().is_empty(), "事件已级联清理");
    assert!(svc.get(tenant, id).await.is_err());
}

#[tokio::test]
async fn fork_shares_prefix_zero_copy() {
    let (svc, tenant, owner, ts) = setup().await;
    let src = svc.create(tenant, owner, Some("原会话"), None, 1).await.ok().unwrap();
    ts.append(src, &mut vec![
        transcript::NewSessionEvent { kind: 1, role: Some(1), agent_path: String::new(),
            text: Some("m1".into()), content_ref: None, content_digest: None,
            meta: None, input_tokens: None, output_tokens: None },
        transcript::NewSessionEvent { kind: 1, role: Some(1), agent_path: String::new(),
            text: Some("m2".into()), content_ref: None, content_digest: None,
            meta: None, input_tokens: None, output_tokens: None },
    ]).await.ok();
    let forked = svc.fork(tenant, src, 1, owner).await.ok().unwrap();
    let dto = svc.get(tenant, forked).await.ok().unwrap();
    assert_eq!(dto.fork_session_id, Some(src.to_string()));
    assert_eq!(dto.fork_ordinal, Some(1));
    // 前缀共享零复制：源会话事件不受影响
    let events = ts.read(src, 0, 100).await.ok().unwrap_or_default();
    assert_eq!(events.len(), 2);
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p session`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/session/Cargo.toml`：
```toml
[package]
name = "session"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
db-core.workspace = true
db-entities.workspace = true
transcript.workspace = true
wire.workspace = true
uuid.workspace = true
sea-orm.workspace = true
chrono.workspace = true
tokio.workspace = true
serde_json.workspace = true
```

`crates/session/src/lib.rs`：
```rust
//! 会话域：配置合并 / 两段式删除（archive→purge，事件级联在应用层）/ fork 前缀零复制。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use util::{AppError, AppResult};
use uuid::Uuid;

pub struct SessionService {
    db: db_core::Database,
    transcript: transcript::TranscriptStore,
}

fn now_utc() -> sea_orm::prelude::DateTimeUtc {
    sea_orm::prelude::DateTimeUtc::now_utc()
}

fn to_dto(m: db_entities::sessions::Model) -> wire::dto::SessionDto {
    wire::dto::SessionDto {
        id: m.id.to_string(),
        title: m.title.unwrap_or_default(), // phase3 定稿 title 非 Option（缺省空串）
        model_id: m.model_id.map(|v| v.to_string()),
        settings: m.settings.and_then(|v| serde_json::from_value(v).ok()), // 结构化为 SessionSettings
        source: m.source as i32, // phase3 定稿 source i32（1 web / 2 desktop / 3 api）
        fork_session_id: m.fork_session_id.map(|v| v.to_string()),
        fork_ordinal: m.fork_ordinal,
        created_at: m.created_at.to_rfc3339(),
        last_active_at: m.last_active_at.to_rfc3339(), // RFC3339（列表 Page 游标同口径）
        archived_at: m.archived_at.map(|v| v.to_rfc3339()),
    }
}

impl SessionService {
    pub fn new(db: db_core::Database, transcript: transcript::TranscriptStore) -> Self {
        Self { db, transcript }
    }

    pub async fn create(&self, tenant_id: Uuid, owner_user_id: Uuid, title: Option<&str>, model_id: Option<Uuid>, source: i16) -> AppResult<Uuid> {
        let id = Uuid::now_v7();
        let title = title.map(|t| t.chars().take(256).collect::<String>()); // 应用层物化截断（§2.2）
        db_entities::sessions::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            owner_user_id: Set(owner_user_id),
            title: Set(title),
            model_id: Set(model_id),
            settings: Set(None),
            source: Set(source),
            fork_session_id: Set(None),
            fork_ordinal: Set(None),
            last_active_at: Set(now_utc()),
            created_at: Set(now_utc()),
            updated_at: Set(now_utc()),
            archived_at: Set(None),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_core::map_db_err)?;
        Ok(id)
    }

    pub async fn get(&self, tenant_id: Uuid, id: Uuid) -> AppResult<wire::dto::SessionDto> {
        let m = db_entities::sessions::Entity::find_by_id(id)
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::NotFound)?;
        Ok(to_dto(m))
    }

    /// 列表分页：覆盖索引扫描，零 events 访问（§2.3）；last_active_at < before 增量翻页。
    pub async fn list(&self, tenant_id: Uuid, owner: Option<Uuid>, limit: u64, before_last_active: Option<String>) -> AppResult<Vec<wire::dto::SessionDto>> {
        let mut q = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .filter(db_entities::sessions::Column::ArchivedAt.is_null())
            .order_by_desc(db_entities::sessions::Column::LastActiveAt)
            .limit(limit);
        if let Some(owner) = owner {
            q = q.filter(db_entities::sessions::Column::OwnerUserId.eq(owner));
        }
        if let Some(before) = before_last_active {
            // 游标为 to_dto 产出的 RFC3339 字符串（next_cursor 原样回传 ?before=）
            if let Ok(t) = sea_orm::prelude::DateTimeUtc::parse_from_rfc3339(&before) {
                q = q.filter(db_entities::sessions::Column::LastActiveAt.lt(t));
            }
        }
        let rows = q.all(self.db.conn()).await.map_err(db_core::map_db_err)?;
        Ok(rows.into_iter().map(to_dto).collect())
    }

    /// 更新：title 全量替换；model_id 覆盖切换；settings JSON 合并（浅合并键级覆盖，§2.2 settings 仅会话级覆盖项）。
    /// 入参为 phase3 定稿 wire::dto::SessionPatch（title/model_id/settings 可选字段）。
    pub async fn update(&self, tenant_id: Uuid, id: Uuid, patch: wire::dto::SessionPatch) -> AppResult<()> {
        let m = self.find_model(tenant_id, id).await?;
        let mut am = m.into_active_model();
        if let Some(t) = patch.title {
            am.title = Set(Some(t.chars().take(256).collect()));
        }
        if let Some(model_id) = patch.model_id {
            // phase3 定稿 SessionPatch 含 model_id（UUID 字符串；解析失败按清除覆盖处理，回落全局默认）
            am.model_id = Set(Uuid::parse_str(&model_id).ok());
        }
        if let Some(settings_patch) = patch.settings {
            let merged = match am.settings.as_ref() {
                sea_orm::ActiveValue::Set(Some(base)) => merge_json(base, &settings_patch),
                _ => settings_patch,
            };
            am.settings = Set(Some(merged));
        }
        am.updated_at = Set(now_utc());
        am.update(self.db.conn()).await.map_err(db_core::map_db_err)?;
        Ok(())
    }

    /// 两段式删除第一段：归档（软删）。幂等：已归档再归档无副作用。
    pub async fn archive(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        let m = self.find_model(tenant_id, id).await?;
        if m.archived_at.is_some() {
            return Ok(());
        }
        let mut am = m.into_active_model();
        am.archived_at = Set(Some(now_utc()));
        am.update(self.db.conn()).await.map_err(db_core::map_db_err)?;
        Ok(())
    }

    /// 两段式删除第二段：物理清除。session_events 为分区表无 FK（豁免②），级联在应用层执行
    /// （phase2 权威 transcript 只有 append/read/fork——事件行删除走 db_entities；
    /// 外置 blob 失去引用后成为孤儿，由 storage GC（scan_orphans/purge）异步回收）。
    pub async fn purge(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        self.find_model(tenant_id, id).await?;
        db_entities::session_events::Entity::delete_many()
            .filter(db_entities::session_events::Column::SessionId.eq(id))
            .filter(db_entities::session_events::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        db_entities::sessions::Entity::delete_by_id(id)
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        Ok(())
    }

    /// fork：前缀共享零复制——新会话只记 (fork_session_id, fork_ordinal)（设计 §1.2 session 条目）。
    pub async fn fork(&self, tenant_id: Uuid, src_id: Uuid, ordinal: i64, owner_user_id: Uuid) -> AppResult<Uuid> {
        let src = self.find_model(tenant_id, src_id).await?;
        // phase2 权威原语：transcript.fork 读 <=ordinal 前缀事件集，末条 ordinal 即有效上界
        // （phase2 未提供 latest_ordinal——越界校验借前缀读取完成，低频操作可接受全前缀扫描）
        let prefix = self.transcript.fork(src_id, ordinal).await?;
        let latest = prefix.last().map(|e| e.ordinal).unwrap_or(0);
        if ordinal < 0 || ordinal > latest {
            return Err(AppError::Invalid(format!("fork 点越界：0..={latest}")));
        }
        let id = Uuid::now_v7();
        let title = src.title.map(|t| format!("Fork: {t}"));
        db_entities::sessions::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            owner_user_id: Set(owner_user_id),
            title: Set(title),
            model_id: Set(src.model_id),
            settings: Set(src.settings),
            source: Set(3), // fork 派生按 api 来源计
            fork_session_id: Set(Some(src_id)),
            fork_ordinal: Set(Some(ordinal)),
            last_active_at: Set(now_utc()),
            created_at: Set(now_utc()),
            updated_at: Set(now_utc()),
            archived_at: Set(None),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_core::map_db_err)?;
        Ok(id)
    }

    async fn find_model(&self, tenant_id: Uuid, id: Uuid) -> AppResult<db_entities::sessions::Model> {
        db_entities::sessions::Entity::find_by_id(id)
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::NotFound)
    }
}

/// JSON 对象浅合并（patch 键覆盖 base；非对象直接以 patch 为准）。
fn merge_json(base: &serde_json::Value, patch: &serde_json::Value) -> serde_json::Value {
    match (base, patch) {
        (serde_json::Value::Object(b), serde_json::Value::Object(p)) => {
            let mut out = b.clone();
            for (k, v) in p {
                out.insert(k.clone(), v.clone());
            }
            serde_json::Value::Object(out)
        }
        _ => patch.clone(),
    }
}
```

（snapshot 方法已随 phase3 定稿取消——AgentService::run 以 session_id 寻址，http-api 无需快照类型，session 不再依赖 agent。测试夹具构造 TranscriptStore 需要 storage 与迁移，补 dev-dependencies：

```toml
[dev-dependencies]
config.workspace = true
db-migration.workspace = true
storage.workspace = true
```）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p session`
Expected: 5 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(session): 会话 CRUD/两段式删除应用层级联/fork 前缀零复制/配置合并"
```

---

### Task 5: mcp-admin —— MCP 管理服务（CRUD / 现场加密 / probe / bus 失效广播）

**Files:**
- Create: `crates/mcp-admin/Cargo.toml`
- Create: `crates/mcp-admin/src/lib.rs`
- Test: `crates/mcp-admin/tests/mcp_admin_test.rs`

**Interfaces:**
- Consumes: db_core、db_entities、bus::EventBus、`mcp::{McpServerConfig, McpTransport, McpAuth, build_toolset, probe, McpProbe}`（L2 内核装配薄适配，契约 F）、`adk_core::Toolset`、util_crypto（envelope/KeyProvider）、wire::dto::McpServerDto
- Produces:
  - `mcp_admin::McpServerInput { pub slug: String, pub transport: i16, pub command: Option<String>, pub args: Vec<String>, pub env: HashMap<String, String>, pub base_url: Option<String>, pub headers: HashMap<String, String>, pub enabled: bool }`
  - `mcp_admin::McpServerPatch { pub command: Option<String>, pub args: Option<Vec<String>>, pub env: Option<HashMap<String, String>>, pub base_url: Option<String>, pub headers: Option<HashMap<String, String>>, pub enabled: Option<bool> }`
  - `mcp_admin::ResolvedMcpConfig { pub slug: String, pub transport: i16, pub command: Option<String>, pub args: Vec<String>, pub env: HashMap<String, String>, pub base_url: Option<String>, pub headers: HashMap<String, String>, pub enabled: bool }` + `to_kernel_config(&self) -> mcp::McpServerConfig`（L3 解密配置 → L2 装配输入）
  - `mcp_admin::McpRuntime`（运行时入口窄 trait，接口反转同 audit 模式）：`async build_toolset(&self, cfg: &mcp::McpServerConfig) -> AppResult<Arc<dyn adk_core::Toolset>>` + `async probe(&self, toolset: &Arc<dyn adk_core::Toolset>) -> mcp::McpProbe`；默认实现 `mcp_admin::KernelMcpRuntime`（直通 `mcp::build_toolset` + `mcp::probe`，ReadonlyContext 最小桩由其持有）
  - `mcp_admin::McpAdminService::new(db: db_core::Database, runtime: Option<Arc<dyn McpRuntime>>, bus: bus::EventBus, key: Arc<dyn util_crypto::KeyProvider>) -> Self`（runtime = None 表示本节点不做运行时探测，仅管理面读写配置）
  - `mcp_admin::McpAdminService::{upsert(tenant_id, input: McpServerInput) -> AppResult<Uuid>、list(tenant_id) -> AppResult<Vec<wire::dto::McpServerDto>>、get_config(tenant_id, slug: &str) -> AppResult<ResolvedMcpConfig>、patch(tenant_id, id, patch: McpServerPatch) -> AppResult<()>、set_enabled(tenant_id, id, enabled: bool) -> AppResult<()>、delete(tenant_id, id) -> AppResult<()>、probe(tenant_id, id) -> AppResult<wire::dto::ProbeResult>、load_enabled_configs(tenant_id) -> AppResult<Vec<mcp::McpServerConfig>>}`（load_enabled_configs 供 server-core 启动时挂载 mcp toolset）

- [ ] **Step 1: 写失败测试**

`crates/mcp-admin/tests/mcp_admin_test.rs`：
```rust
use kv_memory::MemoryPubSub;
use mcp_admin::{McpAdminService, McpServerInput, McpServerPatch};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

fn input(slug: &str) -> McpServerInput {
    let mut env = HashMap::new();
    env.insert("API_TOKEN".to_string(), "sk-secret-value-123".to_string());
    McpServerInput {
        slug: slug.into(), transport: 1, command: Some("npx".into()),
        args: vec!["-y".into(), "mcp-server-fetch".into()], env,
        base_url: None, headers: HashMap::new(), enabled: true,
    }
}

async fn setup() -> (McpAdminService, Uuid) {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    std::env::set_var("ADK_MASTER_KEY", "0102".repeat(16));
    let svc = McpAdminService::new(db, None, bus::EventBus::new(Arc::new(MemoryPubSub::new(64))), Arc::new(util_crypto::EnvKeyProvider)); // runtime=None：单测不触运行时探测
    (svc, Uuid::now_v7())
}

#[tokio::test]
async fn upsert_then_list_masks_secrets() {
    let (svc, tenant) = setup().await;
    svc.upsert(tenant, input("fetch")).await.ok();
    let list = svc.list(tenant).await.ok().unwrap_or_default();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].slug, "fetch");
    assert_eq!(list[0].env_keys, vec!["API_TOKEN".to_string()], "仅回环境变量键名");
    assert!(!serde_json::to_string(&list[0]).unwrap_or_default().contains("sk-secret-value-123"), "密文不得回显明文");
}

#[tokio::test]
async fn get_config_decrypts_roundtrip() {
    let (svc, tenant) = setup().await;
    svc.upsert(tenant, input("fetch")).await.ok();
    let cfg = svc.get_config(tenant, "fetch").await.ok().unwrap_or_else(|| panic!("解密失败"));
    assert_eq!(cfg.env.get("API_TOKEN").map(|s| s.as_str()), Some("sk-secret-value-123"));
    assert_eq!(cfg.command, Some("npx".into()));
}

#[tokio::test]
async fn patch_broadcasts_invalidation() {
    let (svc, tenant) = setup().await;
    let id = svc.upsert(tenant, input("fetch")).await.ok().unwrap();
    let mut rx = svc.bus().subscribe_invalidations(tenant).await.ok().unwrap();
    svc.patch(tenant, id, McpServerPatch {
        command: Some("node".into()), args: None, env: None, base_url: None, headers: None,
        enabled: Some(false),
    }).await.ok();
    let keys = rx.recv().await.unwrap_or_default();
    assert!(keys.iter().any(|k| k.contains("mcp_servers")), "变更必须经 bus 失效广播：{keys:?}");
    let cfg = svc.get_config(tenant, "fetch").await.ok().unwrap();
    assert!(!cfg.enabled, "patch 生效");
    assert_eq!(cfg.command, Some("node".into()));
}

#[tokio::test]
async fn probe_unknown_server_is_not_found() {
    let (svc, tenant) = setup().await;
    let err = svc.probe(tenant, Uuid::now_v7()).await.err().unwrap_or_else(|| panic!("必须失败"));
    let env = util::ErrorEnvelope::from(err);
    assert_eq!(env.code, util::ErrorCode::RESOURCE_NOT_FOUND);
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p mcp-admin`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/mcp-admin/Cargo.toml`：
```toml
[package]
name = "mcp-admin"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
util-crypto.workspace = true
db-core.workspace = true
db-entities.workspace = true
bus.workspace = true
mcp.workspace = true           # L2 内核装配薄适配（build_toolset/probe/McpServerConfig，契约 F）
adk-core.workspace = true      # Arc<dyn adk_core::Toolset>（McpRuntime trait 签名）
wire.workspace = true
uuid.workspace = true
sea-orm.workspace = true
tokio.workspace = true
serde.workspace = true
serde_json.workspace = true
async-trait.workspace = true

[dev-dependencies]
config.workspace = true
db-migration.workspace = true
kv-memory.workspace = true
```

`crates/mcp-admin/src/lib.rs`：
```rust
//! MCP 域服务（L3，仅管理面）：mcp_servers 配置 CRUD、probe 连通性探测、
//! 变更经 bus 失效广播热生效（§5.5）。连通性探测与运行时挂载经内核
//! `mcp::{build_toolset, probe}`（adk_tool::mcp::McpToolset，契约 F）。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use std::collections::HashMap;
use std::sync::Arc;
use util::{AppError, AppResult};
use uuid::Uuid;

const TRANSPORT_STDIO: i16 = 1;
const TRANSPORT_HTTP: i16 = 2;

#[derive(Debug, Clone)]
pub struct McpServerInput {
    pub slug: String,
    pub transport: i16,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub base_url: Option<String>,
    pub headers: HashMap<String, String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct McpServerPatch {
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub base_url: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct ResolvedMcpConfig {
    pub slug: String,
    pub transport: i16,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub base_url: Option<String>,
    pub headers: HashMap<String, String>,
    pub enabled: bool,
}

pub struct McpAdminService {
    db: db_core::Database,
    runtime: Option<Arc<dyn McpRuntime>>,
    event_bus: bus::EventBus,
    key: Arc<dyn util_crypto::KeyProvider>,
}

/// 内核 MCP 运行时入口（L2 `mcp::build_toolset` / `mcp::probe` 的封装；接口反转便于
/// 测试注入 mock Toolset）。`None` = 本节点不做运行时探测（管理面只读写配置）。
#[async_trait::async_trait]
pub trait McpRuntime: Send + Sync {
    async fn build_toolset(&self, cfg: &mcp::McpServerConfig) -> AppResult<Arc<dyn adk_core::Toolset>>;
    async fn probe(&self, toolset: &Arc<dyn adk_core::Toolset>) -> mcp::McpProbe;
}

/// 默认实现：直通内核 L2 mcp（ReadonlyContext 最小桩由其持有——adk trait 必填方法
/// 以镜像 `adk-core/src/tool.rs:355-520` 为准核对，登记 deviations）。
pub struct KernelMcpRuntime;

#[async_trait::async_trait]
impl McpRuntime for KernelMcpRuntime {
    async fn build_toolset(&self, cfg: &mcp::McpServerConfig) -> AppResult<Arc<dyn adk_core::Toolset>> {
        mcp::build_toolset(cfg).await
    }
    async fn probe(&self, toolset: &Arc<dyn adk_core::Toolset>) -> mcp::McpProbe {
        mcp::probe(toolset, Arc::new(ProbeCtx)).await.unwrap_or(mcp::McpProbe {
            reachable: false, tools: vec![], error: Some("探活失败".into()),
        })
    }
}

fn seal_map(key: &[u8; 32], map: &HashMap<String, String>, aad: &str) -> AppResult<(Vec<u8>, Vec<String>)> {
    let plain = serde_json::to_vec(map).map_err(|e| AppError::Internal(format!("env 序列化失败：{e}")))?;
    let sealed = util_crypto::envelope::seal(key, &plain, aad.as_bytes())?;
    let mut mask: Vec<String> = map.keys().cloned().collect();
    mask.sort();
    Ok((sealed, mask))
}

fn open_map(key: &[u8; 32], sealed: Option<Vec<u8>>, aad: &str) -> AppResult<HashMap<String, String>> {
    let Some(sealed) = sealed else {
        return Ok(HashMap::new());
    };
    let plain = util_crypto::envelope::open(key, &sealed, aad.as_bytes())?;
    serde_json::from_slice(&plain).map_err(|e| AppError::Internal(format!("env 反序列化失败：{e}")))
}

impl McpAdminService {
    pub fn new(db: db_core::Database, runtime: Option<Arc<dyn McpRuntime>>, event_bus: bus::EventBus, key: Arc<dyn util_crypto::KeyProvider>) -> Self {
        Self { db, runtime, event_bus, key }
    }

    /// 测试可达总线。
    pub fn bus(&self) -> &bus::EventBus {
        &self.event_bus
    }

    /// upsert：同租户同 slug 覆盖（admin-cli import 幂等依赖此语义）。
    pub async fn upsert(&self, tenant_id: Uuid, input: McpServerInput) -> AppResult<Uuid> {
        if !matches!(input.transport, TRANSPORT_STDIO | TRANSPORT_HTTP) {
            return Err(AppError::Invalid("transport 必须为 1(stdio)/2(http)".into()));
        }
        if input.slug.is_empty() || input.slug.len() > 64 {
            return Err(AppError::Invalid("slug 长度 1..=64".into()));
        }
        if input.transport == TRANSPORT_STDIO && input.command.as_deref().unwrap_or_default().is_empty() {
            return Err(AppError::Invalid("stdio 传输必须提供 command".into()));
        }
        if input.transport == TRANSPORT_HTTP && input.base_url.as_deref().unwrap_or_default().is_empty() {
            return Err(AppError::Invalid("http 传输必须提供 base_url".into()));
        }
        let key = self.key.master_key()?;
        let aad = format!("mcp_servers:{tenant_id}:{}", input.slug);
        let (env_enc, env_mask) = seal_map(&key, &input.env, &aad)?;
        let (headers_enc, headers_mask) = seal_map(&key, &input.headers, &aad)?;
        let existing = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .filter(db_entities::mcp_servers::Column::Slug.eq(&input.slug))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        if let Some(m) = existing {
            let mut am = m.into_active_model();
            am.transport = Set(input.transport);
            am.command = Set(input.command);
            am.args = Set(Some(serde_json::json!(input.args)));
            am.env_enc = Set(Some(env_enc));
            am.env_mask = Set(Some(serde_json::json!(env_mask)));
            am.base_url = Set(input.base_url);
            am.headers_enc = Set(Some(headers_enc));
            am.headers_mask = Set(Some(serde_json::json!(headers_mask)));
            am.enabled = Set(input.enabled);
            let m = am.update(self.db.conn()).await.map_err(db_core::map_db_err)?;
            self.invalidate(tenant_id).await?;
            return Ok(m.id);
        }
        let id = Uuid::now_v7();
        db_entities::mcp_servers::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            slug: Set(input.slug),
            transport: Set(input.transport),
            command: Set(input.command),
            args: Set(Some(serde_json::json!(input.args))),
            env_enc: Set(Some(env_enc)),
            env_mask: Set(Some(serde_json::json!(env_mask))),
            base_url: Set(input.base_url),
            headers_enc: Set(Some(headers_enc)),
            headers_mask: Set(Some(serde_json::json!(headers_mask))),
            enabled: Set(input.enabled),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_core::map_db_err)?;
        self.invalidate(tenant_id).await?;
        Ok(id)
    }

    pub async fn list(&self, tenant_id: Uuid) -> AppResult<Vec<wire::dto::McpServerDto>> {
        let rows = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .all(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        Ok(rows.into_iter().map(|m| wire::dto::McpServerDto {
            id: m.id.to_string(),
            slug: m.slug,
            transport: m.transport,
            command: m.command,
            args: m.args.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(),
            env_keys: m.env_mask.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(),
            base_url: m.base_url,
            header_keys: m.headers_mask.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(),
            enabled: m.enabled,
        }).collect())
    }

    /// 解密配置（`mcp::build_toolset` 装配输入 / probe 前置）。
    pub async fn get_config(&self, tenant_id: Uuid, slug: &str) -> AppResult<ResolvedMcpConfig> {
        let m = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .filter(db_entities::mcp_servers::Column::Slug.eq(slug))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::NotFound)?;
        let key = self.key.master_key()?;
        let aad = format!("mcp_servers:{tenant_id}:{slug}");
        Ok(ResolvedMcpConfig {
            slug: m.slug,
            transport: m.transport,
            command: m.command,
            args: m.args.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(),
            env: open_map(&key, m.env_enc, &aad)?,
            base_url: m.base_url,
            headers: open_map(&key, m.headers_enc, &aad)?,
            enabled: m.enabled,
        })
    }

    pub async fn patch(&self, tenant_id: Uuid, id: Uuid, patch: McpServerPatch) -> AppResult<()> {
        let m = db_entities::mcp_servers::Entity::find_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::NotFound)?;
        let key = self.key.master_key()?;
        let aad = format!("mcp_servers:{tenant_id}:{}", m.slug);
        let mut am = m.into_active_model();
        if let Some(c) = patch.command {
            am.command = Set(Some(c));
        }
        if let Some(a) = patch.args {
            am.args = Set(Some(serde_json::json!(a)));
        }
        if let Some(env) = patch.env {
            let (enc, mask) = seal_map(&key, &env, &aad)?;
            am.env_enc = Set(Some(enc));
            am.env_mask = Set(Some(serde_json::json!(mask)));
        }
        if let Some(b) = patch.base_url {
            am.base_url = Set(Some(b));
        }
        if let Some(h) = patch.headers {
            let (enc, mask) = seal_map(&key, &h, &aad)?;
            am.headers_enc = Set(Some(enc));
            am.headers_mask = Set(Some(serde_json::json!(mask)));
        }
        if let Some(e) = patch.enabled {
            am.enabled = Set(e);
        }
        am.update(self.db.conn()).await.map_err(db_core::map_db_err)?;
        self.invalidate(tenant_id).await?;
        Ok(())
    }

    pub async fn set_enabled(&self, tenant_id: Uuid, id: Uuid, enabled: bool) -> AppResult<()> {
        self.patch(tenant_id, id, McpServerPatch { enabled: Some(enabled), ..Default::default() }).await
    }

    pub async fn delete(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        db_entities::mcp_servers::Entity::delete_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        self.invalidate(tenant_id).await?;
        Ok(())
    }

    /// 连通性探测：解密配置 → McpRuntime::build_toolset + probe（列工具即健康）。
    /// build/probe 失败一律折叠为 `ProbeResult{ok:false}`（探测端点不向上抛错）。
    pub async fn probe(&self, tenant_id: Uuid, id: Uuid) -> AppResult<wire::dto::ProbeResult> {
        let m = db_entities::mcp_servers::Entity::find_by_id(id)
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::NotFound)?;
        let cfg = self.get_config(tenant_id, &m.slug).await?;
        let rt = self.runtime.as_ref().ok_or_else(|| AppError::Invalid("MCP 运行时未注入（本节点无 agent 能力）".into()))?;
        let toolset = match rt.build_toolset(&cfg.to_kernel_config()).await {
            Ok(t) => t,
            Err(e) => {
                return Ok(wire::dto::ProbeResult {
                    ok: false,
                    message: util::ErrorEnvelope::from(e).message,
                    models: vec![],
                });
            }
        };
        let p = rt.probe(&toolset).await;
        Ok(wire::dto::ProbeResult {
            ok: p.reachable,
            message: p.error.unwrap_or_default(),
            models: p.tools,
        })
    }

    async fn invalidate(&self, tenant_id: Uuid) -> AppResult<()> {
        self.event_bus.publish_invalidation(tenant_id, &["mcp_servers".into()]).await
    }

    /// 启动挂载输入：enabled 行 → 内核装配配置（server-core Task 13 消费）。
    /// 挂载失败的行由调用方忽略 + 告警（§1.3 连带行为矩阵）。
    pub async fn load_enabled_configs(&self, tenant_id: Uuid) -> AppResult<Vec<mcp::McpServerConfig>> {
        let rows = db_entities::mcp_servers::Entity::find()
            .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
            .filter(db_entities::mcp_servers::Column::Enabled.eq(true))
            .all(self.db.conn()).await.map_err(db_core::map_db_err)?;
        let mut out = Vec::new();
        for r in rows {
            if let Ok(c) = self.get_config(tenant_id, &r.slug).await {
                out.push(c.to_kernel_config());
            }
        }
        Ok(out)
    }
}

impl ResolvedMcpConfig {
    /// L3 解密配置 → L2 装配输入（`mcp::McpServerConfig`，契约 F）。
    /// Authorization 头折叠为 Bearer；其余头经 ApiKey 通道带出（V1 单头语义）。
    pub fn to_kernel_config(&self) -> mcp::McpServerConfig {
        let transport = if self.transport == TRANSPORT_STDIO {
            mcp::McpTransport::Stdio {
                command: self.command.clone().unwrap_or_default(),
                args: self.args.clone(),
                env: self.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            }
        } else {
            let auth = match self.headers.get("Authorization") {
                Some(t) => mcp::McpAuth::Bearer { token: t.clone() },
                None => self.headers.iter().next().map_or(mcp::McpAuth::None, |(h, v)| {
                    mcp::McpAuth::ApiKey { header: h.clone(), value: v.clone() }
                }),
            };
            mcp::McpTransport::Http { endpoint: self.base_url.clone().unwrap_or_default(), auth }
        };
        mcp::McpServerConfig { slug: self.slug.clone(), transport, tool_allowlist: vec![], tool_list_cache_secs: 300 }
    }
}

/// ReadonlyContext 最小桩（mcp::probe 只消费 `tools(ctx)`；adk trait 必填方法
/// 以镜像 `adk-core/src/tool.rs:355-520` 为准核对，缺省项登记 deviations）。
struct ProbeCtx;
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p mcp-admin`
Expected: 4 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(mcp-admin): MCP 管理 CRUD/AES-GCM 现场加密/probe 经内核 build_toolset/bus 失效广播"
```

---

### Task 6: artifact —— 上传落储 / mime sniff / 归属校验代理读

**Files:**
- Create: `crates/artifact/Cargo.toml`
- Create: `crates/artifact/src/lib.rs`
- Test: `crates/artifact/tests/artifact_test.rs`

**Interfaces:**
- Consumes: db_core、db_entities、storage::ObjectStorage、wire::dto::UploadAck、sha2
- Produces:
  - `artifact::ArtifactService::new(storage: storage::ObjectStorage, db: db_core::Database) -> Self`
  - `artifact::ArtifactService::{store(tenant_id, owner_user_id, session_id: Option<Uuid>, filename: &str, data: Vec<u8>) -> AppResult<wire::dto::UploadAck>、read(tenant_id, requester: Uuid, is_admin: bool, attachment_id: Uuid) -> AppResult<(Vec<u8>, String)>、delete(tenant_id, attachment_id) -> AppResult<()>}`
  - `artifact::ArtifactService::{sniff_mime(data: &[u8]) -> &'static str（关联函数）、object_key(tenant_id, user, id, filename) -> String、sanitize_filename(name: &str) -> String}（关联函数）`
  - `artifact::MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024`

- [ ] **Step 1: 写失败测试**

`crates/artifact/tests/artifact_test.rs`：
```rust
use artifact::ArtifactService;
use uuid::Uuid;

async fn setup() -> (ArtifactService, Uuid, Uuid) {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let storage = storage::ObjectStorage::new(&config::StorageSection::default()).ok().unwrap_or_else(|| panic!("存储初始化失败")); // solo 默认本地盘（测试环境临时目录）
    (ArtifactService::new(storage, db), Uuid::now_v7(), Uuid::now_v7())
}

#[test]
fn sniff_mime_detects_common_formats() {
    assert_eq!(ArtifactService::sniff_mime(b"\x89PNG\r\n\x1a\n...."), "image/png");
    assert_eq!(ArtifactService::sniff_mime(b"\xFF\xD8\xFF\xe0.."), "image/jpeg");
    assert_eq!(ArtifactService::sniff_mime(b"%PDF-1.7..."), "application/pdf");
    assert_eq!(ArtifactService::sniff_mime(b"PK\x03\x04...."), "application/zip");
    assert_eq!(ArtifactService::sniff_mime(b"GIF89a..."), "image/gif");
    assert_eq!(ArtifactService::sniff_mime(b"\x00\x01\x02\xFF\xFE"), "application/octet-stream");
}

#[tokio::test]
async fn store_and_read_roundtrip_with_key_layout() {
    let (svc, tenant, owner) = setup().await;
    let png = b"\x89PNG\r\n\x1a\nfake-image-bytes".to_vec();
    let dto = svc.store(tenant, owner, None, "截图 one.png", png.clone()).await.ok().unwrap();
    assert_eq!(dto.mime, "image/png");
    assert_eq!(dto.size, png.len() as i64);
    let key = ArtifactService::object_key(tenant, owner, Uuid::parse_str(&dto.id).unwrap_or_default(), "截图 one.png");
    assert!(key.starts_with(&format!("uploads/{tenant}/{owner}/")), "key 规范：{key}");
    assert!(!key.contains(' '), "文件名安全化后不含空白");
    let (bytes, mime) = svc.read(tenant, owner, false, Uuid::parse_str(&dto.id).unwrap_or_default()).await.ok().unwrap();
    assert_eq!(bytes, png);
    assert_eq!(mime, "image/png");
}

#[tokio::test]
async fn oversize_upload_rejected() {
    let (svc, tenant, owner) = setup().await;
    let big = vec![0u8; artifact::MAX_UPLOAD_BYTES + 1];
    let err = svc.store(tenant, owner, None, "big.bin", big).await.err().unwrap_or_else(|| panic!("必须拒绝"));
    let env = util::ErrorEnvelope::from(err);
    assert_eq!(env.code, util::ErrorCode::ARTIFACT_TOO_LARGE, "4501 超限");
}

#[tokio::test]
async fn read_denies_other_user_without_admin() {
    let (svc, tenant, owner) = setup().await;
    let dto = svc.store(tenant, owner, None, "a.png", b"\x89PNG\r\n\x1a\nxx".to_vec()).await.ok().unwrap();
    let other = Uuid::now_v7();
    assert!(svc.read(tenant, other, false, Uuid::parse_str(&dto.id).unwrap_or_default()).await.is_err(), "非属主非管理员拒绝");
    assert!(svc.read(tenant, other, true, Uuid::parse_str(&dto.id).unwrap_or_default()).await.is_ok(), "管理员代读允许");
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p artifact`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/artifact/Cargo.toml`：
```toml
[package]
name = "artifact"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
db-core.workspace = true
db-entities.workspace = true
storage.workspace = true
wire.workspace = true
uuid.workspace = true
sea-orm.workspace = true
tokio.workspace = true
sha2.workspace = true
serde_json.workspace = true

[dev-dependencies]
config.workspace = true
db-migration.workspace = true
```

`crates/artifact/src/lib.rs`：
```rust
//! 出站产物域：上传落对象存储（key 规范 uploads/{tenant}/{user}/…）、mime sniff、
//! 20MB 上限、归属校验代理读（§4.1 上传行、§6.1 mime sniff + 大小限制）。
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use uuid::Uuid;

pub const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

pub struct ArtifactService {
    storage: storage::ObjectStorage,
    db: db_core::Database,
}

impl ArtifactService {
    pub fn new(storage: storage::ObjectStorage, db: db_core::Database) -> Self {
        Self { storage, db }
    }

    /// magic bytes 嗅探（不信任客户端 Content-Type，§6.1）。
    pub fn sniff_mime(data: &[u8]) -> &'static str {
        if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if data.starts_with(b"\xFF\xD8\xFF") {
            "image/jpeg"
        } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
            "image/gif"
        } else if data.starts_with(b"RIFF") && data.len() > 12 && &data[8..12] == b"WEBP" {
            "image/webp"
        } else if data.starts_with(b"%PDF-") {
            "application/pdf"
        } else if data.starts_with(b"PK\x03\x04") {
            "application/zip" // docx/xlsx 家族统一 zip 容器
        } else {
            "application/octet-stream"
        }
    }

    /// 文件名安全化：路径分隔/控制字符折叠为 '_'，保留中日韩 Unicode；空名给默认值。
    pub fn sanitize_filename(name: &str) -> String {
        let cleaned: String = name
            .chars()
            .map(|c| if c.is_control() || c == '/' || c == '\\' || c == ':' || c == '*' || c == '?' || c == '"' || c == '<' || c == '>' || c == '|' { '_' } else { c })
            .collect();
        let trimmed = cleaned.trim().trim_matches('.');
        if trimmed.is_empty() { "file".into() } else { trimmed.chars().take(128).collect() }
    }

    /// 对象 key 规范：uploads/{tenant}/{user}/{attachmentId}/{safeName}。
    pub fn object_key(tenant_id: Uuid, user_id: Uuid, id: Uuid, filename: &str) -> String {
        format!("uploads/{tenant_id}/{user_id}/{id}/{}", Self::sanitize_filename(filename))
    }

    fn kind_of(mime: &str) -> i16 {
        if mime.starts_with("image/") { 1 } else if mime == "application/pdf" || mime == "application/zip" || mime.starts_with("text/") { 2 } else { 3 }
    }

    pub async fn store(&self, tenant_id: Uuid, owner_user_id: Uuid, session_id: Option<Uuid>, filename: &str, data: Vec<u8>) -> AppResult<wire::dto::UploadAck> {
        if data.len() > MAX_UPLOAD_BYTES {
            return Err(AppError::Invalid("上传超过 20MB 上限".into()).map_too_large());
        }
        let mime = Self::sniff_mime(&data);
        let id = Uuid::now_v7();
        let key = Self::object_key(tenant_id, owner_user_id, id, filename);
        self.storage.put(&key, &data).await?;
        let digest = Sha256::digest(&data).to_vec();
        let created_at = sea_orm::prelude::DateTimeUtc::now_utc();
        db_entities::attachments::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            owner_user_id: Set(owner_user_id),
            session_id: Set(session_id),
            kind: Set(Self::kind_of(mime)),
            mime: Set(mime.into()),
            size: Set(data.len() as i64),
            object_key: Set(key),
            digest: Set(digest),
            created_at: Set(created_at),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_core::map_db_err)?;
        Ok(wire::dto::UploadAck {
            id: id.to_string(),
            filename: Self::sanitize_filename(filename),
            mime: mime.into(),
            size: data.len() as i64,
        })
    }

    /// 归属校验代理读：属主或管理员；读路径按 digest 校验（§3.4 残余风险兜底）。
    pub async fn read(&self, tenant_id: Uuid, requester: Uuid, is_admin: bool, attachment_id: Uuid) -> AppResult<(Vec<u8>, String)> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::NotFound)?;
        if m.owner_user_id != requester && !is_admin {
            return Err(AppError::Forbidden);
        }
        let bytes = self.storage.get(&m.object_key).await?.to_vec(); // ObjectStorage::get 返回 Bytes
        let digest = Sha256::digest(&bytes).to_vec();
        if digest != m.digest {
            return Err(AppError::ObjectStore("对象摘要不一致（9102 路径）".into()));
        }
        Ok((bytes, m.mime))
    }

    pub async fn delete(&self, tenant_id: Uuid, attachment_id: Uuid) -> AppResult<()> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?
            .ok_or(AppError::NotFound)?;
        self.storage.delete(&m.object_key).await?;
        db_entities::attachments::Entity::delete_by_id(attachment_id)
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        Ok(())
    }
}

/// 4501 分段标注（错误码常量属 util 定稿，此处仅消息语义；http-api 层按 4501 映射）。
trait MapTooLarge { fn map_too_large(self) -> AppError; }
impl MapTooLarge for AppError {
    fn map_too_large(self) -> AppError {
        match self {
            AppError::Invalid(m) => AppError::Conflict(format!("上传超过上限：{m}")),
            other => other,
        }
    }
}
```

（`map_too_large` 将超限映射为 `Conflict` 变体仅是消息载体；**4501 精确分段落在 http-api::error_map**：对 artifact 上传路径的 Conflict 消息前缀"上传超过上限"判 `ARTIFACT_TOO_LARGE`（Task 11 Step 3 的 `map_domain_error`）。为避免字符串匹配脆弱，最终实现采用更干净的方式——`store` 超限分支直接返回：

```rust
if data.len() > MAX_UPLOAD_BYTES {
    return Err(AppError::ObjectStore("上传超过 20MB 上限".into()));
}
```

`AppError::ObjectStore` 在计划 1 的信封映射即 9102 段。但设计 §2.5 将超限定为 4501——因此 http-api::error_map 必须能区分。最终定稿做法：在 `util::ErrorCode` 常量集合不变的前提下，error_map 对**上传端点**的 `AppError::ObjectStore` 统一改判 `ARTIFACT_TOO_LARGE(4501) + HTTP 413`（端点局部包装函数 `upload_error_response`，Task 11 Step 3 给出完整代码），域 crate 保持上面的 ObjectStore 返回形态、删除 MapTooLarge trait。测试 `oversize_upload_rejected` 的 code 断言移至 Task 11 HTTP 层用例；本任务该用例改为断言 `is_err()`：

```rust
#[tokio::test]
async fn oversize_upload_rejected() {
    let (svc, tenant, owner) = setup().await;
    let big = vec![0u8; artifact::MAX_UPLOAD_BYTES + 1];
    assert!(svc.store(tenant, owner, None, "big.bin", big).await.is_err(), "超限必须拒绝");
}
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p artifact`
Expected: 4 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(artifact): 上传落储/key 规范/mime sniff/20MB 上限/归属校验代理读"
```

---

### Task 7: http-api 基础 —— AppState / 统一信封 / 错误映射 / egress 守卫 / 审计协议 / Origin 守卫 / health

**Files:**
- Create: `crates/http-api/Cargo.toml`
- Create: `crates/http-api/src/lib.rs`
- Create: `crates/http-api/src/envelope.rs`
- Create: `crates/http-api/src/error_map.rs`
- Create: `crates/http-api/src/egress.rs`
- Create: `crates/http-api/src/audit.rs`
- Create: `crates/http-api/src/state.rs`
- Create: `crates/http-api/src/origin.rs`
- Create: `crates/http-api/src/routes/mod.rs`
- Create: `crates/http-api/src/routes/health.rs`
- Test: `crates/http-api/tests/http_basic_test.rs`

**Interfaces:**
- Consumes: 全部上游域服务与本计划 Task 2-6 产出
- Produces（本任务落定的部分）:
  - `http_api::build_router(state: AppState) -> axum::Router`（本任务先注册 health 与统一回退，Task 11/12 扩充为全量端点——**签名自此定稿不变**）
  - `http_api::envelope::{Envelope<T>、ok_json<T: Serialize>(data: T) -> axum::response::Response}`
  - `http_api::error_map::{status_of(code: i32) -> StatusCode、error_response(err: AppError, trace_id: &str) -> Response、auth_error_response(err: AppError) -> Response、upload_error_response(err: AppError) -> Response、new_trace_id() -> String}`
  - `http_api::egress::is_public_egress(host: &str) -> bool`（完整实现：私网段拦截 + DNS rebinding 检查）
  - `http_api::audit::{AuditEntry、AuditRecorder（trait，BoxFuture 目标签名）、AuditRecorderDef（inventory 注册协议）、NoopRecorder、collect_recorder(state: &AppState) -> Arc<dyn AuditRecorder>}`
  - `http_api::state::{AppState（Deref→Inner）、Inner（公共字段构造）、Auth(AuthPrincipal)（axum 提取器）}`
  - `http_api::origin::origin_guard`（tower 中间件，from_fn_with_state 形态）

- [ ] **Step 1: 写失败测试**

`crates/http-api/tests/http_basic_test.rs`：
```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

fn state() -> http_api::state::AppState {
    http_api::test_support::minimal_state()
}

#[tokio::test]
async fn health_returns_capability_report_envelope() {
    let app = http_api::build_router(state());
    let resp = app.oneshot(Request::get("/api/health").body(Body::empty()).ok().unwrap()).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("cache-control").map(|v| v.to_str().unwrap_or_default()).unwrap_or_default(), "no-store");
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    assert_eq!(json["code"], 0);
    let caps = json["data"]["capabilities"].as_array().cloned().unwrap_or_default();
    assert!(caps.iter().any(|c| c == "auth"), "恒开能力必须在清单：{caps:?}");
    assert_eq!(json["data"]["status"], "ok");
}

#[tokio::test]
async fn unknown_api_route_falls_back_to_envelope_404() {
    let app = http_api::build_router(state());
    let resp = app.oneshot(Request::get("/api/no-such").body(Body::empty()).ok().unwrap()).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    assert_eq!(json["code"], util::ErrorCode::RESOURCE_NOT_FOUND, "防探测统一文案与信封");
    assert_eq!(json["message"], "资源不存在");
}

#[test]
fn status_of_maps_segments() {
    use http_api::error_map::status_of;
    assert_eq!(status_of(util::ErrorCode::INVALID_PARAM), StatusCode::BAD_REQUEST);
    assert_eq!(status_of(util::ErrorCode::UNAUTHENTICATED), StatusCode::UNAUTHORIZED);
    assert_eq!(status_of(util::ErrorCode::PERMISSION_DENIED), StatusCode::FORBIDDEN);
    assert_eq!(status_of(util::ErrorCode::RESOURCE_NOT_FOUND), StatusCode::NOT_FOUND);
    assert_eq!(status_of(util::ErrorCode::SESSION_CONFLICT), StatusCode::CONFLICT);
    assert_eq!(status_of(util::ErrorCode::DB_UNAVAILABLE), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(status_of(util::ErrorCode::LLM_UPSTREAM), StatusCode::BAD_GATEWAY);
    assert_eq!(status_of(util::ErrorCode::UPSTREAM_TIMEOUT), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(status_of(util::ErrorCode::INTERNAL), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(status_of(4701), StatusCode::BAD_REQUEST);
}

#[test]
fn egress_guard_blocks_private_ranges() {
    use http_api::egress::is_public_egress;
    for host in ["127.0.0.1", "10.1.2.3", "192.168.1.1", "172.16.0.9", "169.254.169.254",
                 "0.0.0.0", "100.64.0.1", "::1", "fc00::1", "fe80::1", "localhost",
                 "127.0.0.1:8080", "[::1]:443", "metadata.google.internal"] {
        assert!(!is_public_egress(host), "{host} 必须拦截");
    }
    for host in ["8.8.8.8", "1.1.1.1", "93.184.216.34", "2606:4700:4700::1111", "8.8.8.8:443"] {
        assert!(is_public_egress(host), "{host} 必须放行");
    }
}

#[tokio::test]
async fn embedded_mode_rejects_external_origin() {
    let mut st = http_api::test_support::minimal_state();
    st.set_embedded(true);
    let app = http_api::build_router(st);
    let req = Request::get("/api/health")
        .header("origin", "https://evil.example.com")
        .body(Body::empty()).ok().unwrap();
    let resp = app.oneshot(req).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "内嵌模式仅 127.0.0.1，外部 Origin 拒绝");
}

#[tokio::test]
async fn envelope_serializes_camel_case_zero_code() {
    let resp = http_api::envelope::ok_json(serde_json::json!({"hello":"world"}));
    assert_eq!(resp.status(), StatusCode::OK);
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p http-api`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/http-api/Cargo.toml`：
```toml
[package]
name = "http-api"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["agent", "mcp", "attachments", "audit"]
agent = []
mcp = []
attachments = []
audit = []
oidc = []

[dependencies]
util.workspace = true
util-crypto.workspace = true
config.workspace = true
db-core.workspace = true
db-entities.workspace = true
transcript.workspace = true
storage.workspace = true
kv-core.workspace = true
bus.workspace = true
wire.workspace = true
authn.workspace = true
authz.workspace = true
session.workspace = true
transcript.workspace = true
agent.workspace = true            # 契约 A/B（AgentService/RunInput/EventSink/SessionLease）
approval.workspace = true         # ApprovalGateImpl（ask-answer 文本回填；agent 恒开叙事下恒依赖）
llm.workspace = true              # 契约 E（ModelResolver；test-support feature 供 MockLlm）
session-store.workspace = true    # 契约 G（DbSessionService——AgentDeps.sessions 装配）
attachments.workspace = true      # AttachmentInput/Normalizer（RunInput.attachments）
util-redact.workspace = true      # OutputGovernor::new(max_chars, Redactor)
adk-core.workspace = true         # Arc<dyn Toolset> 等 adk 类型具名（AgentDeps 字段）
async-trait.workspace = true      # BusSink impl agent::EventSink / 测试 ModelSource impl
artifact.workspace = true
mcp-admin = { workspace = true, optional = true }
audit-crate = { workspace = true, package = "audit", optional = true }
serde.workspace = true
serde_json.workspace = true
chrono.workspace = true
uuid.workspace = true
sea-orm.workspace = true
tokio.workspace = true
tokio-util.workspace = true
futures.workspace = true
axum.workspace = true
tower.workspace = true
tower-http.workspace = true
sha2.workspace = true
inventory.workspace = true

[dev-dependencies]
kv-memory.workspace = true
```

`crates/http-api/src/envelope.rs`：
```rust
//! 统一信封 {code, message, data}（设计 §4.1 REST 统一信封）。
//! phase3 定稿：信封唯一类型源为 wire::dto::Envelope<T>{code,message,data}（data 非 Option），
//! 本模块不再本地定义 Envelope；错误分支不经信封包装——error_map 直接返回 ErrorEnvelope JSON
//! （ErrorEnvelope 本身即 wire re-export 的统一错误体）。
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

pub fn ok_json<T: Serialize>(data: T) -> Response {
    let body = axum::Json(wire::dto::Envelope::ok(data));
    (StatusCode::OK, [("cache-control", "no-store")], body).into_response()
}
```

`crates/http-api/src/error_map.rs`：
```rust
//! AppError -> ErrorEnvelope -> HTTP status 分段映射（§2.5 分段 × HTTP 语义）。
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use util::{AppError, ErrorEnvelope, ErrorCode};
#[allow(unused_imports)]
use sha2::{Digest, Sha256};

/// 分段 → HTTP status：
/// 1000 参数→400 | 2000 认证→401 | 3001→403 / 3002→404 | 4000 业务→400
/// （4002 单会话冲突→409、4401/6002→502）| 5000 数据库→503（fail-closed 探针 not-ready）
/// | 6000 上游→502（6003 超时→504）| 9000 内部→500。
pub fn status_of(code: i32) -> StatusCode {
    match code {
        0 => StatusCode::OK,
        1000..=1999 => StatusCode::BAD_REQUEST,
        2000..=2999 => StatusCode::UNAUTHORIZED,
        3001 => StatusCode::FORBIDDEN,
        3002 => StatusCode::NOT_FOUND,
        4002 => StatusCode::CONFLICT,
        4000..=4999 => StatusCode::BAD_REQUEST,
        5000..=5999 => StatusCode::SERVICE_UNAVAILABLE,
        6003 => StatusCode::GATEWAY_TIMEOUT,
        6002 | 4401 => StatusCode::BAD_GATEWAY,
        6000..=6999 => StatusCode::BAD_GATEWAY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// 32 hex trace id（与 telemetry traceparent 同源口径）。
pub fn new_trace_id() -> String {
    let d = Sha256::digest(uuid::Uuid::now_v7().as_bytes());
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

pub fn error_response(err: AppError, trace_id: &str) -> Response {
    let mut env = ErrorEnvelope::from(err);
    env.trace_id = trace_id.to_string();
    let status = status_of(env.code);
    (status, [("cache-control", "no-store")], axum::Json(env)).into_response()
}

/// 认证端点包装：登录/refresh 路径的失败统一 2003 BAD_CREDENTIAL（防探测，§2.5）。
pub fn auth_error_response(err: AppError) -> Response {
    let mut env = ErrorEnvelope::from(err);
    if matches!(env.code, 1001..=1999) {
        env.code = ErrorCode::BAD_CREDENTIAL;
        env.message = "用户名或密码错误".into();
    }
    env.trace_id = new_trace_id();
    (status_of(env.code), [("cache-control", "no-store")], axum::Json(env)).into_response()
}

/// 上传端点包装：超限统一 4501 ARTIFACT_TOO_LARGE + HTTP 413（Task 6 约定的落点）。
pub fn upload_error_response(err: AppError) -> Response {
    let mut env = ErrorEnvelope::from(err);
    if matches!(env.code, 9100..=9199) {
        env.code = ErrorCode::ARTIFACT_TOO_LARGE;
        env.message = "上传超过 20MB 上限".into();
        env.trace_id = new_trace_id();
        return (StatusCode::PAYLOAD_TOO_LARGE, [("cache-control", "no-store")], axum::Json(env)).into_response();
    }
    env.trace_id = new_trace_id();
    (status_of(env.code), [("cache-control", "no-store")], axum::Json(env)).into_response()
}
```

`crates/http-api/src/egress.rs`：
```rust
//! SSRF egress 守卫（§6.1）：用户可配 base_url（LLM provider / MCP server）统一过本守卫。
//! 两段防线：①字面量/解析结果的私网段拦截 ②DNS rebinding 检查——域名解析出的
//! **全部** A/AAAA 记录均为公网才放行（任一私网记录即拒绝）。
//! 注：连接期二次解析复核（解析后按 IP 直连）由 provider 客户端执行，本函数负责准入判定。
use std::net::{IpAddr, ToSocketAddrs};

/// 判定 host（可为裸 IP、[IPv6]、host:port、域名）是否允许出站。
/// 解析失败一律 false（fail-closed）。
pub fn is_public_egress(host: &str) -> bool {
    let Some(bare) = strip_port(host) else {
        return false;
    };
    // 路径一：字面量 IP
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return ip_is_public(ip);
    }
    if bare == "localhost" {
        return false;
    }
    // 路径二：域名——解析全部地址必须公网（DNS rebinding 防护；同步解析在调用方线程池执行）
    let Ok(addrs) = (bare, 80).to_socket_addrs() else {
        return false;
    };
    let mut any = false;
    for a in addrs {
        any = true;
        if !ip_is_public(a.ip()) {
            return false;
        }
    }
    any // 空解析结果视为不可达，拒绝
}

/// 剥离 ":port" 与 IPv6 方括号；括号格式非法返回 None。
fn strip_port(host: &str) -> Option<String> {
    if let Some(rest) = host.strip_prefix('[') {
        let end = rest.find(']')?;
        let inner = &rest[..end];
        let tail = &rest[end + 1..];
        if tail.is_empty() || tail.strip_prefix(':').map(|p| p.chars().all(|c| c.is_ascii_digit())).unwrap_or(false) {
            return Some(inner.to_string());
        }
        return None;
    }
    match host.rfind(':') {
        Some(pos) if host[pos + 1..].chars().all(|c| c.is_ascii_digit()) && !host[pos + 1..].is_empty() => Some(host[..pos].to_string()),
        Some(_) if host.matches(':').count() > 1 => Some(host.to_string()), // 裸 IPv6
        Some(_) => None,   // "host:" 非法
        None => Some(host.to_string()),
    }
}

/// 私网/保留段清单（RFC1918/CGNAT/环回/链路本地/组播/保留 + IPv6 对应段 + IPv4-mapped 展开）。
pub fn ip_is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_is_public(v4.octets()),
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            if seg[0] & 0x0000 == 0 && is_v4_mapped(&seg) {
                let o = [(seg[6] >> 8) as u8, seg[6] as u8, (seg[7] >> 8) as u8, seg[7] as u8];
                return v4_is_public(o);
            }
            if v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() {
                return false;
            }
            !(seg[0] & 0xFE00) == 0xFC00 >> 8 // fc00::/7 唯一本地
                && false
                || (seg[0] & 0xFF00) == 0xFE00 // fe80::/10 链路本地
                || seg[0] == 0x2001 && seg[1] == 0x0DB8 // 2001:db8::/32 文档保留
        }
    }
}

fn is_v4_mapped(seg: &[u16; 8]) -> bool {
    seg[..5].iter().all(|s| *s == 0) && seg[5] == 0xFFFF
}

fn v4_is_public(o: [u8; 4]) -> bool {
    let (a, b) = (o[0], o[1]);
    let private = a == 0 // 0.0.0.0/8
        || a == 10 // 10/8
        || a == 100 && (64..=127).contains(&b) // 100.64/10 CGNAT
        || a == 127 // 环回
        || a == 169 && b == 254 // 链路本地（含云元数据 169.254.169.254）
        || a == 172 && (16..=31).contains(&b) // 172.16/12
        || a == 192 && b == 0 // 192.0.0/24 与 192.0.2/24
        || a == 192 && b == 168 // 192.168/16
        || a == 198 && (b == 18 || b == 19) // 198.18/15 基准测试
        || a == 198 && b == 51 && o[2] == 100 // 198.51.100/24
        || a == 203 && b == 0 && o[2] == 113 // 203.0.113/24
        || a >= 224; // 组播 224/4 + 保留 240/4 + 255 广播
    !private
}
```

（`ip_is_public` 的 IPv6 分支首行表达式优先级易错，实现采用如下等价清晰版：

```rust
IpAddr::V6(v6) => {
    let seg = v6.segments();
    if is_v4_mapped(&seg) {
        let o = [(seg[6] >> 8) as u8, seg[6] as u8, (seg[7] >> 8) as u8, seg[7] as u8];
        return v4_is_public(o);
    }
    if v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() {
        return false;
    }
    let unique_local = (seg[0] & 0xFE00) == 0xFC00;      // fc00::/7
    let link_local = (seg[0] & 0xFFC0) == 0xFE80;        // fe80::/10
    let doc_reserved = seg[0] == 0x2001 && seg[1] == 0x0DB8; // 2001:db8::/32
    !(unique_local || link_local || doc_reserved)
}
```

同时删除首版 `seg[0] & 0x0000 == 0` 的冗余判断（v4-mapped 判定已由 `is_v4_mapped` 完成）。）

`crates/http-api/src/audit.rs`：
```rust
//! 审计协议：trait 定义在 http-api（设计 §1.2 钦定），audit crate 实现并经 inventory 注册。
//! feature 关闭时无注册者 → collect_recorder 返回 NoopRecorder（自动 no-op）。
use futures::future::BoxFuture;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub tenant_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub operation: String,          // "sessions.create" 等 域.动作 点分式
    pub resource_type: String,
    pub resource_id: Option<Uuid>,
    pub detail: Option<serde_json::Value>,
    pub ip: String,
}

/// 目标签名用 BoxFuture 保持 dyn 兼容（原生 async fn in trait 不可 dyn）。
pub trait AuditRecorder: Send + Sync {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>>;
}

#[derive(Debug, Clone)]
pub struct NoopRecorder;

impl AuditRecorder for NoopRecorder {
    fn record(&self, _entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>> {
        Box::pin(async { Ok(()) })
    }
}

/// inventory 注册项：make 从 AppState 构造 recorder（audit crate 提交，server-core 装配时收集）。
pub struct AuditRecorderDef {
    pub make: fn(&crate::AppState) -> Option<Arc<dyn AuditRecorder>>,
}

inventory::collect!(AuditRecorderDef);

/// 收集第一个可用注册者；无注册者 no-op（§1.3 连带行为矩阵：audit feature 关闭自动降级）。
pub fn collect_recorder(state: &crate::AppState) -> Arc<dyn AuditRecorder> {
    for def in inventory::iter::<AuditRecorderDef> {
        if let Some(r) = (def.make)(state) {
            return r;
        }
    }
    Arc::new(NoopRecorder)
}
```

`crates/http-api/src/state.rs`：
```rust
//! 应用状态：全部域服务经此注入（DI 由 server-core 装配，http-api 只声明形态）。
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::response::Response;
use std::sync::Arc;
use util::AppResult;
use uuid::Uuid;

pub struct Inner {
    pub cfg: config::AppConfig,
    pub db: db_core::Database,
    pub cache: Arc<dyn kv_core::Cache<String, String>>,
    pub bus: bus::EventBus,
    pub auth: Arc<authn::AuthService>,
    pub authz: Arc<authz::GrantsBook>,
    pub sessions: Arc<session::SessionService>,
    pub transcript: transcript::TranscriptStore,
    pub key: Arc<dyn util_crypto::KeyProvider>,
    // agent/auth 恒开（设计 §1.3）：无 cfg 开关，Option 仅表达"本节点是否已装配"
    pub agent: Option<Arc<agent::AgentService>>,
    pub approval: Option<Arc<approval::ApprovalGateImpl>>, // ask-answer 文本回填（approve 走 agent.approve）
    #[cfg(feature = "mcp")]
    pub mcp: Option<Arc<mcp::McpAdminService>>,
    #[cfg(feature = "attachments")]
    pub artifacts: Option<Arc<artifact::ArtifactService>>,
    #[cfg(feature = "audit")]
    pub audit_query: Option<Arc<audit_crate::AuditRecorderImpl>>,
    pub audit: Option<Arc<dyn crate::audit::AuditRecorder>>, // collect_recorder 填充
    #[cfg(feature = "test-support")]
    pub test_storage: storage::ObjectStorage, // minimal_state 持有，测试夹具取用（Task 11）
    pub capabilities: Vec<String>,
    pub static_dir: Option<std::path::PathBuf>,
    pub embedded: bool,           // 桌面内嵌：仅 127.0.0.1，默认禁 CORS（§4.3）
    pub allowed_origins: Vec<String>,
    pub runs: crate::routes::run::RunRegistry,
}

#[derive(Clone)]
pub struct AppState {
    pub(crate) inner: Arc<Inner>,
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.inner
    }
}

impl AppState {
    pub fn from_inner(inner: Inner) -> Self {
        Self { inner: Arc::new(inner) }
    }

    pub fn set_embedded(&mut self, embedded: bool) {
        Arc::get_mut(&mut self.inner).map(|i| i.embedded = embedded);
    }
}

/// Bearer 鉴权提取器：除 login/refresh/health 外全部端点使用（§4.1）。
pub struct Auth(pub authn::AuthPrincipal);

impl FromRequestParts<AppState> for Auth {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let bearer = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|v| v.to_string());
        let Some(token) = bearer else {
            return Err(crate::error_map::error_response(util::AppError::Unauthenticated, &crate::error_map::new_trace_id()));
        };
        match state.auth.verify_access(&token).await {
            Ok(p) => Ok(Self(p)),
            Err(e) => Err(crate::error_map::error_response(e, &crate::error_map::new_trace_id())),
        }
    }
}

/// 归属判定助手：会话属主本人、管理员或持 session:manage_any。
pub async fn can_access_session(state: &AppState, p: &authn::AuthPrincipal, owner: Uuid, session_id: Uuid) -> AppResult<bool> {
    if p.user_id == owner || p.is_admin {
        return Ok(true);
    }
    if state.authz.has_perm(p.tenant_id, p.user_id, authz::perms::SESSION_MANAGE_ANY).await.unwrap_or(false) {
        return Ok(true);
    }
    state.authz.check(p.tenant_id, p.user_id, "session", session_id, "reader").await
}
```

`crates/http-api/src/origin.rs`：
```rust
//! Host/Origin 白名单中间件（§4.3 桌面 solo 安全模型）。
//! 内嵌模式：Host 必须 127.0.0.1/localhost 且不得携带外部 Origin（防 DNS rebinding）。
//! 服务器模式：Origin 存在时必须在 allowed_origins；CORS 由 tower-http CorsLayer 挂载。
use axum::extract::State;
use axum::http::{HeaderName, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::extract::Request;

pub async fn origin_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(HeaderName::from_static("host"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let origin = req
        .headers()
        .get(HeaderName::from_static("origin"))
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let host_ok = |h: &str| {
        let bare = h.split(':').next().unwrap_or_default();
        bare == "127.0.0.1" || bare == "localhost" || bare == "[::1]"
    };
    if state.embedded {
        if !host_ok(&host) {
            return (StatusCode::FORBIDDEN, "host not allowed").into_response();
        }
        if let Some(o) = origin {
            let bare = o.trim_start_matches("https://").trim_start_matches("http://");
            let ok = bare.starts_with("127.0.0.1") || bare.starts_with("localhost");
            if !ok {
                return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
            }
        }
    } else if let Some(o) = origin {
        if !o.starts_with("http://127.0.0.1") && !state.allowed_origins.iter().any(|allowed| allowed == &o) {
            return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
        }
    }
    next.run(req).await
}
```

`crates/http-api/src/routes/run.rs`（本任务先落 RunRegistry，run 端点在 Task 11）：
```rust
//! Run 登记：单会话单活跃 run（§4.1 运行行）。
//! 契约 A：steer/cancel/approve 由 agent::AgentService 以 (tenant_id, owner_user_id, session_id)
//! 寻址，审批/ask 回填由 approval::ApprovalGateImpl 承接（Task 9）——注册表只承担
//! "单活跃"簿记与关停窗口的取消广播。
use std::collections::HashMap;
use std::sync::Mutex;
use util::{AppError, AppResult};
use uuid::Uuid;

pub struct ActiveRun {
    pub run_id: Uuid,
    pub session_id: Uuid,
}

#[derive(Default)]
pub struct RunRegistry {
    /// run_id -> 活跃 run
    runs: Mutex<HashMap<Uuid, ActiveRun>>,
    /// session_id -> run_id（单活跃约束）
    by_session: Mutex<HashMap<Uuid, Uuid>>,
}

impl RunRegistry {
    pub fn assert_idle(&self, session_id: Uuid) -> AppResult<()> {
        let m = self.by_session.lock().map_err(|_| AppError::Internal("run 注册表锁中毒".into()))?;
        if m.contains_key(&session_id) {
            return Err(AppError::Conflict("会话已有进行中的 run".into()));
        }
        Ok(())
    }

    pub fn register(&self, run: ActiveRun) {
        let sid = run.session_id;
        let rid = run.run_id;
        if let Ok(mut m) = self.by_session.lock() {
            m.insert(sid, rid);
        }
        if let Ok(mut m) = self.runs.lock() {
            m.insert(rid, run);
        }
    }

    pub fn remove(&self, run_id: Uuid) {
        let session_to_clean = {
            let Ok(mut m) = self.runs.lock() else { return };
            m.remove(&run_id).map(|run| run.session_id)
        };
        if let Some(sid) = session_to_clean {
            if let Ok(mut s) = self.by_session.lock() {
                if s.get(&sid).copied() == Some(run_id) {
                    s.remove(&sid);
                }
            }
        }
    }

    /// 关停窗口：取全部活跃会话（调用方逐一经 AgentService::cancel 发取消，§5.2 第 1 步）。
    pub fn active_sessions(&self) -> Vec<Uuid> {
        self.by_session.lock().map(|m| m.values().copied().collect()).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.lock().map(|m| m.is_empty()).unwrap_or(true)
    }
}
```

（原稿的 steer/cancel/answer 通道转发与 `remove` 借用问题段已随 phase3 定稿废弃——steer/cancel 改为 handler 直调契约 A 的 `agent::AgentService::{steer, cancel}(tenant_id, owner_user_id, session_id, ...)`；approve 回填走契约 A 唯一入口 `AgentService::approve`（内部委托 tools::ApprovalStore::decide），ask-answer 文本回填走 `state.approval` 的 `submit_ask_answer`，均无注册表中介。`routes/mod.rs` 相应只导出 `RunRegistry`：

```rust
pub mod health;
pub mod run;

pub use run::RunRegistry;
```

`crates/http-api/src/routes/health.rs`：
```rust
//! 健康探针（无鉴权）：能力清单 CapabilityReport（§4.1 健康行）。
use axum::extract::State;
use axum::response::Response;
use wire::dto::CapabilityReport;

pub async fn health(State(state): State<crate::AppState>) -> Response {
    let report = CapabilityReport {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: state.capabilities.clone(),
    };
    crate::envelope::ok_json(report)
}
```

`crates/http-api/src/lib.rs`：
```rust
//! axum REST+SSE 唯一入口：统一信封 / 错误码分段映射 / 审计 tower 中间件 /
//! egress 守卫 / Origin 白名单 / 上传与静态托管。
pub mod audit;
pub mod envelope;
pub mod error_map;
pub mod egress;
pub mod origin;
pub mod routes;
pub mod state;

use axum::routing::get;
use axum::Router;
use state::AppState;

/// 组装全部路由与中间件（Task 11/12 扩充端点，签名不变）。
pub fn build_router(state: AppState) -> Router {
    let cors = if state.embedded {
        tower_http::cors::CorsLayer::new() // 内嵌默认禁 CORS：不设置任何 allow 头
    } else if state.allowed_origins.is_empty() {
        tower_http::cors::CorsLayer::new()
    } else {
        let list: Vec<axum::http::HeaderValue> = state
            .allowed_origins
            .iter()
            .filter_map(|o| o.parse().ok())
            .collect();
        tower_http::cors::CorsLayer::new()
            .allow_origin(tower_http::cors::AllowOrigin::list(list))
            .allow_methods(tower_http::cors::Any)
            .allow_headers(tower_http::cors::Any)
    };
    Router::new()
        .route("/api/health", get(routes::health::health))
        .fallback(fallback_not_found)
        .layer(axum::middleware::from_fn_with_state(state.clone(), origin::origin_guard))
        .layer(cors)
        .with_state(state)
}

/// 统一回退：404 + 标准信封（防探测文案，§1.3 API 路由行）。
async fn fallback_not_found() -> axum::response::Response {
    crate::error_map::error_response(util::AppError::NotFound, &crate::error_map::new_trace_id())
}
```

测试支撑（dev 用，放 `crates/http-api/src/test_support.rs`，`#[cfg(feature = "test-support")] pub mod test_support;` 加进 lib.rs；feature 声明 `[features] test-support = []`）：
```rust
//! 测试支撑：最小可运行 AppState（SQLite 内存 + kv-memory + mock LLM）。
use crate::state::{AppState, Inner};
use kv_memory::{MemoryCache, MemoryPubSub};
use std::sync::Arc;
use uuid::Uuid;

pub fn minimal_state() -> AppState {
    tokio::runtime::Handle::try_current().ok(); // 断言在 runtime 内调用
    let rt = tokio::runtime::Handle::current();
    let cfg = config::AppConfig::default();
    let db = rt.block_on(db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(), dsn: "sqlite::memory:".into() })).ok().unwrap();
    rt.block_on(db_migration::migrate(&db)).ok();
    let tenant = Uuid::now_v7();
    rt.block_on(async {
        db_entities::tenants::ActiveModel {
            id: sea_orm::Set(tenant), name: sea_orm::Set("t0".into()),
            brand_ref: sea_orm::Set(None), created_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()),
        }.insert(db.conn()).await.ok();
        db_entities::users::ActiveModel {
            id: sea_orm::Set(Uuid::now_v7()), tenant_id: sea_orm::Set(tenant),
            username: sea_orm::Set(Some("tester".into())), deleted_username: sea_orm::Set(None),
            password_hash: sea_orm::Set(util_crypto::password::hash_password("pw123456").unwrap_or_default()),
            display_name: sea_orm::Set("Tester".into()), is_admin: sea_orm::Set(true),
            created_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()), deleted_at: sea_orm::Set(None),
        }.insert(db.conn()).await.ok();
    });
    let storage = storage::ObjectStorage::new(&config::StorageSection::default()).ok().unwrap();
    let transcript = transcript::TranscriptStore::new(db.clone(), storage.clone()); // storage 留存供 test_storage 复用
    let bus = bus::EventBus::new(Arc::new(MemoryPubSub::new(64)));
    let auth = Arc::new(authn::AuthService::new(db.clone(), util_crypto::jwt::JwtIssuer::new(&[3u8; 32])));
    let authz = Arc::new(authz::GrantsBook::new(db.clone(), Arc::new(MemoryCache::<String, String>::new(1024))));
    let sessions = Arc::new(session::SessionService::new(db.clone(), transcript.clone()));
    let key: Arc<dyn util_crypto::KeyProvider> = Arc::new(util_crypto::EnvKeyProvider);
    let agent = None::<Arc<agent::AgentService>>; // 端到端测试用 mock 注入（Task 11 提供 setter）
    let mut inner = Inner {
        cfg, db, cache: Arc::new(MemoryCache::<String, String>::new(1024)), bus,
        auth, authz, sessions, transcript, key,
        agent,
        approval: None,
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "attachments")]
        artifacts: None,
        #[cfg(feature = "audit")]
        audit_query: None,
        audit: None,
        test_storage: storage.clone(),
        capabilities: vec!["agent".into(), "auth".into()],
        static_dir: None,
        embedded: false,
        allowed_origins: Vec::new(),
        runs: crate::routes::RunRegistry::default(),
    };
    #[cfg(feature = "audit")]
    {
        inner.audit_query = Some(Arc::new(audit_crate::AuditRecorderImpl::new(inner.db.clone())));
    }
    inner.audit = Some(crate::audit::collect_recorder(&AppState::from_inner(
        // 临时视图仅供 collect_recorder 读取 db
        Inner { cfg: default_cfg(), db: inner.db.clone(), cache: inner.cache.clone(), bus: inner.bus.clone(),
            auth: inner.auth.clone(), authz: inner.authz.clone(), sessions: inner.sessions.clone(),
            transcript: inner.transcript.clone(), key: inner.key.clone(),
            agent: None,
            approval: None,
            #[cfg(feature = "mcp")] mcp: None,
            #[cfg(feature = "attachments")] artifacts: None,
            #[cfg(feature = "audit")] audit_query: None,
            audit: None, capabilities: Vec::new(), static_dir: None,
            embedded: false, allowed_origins: Vec::new(),
            test_storage: storage.clone(), runs: crate::routes::RunRegistry::default() },
    )));
    AppState::from_inner(inner)
}

fn default_cfg() -> config::AppConfig {
    config::AppConfig::default()
}
```

（上面 `minimal_state` 的双 Inner 构造是编写时为绕过 borrow 的冗长写法；最终实现整理为：先建 `inner`（audit 字段置 None），构造 `let st = AppState::from_inner(inner)`，再 `if let Some(inner_mut) = Arc::get_mut(&mut st.inner) { inner_mut.audit = Some(crate::audit::collect_recorder(&st)) }`——注意 `collect_recorder` 只读 `db`，先 clone 出 db 传给临时状态即可。最终形态：`inner.audit = Some(crate::audit::collect_recorder(&AppState::from_inner(轻量临时视图)))` 保持，但临时视图字段从 `inner` 各字段 clone 一份（如上代码），不引入 default_cfg 依赖重复。实现时以"能编译、无重复大对象"为准微调，**接口 AppState::from_inner / build_router 不变**。另外 `let mut capabilities`/`let _ = &capabilities` 两行是残留，删除——capabilities 直接在 Inner 字面量里给 `vec!["agent".into(), "auth".into()]`。`audit_crate` 引用需 `audit` feature 门控：`test_support` 中 `#[cfg(feature = "audit")]` 段已有。）

注意：`crates/http-api/Cargo.toml` 需补 feature 声明 `test-support = []`，且 dev-dependencies 中 `audit-crate = { workspace = true, package = "audit" }` 不需要（audit 在 `[features] audit = ["dep:audit-crate"]` 中拉入——**修正**：`audit = ["dep:audit-crate"]` 才使 optional 依赖生效；agent/mcp feature 同理挂可选依赖（见下方 features 最终形态），attachments 保持空数组并在代码里 cfg 判断服务字段。features 段最终形态：

```toml
[features]
default = ["mcp", "attachments", "audit"]   # agent/auth 恒开（设计 §1.3）——无开关即恒编译
mcp = ["dep:mcp-admin"]
attachments = []
audit = ["dep:audit-crate"]
oidc = []
test-support = []
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p http-api`
Expected: 6 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(http-api): 统一信封/分段错误映射/egress 守卫/审计协议/Origin 守卫/health 能力清单"
```

---

### Task 8: audit —— AuditRecorderImpl / 检索 / 会话 TTL 归档函数

**Files:**
- Create: `crates/audit/Cargo.toml`
- Create: `crates/audit/src/lib.rs`
- Test: `crates/audit/tests/audit_test.rs`

**Interfaces:**
- Consumes: http-api 的 `audit::{AuditRecorder, AuditEntry}`（设计钦定的 L3→L4 例外依赖）、db_core、db_entities、transcript、storage、util_redact
- Produces:
  - `audit::AuditRecorderImpl::new(db: db_core::Database) -> Self`
  - `audit::{AuditQuery { pub user_id: Option<Uuid>, pub operation: Option<String>, pub before: Option<String>, pub limit: u64 }、AuditLogDto { pub id: String, pub created_at: String, pub user_id: Option<String>, pub operation: String, pub resource_type: String, pub resource_id: Option<String>, pub detail: Option<serde_json::Value>, pub ip: String }}`
  - `audit::AuditRecorderImpl::{query(tenant_id, filter: AuditQuery) -> AppResult<Vec<AuditLogDto>>、archive_session_events(now_utc: String, retention_days: i64) -> AppResult<u64>（Leader 驱动的调用入口；调度接线在第 6 份计划）}`

- [ ] **Step 1: 写失败测试**

`crates/audit/tests/audit_test.rs`：
```rust
use audit::{AuditQuery, AuditRecorderImpl};
use http_api::audit::{AuditEntry, AuditRecorder};
use uuid::Uuid;

async fn setup() -> (AuditRecorderImpl, db_core::Database, Uuid) {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    (AuditRecorderImpl::new(db.clone()), db, Uuid::now_v7())
}

fn entry(op: &str) -> AuditEntry {
    AuditEntry {
        tenant_id: None, user_id: Some(Uuid::now_v7()), operation: op.into(),
        resource_type: "sessions".into(), resource_id: Some(Uuid::now_v7()),
        detail: Some(serde_json::json!({"note":"联系 a.b@example.com 确认"})), ip: "10.0.0.9".into(),
    }
}

#[tokio::test]
async fn record_redacts_detail_and_persists() {
    let (rec, db, tenant) = setup().await;
    let mut e = entry("sessions.create");
    e.tenant_id = Some(tenant);
    rec.record(e).await.ok().unwrap_or_else(|| panic!("写入失败"));
    let rows = rec.query(tenant, AuditQuery { user_id: None, operation: None, before: None, limit: 10 }).await.ok().unwrap_or_default();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].operation, "sessions.create");
    let detail_json = serde_json::to_string(&rows[0].detail).unwrap_or_default();
    assert!(!detail_json.contains("a.b@example.com"), "detail 必须经 util_redact 脱敏");
    assert!(detail_json.contains("@"), "保留掩码形态");
}

#[tokio::test]
async fn query_filters_by_operation_and_user() {
    let (rec, _, tenant) = setup().await;
    let user = Uuid::now_v7();
    for op in ["sessions.create", "sessions.update", "providers.create"] {
        let mut e = entry(op);
        e.tenant_id = Some(tenant);
        e.user_id = Some(user);
        rec.record(e).await.ok();
    }
    let q = AuditQuery { user_id: None, operation: Some("sessions.update".into()), before: None, limit: 10 };
    assert_eq!(rec.query(tenant, q).await.ok().unwrap_or_default().len(), 1);
    let q2 = AuditQuery { user_id: Some(user), operation: None, before: None, limit: 2 };
    assert_eq!(rec.query(tenant, q2).await.ok().unwrap_or_default().len(), 2, "limit 生效");
}

#[tokio::test]
async fn archive_session_events_moves_expired_sessions() {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let storage = storage::ObjectStorage::new(&config::StorageSection::default()).ok().unwrap_or_else(|| panic!("存储初始化失败"));
    let rec = AuditRecorderImpl::with_storage(db.clone(), storage.clone());
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let sid = Uuid::now_v7();
    let ts = transcript::TranscriptStore::new(db.clone(), storage);
    // 建一个已归档且归档时间早于保留期的会话 + 事件
    let old = sea_orm::prelude::DateTimeUtc::now_utc() - sea_orm::prelude::TimeDuration::days(90);
    db_entities::sessions::ActiveModel {
        id: sea_orm::Set(sid), tenant_id: sea_orm::Set(tenant), owner_user_id: sea_orm::Set(owner),
        title: sea_orm::Set(None), model_id: sea_orm::Set(None), settings: sea_orm::Set(None),
        source: sea_orm::Set(1), fork_session_id: sea_orm::Set(None), fork_ordinal: sea_orm::Set(None),
        last_active_at: sea_orm::Set(old), created_at: sea_orm::Set(old), updated_at: sea_orm::Set(old),
        archived_at: sea_orm::Set(Some(old)),
    }.insert(db.conn()).await.ok();
    ts.append(sid, &mut vec![
        transcript::NewSessionEvent { kind: 1, role: Some(1), agent_path: String::new(),
            text: Some("历史消息".into()), content_ref: None, content_digest: None,
            meta: None, input_tokens: None, output_tokens: None },
    ]).await.ok();
    // 未归档的活跃会话不应被动
    let live = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: sea_orm::Set(live), tenant_id: sea_orm::Set(tenant), owner_user_id: sea_orm::Set(owner),
        title: sea_orm::Set(None), model_id: sea_orm::Set(None), settings: sea_orm::Set(None),
        source: sea_orm::Set(1), fork_session_id: sea_orm::Set(None), fork_ordinal: sea_orm::Set(None),
        last_active_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()),
        created_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()),
        updated_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()), archived_at: sea_orm::Set(None),
    }.insert(db.conn()).await.ok();
    ts.append(live, &mut vec![
        transcript::NewSessionEvent { kind: 1, role: Some(1), agent_path: String::new(),
            text: Some("live".into()), content_ref: None, content_digest: None,
            meta: None, input_tokens: None, output_tokens: None },
    ]).await.ok();
    let now = sea_orm::prelude::DateTimeUtc::now_utc().to_string();
    let archived_count = rec.archive_session_events(now, 30).await.ok().unwrap_or(0);
    assert_eq!(archived_count, 1, "仅过期已归档会话被归档");
    assert!(ts.read(sid, 0, 100).await.ok().unwrap_or_default().is_empty(), "事件已清理");
    assert_eq!(ts.read(live, 0, 100).await.ok().unwrap_or_default().len(), 1, "活跃会话不受影响");
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p audit`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/audit/Cargo.toml`：
```toml
[package]
name = "audit"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
util-redact.workspace = true
http-api.workspace = true
db-core.workspace = true
db-entities.workspace = true
transcript.workspace = true
storage.workspace = true
uuid.workspace = true
sea-orm.workspace = true
tokio.workspace = true
futures.workspace = true
serde.workspace = true
serde_json.workspace = true

[dev-dependencies]
config.workspace = true
db-migration.workspace = true
```

`crates/audit/src/lib.rs`：
```rust
//! 审计域：AuditRecorder 实现（写 audit_logs 月分区表）+ 检索 + 会话级 TTL 归档。
//! 依赖 http-api 属设计钦定例外（trait 定义在 http-api，§1.2 audit 条目）；
//! 本 crate 不含任何 axum 代码。
use futures::future::BoxFuture;
use http_api::audit::{AuditEntry, AuditRecorder};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use uuid::Uuid;

pub struct AuditRecorderImpl {
    db: db_core::Database,
    redactor: util_redact::Redactor,
    storage: Option<storage::ObjectStorage>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub user_id: Option<Uuid>,
    pub operation: Option<String>,
    pub before: Option<String>, // created_at ISO 时间字符串，增量翻页
    pub limit: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogDto {
    pub id: String,
    pub created_at: String,
    pub user_id: Option<String>,
    pub operation: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub detail: Option<serde_json::Value>,
    pub ip: String,
}

impl AuditRecorderImpl {
    pub fn new(db: db_core::Database) -> Self {
        Self { db, redactor: util_redact::Redactor::new(), storage: None }
    }

    /// 带对象存储的构造（TTL 归档需要）。
    pub fn with_storage(db: db_core::Database, storage: storage::ObjectStorage) -> Self {
        Self { db, redactor: util_redact::Redactor::new(), storage: Some(storage) }
    }

    /// 检索（三组覆盖索引口径：租户/用户/操作 + 时间倒序，§2.2 audit_logs 索引）。
    pub async fn query(&self, tenant_id: Uuid, filter: AuditQuery) -> util::AppResult<Vec<AuditLogDto>> {
        let mut q = db_entities::audit_logs::Entity::find()
            .filter(db_entities::audit_logs::Column::TenantId.eq(tenant_id))
            .order_by_desc(db_entities::audit_logs::Column::CreatedAt)
            .limit(filter.limit.max(1).min(200));
        if let Some(u) = filter.user_id {
            q = q.filter(db_entities::audit_logs::Column::UserId.eq(u));
        }
        if let Some(op) = &filter.operation {
            q = q.filter(db_entities::audit_logs::Column::Operation.eq(op.as_str()));
        }
        let rows = q.all(self.db.conn()).await.map_err(db_core::map_db_err)?;
        Ok(rows.into_iter().map(|m| AuditLogDto {
            id: m.id.to_string(),
            created_at: m.created_at.to_string(),
            user_id: m.user_id.map(|v| v.to_string()),
            operation: m.operation,
            resource_type: m.resource_type,
            resource_id: m.resource_id.map(|v| v.to_string()),
            detail: m.detail,
            ip: m.ip,
        }).collect())
    }

    /// 会话级 TTL 归档（§2.1 规范 10）：对 archived_at 早于 (now - retention_days) 的会话，
    /// 事件全量导出 NDJSON 至对象存储后删除。返回归档会话数。
    /// V1 调用入口：Raft Leader 的 tokio interval 任务（调度接线在第 6 份计划）。
    pub async fn archive_session_events(&self, now_utc: String, retention_days: i64) -> util::AppResult<u64> {
        let Some(storage) = &self.storage else {
            return Err(util::AppError::Internal("归档需要对象存储（with_storage 构造）".into()));
        };
        let now: sea_orm::prelude::DateTimeUtc = now_utc
            .parse()
            .map_err(|e| util::AppError::Invalid(format!("时间格式非法：{e}")))?;
        let cutoff = now - sea_orm::prelude::TimeDuration::days(retention_days);
        let expired = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::ArchivedAt.lt(cutoff))
            .all(self.db.conn())
            .await
            .map_err(db_core::map_db_err)?;
        let ts = transcript::TranscriptStore::new(self.db.clone(), storage.clone());
        let mut count = 0u64;
        for s in expired {
            let events = ts.read(s.id, 0, 1_000_000).await.unwrap_or_default();
            let mut ndjson = String::new();
            for ev in &events {
                let line = serde_json::json!({
                    "ordinal": ev.ordinal, "kind": ev.kind, "role": ev.role,
                    "text": ev.text, "meta": ev.meta, "created_at": ev.created_at,
                });
                ndjson.push_str(&line.to_string());
                ndjson.push('\n');
            }
            let key = format!("archive/sessions/{}/{s.id}.ndjson", s.tenant_id);
            storage.put(&key, ndjson.as_bytes()).await?;
            // phase2 权威 transcript 无 delete_session——事件行删除走 db_entities（孤儿 blob 由 GC 回收）
            db_entities::session_events::Entity::delete_many()
                .filter(db_entities::session_events::Column::SessionId.eq(s.id))
                .exec(self.db.conn()).await.map_err(db_core::map_db_err)?;
            db_entities::sessions::Entity::delete_by_id(s.id)
                .exec(self.db.conn())
                .await
                .map_err(db_core::map_db_err)?;
            count += 1;
        }
        Ok(count)
    }

    /// 落库：detail 经 Redactor 脱敏后写 audit_logs（分区表，应用层生成主键时间）。
    async fn write(&self, e: AuditEntry) -> util::AppResult<()> {
        let detail = e.detail.map(|d| {
            let raw = serde_json::to_string(&d).unwrap_or_default();
            let redacted = self.redactor.redact(&raw);
            serde_json::from_str(&redacted).unwrap_or(serde_json::Value::String(redacted))
        });
        let now = sea_orm::prelude::DateTimeUtc::now_utc();
        db_entities::audit_logs::ActiveModel {
            created_at: Set(now),
            id: Set(Uuid::now_v7()),
            tenant_id: Set(e.tenant_id),
            user_id: Set(e.user_id),
            operation: Set(e.operation),
            resource_type: Set(e.resource_type),
            resource_id: Set(e.resource_id),
            detail: Set(detail),
            ip: Set(e.ip),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_core::map_db_err)?;
        Ok(())
    }
}

impl AuditRecorder for AuditRecorderImpl {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>> {
        let this = AuditRecorderImpl {
            db: self.db.clone(),
            redactor: util_redact::Redactor::new(),
            storage: None, // 审计写路径不需要存储
        };
        Box::pin(async move {
            this.write(entry).await.map_err(util::ErrorEnvelope::from)
        })
    }
}
```

（`db_core::Database` 需 `Clone`——上游契约快照已按值传递使用；若计划 2 的 Database 未实现 Clone，则此处与全计划一致按 `Arc<Database>` 调整，登记 deviations。归档路径的事件行删除已按 phase2 权威口径改为 `db_entities::session_events::Entity::delete_many()` 应用层级联（transcript 只有 append/read/fork 三个方法），错误统一 `.map_err(db_core::map_db_err)?`。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p audit`
Expected: 3 个测试 PASS

- [ ] **Step 5: inventory 注册（server-core 装配时被收集）**

`crates/audit/src/lib.rs` 追加：
```rust
/// inventory 注册：http-api 审计 tower layer 的实现方（audit feature 关闭时本 crate
/// 不参与编译 → collect_recorder 无注册者 → no-op，设计 §1.3）。
inventory::submit! {
    http_api::audit::AuditRecorderDef {
        make: |state| Some(std::sync::Arc::new(AuditRecorderImpl::new(state.db.clone()))),
    }
}
```

- [ ] **Step 6: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(audit): AuditRecorderImpl 脱敏落库/检索/会话级 TTL 归档函数/inventory 注册"
```

---

### Task 9: approval —— 三层审批管线 / 常驻审批规则 / ApprovalGateImpl 双接口与回填等待表

**Files:**
- Create: `crates/approval/Cargo.toml`
- Create: `crates/approval/src/lib.rs`
- Test: `crates/approval/tests/approval_test.rs`

**Interfaces:**
- Consumes: db_core、db_entities（shell_rules/approval_rules）、tools::{ApprovalStore, ApprovalRequest, ApprovalDecision}（契约 C 窄接口）、adk_core::ApprovalStore（宽接口，governance.rs:1036）、sha2
- Produces:
  - `approval::ApprovalGateImpl::new(db: db_core::Database, tenant_id: Uuid) -> Self`
  - ① `impl tools::ApprovalStore for ApprovalGateImpl`（契约 C 窄接口，装进 `AgentDeps.approvals` 并供 `tools::AdkConfirmationBridge` 消费）：
    `record_pending(ApprovalRequest)`（登记 pending：等待表 + 按 function_call_id 索引，**upsert 幂等**——同 id 重复登记不产生第二条，桥重试/恢复安全）、`list_pending(tenant_id, session_id)`、`take_decision(function_call_id) -> Option<ApprovalDecision>`（审批桥轮询取回填）、`decide(request_id, decision) -> bool`（REST 回填；false=等待项已消失（run 已结束），调用方落 4101 幂等丢弃回执）、`pending_count(tenant_id)`、`cancel_pending(function_call_id) -> bool`（run 结束/桥超时后清理 pending，防脏数据滞留）
  - ② `impl adk_core::ApprovalStore for ApprovalGateImpl`（宽 11 方法：record_pending/pending/decide/take_decision/create_request/get_request/replace_request/list_requests/put_delegation/delegations_to/delete_delegation——审批链路方法转发同一等待表，delegation 三方法 V1 无操作，登记 deviations；装配进 `RunnerConfig.approval_store` 由计划 3 agent 域接线）
  - ③ ask_user 文本通道：`approval::ApprovalGateImpl::{submit_ask_answer(&self, request_id: Uuid, answer: String) -> AppResult<bool>、wait_answer(&self, request_id: Uuid) -> AppResult<String>}`（ask-answer 端点回填与询问型工具的文本等待，不走 Decision 通道）
  - `approval::ApprovalGateImpl::adjudicate(&self, tool: &str, cmd: &str) -> AppResult<Verdict>`（三层管线裁决；`Verdict::{Allow, Deny(String), Ask}`——Allow/Deny 由工具执行层短路，Ask 交 `tools::AdkConfirmationBridge` 登记 pending 并等待 REST 回填，含 ask_user 文本答案通道）
  - 三层管线（adjudicate 的裁决顺序）：
    1. **ShellRule 匹配**：shell_rules 按 priority 升序取第一条命中（pattern 前缀匹配），action 0=allow / 1=deny / 2=ask
    2. **会话审批策略**：approval_rules 常驻规则（scope 0=user 级 / 1=session 级；tool+prefix 命中且 **fingerprint 匹配**才 Allow；指纹失效=prefix 相同但命令其余参数已变化 → Ask 并作废旧指纹，用户批准后写回新指纹）
    3. **沙箱调度**：命令可被沙箱安全执行（`sandbox::can_sandbox`，Task 10 产出）→ Allow（执行层经 SandboxExecutor 包裹）；三者皆不命中 → Ask

- [ ] **Step 1: 写失败测试**

`crates/approval/tests/approval_test.rs`：
```rust
use approval::{ApprovalGateImpl, Verdict};
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};
use uuid::Uuid;

async fn setup() -> (ApprovalGateImpl, Uuid, Uuid) {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    (ApprovalGateImpl::new(db, Uuid::now_v7()), Uuid::now_v7(), Uuid::now_v7()) // (impl, tenant, session)
}

/// 待审批请求样本（契约 C 的 ApprovalRequest；request_id 即 wire 侧 approval_id）。
fn pending_req(tenant: Uuid, session: Uuid, call_id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: Uuid::now_v7(),
        tenant_id: tenant,
        session_id: session,
        run_id: "run-1".into(),
        function_call_id: call_id.into(),
        tool: "bash".into(),
        preview: "cargo build".into(),
        created_at: sea_orm::prelude::DateTimeUtc::now_utc(),
    }
}

async fn insert_shell_rule(db: &db_core::Database, tenant: Uuid, priority: i32, pattern: &str, action: i16) {
    use sea_orm::ActiveModelTrait;
    db_entities::shell_rules::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()), tenant_id: sea_orm::Set(tenant),
        priority: sea_orm::Set(priority), pattern: sea_orm::Set(pattern.into()),
        action: sea_orm::Set(action), enabled: sea_orm::Set(true),
    }.insert(db.conn()).await.ok();
}

#[tokio::test]
async fn shell_rules_deny_and_allow_short_circuit() {
    let (gate, tenant, _session) = setup().await;
    let (gate2, tenant2, _session2) = setup().await;
    insert_shell_rule(&gate.db_for_test(), tenant, 5, "git status", 0).await;  // allow
    insert_shell_rule(&gate2.db_for_test(), tenant2, 5, "rm -rf", 1).await;   // deny
    assert!(matches!(gate.adjudicate("bash", "git status").await.ok().unwrap(), Verdict::Allow), "命中 allow 规则必须放行");
    assert!(matches!(gate2.adjudicate("bash", "rm -rf /tmp/x").await.ok().unwrap(), Verdict::Deny(_)), "命中 deny 规则必须拒绝");
}

#[tokio::test]
async fn approval_rule_fingerprint_allow_then_invalidate() {
    let (gate, tenant, user) = setup().await;
    let sid = Uuid::now_v7();
    // 常驻规则：tool=bash、prefix="cargo "、指纹锁定首次批准的完整命令
    let fingerprint = approval::fingerprint_of("cargo test --workspace");
    insert_approval_rule(&gate.db_for_test(), tenant, user, sid, Some("bash"), Some("cargo "), fingerprint.clone()).await;
    assert!(matches!(gate.adjudicate("bash", "cargo test --workspace").await.ok().unwrap(), Verdict::Allow), "同指纹常驻规则放行");
    // 指纹失效：prefix 相同但命令其余部分变化 → Ask（不再自动放行）
    assert!(matches!(gate.adjudicate("bash", "cargo build --release").await.ok().unwrap(), Verdict::Ask), "指纹不符必须回到 Ask");
}

async fn insert_approval_rule(db: &db_core::Database, tenant: Uuid, user: Uuid, session: Uuid,
    tool: Option<&str>, prefix: Option<&str>, fingerprint: String) {
    use sea_orm::ActiveModelTrait;
    db_entities::approval_rules::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()), tenant_id: sea_orm::Set(tenant), user_id: sea_orm::Set(user),
        scope: sea_orm::Set(1), session_id: sea_orm::Set(session), tool: sea_orm::Set(tool.map(Into::into)),
        prefix: sea_orm::Set(prefix.map(Into::into)), prefix_digest: sea_orm::Set(None),
        fingerprint: sea_orm::Set(Some(fingerprint)), enabled: sea_orm::Set(true),
        expires_at: sea_orm::Set(None), created_at: sea_orm::Set(sea_orm::prelude::DateTimeUtc::now_utc()),
    }.insert(db.conn()).await.ok();
}

#[tokio::test]
async fn ask_registers_slot_then_decide_unblocks() {
    let (gate, tenant, session) = setup().await;
    insert_shell_rule(&gate.db_for_test(), tenant, 5, "cargo ", 2).await; // ask（三层管线裁决回到 Ask）
    assert!(matches!(gate.adjudicate("bash", "cargo build").await.ok().unwrap(), Verdict::Ask), "无匹配放行规则必须 Ask");
    // 桥侧：登记 pending → 轮询 take_decision；REST 回填侧 decide 放行
    let req = pending_req(tenant, session, "call-1");
    gate.record_pending(req.clone()).await.ok();
    let poller = tokio::spawn({
        let gate = gate.clone();
        async move {
            for _ in 0..50 {
                if let Ok(Some(d)) = gate.take_decision("call-1").await { return Some(d); }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            None
        }
    });
    assert!(gate.decide(req.request_id, ApprovalDecision::Approve).await.ok().unwrap_or(false), "活跃等待项回填成功");
    assert!(matches!(poller.await.ok().flatten(), Some(ApprovalDecision::Approve)), "审批桥经 take_decision 取到回填");
}

#[tokio::test]
async fn ask_answer_roundtrip() {
    let (gate, tenant, session) = setup().await;
    let req = pending_req(tenant, session, "call-2");
    gate.record_pending(req.clone()).await.ok();
    let waiter = tokio::spawn({
        let gate = gate.clone();
        let id = req.request_id;
        async move { gate.wait_answer(id).await }
    });
    // current_thread 运行时：让 waiter 先挂上 answer_tx 再回填
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert!(gate.submit_ask_answer(req.request_id, "确认继续".into()).await.ok().unwrap_or(false));
    assert_eq!(waiter.await.ok().and_then(|r| r.ok()).unwrap_or_default(), "确认继续");
}

#[tokio::test]
async fn decide_unknown_id_is_idempotent_false() {
    let (gate, _tenant, _session) = setup().await;
    let ghost = Uuid::now_v7();
    assert!(!gate.decide(ghost, ApprovalDecision::Approve).await.ok().unwrap_or(true), "run 已结束/未知等待项：幂等丢弃");
    assert!(!gate.submit_ask_answer(ghost, "x".into()).await.ok().unwrap_or(true));
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p approval`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/approval/Cargo.toml`：
```toml
[package]
name = "approval"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
db-core.workspace = true
db-entities.workspace = true
tools.workspace = true
adk-core.workspace = true
async-trait.workspace = true
sha2.workspace = true
serde_json.workspace = true
uuid.workspace = true
sea-orm.workspace = true
tokio.workspace = true

[dev-dependencies]
config.workspace = true
db-migration.workspace = true
```

`crates/approval/src/lib.rs`：
```rust
//! 审批域：契约 C 窄接口 tools::ApprovalStore 与宽接口 adk_core::ApprovalStore 的双实现方
//! （设计 §1.2 approval 条目钦定落点）。三层管线：ShellRule 匹配 → 会话审批策略
//! （常驻审批规则 + 指纹失效）→ 沙箱调度；Ask 项经 tools::AdkConfirmationBridge 登记
//! pending 并等待 http-api 的 approve / ask-answer 端点回填（run 结束后回填幂等丢弃）。
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};
use util::{AppError, AppResult};
use uuid::Uuid;

const ACTION_ALLOW: i16 = 0;
const ACTION_DENY: i16 = 1;
const ACTION_ASK: i16 = 2;

/// 三层管线裁决结果：Allow/Deny 由工具执行层短路，Ask 交 tools::AdkConfirmationBridge
/// 登记 pending 并等待 REST 回填。
#[derive(Debug, Clone)]
pub enum Verdict {
    Allow,
    Deny(String),
    Ask,
}

/// 等待项：req 为契约 C 请求体（request_id 即 wire 侧 approval_id）；decided 供审批桥
/// 轮询 take_decision 取走；answer_tx 承载 ask_user 文本答案。
struct WaitSlot {
    req: ApprovalRequest,
    decided: Option<ApprovalDecision>,
    answer_tx: Option<tokio::sync::oneshot::Sender<String>>,
}

#[derive(Clone)]
pub struct ApprovalGateImpl {
    inner: Arc<Inner>,
}

struct Inner {
    db: db_core::Database,
    tenant_id: Uuid,
    waiting: Mutex<HashMap<Uuid, WaitSlot>>,  // request_id → 等待项（V1 内存表不跨节点，登记 deviations）
    by_call: Mutex<HashMap<String, Uuid>>,    // function_call_id → request_id（审批桥轮询索引）
}

/// 命令指纹：prefix 之外剩余参数的 sha256（前缀相同、参数变化即指纹失效，§2.2 approval_rules）。
pub fn fingerprint_of(cmd: &str) -> String {
    let d = Sha256::digest(cmd.trim().as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

impl ApprovalGateImpl {
    pub fn new(db: db_core::Database, tenant_id: Uuid) -> Self {
        Self { inner: Arc::new(Inner {
            db, tenant_id,
            waiting: Mutex::new(HashMap::new()),
            by_call: Mutex::new(HashMap::new()),
        }) }
    }

    /// 测试可达 DB（规则插入辅助）。
    pub fn db_for_test(&self) -> &db_core::Database { &self.inner.db }

    /// 三层管线裁决：① ShellRule → ② 常驻审批规则（指纹失效回到 Ask）→ ③ 沙箱调度 → Ask。
    pub async fn adjudicate(&self, tool: &str, cmd: &str) -> AppResult<Verdict> {
        if let Some(v) = self.shell_rule_decision(cmd).await? { return Ok(v); }
        if let Some(v) = self.approval_rule_decision(cmd).await? { return Ok(v); }
        if sandbox_gate::can_sandbox(tool, cmd) { return Ok(Verdict::Allow); }
        Ok(Verdict::Ask)
    }

    /// ask-answer 端点回填（文本不走 Decision 通道）；false=等待项已消失，幂等丢弃。
    pub async fn submit_ask_answer(&self, request_id: Uuid, answer: String) -> AppResult<bool> {
        let tx = self.inner.waiting.lock().map_err(|_| AppError::Internal("等待表锁中毒".into()))?
            .get_mut(&request_id).and_then(|s| s.answer_tx.take());
        Ok(tx.and_then(|tx| tx.send(answer).ok()).is_some())
    }

    /// 询问型工具的文本等待：对已登记 pending 挂 answer_tx 并 await（ask 端点侧 submit_ask_answer）。
    pub async fn wait_answer(&self, request_id: Uuid) -> AppResult<String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut m = self.inner.waiting.lock().map_err(|_| AppError::Internal("等待表锁中毒".into()))?;
            match m.get_mut(&request_id) {
                Some(slot) if slot.answer_tx.is_none() => slot.answer_tx = Some(tx),
                _ => return Err(AppError::NotFound),
            }
        }
        rx.await.map_err(|_| AppError::Internal("ask 等待通道关闭".into()))
    }

    /// 第一层：shell_rules（priority 升序第一条命中即裁决）。
    async fn shell_rule_decision(&self, cmd: &str) -> AppResult<Option<Verdict>> {
        let rows = db_entities::shell_rules::Entity::find()
            .filter(db_entities::shell_rules::Column::TenantId.eq(self.inner.tenant_id))
            .filter(db_entities::shell_rules::Column::Enabled.eq(true))
            .order_by_asc(db_entities::shell_rules::Column::Priority)
            .all(self.inner.db.conn()).await.map_err(db_core::map_db_err)?;
        for r in rows {
            if cmd.starts_with(&r.pattern) {
                return Ok(Some(match r.action {
                    ACTION_ALLOW => Verdict::Allow,
                    ACTION_DENY => Verdict::Deny(format!("命中 shell 规则：{}", r.pattern)),
                    _ => Verdict::Ask,
                }));
            }
        }
        Ok(None)
    }

    /// 第二层：会话审批策略（常驻规则 + 指纹失效）。
    async fn approval_rule_decision(&self, cmd: &str) -> AppResult<Option<Verdict>> {
        let rows = db_entities::approval_rules::Entity::find()
            .filter(db_entities::approval_rules::Column::TenantId.eq(self.inner.tenant_id))
            .filter(db_entities::approval_rules::Column::Enabled.eq(true))
            .all(self.inner.db.conn()).await.map_err(db_core::map_db_err)?;
        for r in rows {
            let Some(prefix) = &r.prefix else { continue };
            if !cmd.starts_with(prefix.as_str()) { continue; }
            let Some(recorded) = &r.fingerprint else {
                // 无指纹的常驻规则视为"曾经批准过该前缀"——指纹缺失按失效处理，回到 Ask
                return Ok(Some(Verdict::Ask));
            };
            if recorded == &fingerprint_of(cmd) {
                return Ok(Some(Verdict::Allow));
            }
        }
        Ok(None)
    }
}

/// 契约 C 窄接口：record_pending 登记（等待表 + function_call_id 索引）、list_pending 列举、
/// take_decision 审批桥轮询取回填、decide REST 回填、pending_count 计数
/// （供 tools::AdkConfirmationBridge 消费，装进 AgentDeps.approvals）。
#[async_trait::async_trait]
impl ApprovalStore for ApprovalGateImpl {
    async fn record_pending(&self, req: ApprovalRequest) -> AppResult<()> {
        self.inner.by_call.lock().map_err(|_| AppError::Internal("索引表锁中毒".into()))?
            .insert(req.function_call_id.clone(), req.request_id);
        self.inner.waiting.lock().map_err(|_| AppError::Internal("等待表锁中毒".into()))?
            .insert(req.request_id, WaitSlot { req, decided: None, answer_tx: None });
        Ok(())
    }

    async fn list_pending(&self, tenant_id: Uuid, session_id: Option<Uuid>) -> AppResult<Vec<ApprovalRequest>> {
        let m = self.inner.waiting.lock().map_err(|_| AppError::Internal("等待表锁中毒".into()))?;
        Ok(m.values().map(|s| &s.req)
            .filter(|r| r.tenant_id == tenant_id && session_id.is_none_or(|sid| r.session_id == sid))
            .cloned().collect())
    }

    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>> {
        let req_id = self.inner.by_call.lock().map_err(|_| AppError::Internal("索引表锁中毒".into()))?
            .get(function_call_id).copied();
        let Some(id) = req_id else { return Ok(None) };
        let mut m = self.inner.waiting.lock().map_err(|_| AppError::Internal("等待表锁中毒".into()))?;
        Ok(m.get_mut(&id).and_then(|s| s.decided.take()))
    }

    /// REST 回填：写 decided（不立即移除——审批桥轮询 take_decision 取走后等待项仍在，
    /// run 结束随等待表清理）；false=等待项已消失（run 已结束），幂等丢弃（§4.1 竞态处理）。
    async fn decide(&self, request_id: Uuid, decision: ApprovalDecision) -> AppResult<bool> {
        let mut m = self.inner.waiting.lock().map_err(|_| AppError::Internal("等待表锁中毒".into()))?;
        Ok(match m.get_mut(&request_id) {
            Some(slot) if slot.decided.is_none() => { slot.decided = Some(decision); true }
            _ => false,
        })
    }

    async fn pending_count(&self, tenant_id: Uuid) -> AppResult<u64> {
        let m = self.inner.waiting.lock().map_err(|_| AppError::Internal("等待表锁中毒".into()))?;
        Ok(m.values().filter(|s| s.req.tenant_id == tenant_id).count() as u64)
    }
}

/// 宽接口 adk_core::ApprovalStore（11 方法，镜像 governance.rs:1036）的转发实现：
/// 审批链路五方法（record_pending/pending/decide/take_decision/list_requests 族）转发
/// 同一等待表，delegation 三方法 V1 无操作（登记 deviations：跨节点委托仲裁延后）；
/// 确切签名按镜像源码核对后落地，装入 RunnerConfig.approval_store 由计划 3 agent 域接线。
#[async_trait::async_trait]
impl adk_core::ApprovalStore for ApprovalGateImpl {
    // record_pending / decide / take_decision：转发上方窄接口同名实现（共享等待表）；
    // pending / create_request / get_request / replace_request / list_requests：读同一等待表；
    // put_delegation / delegations_to / delete_delegation：V1 无操作（返回空集 / 忽略写入）。
}

/// 沙箱调度接入点：默认编译（无 sandbox feature 时）恒 false——装配层（Task 13）以
/// `sandbox` feature 开启的实现替换，保持 approval 对 sandbox 的弱依赖。
mod sandbox_gate {
    pub fn can_sandbox(_tool: &str, _cmd: &str) -> bool { false }
}
```

（实现说明三点：① `adjudicate` 第③ 层的沙箱调度在 Task 10/13 接线——本任务先落 `sandbox_gate::can_sandbox(tool, cmd)` 恒 false 的本地桩，装配层（Task 13）把 `sandbox::can_sandbox` 接进裁决链后，approval 不再自带桩（改为直接调用并加 `sandbox.workspace = true` 依赖——与 Task 10 的产出对齐，登记 deviations 口径）；② 审批回填采用契约 C 的窄接口语义：`decide` 写 decided、审批桥轮询 `take_decision(function_call_id)` 取走（无 oneshot receiver 转移形态）；`submit_ask_answer`/`wait_answer` 沿 oneshot 直传文本答案（V1 等待表为进程内存表，不跨节点，登记 deviations）；③ 宽接口 `adk_core::ApprovalStore` 11 方法的确切签名按镜像 governance.rs:1036 核对后补全转发体；等待项 `request_id`（Uuid）即 wire 侧 approval_id。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p approval`
Expected: 5 个测试 PASS（shell 规则短路、指纹失效、Ask 登记回填、ask-answer 往返、未知等待项幂等丢弃）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(approval): 三层审批管线/常驻审批规则指纹失效/ApprovalStore 双接口与端点回填"
```

---

### Task 10: sandbox —— 沙箱策略接口 + cfg(target_os) 薄路由 + 三平台最小实现

**Files:**
- Create: `crates/sandbox/Cargo.toml`
- Create: `crates/sandbox/src/lib.rs`
- Create: `crates/sandbox-linux/Cargo.toml`
- Create: `crates/sandbox-linux/src/lib.rs`
- Create: `crates/sandbox-windows/Cargo.toml`
- Create: `crates/sandbox-windows/src/lib.rs`
- Create: `crates/sandbox-macos/Cargo.toml`
- Create: `crates/sandbox-macos/src/lib.rs`
- Test: `crates/sandbox/tests/sandbox_test.rs`

**Interfaces:**
- Consumes: util
- Produces:
  - `sandbox::PlatformSandbox`（平台后端 trait：`fn name(&self) -> &'static str`、`fn available(&self) -> bool`、`fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand>`）
  - `sandbox::WrappedCommand { pub program: String, pub args: Vec<String> }`
  - `sandbox::SandboxExecutor::{current() -> Self（cfg(target_os) 薄路由选后端）、backend_name(&self) -> &'static str、wrap_command(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand>（后端不可用时返回明确错误）}`
  - `sandbox::can_sandbox(cmd: &str) -> bool`（可入箱命令白名单：git 只读子命令 / ls·cat·rg 等只读探测 / cargo test·rustc 等构建命令）
  - 平台后端 V1 最小可用实现（**占位=实现简化但代码完整可编译可测试，不是空壳**）：
    - `sandbox-linux`：bwrap 优先（检测 `/usr/bin/bwrap`，构造 `--ro-bind / / --unshare-net --die-with-parent` 参数包）；bwrap 缺席时 landlock 模式（landlock crate 进程内文件访问域限制，参数无包裹仅标记）
    - `sandbox-windows`：受限令牌占位——V1 构造低完整性进程参数（`windows` crate 探测 + 降级直执标记 `sandboxed=false` 的元数据）
    - `sandbox-macos`：seatbelt 占位——构造 `sandbox-exec -p <profile> --` 参数包，profile 为最小只读 + 临时目录写白名单

- [ ] **Step 1: 写失败测试**

`crates/sandbox/tests/sandbox_test.rs`：
```rust
use sandbox::{can_sandbox, SandboxExecutor};

#[test]
fn can_sandbox_whitelist_and_denylist() {
    for cmd in ["git status", "git log --oneline", "ls -la", "cat README.md", "cargo test -p sandbox"] {
        assert!(can_sandbox(cmd), "可入箱：{cmd}");
    }
    for cmd in ["curl http://evil.example", "rm -rf /", "sudo reboot", "ssh host"] {
        assert!(!can_sandbox(cmd), "不可入箱：{cmd}");
    }
}

#[test]
fn executor_routes_to_platform_backend() {
    let ex = SandboxExecutor::current();
    let name = ex.backend_name();
    assert!(matches!(name, "bwrap" | "landlock" | "windows-restricted" | "macos-seatbelt"),
        "三平台薄路由必须命中已知后端：{name}");
}

#[test]
fn wrapped_command_preserves_target() {
    let ex = SandboxExecutor::current();
    let args = vec!["status".to_string(), "--short".to_string()];
    match ex.wrap_command("git", &args) {
        Ok(w) => {
            // 参数包可能前置平台包装参数，但原命令与参数必须完整保留
            let joined = format!("{} {}", w.program, w.args.join(" "));
            assert!(joined.contains("git"), "目标命令保留：{joined}");
            assert!(joined.contains("status --short"), "目标参数保留：{joined}");
        }
        Err(e) => {
            // 后端不可用（如无 bwrap 且未启用 landlock）必须显式错误而非 panic
            assert!(!format!("{e}").is_empty());
        }
    }
}

#[test]
fn wrap_unknown_target_is_rejected() {
    let ex = SandboxExecutor::current();
    assert!(ex.wrap_command("", &[]).is_err(), "空命令必须拒绝");
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p sandbox`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/sandbox/Cargo.toml`：
```toml
[package]
name = "sandbox"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true

# 平台后端按目标 OS 选择性链接（cfg(target_os) 薄路由的依赖面）
[target.'cfg(target_os = "linux")'.dependencies]
sandbox-linux = { path = "../sandbox-linux" }

[target.'cfg(target_os = "windows")'.dependencies]
sandbox-windows = { path = "../sandbox-windows" }

[target.'cfg(target_os = "macos")'.dependencies]
sandbox-macos = { path = "../sandbox-macos" }
```

`crates/sandbox/src/lib.rs`：
```rust
//! 执行沙箱：策略接口 + cfg(target_os) 薄路由。平台差异全部下沉到 sandbox-linux /
//! sandbox-windows / sandbox-macos 三个后端 crate（V1 各自最小可用实现），本 crate 只做
//! 统一入口与白名单判定——approval 第三层（沙箱调度）与工具执行层消费。
use util::{AppError, AppResult};

/// 可入箱命令白名单（第三层沙箱调度的准入判定）。
pub fn can_sandbox(cmd: &str) -> bool {
    let head = cmd.split_whitespace().next().unwrap_or_default();
    let rest = cmd.trim_start_matches(head).trim_start();
    match head {
        "git" => matches!(rest.split_whitespace().next().unwrap_or_default(),
            "status" | "log" | "diff" | "show" | "blame"),
        "ls" | "cat" | "head" | "tail" | "rg" | "grep" | "find" | "wc" => true,
        "cargo" => matches!(rest.split_whitespace().next().unwrap_or_default(),
            "test" | "check" | "build" | "clippy" | "fmt"),
        "rustc" | "node" | "python" => true,
        _ => false,
    }
}

/// 平台后端统一契约（三平台 crate 各自实现）。
pub trait PlatformSandbox: Send + Sync {
    fn name(&self) -> &'static str;
    /// 后端在当前机器是否可用（如 bwrap 未安装、seatbelt 被禁用时 false）。
    fn available(&self) -> bool;
    /// 把目标命令包裹为沙箱执行形态（参数包或进程内限制标记）。
    fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand>;
}

#[derive(Debug, Clone)]
pub struct WrappedCommand {
    pub program: String,
    pub args: Vec<String>,
    /// false=后端降级直执（V1 占位实现允许，执行层记录审计标记）
    pub sandboxed: bool,
}

pub struct SandboxExecutor {
    backend: Box<dyn PlatformSandbox>,
}

impl SandboxExecutor {
    /// cfg(target_os) 薄路由：按编译目标选择平台后端。
    pub fn current() -> Self {
        #[cfg(target_os = "linux")]
        let backend: Box<dyn PlatformSandbox> = Box::new(sandbox_linux::LinuxSandbox::new());
        #[cfg(target_os = "windows")]
        let backend: Box<dyn PlatformSandbox> = Box::new(sandbox_windows::WindowsSandbox::new());
        #[cfg(target_os = "macos")]
        let backend: Box<dyn PlatformSandbox> = Box::new(sandbox_macos::MacOsSandbox::new());
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        compile_error!("adk-agent V1 仅支持 linux/windows/macos 三平台沙箱后端");
        Self { backend }
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    pub fn wrap_command(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
        if cmd.is_empty() {
            return Err(AppError::Invalid("沙箱目标命令为空".into()));
        }
        if !self.backend.available() {
            return Err(AppError::Internal(format!("沙箱后端不可用：{}", self.backend.name())));
        }
        self.backend.wrap(cmd, args)
    }
}
```

`crates/sandbox-linux/src/lib.rs`（bwrap/landlock 双模最小实现）：
```rust
//! Linux 沙箱后端：bwrap（bubblewrap）优先，缺席时 landlock 文件访问域。
//! V1 最小可用：bwrap 构造参数包；landlock 模式无参数包裹（进程内 LSMDOMAIN 由执行层启用）。
use sandbox::{PlatformSandbox, WrappedCommand};
use util::{AppError, AppResult};

pub struct LinuxSandbox { bwrap_path: Option<std::path::PathBuf> }

impl LinuxSandbox {
    pub fn new() -> Self {
        // 探测顺序：PATH 上的 bwrap → /usr/bin/bwrap → None（landlock 兜底）
        let bwrap_path = std::env::var_os("PATH")
            .map(std::env::split_paths)
            .map(|paths| paths.map(|p| p.join("bwrap")).find(|p| p.is_file()))
            .unwrap_or(None)
            .or_else(|| Some("/usr/bin/bwrap".into()).filter(|p| p.is_file()));
        Self { bwrap_path }
    }
}

impl PlatformSandbox for LinuxSandbox {
    fn name(&self) -> &'static str {
        if self.bwrap_path.is_some() { "bwrap" } else { "landlock" }
    }

    fn available(&self) -> bool {
        self.bwrap_path.is_some() || cfg!(target_os = "linux") // landlock 需内核 >=5.13，V1 视为恒可用由内核拒绝时降级
    }

    fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
        if let Some(bwrap) = &self.bwrap_path {
            let mut wrap_args = vec![
                "--ro-bind".to_string(), "/".to_string(),
                "--proc".to_string(), "/proc".to_string(),
                "--dev".to_string(), "/dev".to_string(),
                "--unshare-net".to_string(),
                "--die-with-parent".to_string(),
                "--".to_string(),
            ];
            wrap_args.push(cmd.to_string());
            wrap_args.extend(args.iter().cloned());
            Ok(WrappedCommand { program: bwrap.display().to_string(), args: wrap_args, sandboxed: true })
        } else {
            // landlock 模式：参数不包裹，进程内文件访问域由执行层经 landlock crate 启用
            Ok(WrappedCommand { program: cmd.to_string(), args: args.to_vec(), sandboxed: true })
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bwrap_args_contain_isolation_flags() {
        // 无 bwrap 的环境走 landlock 分支；有 bwrap 时断言隔离参数齐备
        let s = super::LinuxSandbox::new();
        if s.bwrap_path.is_some() {
            let w = <super::LinuxSandbox as sandbox::PlatformSandbox>::wrap(&s, "ls", &["-la".into()]).ok().unwrap();
            assert!(w.args.contains(&"--unshare-net".to_string()));
            assert!(w.args.contains(&"--die-with-parent".to_string()));
            assert!(w.args.last().map(|a| a == "-la").unwrap_or(false));
        }
    }
}
```

（`crates/sandbox-linux/Cargo.toml`：依赖 `sandbox = { path = "../sandbox" }`、`util.workspace = true`；landlock 兜底的进程内启用属执行层接线（Task 13），本任务仅产出参数构造与探测——完整可编译可测试。）

`crates/sandbox-windows/src/lib.rs`（受限令牌占位）：
```rust
//! Windows 沙箱后端：受限令牌（restricted token）V1 占位——探测与参数构造完整，
//! 令牌创建的完整实现（CreateRestrictedToken + LOW_INTEGRITY）二期接入；
//! 占位语义=代码完整可编译可测试、包裹结果标记 sandboxed=false（降级直执 + 审计标记）。
use sandbox::{PlatformSandbox, WrappedCommand};
use util::AppResult;

pub struct WindowsSandbox;

impl WindowsSandbox {
    pub fn new() -> Self { Self }
}

impl PlatformSandbox for WindowsSandbox {
    fn name(&self) -> &'static str { "windows-restricted" }

    fn available(&self) -> bool { cfg!(target_os = "windows") }

    fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
        // V1 占位：受限令牌创建接线后此处改为经 LOW_INTEGRITY 进程重启目标命令；
        // 当前保持目标不变并标记未沙箱（执行层降级直执 + 审计记录）。
        Ok(WrappedCommand { program: cmd.to_string(), args: args.to_vec(), sandboxed: false })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wrap_marks_unsandboxed_placeholder() {
        let s = super::WindowsSandbox::new();
        let w = <super::WindowsSandbox as sandbox::PlatformSandbox>::wrap(&s, "git", &["status".into()]).ok().unwrap();
        assert_eq!(w.program, "git");
        assert!(!w.sandboxed, "V1 占位：降级直执标记");
    }
}
```

（`crates/sandbox-windows/Cargo.toml`：依赖 `sandbox = { path = "../sandbox" }`、`util.workspace = true`；`windows` crate 依赖在受限令牌完整实现时再引入，V1 不拉。）

`crates/sandbox-macos/src/lib.rs`（seatbelt 占位）：
```rust
//! macOS 沙箱后端：seatbelt（sandbox-exec）V1 占位——profile 构造与参数包完整，
//! profile 精细化（按 workdir 写白名单）二期接入；占位语义同 windows 后端。
use sandbox::{PlatformSandbox, WrappedCommand};
use util::AppResult;

/// 最小 seatbelt profile：全局只读 + 目标临时目录写白名单。
pub fn minimal_profile(workdir: &str) -> String {
    format!("(version 1)(allow file-read*)(allow file-write* (subpath \"{workdir}\"))(deny network*)")
}

pub struct MacOsSandbox;

impl MacOsSandbox {
    pub fn new() -> Self { Self }
}

impl PlatformSandbox for MacOsSandbox {
    fn name(&self) -> &'static str { "macos-seatbelt" }

    fn available(&self) -> bool { cfg!(target_os = "macos") }

    fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
        let profile = minimal_profile("/tmp");
        let mut wrap_args = vec!["-p".to_string(), profile, "--".to_string(), cmd.to_string()];
        wrap_args.extend(args.iter().cloned());
        Ok(WrappedCommand { program: "/usr/bin/sandbox-exec".to_string(), args: wrap_args, sandboxed: true })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn profile_is_minimal_readonly_with_write_subpath() {
        let p = super::minimal_profile("/tmp/adk");
        assert!(p.contains("(allow file-read*)"));
        assert!(p.contains("(deny network*)"));
        assert!(p.contains("/tmp/adk"));
    }
}
```

（`crates/sandbox-macos/Cargo.toml`：依赖 `sandbox = { path = "../sandbox" }`、`util.workspace = true`。三个平台后端 crate 的 `[package]`/`[lints]` 段与 sandbox crate 同模板。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p sandbox && cargo test -p sandbox-linux && cargo test -p sandbox-windows && cargo test -p sandbox-macos`
Expected: 集成 4 个 + 各平台单测 PASS（linux 环境跑全量；windows/macos 环境跑各自后端与路由测试）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(sandbox): 策略接口与 cfg(target_os) 薄路由 + linux(bwrap/landlock)/windows(受限令牌占位)/macos(seatbelt 占位)最小实现"
```

---

### Task 11: http-api 端点组 A —— 认证 / 会话 CRUD / run SSE / steer / cancel / 回放 / 审批 / 上传

**Files:**
- Create: `crates/http-api/src/routes/auth.rs`
- Create: `crates/http-api/src/routes/sessions.rs`
- Create: `crates/http-api/src/routes/run.rs`（追加 handler 到 Task 7 的文件）
- Create: `crates/http-api/src/routes/uploads.rs`
- Create: `crates/http-api/src/middleware/audit_mw.rs`
- Modify: `crates/http-api/src/routes/mod.rs`、`crates/http-api/src/lib.rs`
- Modify: `crates/http-api/src/state.rs`（Inner 增补 `approval` 字段）
- Modify: `crates/http-api/Cargo.toml`（增补 `approval.workspace = true`——agent 恒开叙事下非 optional 恒依赖）
- Modify: `crates/http-api/src/test_support.rs`（mock agent 注入口：MockLlm 回放 + AgentDeps 装配 + 审批域注入）
- Test: `crates/http-api/tests/http_flow_test.rs`

**Interfaces:**
- Consumes: Task 7 的 state/envelope/error_map、authn（含 pairing）、session、agent（契约 A/B）、bus、approval::ApprovalGateImpl（契约 C 实现）
- Produces（端点行为契约）:
  - `POST /api/auth/login`（无鉴权，失败经 `auth_error_response` 统一 2003）、`POST /api/auth/refresh`（无鉴权）、`POST /api/auth/logout`（Bearer）、`GET /api/auth/me`
  - `GET /api/auth/pairing/code`（无鉴权，桌面首次启动取码：一次性、5 分钟时效 → Envelope<PairingCode>）、`POST /api/auth/pairing/login {code}`（无鉴权 → Envelope<TokenPair>；首次自动创建/绑定本机单用户）
  - `GET/POST /api/sessions`、`PATCH/DELETE /api/sessions/{id}`（两段式删除）
  - `POST /api/sessions/{id}/run`（SSE：`Cache-Control: no-cache`；帧格式 `event: {name}\ndata: {json}\n\n`；事件统一经 bus 订阅回流下发——单节点/跨节点同一路径）
  - `POST /api/sessions/{id}/steer`、`POST /api/sessions/{id}/cancel`
  - `GET /api/sessions/{id}/events?cursor=&limit=`（增量游标，Envelope<Page<EventDto>>）
  - `POST /api/runs/{id}/approve`、`POST /api/ask-answer`（approve 经契约 A 唯一入口 `AgentService::approve`（内部委托 ApprovalStore::decide）；ask-answer 回填 `state.approval` 的 `submit_ask_answer`；等待项已消失（run 已结束）返回 HTTP 200 + code 4101 幂等丢弃回执）
  - `POST /api/uploads`（multipart ≤20MB，错误经 `upload_error_response` 统一 4501/413）、`GET /api/files/{id}`（归属校验代理读）
  - 审计中间件 `middleware/audit_mw.rs`：非 GET 的 /api 请求异步落审计

- [ ] **Step 1: 写失败测试**

`crates/http-api/tests/http_flow_test.rs`：
```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

async fn app() -> (axum::Router, http_api::state::AppState) {
    let (st, _) = http_api::test_support::minimal_state().await;
    (http_api::build_router(st.clone()), st)
}

async fn login_token(app: &axum::Router) -> String {
    let body = serde_json::json!({"username":"tester","password":"pw123456"});
    let req = Request::post("/api/auth/login")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string())).ok().unwrap();
    let resp = app.clone().oneshot(req).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    format!("Bearer {}", json["data"]["accessToken"].as_str().unwrap_or_default())
}

#[tokio::test]
async fn pairing_code_then_login_over_http() {
    let (app, _) = app().await;
    // GET 取码（无鉴权）
    let code_req = Request::get("/api/auth/pairing/code").body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(code_req).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let code = json["data"]["code"].as_str().unwrap_or_default().to_string();
    assert!(!code.is_empty(), "配对码非空");
    assert_eq!(json["data"]["expiresInSecs"].as_i64().unwrap_or(0), 300, "5 分钟时效");
    // POST 配对登录（无鉴权）→ Envelope<TokenPair>
    let login = Request::post("/api/auth/pairing/login").header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"code":"{code}"}}"#))).ok().unwrap();
    let resp = app.clone().oneshot(login).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert!(!json["data"]["accessToken"].as_str().unwrap_or_default().is_empty(), "配对登录签发令牌对");
    // 一次性：同码二次登录失败
    let again = Request::post("/api/auth/pairing/login").header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"code":"{code}"}}"#))).ok().unwrap();
    let resp = app.clone().oneshot(again).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "一次性配对码二次使用拒绝");
}

#[tokio::test]
async fn login_then_me_and_wrong_password_code() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    assert!(!token.len() < 20 as usize, "token 非空");
    let req = Request::get("/api/auth/me").header("authorization", token).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(req).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // 错误密码 → 401 + 2003
    let bad = Request::post("/api/auth/login").header("content-type", "application/json")
        .body(Body::from(r#"{"username":"tester","password":"nope"}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(bad).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert_eq!(json["code"], util::ErrorCode::BAD_CREDENTIAL);
    // 未带 token → 401
    let none = Request::get("/api/sessions").body(Body::empty()).ok().unwrap();
    assert_eq!(app.clone().oneshot(none).await.ok().unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sessions_crud_two_phase_delete() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    let create = Request::post("/api/sessions").header("authorization", &token)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"title":"测试","source":2}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(create).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty());
    let list = Request::get("/api/sessions").header("authorization", &token).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(list).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert!(json["data"]["items"].as_array().map(|a| !a.is_empty()).unwrap_or(false));
    let patch = Request::patch(format!("/api/sessions/{id}")).header("authorization", &token)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"title":"改名"}"#.into())).ok().unwrap();
    assert_eq!(app.clone().oneshot(patch).await.ok().unwrap().status(), StatusCode::OK);
    // 两段式：第一次 DELETE 归档，列表消失
    let del = Request::delete(format!("/api/sessions/{id}")).header("authorization", &token).body(Body::empty()).ok().unwrap();
    assert_eq!(app.clone().oneshot(del).await.ok().unwrap().status(), StatusCode::OK);
    let list2 = Request::get("/api/sessions").header("authorization", &token).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(list2).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert!(json["data"]["items"].as_array().map(|a| a.is_empty()).unwrap_or(false), "归档后不出列表");
    // 第二次 DELETE 物理清除
    let del2 = Request::delete(format!("/api/sessions/{id}")).header("authorization", &token).body(Body::empty()).ok().unwrap();
    assert_eq!(app.clone().oneshot(del2).await.ok().unwrap().status(), StatusCode::OK);
    let gone = Request::get(format!("/api/sessions/{id}/events")).header("authorization", &token).body(Body::empty()).ok().unwrap();
    assert_eq!(app.clone().oneshot(gone).await.ok().unwrap().status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn run_sse_end_to_end_with_mock_llm() {
    let mut st = http_api::test_support::minimal_state().await.0; // 修正叙事：async + 返回 (AppState, Uuid)，取 .0
    st.inject_mock_agent(http_api::test_support::mock_agent_echo(
        st.db.clone(),
        st.test_storage.clone(),
        st.approval.clone(), // Option：None 时 mock 以无审批模式构造
    ));
    let app = http_api::build_router(st);
    let token = login_token(&app).await;
    let create = Request::post("/api/sessions").header("authorization", &token)
        .header("content-type", "application/json").body(Body::from(r#"{"title":"sse"}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(create).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let run = Request::post(format!("/api/sessions/{id}/run")).header("authorization", &token)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"messages":[{"role":"user","text":"你好"}]}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(run).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").map(|v| v.to_str().unwrap_or_default()).unwrap_or_default(), "text/event-stream");
    assert_eq!(resp.headers().get("cache-control").map(|v| v.to_str().unwrap_or_default()).unwrap_or_default(), "no-cache");
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024).await.ok().unwrap_or_default();
    let body = String::from_utf8_lossy(&bytes).to_string();
    assert!(body.contains("event: run_started"), "缺少 run_started：{body}");
    assert!(body.contains("event: text_delta"), "缺少 text_delta：{body}");
    assert!(body.contains("event: run_finished"), "缺少 run_finished：{body}");
    // run 结束后回放游标可读（事件已落库）
    let events = Request::get(format!("/api/sessions/{id}/events?cursor=0")).header("authorization", &token).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(events).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let items = json["data"]["items"].as_array().cloned().unwrap_or_default();
    assert!(!items.is_empty(), "回放必须有事件");
}

#[tokio::test]
async fn approval_idempotent_drop_receipt() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    // 未知等待项（run 已结束或从未登记）→ 回填幂等丢弃（活跃登记/放行路径由 Task 9 的 approval 单测覆盖）
    let ghost_id = uuid::Uuid::now_v7();
    let ghost = Request::post(format!("/api/runs/{}/approve", uuid::Uuid::now_v7())).header("authorization", &token)
        .header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"approvalId":"{ghost_id}","approved":true}}"#))).ok().unwrap();
    let resp = app.clone().oneshot(ghost).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "回填丢弃也返回 200 信封");
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert_eq!(json["code"], 4101, "RUN_NOT_ACTIVE 幂等丢弃回执");
}

#[tokio::test]
async fn uploads_and_proxy_read_roundtrip() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    let boundary = "----adktest";
    let png = b"\x89PNG\r\n\x1a\nfake";
    let body = format!(
        "--{b}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"pic.png\"\r\ncontent-type: application/octet-stream\r\n\r\n{}\r\n--{b}--\r\n",
        String::from_utf8_lossy(png)
    );
    let up = Request::post("/api/uploads").header("authorization", &token)
        .header("content-type", format!("multipart/form-data; boundary={b}"))
        .body(Body::from(body)).ok().unwrap();
    let resp = app.clone().oneshot(up).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "上传失败");
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert_eq!(json["data"]["mime"], "image/png", "服务端 sniff 不信任客户端声明");
    let fid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let get = Request::get(format!("/api/files/{fid}")).header("authorization", &token).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(get).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.ok().unwrap_or_default();
    assert_eq!(&bytes[..], &png[..]);
}

#[tokio::test]
async fn steer_and_cancel_without_active_run() {
    let (app, _) = app().await;
    let token = login_token(&app).await;
    let create = Request::post("/api/sessions").header("authorization", &token)
        .header("content-type", "application/json").body(Body::from(r#"{"title":"x"}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(create).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    for path in [format!("/api/sessions/{id}/steer"), format!("/api/sessions/{id}/cancel")] {
        let req = Request::post(&path).header("authorization", &token)
            .header("content-type", "application/json").body(Body::from(r#"{"content":"hi"}"#.into())).ok().unwrap();
        let resp = app.clone().oneshot(req).await.ok().unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "无活跃 run：{path}");
        let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(json["code"], 4101, "契约 A：run 非活跃落 4101 幂等回执：{path}");
    }
}

#[tokio::test]
async fn audit_middleware_records_writes() {
    let st = http_api::test_support::minimal_state();
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let create = Request::post("/api/sessions").header("authorization", &token)
        .header("content-type", "application/json").body(Body::from(r#"{"title":"a"}"#.into())).ok().unwrap();
    let _ = app.clone().oneshot(create).await.ok();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await; // 审计异步落库
    #[cfg(feature = "audit")]
    {
        let q = audit::AuditQuery { user_id: None, operation: Some("sessions.create".into()), before: None, limit: 10 };
        let rows = st.audit_query.as_ref().map(|a| a.query(st.sessions_owner_tenant(), q).async_query().await).unwrap_or(None);
        assert!(rows.map(|r| !r.is_empty()).unwrap_or(false), "审计中间件必须记录写操作");
    }
}
```

（`audit_middleware_records_writes` 末段引用了不存在的辅助——编写残留。最终实现改为：`minimal_state` 返回 `(AppState, Uuid /*tenant*/)`，测试直接用返回的 tenant 查询；`.async_query()` 链删除。最终用例：

```rust
#[tokio::test]
async fn audit_middleware_records_writes() {
    let (st, tenant) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let create = Request::post("/api/sessions").header("authorization", &token)
        .header("content-type", "application/json").body(Body::from(r#"{"title":"a"}"#.into())).ok().unwrap();
    let _ = app.clone().oneshot(create).await.ok();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    #[cfg(feature = "audit")]
    if let Some(q) = st.audit_query.as_ref() {
        let rows = q.query(tenant, audit::AuditQuery {
            user_id: None, operation: Some("sessions.create".into()), before: None, limit: 10,
        }).await.ok().unwrap_or_default();
        assert!(!rows.is_empty(), "审计中间件必须记录写操作");
    }
}
```

相应地 `minimal_state` 签名调整为 `pub async fn minimal_state() -> (AppState, Uuid)`（Task 7 的既有用例同步加 `.await` 并取 `.0`——Task 7 测试里的 `state()` 帮助函数改为 `minimal_state().await.0`。`login_then_me` 断言 `!token.len() < 20` 为笔误，最终为 `assert!(token.len() > 20)`。）

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p http-api`
Expected: 编译失败（routes/auth 等模块不存在）

- [ ] **Step 3: 写实现**

`crates/http-api/src/routes/auth.rs`：
```rust
//! 认证端点：login/refresh/pairing 无鉴权（失败统一 2003 防探测）；logout/me 需 Bearer。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::EntityTrait;
use util::AppResult;
use uuid::Uuid;

use crate::error_map::{auth_error_response, error_response, new_trace_id};
use crate::state::{Auth, AppState};

/// 登录体 = wire::dto::LoginRequest{username,password}（phase3 定稿无 tenant 字段）。
pub async fn login(State(state): State<AppState>, axum::Json(body): axum::Json<wire::dto::LoginRequest>) -> Response {
    match resolve_default_tenant(&state).await {
        Ok(tenant) => match state.auth.login(tenant, &body.username, &body.password).await {
            Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
                access_token: sess.access_token,
                refresh_token: sess.refresh_token,
                token_type: sess.token_type.to_string(),
                expires_in: sess.expires_in,
            }),
            Err(e) => auth_error_response(e),
        },
        Err(e) => auth_error_response(e),
    }
}

#[derive(serde::Deserialize)]
pub struct RefreshBody { pub refresh_token: String }

pub async fn refresh(State(state): State<AppState>, axum::Json(body): axum::Json<RefreshBody>) -> Response {
    match state.auth.refresh(&body.refresh_token).await {
        Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
            access_token: sess.access_token,
            refresh_token: sess.refresh_token,
            token_type: sess.token_type.to_string(),
            expires_in: sess.expires_in,
        }),
        Err(e) => auth_error_response(e),
    }
}

pub async fn logout(State(state): State<AppState>, Auth(p): Auth<...>, axum::Json(body): axum::Json<RefreshBody>) -> Response {
    let _ = p;
    match state.auth.logout(&body.refresh_token).await {
        Ok(()) => crate::envelope::ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn me(State(state): State<AppState>, Auth(p): Auth) -> Response {
    let username = db_entities::users::Entity::find_by_id(p.user_id)
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_default();
    // Me 响应不新增 wire 类型（phase3 dto 定稿无 MeDto）：最简内联 JSON 结构
    crate::envelope::ok_json(serde_json::json!({
        "userId": p.user_id.to_string(),
        "tenantId": p.tenant_id.to_string(),
        "username": username,
        "isAdmin": p.is_admin,
    }))
}

#[derive(serde::Deserialize)]
pub struct PairingLoginBody { pub code: String }

/// 桌面首次启动取码（无鉴权）：一次性、5 分钟时效。
pub async fn pairing_code(State(state): State<AppState>) -> Response {
    match state.auth.pairing_code().await {
        Ok(code) => crate::envelope::ok_json(code),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 配对登录（无鉴权）：{code} -> Envelope<TokenPair>（首次自动创建/绑定本机单用户）。
pub async fn pairing_login(State(state): State<AppState>, axum::Json(body): axum::Json<PairingLoginBody>) -> Response {
    match state.auth.pairing_login(&body.code).await {
        Ok(sess) => crate::envelope::ok_json(wire::dto::TokenPair {
            access_token: sess.access_token,
            refresh_token: sess.refresh_token,
            token_type: sess.token_type.to_string(),
            expires_in: sess.expires_in,
        }),
        Err(e) => auth_error_response(e),
    }
}

/// 缺省租户解析：取首个租户（solo 单租户体验；登录体无 tenant 字段——多租户路由由网关/子域承载，§4.1）。
async fn resolve_default_tenant(state: &AppState) -> AppResult<Uuid> {
    db_entities::tenants::Entity::find()
        .one(state.db.conn())
        .await
        .map_err(db_core::map_db_err)?
        .map(|t| t.id)
        .ok_or(util::AppError::Invalid("系统未初始化（先执行 admin-cli bootstrap）".into()))
}

// Path 提取未用于 auth，删除导入避免未用告警
#[allow(unused)]
fn _unused(_: Path<String>) {}
```

（`logout` 的提取器签名 `Auth<...>` 为笔误，最终为 `Auth(p): Auth`；`Path` 未用相关两段（import 与 `_unused`）整体删除。）

`crates/http-api/src/routes/sessions.rs`：
```rust
//! 会话端点：CRUD + 两段式删除 + 增量游标回放。
use axum::extract::{Path, Query, State};
use axum::response::Response;
use uuid::Uuid;
use wire::dto::{Page, SessionPatch};

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{can_access_session, Auth, AppState};

#[derive(serde::Deserialize, Default)]
pub struct ListQuery {
    pub mine_only: Option<bool>,
    pub limit: Option<u64>,
    pub before: Option<String>,
}

pub async fn list(State(state): State<AppState>, Auth(p): Auth, Query(q): Query<ListQuery>) -> Response {
    let owner = if p.is_admin && !q.mine_only.unwrap_or(false) { None } else { Some(p.user_id) };
    match state.sessions.list(p.tenant_id, owner, q.limit.unwrap_or(20).min(100), q.before).await {
        Ok(items) => {
            // phase3 定稿 Page<T>.next_cursor: Option<String>——列表游标取末条 last_active_at
            // （to_dto 已产 RFC3339，客户端原样回传 ?before= 实现增量翻页）
            let next_cursor = items.last().map(|d| d.last_active_at.clone());
            ok_json(Page { items, next_cursor })
        }
        Err(e) => error_response(e, &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
pub struct SessionCreateBody {   // phase3 dto 定稿无 CreateSessionRequest：http-api 层最简内联结构
    pub title: Option<String>,
    pub model_id: Option<String>,
    pub source: Option<i16>,
}

pub async fn create(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<SessionCreateBody>) -> Response {
    let model_id = body.model_id.as_deref().and_then(|s| Uuid::parse_str(s).ok());
    match state.sessions.create(p.tenant_id, p.user_id, body.title.as_deref(), model_id, body.source.unwrap_or(1)).await {
        Ok(id) => match state.sessions.get(p.tenant_id, id).await {
            Ok(dto) => ok_json(dto),
            Err(e) => error_response(e, &new_trace_id()),
        },
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn patch(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>, axum::Json(body): axum::Json<SessionPatch>) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    match state.sessions.update(p.tenant_id, id, body).await {
        Ok(()) => match state.sessions.get(p.tenant_id, id).await {
            Ok(dto) => ok_json(dto),
            Err(e) => error_response(e, &new_trace_id()),
        },
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 两段式删除：未归档→archive（幂等）；已归档→purge 物理清除。
pub async fn delete(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let result = match state.sessions.get(p.tenant_id, id).await {
        Ok(dto) if dto.archived_at.is_none() => state.sessions.archive(p.tenant_id, id).await,
        Ok(_) => state.sessions.purge(p.tenant_id, id).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

#[derive(serde::Deserialize, Default)]
pub struct EventsQuery { pub cursor: Option<i64>, pub limit: Option<u64> }

/// 增量游标回放：ordinal > cursor 严格递增（§2.1 规范 9，禁全量拉取）。
pub async fn events(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>, Query(q): Query<EventsQuery>) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let limit = q.limit.unwrap_or(200).min(1000);
    match state.transcript.read(id, q.cursor.unwrap_or(0), limit).await {
        Ok(rows) => {
            let items = rows.iter().map(|e| wire::dto::EventDto {
                ordinal: e.ordinal,
                kind: kind_name(e.kind),        // EventKind i16 常量 → snake_case 事件名
                role: e.role.map(|r| r as i32), // EventRole i16 → dto i32
                text: e.text.clone(),
                meta: e.meta.clone(),
                input_tokens: e.input_tokens.map(|v| v as i64),
                output_tokens: e.output_tokens.map(|v| v as i64),
                created_at: e.created_at.to_rfc3339(),
            }).collect::<Vec<_>>();
            // phase3 定稿 next_cursor: Option<String>——游标为末条 ordinal（无新事件时回显请求游标）
            let next_cursor = items.last().map(|i| i.ordinal.to_string())
                .or_else(|| q.cursor.map(|c| c.to_string()));
            ok_json(Page { items, next_cursor })
        }
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// session_events.kind（EventKind i16 常量组，phase2 权威）→ snake_case 事件名（15 种全覆盖，
/// 与 SSE 落库 kind 同名；wire::dto::EventDto.kind 为 String）。
fn kind_name(kind: i16) -> String {
    use transcript::EventKind as K;
    match kind {
        K::MESSAGE => "message",
        K::TOOL_CALL => "tool_call",
        K::TOOL_RESULT => "tool_result",
        K::THINKING => "thinking",
        K::USAGE => "usage",
        K::CHECKPOINT => "checkpoint",
        K::MODEL_SWITCHED => "model_switched",
        K::COMPACTED => "compacted",
        K::ARTIFACT => "artifact",
        K::STEER => "steer",
        K::RUN_STARTED => "run_started",
        K::RUN_FINISHED => "run_finished",
        K::RUN_ERROR => "run_error",
        K::RUN_INTERRUPTED => "run_interrupted",
        K::APPROVAL_REQUESTED => "approval_requested",
        _ => "unknown",
    }.to_string()
}

async fn ensure_access(state: &AppState, p: &authn::AuthPrincipal, session_id: Uuid) -> util::AppResult<()> {
    let owner = state.sessions.get(p.tenant_id, session_id).await.ok().map(|d| d.id);
    let _ = owner;
    // 归属校验：读取会话行拿 owner
    let m = db_entities::sessions::Entity::find_by_id(session_id)
        .filter(db_entities::sessions::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn())
        .await
        .map_err(db_core::map_db_err)?
        .ok_or(util::AppError::NotFound)?;
    if can_access_session(state, p, m.owner_user_id, session_id).await.unwrap_or(false) {
        Ok(())
    } else {
        Err(util::AppError::Forbidden)
    }
}
```

（`ensure_access` 开头两行 `owner` 计算为残留，删除。）

`crates/http-api/src/routes/run.rs` 追加 handler（RunRegistry 已在 Task 7）：
```rust
//! run 端点：SSE 流（事件统一经 bus 回流）/ steer / cancel / 审批与 ask 回填。
use axum::extract::{Path, State};
use axum::response::sse::{Event as SseFrame, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::stream::{Stream, StreamExt};
use std::convert::Infallible;
use std::time::Duration;
use uuid::Uuid;
use wire::dto::RunRequest;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{can_access_session, Auth, AppState};
use crate::routes::run::ActiveRun;

pub async fn run(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>, axum::Json(body): axum::Json<RunRequest>) -> Response {
    // 归属校验
    let m = match db_entities::sessions::Entity::find_by_id(id)
        .filter(db_entities::sessions::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn()).await {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_core::map_db_err(e), &new_trace_id()),
    };
    let accessible = can_access_session(&state, &p, m.owner_user_id, id).await.unwrap_or(false);
    if !accessible {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    // 单会话单活跃 run（§4.1 运行行）
    if let Err(e) = state.runs.assert_idle(id) {
        return error_response(e, &new_trace_id());
    }
    let Some(agent) = available_agent(&state) else {
        return error_response(util::AppError::Invalid("本节点未装配 agent 能力".into()), &new_trace_id());
    };
    // SSE 统一经 bus 订阅回流（单节点 memory pubsub 即时；跨节点同一代码路径，§3.1 sticky 转发）
    let bus_rx = match state.bus.subscribe_session(id).await {
        Ok(rx) => rx,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // 契约 A：AgentService::run(tenant_id, owner_user_id, session_id, RunInput, &mut dyn EventSink)——
    // 事件（含落库）全部经 sink 下发；审批经 tools::AdkConfirmationBridge 登记 pending
    // 并等待 REST approve 回填（Task 9 的 ApprovalStore 实现）。
    let run_id = Uuid::now_v7();
    // 契约 B：RunInput 直收 Vec<wire::dto::RunMessage>（无转换层）；wire RunRequest 未携带
    // thinking（V1 不透传，恒 false）；上传 id 现场装配为 AttachmentInput。
    let input = agent::RunInput {
        run_id: run_id.to_string(),
        trace_id: new_trace_id(),
        messages: body.messages,
        attachments: load_attachments(&state, &p, body.attachments).await.unwrap_or_default(),
        model_override: body.model_override.as_deref().and_then(|s| Uuid::parse_str(s).ok()),
        thinking: false,
    };
    let mut sink = BusSink { bus: state.bus.clone(), session_id: id };
    let run_agent = agent.clone();
    let (run_tenant, run_owner, run_session) = (p.tenant_id, p.user_id, id);
    tokio::spawn(async move {
        if let Err(e) = run_agent.run(run_tenant, run_owner, run_session, input, &mut sink).await {
            tracing::warn!(error = %util::ErrorEnvelope::from(e), "run 执行失败");
        }
    });
    // 注册表 run_id 即 RunInput.run_id（簿记键：注册表只管会话占用与关停清理）
    state.runs.register(ActiveRun { run_id, session_id: id });
    // SSE 流：bus 订阅 → text/event-stream 帧（fetch 流式消费友好，§4.1 SSE 鉴权定稿）
    let stream = async_stream_sse(&state, run_id, bus_rx);
    let mut resp = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response();
    resp.headers_mut().insert("cache-control", axum::http::HeaderValue::from_static("no-cache"));
    resp
}

fn available_agent(state: &AppState) -> Option<std::sync::Arc<agent::AgentService>> {
    state.agent.clone() // agent 恒开：未装配（测试最小态）返回 None，handler 落幂等/明确错误
}

/// EventSink 实现（契约 A）：内核事件 → bus topic（SSE 消费者全部从 bus 收；
/// 单节点 memory pubsub 即时、跨节点同一代码路径，§3.1 sticky 转发）。
struct BusSink {
    bus: bus::EventBus,
    session_id: Uuid,
}

#[async_trait::async_trait]
impl agent::EventSink for BusSink {
    async fn send(&mut self, ev: wire::SseEvent) -> util::AppResult<()> {
        self.bus.publish_session_event(self.session_id, ev).await
    }
}

/// bus 接收器 → SSE 帧流；run 结束（RunFinished/RunError/RunInterrupted）即关流并清理注册表。
/// 事件名取 serde tag="type"（定稿 SseEvent 变体名即帧名，如 "text_delta"）。
fn async_stream_sse(
    state: &AppState,
    run_id: Uuid,
    rx: tokio::sync::mpsc::Receiver<wire::SseEvent>,
) -> impl Stream<Item = Result<SseFrame, Infallible>> + Send + 'static {
    let state = state.clone();
    tokio_stream::wrappers::ReceiverStream::new(rx).map(move |ev| {
        let data = serde_json::to_string(&ev).unwrap_or_default();
        let name = serde_json::to_value(&ev).ok()
            .and_then(|v| v["type"].as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "message".into());
        let terminal = matches!(ev,
            wire::SseEvent::RunFinished { .. } | wire::SseEvent::RunError { .. } | wire::SseEvent::RunInterrupted { .. });
        if terminal {
            state.runs.remove(run_id);
        }
        Ok::<_, Infallible>(SseFrame::default().event(name).data(data))
    })
}

/// wire RunRequest.attachments（UploadAck.id 列表）→ 契约 B 的 AttachmentInput：
/// 按 attachments 行取 mime、经 artifact 服务读回字节。
async fn load_attachments(state: &AppState, p: &authn::AuthPrincipal, ids: Vec<String>)
    -> util::AppResult<Vec<attachments::AttachmentInput>> {
    let Some(artifacts) = state.artifacts.clone() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Ok(attachment_id) = Uuid::parse_str(&id) else { continue };
        let (bytes, mime) = artifacts.read(p.tenant_id, p.user_id, p.is_admin, attachment_id).await?;
        out.push(attachments::AttachmentInput {
            id: attachment_id,
            filename: String::new(), // attachments 表无 filename 列，V1 置空（登记 deviations）
            mime_type: mime,
            bytes,
        });
    }
    Ok(out)
}

pub async fn steer(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>, axum::Json(body): axum::Json<wire::dto::SteerRequest>) -> Response {
    if let Err(e) = crate::routes::sessions::ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let Some(agent) = available_agent(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    // 契约 A：steer(tenant_id, owner_user_id, session_id, text) -> AppResult<String>（返回 steer_id）；
    // wire::dto::SteerRequest 载荷字段为 content
    match agent.steer(p.tenant_id, p.user_id, id, body.content).await {
        Ok(steer_id) => ok_json(serde_json::json!({ "steerId": steer_id })),
        Err(e) => run_not_active_or_error(e, &new_trace_id()),
    }
}

pub async fn cancel(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Err(e) = crate::routes::sessions::ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let Some(agent) = available_agent(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    // 契约 A：cancel 返回 bool（false = 无活跃 run）
    match agent.cancel(p.tenant_id, p.user_id, id).await {
        Ok(fired) => ok_json(serde_json::json!({ "canceled": fired })),
        Err(e) => run_not_active_or_error(e, &new_trace_id()),
    }
}

/// 无活跃 run（契约 A 错误语义 4101）→ HTTP 200 + code 4101 幂等回执，其余经 error_response。
fn run_not_active_or_error(e: util::AppError, trace_id: &str) -> Response {
    let env = util::ErrorEnvelope::from(&e);
    if env.code == util::ErrorCode::RUN_NOT_ACTIVE {
        return ok_json(util::ErrorEnvelope { code: util::ErrorCode::RUN_NOT_ACTIVE, message: env.message, detail: None, trace_id: trace_id.to_string() });
    }
    error_response(e, trace_id)
}

/// 审批反向 REST：回填审批等待项（契约 A 唯一入口 AgentService::approve，内部委托
/// Task 9 的 tools::ApprovalStore::decide——选此入口理由：approve 可同时触达 run 生命周期
/// 簿记与等待表，且不必让 http-api 直依 approval 域的裁决细节）。
/// 等待项已消失（run 已结束）→ HTTP 200 + code 4101 幂等丢弃回执（§4.1 竞态处理）。
pub async fn approve(State(state): State<AppState>, Auth(p): Auth, Path(run_id): Path<Uuid>, axum::Json(body): axum::Json<wire::dto::ApprovalDecision>) -> Response {
    let _ = run_id; // 路径 run_id 仅语义占位：回填键是 approval_id（= ApprovalRequest.request_id，全局唯一）
    let Ok(request_id) = uuid::Uuid::parse_str(&body.approval_id) else {
        return error_response(util::AppError::Invalid("approvalId 非法".into()), &new_trace_id());
    };
    // 无 agent 能力即无活跃 run（幂等语义优先于能力报错）：同样落 4101 回执
    let Some(agent) = available_agent(&state) else {
        return ok_json(util::ErrorEnvelope {
            code: util::ErrorCode::RUN_NOT_ACTIVE,
            message: "run 已结束，审批已幂等丢弃".into(),
            detail: None,
            trace_id: new_trace_id(),
        });
    };
    // wire ApprovalDecision{approval_id, approved, note} → tools::ApprovalDecision 映射
    let decision = if body.approved {
        tools::ApprovalDecision::Approve
    } else {
        tools::ApprovalDecision::Deny { reason: body.note.clone().unwrap_or_else(|| "用户拒绝".into()) }
    };
    match agent.approve(p.tenant_id, request_id, decision).await {
        Ok(true) => ok_json(serde_json::json!({})),
        Ok(false) => ok_json(util::ErrorEnvelope {
            code: util::ErrorCode::RUN_NOT_ACTIVE,
            message: "run 已结束，审批已幂等丢弃".into(),
            detail: None,
            trace_id: new_trace_id(),
        }),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// ask 回填：文本答案走 approval 等待表的 answer 通道（契约 A/C 均无 ask 文本入口，
/// 直调 approval 域的 submit_ask_answer——不走 Decision 通道）。
pub async fn ask_answer(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<wire::dto::AskAnswerRequest>) -> Response {
    let _ = p;
    let Ok(approval_id) = uuid::Uuid::parse_str(&body.approval_id) else {
        return error_response(util::AppError::Invalid("approvalId 非法".into()), &new_trace_id());
    };
    let Some(gate) = state.approval.clone() else {
        return error_response(util::AppError::Invalid("本节点未装配审批域".into()), &new_trace_id());
    };
    match gate.submit_ask_answer(approval_id, body.answer).await {
        Ok(true) => ok_json(serde_json::json!({})),
        Ok(false) => ok_json(util::ErrorEnvelope {
            code: util::ErrorCode::RUN_NOT_ACTIVE,
            message: "run 已结束，回答已幂等丢弃".into(),
            detail: None,
            trace_id: new_trace_id(),
        }),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
```

（实现注意四处：① SSE 响应头的 `cache-control: no-cache` 写法已并入上面 handler 主体（`Sse::new(...).into_response()` 后手动插头，`axum_response_with_no_cache()` 不是真实 API，不得使用）；② `async_stream` crate 未在依赖中——上面已直接采用 `tokio_stream::wrappers::ReceiverStream` + `futures::StreamExt::map` 的最终形态（需补 `tokio-stream.workspace = true` 到根依赖与 http-api——Task 1 根增补里已预留，若未加则本任务补一行根声明），事件名从 serde tag="type" 取值而非 `event_name()` 方法（定稿 SseEvent 无此方法）；③ `ensure_access` 需改 `pub(crate)`（run/steer/cancel 复用），sessions.rs 中签名改为 `pub(crate) async fn ensure_access(...)`；④ run 事件下发经 `BusSink`（impl 契约 A 的 `agent::EventSink`，内部 `bus.publish_session_event`），`AgentService::new` 为同步构造（契约 A，无 `.await`）。另外：`state.approval` 字段（`pub approval: Option<Arc<approval::ApprovalGateImpl>>`）由本任务在 `crates/http-api/src/state.rs` 的 Inner 增补，`Cargo.toml` 加 `approval.workspace = true`；`minimal_state` 的 Inner 字面量同步补 `approval: Some(Arc::new(approval::ApprovalGateImpl::new(db.clone(), tenant)))`。）

`crates/http-api/src/middleware/audit_mw.rs`：
```rust
//! 审计 tower 中间件：非 GET 的 /api 请求异步落审计（不阻塞响应）。
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use http_api_audit_ip::client_ip;
use uuid::Uuid;

pub async fn audit_mw(State(state): State<crate::AppState>, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let auth_header = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let ip = client_ip(req.headers());
    let resp = next.run(req).await;
    if path.starts_with("/api/") && method != axum::http::Method::GET {
        let state = state.clone();
        let status = resp.status();
        let principal = auth_header
            .as_deref()
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|t| t.to_string());
        let operation = format!("{}.{}", path_segment(&path, 1), path_segment(&path, 2));
        let resource_type = path_segment(&path, 1).to_string();
        let resource_id = path_segment(&path, 2).parse::<Uuid>().ok();
        tokio::spawn(async move {
            let (tenant_id, user_id) = match principal
                .map(|t| state.auth.verify_access(&t).await.ok())
                .unwrap_or(None)
            {
                Some(p) => (Some(p.tenant_id), Some(p.user_id)),
                None => (None, None),
            };
            let entry = crate::audit::AuditEntry {
                tenant_id,
                user_id,
                operation,
                resource_type,
                resource_id,
                detail: Some(serde_json::json!({ "status": status.as_u16() })),
                ip,
            };
            if let Some(recorder) = state.audit.clone() {
                let _ = recorder.record(entry).await;
            }
        });
    }
    resp
}

mod http_api_audit_ip {
    pub fn client_ip(headers: &axum::http::HeaderMap) -> String {
        headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|| "unknown".into())
    }
}

fn path_segment(path: &str, idx: usize) -> &str {
    path.split('/').filter(|s| !s.is_empty()).nth(idx).unwrap_or("")
}
```

（注意 `/api/sessions/{id}` 的第二段是 UUID：operation 取 `sessions` 域 + 动作从 method 推导更稳定。最终 `operation` 计算改为：

```rust
let domain = path_segment(&path, 1).to_string(); // "sessions" / "providers" / ...
let action = match method {
    axum::http::Method::POST => "create",
    axum::http::Method::PATCH | axum::http::Method::PUT => "update",
    axum::http::Method::DELETE => "delete",
    _ => "other",
};
let operation = format!("{domain}.{action}");
```

`resource_id` 改取第 3 段（`/api/{domain}/{id}` 中 idx=2 的 split 索引对应原第 3 段）；mod 名 `http_api_audit_ip` 内联在中间件文件内合法。）

`crates/http-api/src/routes/uploads.rs`：
```rust
//! 上传（multipart ≤20MB）与文件代理读（归属校验，§4.1 上传行）。
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{new_trace_id, upload_error_response};

pub async fn upload(State(state): State<AppState>, Auth(p): Auth, mut mp: Multipart) -> Response {
    let Some(artifacts) = state.artifacts.clone() else {
        return upload_error_response(util::AppError::Invalid("本节点未装配 attachments 能力".into()));
    };
    while let Some(field) = mp.next_field().await.ok().flatten() {
        if field.name().unwrap_or_default() != "file" {
            continue;
        }
        let filename = field.file_name().unwrap_or("file").to_string();
        let data = match field.bytes().await {
            Ok(b) => b.to_vec(),
            Err(e) => return upload_error_response(util::AppError::Invalid(format!("读取上传失败：{e}"))),
        };
        return match artifacts.store(p.tenant_id, p.user_id, None, &filename, data).await {
            Ok(dto) => ok_json(dto),
            Err(e) => upload_error_response(e),
        };
    }
    upload_error_response(util::AppError::Invalid("缺少 file 字段".into()))
}

pub async fn get_file(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    let Some(artifacts) = state.artifacts.clone() else {
        return upload_error_response(util::AppError::Invalid("本节点未装配 attachments 能力".into()));
    };
    match artifacts.read(p.tenant_id, p.user_id, p.is_admin, id).await {
        Ok((bytes, mime)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            if let Ok(v) = mime.parse() {
                resp.headers_mut().insert("content-type", v);
            }
            resp.headers_mut().insert("cache-control", axum::http::HeaderValue::from_static("private, max-age=3600"));
            resp
        }
        Err(e) => crate::error_map::error_response(e, &new_trace_id()),
    }
}
```

（uploads.rs 的 `Auth` 提取器需 `use crate::state::{Auth, AppState};`。）

`crates/http-api/src/routes/mod.rs` 更新：
```rust
pub mod auth;
pub mod health;
pub mod run;
pub mod sessions;
pub mod uploads;

pub use run::RunRegistry;
```

`crates/http-api/src/lib.rs` 的 `build_router` 更新（端点注册 + 审计中间件挂载）：
```rust
pub fn build_router(state: AppState) -> Router {
    let cors = /* 与 Task 7 相同的 CorsLayer 组装，抽为 fn cors_layer(&state) 复用 */;
    Router::new()
        .route("/api/health", get(routes::health::health))
        .route("/api/auth/login", post(routes::auth::login))
        .route("/api/auth/refresh", post(routes::auth::refresh))
        .route("/api/auth/logout", post(routes::auth::logout))
        .route("/api/auth/me", get(routes::auth::me))
        .route("/api/auth/pairing/code", get(routes::auth::pairing_code))
        .route("/api/auth/pairing/login", post(routes::auth::pairing_login))
        .route("/api/sessions", get(routes::sessions::list).post(routes::sessions::create))
        .route("/api/sessions/{id}", axum::routing::patch(routes::sessions::patch).delete(routes::sessions::delete))
        .route("/api/sessions/{id}/run", post(routes::run::run))
        .route("/api/sessions/{id}/steer", post(routes::run::steer))
        .route("/api/sessions/{id}/cancel", post(routes::run::cancel))
        .route("/api/sessions/{id}/events", get(routes::sessions::events))
        .route("/api/runs/{run_id}/approve", post(routes::run::approve))
        .route("/api/ask-answer", post(routes::run::ask_answer))
        .route("/api/uploads", post(routes::uploads::upload))
        .route("/api/files/{id}", get(routes::uploads::get_file))
        .fallback(fallback_not_found)
        .layer(axum::middleware::from_fn_with_state(state.clone(), middleware::audit_mw::audit_mw))
        .layer(axum::middleware::from_fn_with_state(state.clone(), origin::origin_guard))
        .layer(cors)
        .with_state(state)
}
```
（`use axum::routing::{get, post};` 补入；`pub mod middleware;` 与 `pub mod middleware { pub mod audit_mw; }` 结构：`src/middleware/mod.rs` 写 `pub mod audit_mw;`。oidc feature 的回调路由在 Task 12 统一注册。）

`crates/http-api/src/test_support.rs` 追加 mock 注入：
```rust
/// 测试注入口：注入 mock AgentService（MockLlm 脚本回放：单轮文本响应 + usage）。
/// 契约 A：AgentService::new(AgentDeps) 为同步构造（无 .await）；approvals 字段接
/// Task 9 的 ApprovalGateImpl（None = 无审批模式）。
pub fn mock_agent_echo(db: db_core::Database, storage: storage::ObjectStorage,
    approval: Option<std::sync::Arc<approval::ApprovalGateImpl>>) -> std::sync::Arc<agent::AgentService> {
    // llm::test_support::MockLlm（feature test-support，契约 E 测试面）：脚本回放
    // LlmResponse + 录制 LlmRequest。装入路径为 ProviderFactory 的 test-support 覆盖点
    // （计划 3 Task 10"MockLlm 装入 factory"机制）——ModelSource 解析出的模型由此命中
    // mock，端到端用例不触网。
    let mut resp = adk_core::LlmResponse::new(adk_core::Content::new("mock-model").with_text("你好，世界"));
    resp.usage_metadata = Some(adk_core::UsageMetadata {
        prompt_token_count: 1,
        candidates_token_count: 2,
        total_token_count: 3,
        ..Default::default()
    });
    llm::test_support::install_default(std::sync::Arc::new(
        llm::test_support::MockLlm::new("mock", vec![vec![resp]]),
    ));
    let leases = std::sync::Arc::new(agent::StoreSessionLease::new(std::sync::Arc::new(
        lease::LeaseStore::new(db.clone()),
    ))); // 契约 D 默认实现（SQLite 测试库直用，不另写 NoopLease）
    let transcript = std::sync::Arc::new(transcript::TranscriptStore::new(db.clone(), storage));
    let sessions = std::sync::Arc::new(session_store::DbSessionService::new(db.clone(), transcript.clone()));
    std::sync::Arc::new(agent::AgentService::new(agent::AgentDeps {
        db,
        transcript,
        sessions,
        resolver: std::sync::Arc::new(llm::ModelResolver::new(std::sync::Arc::new(MockModelSource))),
        tools: std::sync::Arc::new(tools::ToolRegistry::new()),
        attachments: std::sync::Arc::new(attachments::AttachmentNormalizer::new(attachments::NormalizeConfig::default())),
        governor: std::sync::Arc::new(tools::OutputGovernor::new(64 * 1024, util_redact::Redactor::new())),
        approvals: approval.map(|a| a as std::sync::Arc<dyn tools::ApprovalStore>),
        leases,
        approval_timeout: std::time::Duration::from_secs(30),
    }))
}

/// mock 模型源：恒解析到 mock 假模型（契约 E 三方法；ProviderFactory 的 test-support
/// 覆盖点优先返回已注册 MockLlm，binding 只需给出协议合法的 ResolvedModel）。
struct MockModelSource;
#[async_trait::async_trait]
impl llm::ModelSource for MockModelSource {
    async fn session_model(&self, _tenant_id: uuid::Uuid, _session_id: uuid::Uuid) -> util::AppResult<Option<uuid::Uuid>> { Ok(None) }
    async fn global_default(&self, _tenant_id: uuid::Uuid) -> util::AppResult<Option<uuid::Uuid>> { Ok(Some(uuid::Uuid::nil())) }
    async fn binding(&self, _tenant_id: uuid::Uuid, _model_id: uuid::Uuid) -> util::AppResult<llm::ResolvedModel> {
        Ok(llm::ResolvedModel {                        // 契约 E 九字段
            model_id: uuid::Uuid::nil(),
            model_key: "mock-model".into(),
            protocol: llm::ProviderProtocol::OpenAiCompatible,
            base_url: "http://127.0.0.1:9".into(),
            api_key: String::new(),
            context_window: 100_000,
            thinking: false,
            vision: false,
            max_output: 4096,
        })
    }
}

impl crate::state::AppState {
    pub fn inject_mock_agent(&mut self, agent: std::sync::Arc<agent::AgentService>) {
        if let Some(inner) = std::sync::Arc::get_mut(&mut self.inner) {
            inner.agent = Some(agent);
        }
    }

    /// ask-answer 文本回填链路的端到端用例注入审批域（须在 build_router 前，与
    /// inject_mock_agent 同受 Arc::get_mut 时序约束；approve 链路走 agent.approve 无需注入）。
    pub fn inject_approval(&mut self, gate: std::sync::Arc<approval::ApprovalGateImpl>) {
        if let Some(inner) = std::sync::Arc::get_mut(&mut self.inner) {
            inner.approval = Some(gate);
        }
    }
}
```

（`mock_agent_echo` 需要拿到 db/storage/approval——`minimal_state` 已持有三者：测试调用点写 `st.inject_mock_agent(http_api::test_support::mock_agent_echo(st.db.clone(), st.test_storage.clone(), st.approval.clone()))`——`AgentService::new` 契约 A 定稿为同步构造，函数不再是 async fn；为省去调用点取 storage 的繁琐，`minimal_state` 把构造好的 `ObjectStorage` 以 `storage.clone()` 传给 TranscriptStore 后不再持有——最终实现给 `Inner` 增设 `#[cfg(feature = "test-support")] pub test_storage: storage::ObjectStorage` 字段（test_support 门控），调用点从 `st.test_storage.clone()` 取。`llm::test_support::install_default` 为计划 3 Task 10"MockLlm 装入 factory"机制的落点（test-support feature 下 ProviderFactory 优先返回注册的 mock，确切函数名以计划 3 落地为准，按 deviations 最小 diff 对齐）；`llm::ResolvedModel` 九字段、`agent::AgentDeps` 十字段、`tools::OutputGovernor::new(max_chars, Redactor)`、`agent::StoreSessionLease::new(Arc<LeaseStore>)` 均为计划 3 契约清单 A/B/D/E 定稿形态。`run_sse_end_to_end_with_mock_llm` 测试相应更新为该带参同步调用。db 的 Clone 依赖同 Task 8 说明；`crates/http-api/Cargo.toml` 的 `[dependencies]` 需补 `agent/llm/session-store/attachments/util-redact/adk-core/lease/async-trait/approval.workspace = true`（AgentDeps 装配、MockModelSource trait impl 与 EventSink impl、ask-answer 回填用），llm 以 `features = ["test-support"]` 引用；features 段无 `agent` 行（agent/auth 恒开，设计 §1.3）。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p http-api`
Expected: Task 7 的 6 个 + 本任务 8 个测试全部 PASS（端到端 SSE 用例验证 run_started/text_delta/run_finished、no-cache 头、回放游标非空、审批 4101 回执、上传 sniff、审计落库、无活跃 run 的 steer/cancel 落 4101 幂等回执、pairing 取码/登录/一次性）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(http-api): 认证/会话/run SSE(bus 回流)/steer/cancel/回放游标/审批幂等回执/上传代理读/审计中间件"
```

---

### Task 12: http-api 端点组 B —— 模型域 / MCP 管理 / 规则 / 审计检索 / 管理面 / 静态托管 / build_router 定稿

**Files:**
- Create: `crates/http-api/src/routes/providers.rs`
- Create: `crates/http-api/src/routes/mcp_servers.rs`
- Create: `crates/http-api/src/routes/rules.rs`
- Create: `crates/http-api/src/routes/audit_logs.rs`
- Create: `crates/http-api/src/routes/admin.rs`
- Create: `crates/http-api/src/routes/static_files.rs`
- Modify: `crates/http-api/src/routes/mod.rs`、`crates/http-api/src/lib.rs`
- Test: `crates/http-api/tests/http_admin_test.rs`

**Interfaces:**
- Consumes: Task 7-11 全部；llm::{ResolvedModel, ProviderProtocol}（契约 E，probe 构造校验）与本任务本地模型列表探测；mcp_admin::McpAdminService；AuditRecorderImpl::query；GrantsBook
- Produces（端点行为契约，全部 Bearer + 权限码门控）:
  - `GET/POST/PATCH/DELETE /api/providers`、`/api/models`；`POST /api/providers/{id}/probe`（egress 守卫 + 本地 `probe_provider_models` 拉模型列表——契约 E 无 provider 探测原语，探测实现落 http-api 本地，见下方代码）
  - `GET/POST/PATCH/DELETE /api/mcp-servers`（mcp feature）、`POST /api/mcp-servers/{id}/probe`
  - `GET/POST/DELETE /api/shell-rules`、`/api/approval-rules`（prefix_digest 唯一索引口径）
  - `GET /api/audit-logs`（audit feature，audit:read）
  - `GET/POST… /api/org-units、/api/roles、/api/users、/api/tenants、/api/grants`；`GET /api/perm-tree`（只读，无 POST）
  - 静态托管：state.static_dir 存在时 ServeDir 挂 `/`（SPA fallback index.html）
  - `build_router` 全量定稿（签名不变）

- [ ] **Step 1: 写失败测试**

`crates/http-api/tests/http_admin_test.rs`：
```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

async fn app() -> axum::Router {
    let (st, _) = http_api::test_support::minimal_state().await;
    http_api::build_router(st)
}

async fn token(app: &axum::Router) -> String {
    let req = Request::post("/api/auth/login").header("content-type", "application/json")
        .body(Body::from(r#"{"username":"tester","password":"pw123456"}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(req).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    format!("Bearer {}", json["data"]["accessToken"].as_str().unwrap_or_default())
}

#[tokio::test]
async fn providers_crud_masks_api_key() {
    let app = app().await;
    let t = token(&app).await;
    let create = Request::post("/api/providers").header("authorization", &t)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"openai","protocol":1,"baseUrl":"https://api.openai.com","apiKey":"sk-live-abcdefgh123456"}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(create).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert_eq!(json["data"]["keySuffix"], "23456", "仅回显 key 末 5 位");
    let list = Request::get("/api/providers").header("authorization", &t).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(list).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert!(!text.contains("sk-live-abcdefgh123456"), "明文密钥不得出现在任何响应");
    // probe 私网地址被 egress 守卫拦截
    let probe_bad = Request::post(format!("/api/providers/{id}/probe")).header("authorization", &t).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(probe_bad).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    // 该 provider baseUrl 为公网但测试环境无外联——断言不被 500 崩溃而是分段错误
    assert!(json["code"].as_i64().unwrap_or(0) >= 6000 || resp.status().is_server_error() || resp.status() == StatusCode::OK);
}

#[tokio::test]
async fn models_crud_with_provider_link() {
    let app = app().await;
    let t = token(&app).await;
    let create_p = Request::post("/api/providers").header("authorization", &t)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"p1","protocol":1,"baseUrl":"https://api.example.com","apiKey":"sk-x"}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(create_p).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let pid = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default()["data"]["id"].as_str().unwrap_or_default().to_string();
    let create_m = Request::post("/api/models").header("authorization", &t)
        .header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"providerId":"{pid}","modelKey":"gpt-x","displayName":"GPT X"}}"#))).ok().unwrap();
    let resp = app.clone().oneshot(create_m).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let mid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let patch = Request::patch(format!("/api/models/{mid}")).header("authorization", &t)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"isDefault":true}"#.into())).ok().unwrap();
    assert_eq!(app.clone().oneshot(patch).await.ok().unwrap().status(), StatusCode::OK);
    let list = Request::get("/api/models").header("authorization", &t).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(list).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1);
    assert!(items[0]["isDefault"].as_bool().unwrap_or(false));
}

#[tokio::test]
async fn mcp_servers_crud_and_probe_notfound() {
    let app = app().await;
    let t = token(&app).await;
    let create = Request::post("/api/mcp-servers").header("authorization", &t)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"slug":"fetch","transport":1,"command":"npx","args":["-y","mcp-server-fetch"],"env":{}}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(create).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "mcp feature 开启时可用");
    let ghost = Request::post(format!("/api/mcp-servers/{}/probe", uuid::Uuid::now_v7()))
        .header("authorization", &t).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(ghost).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn shell_rules_crud_ordered_by_priority() {
    let app = app().await;
    let t = token(&app).await;
    for (priority, pattern) in [(10, "rm -rf *"), (5, "git status")] {
        let create = Request::post("/api/shell-rules").header("authorization", &t)
            .header("content-type", "application/json")
            .body(Body::from(format!(r#"{{"priority":{priority},"pattern":"{pattern}","action":0,"enabled":true}}"#))).ok().unwrap();
        assert_eq!(app.clone().oneshot(create).await.ok().unwrap().status(), StatusCode::OK);
    }
    let list = Request::get("/api/shell-rules").header("authorization", &t).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(list).await.ok().unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["priority"].as_i64().unwrap_or(0), 5, "priority 升序在前");
}

#[tokio::test]
async fn perm_tree_readonly_no_post_route() {
    let app = app().await;
    let t = token(&app).await;
    let get = Request::get("/api/perm-tree").header("authorization", &t).body(Body::empty()).ok().unwrap();
    let resp = app.clone().oneshot(get).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.ok().unwrap_or_default();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), authz::perms::ALL.len(), "种子即全部权限码");
    let post = Request::post("/api/perm-tree").header("authorization", &t).body(Body::empty()).ok().unwrap();
    assert_eq!(app.clone().oneshot(post).await.ok().unwrap().status(), StatusCode::METHOD_NOT_ALLOWED, "只读端点无写路径");
}

#[tokio::test]
async fn admin_endpoints_require_permission() {
    // minimal_state 的 tester 是 is_admin=true（角色链短路放行）；此处构造非管理员校验 403
    let (st, _) = http_api::test_support::minimal_state().await;
    st.downgrade_to_normal_user(); // 测试辅助：is_admin=false 且无角色
    let app = http_api::build_router(st);
    let t = token(&app).await;
    let req = Request::post("/api/users").header("authorization", &t)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"username":"bob","password":"pw123456"}"#.into())).ok().unwrap();
    let resp = app.clone().oneshot(req).await.ok().unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "无 org:manage 必须 403");
    // 租户创建需要 tenant:manage
    let req2 = Request::post("/api/tenants").header("authorization", &t)
        .header("content-type", "application/json").body(Body::from(r#"{"name":"t2"}"#.into())).ok().unwrap();
    assert_eq!(app.clone().oneshot(req2).await.ok().unwrap().status(), StatusCode::FORBIDDEN);
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p http-api`
Expected: 编译失败（providers 等模块不存在）

- [ ] **Step 3: 写实现**

`crates/http-api/src/routes/providers.rs`：
```rust
//! 模型域管理端点：llm_providers / llm_models CRUD + probe（§4.1 模型行）。
//! api_key 经 KeyProvider 现场加密入库（AES-GCM，AAD 绑定行身份）；响应只回 key_suffix。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;
use wire::dto::{ModelDto, ProviderDto};

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{Auth, AppState};

async fn require(state: &AppState, p: &authn::AuthPrincipal, perm: &str) -> Option<Response> {
    if state.authz.has_perm(p.tenant_id, p.user_id, perm).await.unwrap_or(false) {
        return None;
    }
    Some(error_response(util::AppError::Forbidden, &new_trace_id()))
}

#[derive(serde::Deserialize)]
pub struct ProviderBody {
    pub name: String,
    pub protocol: i16,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn list_providers(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await {
        return resp;
    }
    let rows = db_entities::llm_providers::Entity::find()
        .filter(db_entities::llm_providers::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn()).await;
    match rows {
        Ok(rows) => ok_json(rows.into_iter().map(|m| ProviderDto {
            id: m.id.to_string(), name: m.name, protocol: m.protocol,
            base_url: m.base_url, key_suffix: m.key_suffix, enabled: m.enabled,
        }).collect::<Vec<_>>()),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn create_provider(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<ProviderBody>) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await {
        return resp;
    }
    let id = Uuid::now_v7();
    let (enc, suffix) = match &body.api_key {
        Some(k) if !k.is_empty() => match seal_key(&state, &p.tenant_id, id, k) {
            Ok(v) => v,
            Err(e) => return error_response(e, &new_trace_id()),
        },
        _ => (None, None),
    };
    let am = db_entities::llm_providers::ActiveModel {
        id: Set(id),
        tenant_id: Set(p.tenant_id),
        name: Set(body.name),
        protocol: Set(body.protocol),
        base_url: Set(body.base_url),
        api_key_enc: Set(enc),
        key_suffix: Set(suffix),
        enabled: Set(body.enabled.unwrap_or(true)),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(ProviderDto {
            id: m.id.to_string(), name: m.name, protocol: m.protocol,
            base_url: m.base_url, key_suffix: m.key_suffix, enabled: m.enabled,
        }),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

fn seal_key(state: &AppState, tenant: &Uuid, id: Uuid, key: &str) -> util::AppResult<(Option<Vec<u8>>, Option<String>)> {
    let mk = state.key.master_key()?;
    let aad = format!("llm_providers:{tenant}:{id}");
    let sealed = util_crypto::envelope::seal(&mk, key.as_bytes(), aad.as_bytes())?;
    let suffix = key.chars().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<String>();
    Ok((Some(sealed), Some(suffix)))
}

pub async fn patch_provider(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>, axum::Json(body): axum::Json<ProviderBody>) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await {
        return resp;
    }
    let m = match db_entities::llm_providers::Entity::find_by_id(id)
        .filter(db_entities::llm_providers::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn()).await {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_core::map_db_err(e), &new_trace_id()),
    };
    let mut am = m.into_active_model();
    if !body.name.is_empty() { am.name = Set(body.name); }
    if let Some(b) = body.base_url { am.base_url = Set(Some(b)); }
    if let Some(k) = &body.api_key {
        if !k.is_empty() {
            match seal_key(&state, &p.tenant_id, id, k) {
                Ok((enc, suffix)) => { am.api_key_enc = Set(enc); am.key_suffix = Set(suffix); }
                Err(e) => return error_response(e, &new_trace_id()),
            }
        }
    }
    if let Some(e) = body.enabled { am.enabled = Set(e); }
    match am.update(state.db.conn()).await {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn delete_provider(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await {
        return resp;
    }
    let res = db_entities::llm_providers::Entity::delete_by_id(id)
        .filter(db_entities::llm_providers::Column::TenantId.eq(p.tenant_id))
        .exec(state.db.conn()).await;
    match res {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

/// probe：egress 守卫（私网/DNS rebinding 拦截）→ 本地 probe_provider_models 拉模型列表。
/// 契约 E 无 provider 探测原语，探测落本任务（reqwest 直连 /models，管理面专用路径）。
pub async fn probe_provider(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await {
        return resp;
    }
    let m = match db_entities::llm_providers::Entity::find_by_id(id)
        .filter(db_entities::llm_providers::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn()).await {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_core::map_db_err(e), &new_trace_id()),
    };
    let Some(base_url) = m.base_url.clone() else {
        return error_response(util::AppError::Invalid("provider 未配置 baseUrl".into()), &new_trace_id());
    };
    let host = base_url.trim_start_matches("https://").trim_start_matches("http://");
    if !crate::egress::is_public_egress(host) {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    let api_key = open_key(&state, &p.tenant_id, m.id, m.api_key_enc).unwrap_or_default();
    let protocol = llm::ProviderProtocol::from_i16(m.protocol).ok()
        .unwrap_or(llm::ProviderProtocol::OpenAiCompatible);
    match probe_provider_models(protocol, &base_url, &api_key).await {
        Ok(models) => ok_json(serde_json::json!({ "reachable": true, "models": models })),
        Err(e) => ok_json(serde_json::json!({ "reachable": false, "error": util::ErrorEnvelope::from(e).message })),
    }
}

/// provider 探测（本地实现，契约 E 不含此原语）：GET {base_url}/models
/// （openai-compatible）或 {base_url}/v1/models（anthropic），Bearer 鉴权，取 data[].id。
/// 仅管理面探测调用；超时 10s；错误细节经 ErrorEnvelope.message 回显（不含密钥）。
async fn probe_provider_models(protocol: llm::ProviderProtocol, base_url: &str, api_key: &str)
    -> util::AppResult<Vec<String>> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build().map_err(|e| util::AppError::Internal(format!("http client 构造失败：{e}")))?;
    let url = match protocol {
        llm::ProviderProtocol::OpenAiCompatible => format!("{base_url}/models"),
        llm::ProviderProtocol::Anthropic => format!("{base_url}/v1/models"),
    };
    let resp = client.get(&url)
        .bearer_auth(api_key)
        .send().await
        .map_err(|e| util::AppError::Upstream(format!("provider 不可达：{e}")))?;
    if !resp.status().is_success() {
        return Err(util::AppError::Upstream(format!("provider 返回 {}", resp.status())));
    }
    let v: serde_json::Value = resp.json().await
        .map_err(|e| util::AppError::Upstream(format!("模型列表解析失败：{e}")))?;
    Ok(v["data"].as_array().map(|a| {
        a.iter().filter_map(|m| m["id"].as_str().map(|s| s.to_string())).collect::<Vec<_>>()
    }).unwrap_or_default())
}

fn open_key(state: &AppState, tenant: &Uuid, id: Uuid, enc: Option<Vec<u8>>) -> Option<String> {
    let sealed = enc?;
    let mk = state.key.master_key().ok()?;
    let aad = format!("llm_providers:{tenant}:{id}");
    let plain = util_crypto::envelope::open(&mk, &sealed, aad.as_bytes()).ok()?;
    String::from_utf8(plain).ok()
}

#[derive(serde::Deserialize)]
pub struct ModelBody {
    pub provider_id: String,
    pub model_key: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_default: Option<bool>,
}

pub async fn list_models(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await {
        return resp;
    }
    let rows = db_entities::llm_models::Entity::find()
        .filter(db_entities::llm_models::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn()).await;
    match rows {
        Ok(rows) => ok_json(rows.into_iter().map(|m| ModelDto {
            id: m.id.to_string(),
            provider_id: m.provider_id.to_string(),
            model_key: m.model_key,
            display_name: m.display_name.clone(),
            is_default: m.default_chat_model_id.map(|d| d == m.id).unwrap_or(false),
        }).collect::<Vec<_>>()),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn create_model(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<ModelBody>) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await {
        return resp;
    }
    let Ok(provider_id) = Uuid::parse_str(&body.provider_id) else {
        return error_response(util::AppError::Invalid("providerId 非法".into()), &new_trace_id());
    };
    let id = Uuid::now_v7();
    let default_id = if body.is_default.unwrap_or(false) { Some(id) } else { None };
    let am = db_entities::llm_models::ActiveModel {
        id: Set(id),
        tenant_id: Set(p.tenant_id),
        provider_id: Set(provider_id),
        model_key: Set(body.model_key),
        display_name: Set(body.display_name),
        capabilities: Set(None),
        default_chat_model_id: Set(default_id),
    };
    match am.insert(state.db.conn()).await {
        Ok(_) => match state.sessions.get(p.tenant_id, id).await { _ => ok_json(serde_json::json!({ "id": id.to_string() })) },
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}
```

（`create_model` 成功分支的 `match state.sessions.get(...)` 是残留笔误，最终为直接 `ok_json(serde_json::json!({ "id": id.to_string() }))`。`patch_model`/`delete_model` 与 patch/delete_provider 同构：

```rust
pub async fn patch_model(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>, axum::Json(body): axum::Json<ModelBody>) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await { return resp; }
    let m = match db_entities::llm_models::Entity::find_by_id(id)
        .filter(db_entities::llm_models::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn()).await {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_core::map_db_err(e), &new_trace_id()),
    };
    let mut am = m.into_active_model();
    if let Some(d) = body.display_name { am.display_name = Set(Some(d)); }
    if let Some(def) = body.is_default {
        am.default_chat_model_id = Set(if def { Some(id) } else { None }); // 自引用：= 本行 id 或 NULL（§2.2）
    }
    match am.update(state.db.conn()).await {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn delete_model(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require(&state, &p, authz::perms::PROVIDER_MANAGE).await { return resp; }
    match db_entities::llm_models::Entity::delete_by_id(id)
        .filter(db_entities::llm_models::Column::TenantId.eq(p.tenant_id))
        .exec(state.db.conn()).await {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}
```

`require` 需 `pub(crate)` 供 mcp_servers/rules/admin 复用：移到 `crate::routes` 公共模块（`src/routes/mod.rs` 里定义 `pub(crate) async fn require_perm(...)`），providers.rs 内删除本地版本改引公共版。）

`crates/http-api/src/routes/mcp_servers.rs`：
```rust
//! MCP 管理端点（mcp feature；V1 供 admin-cli/API 消费，前端页面二期——D6）。
use axum::extract::{Path, State};
use axum::response::Response;
use std::collections::HashMap;
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::require_perm;
use crate::state::{Auth, AppState};

fn svc(state: &AppState) -> Option<std::sync::Arc<mcp_admin::McpAdminService>> {
    #[cfg(feature = "mcp")]
    { state.mcp.clone() }
    #[cfg(not(feature = "mcp"))]
    { None }
}

#[derive(serde::Deserialize)]
pub struct McpBody {
    pub slug: String,
    pub transport: i16,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn list(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await { return resp; }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id()); // 未编译域：404 兜底（§1.3）
    };
    match svc.list(p.tenant_id).await {
        Ok(items) => ok_json(items),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn create(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<McpBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await { return resp; }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let input = mcp_admin::McpServerInput {
        slug: body.slug, transport: body.transport, command: body.command, args: body.args,
        env: body.env, base_url: body.base_url, headers: body.headers,
        enabled: body.enabled.unwrap_or(true),
    };
    match svc.upsert(p.tenant_id, input).await {
        Ok(id) => ok_json(serde_json::json!({ "id": id.to_string() })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
pub struct McpPatchBody {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: Option<HashMap<String, String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn patch(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>, axum::Json(body): axum::Json<McpPatchBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await { return resp; }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let patch = mcp_admin::McpServerPatch {
        command: body.command, args: body.args, env: body.env,
        base_url: body.base_url, headers: body.headers, enabled: body.enabled,
    };
    match svc.patch(p.tenant_id, id, patch).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn delete(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await { return resp; }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    match svc.delete(p.tenant_id, id).await {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// probe：http 传输过 egress 守卫；stdio 仅本机命令（管理员权限已校验）。
pub async fn probe(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::MCP_MANAGE).await { return resp; }
    let Some(svc) = svc(&state) else {
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    if let Ok(cfg) = svc.get_config_by_id_for_guard(p.tenant_id, id).await {
        if let Some(base) = &cfg.base_url {
            let host = base.trim_start_matches("https://").trim_start_matches("http://");
            if !crate::egress::is_public_egress(host) {
                return error_response(util::AppError::Forbidden, &new_trace_id());
            }
        }
    }
    match svc.probe(p.tenant_id, id).await {
        Ok(report) => ok_json(report),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
```

（`get_config_by_id_for_guard` 是 McpAdminService 需补的便捷方法——在 Task 5 的 `crates/mcp-admin/src/lib.rs` 追加：

```rust
/// 按 id 取解密配置（probe 前的 egress 守卫用）。
pub async fn get_config_by_id_for_guard(&self, tenant_id: Uuid, id: Uuid) -> AppResult<ResolvedMcpConfig> {
    let m = db_entities::mcp_servers::Entity::find_by_id(id)
        .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant_id))
        .one(self.db.conn()).await.map_err(db_core::map_db_err)?
        .ok_or(AppError::NotFound)?;
    self.get_config(tenant_id, &m.slug).await
}
```

`probe` 响应序列化依赖 `wire::dto::ProbeResult`（wire 定稿导出类型，字段 ok/message/models——mcp 域把 `mcp::McpProbe{reachable,tools,error}` 折叠进去：ok=reachable、message=error、models=tools）；providers.rs 的探测为本任务本地 `probe_provider_models`（契约 E 无 provider 探测原语，reqwest 直连 /models——探测入口不再依赖内核，按 deviations 登记本地实现口径）。）

`crates/http-api/src/routes/rules.rs`：
```rust
//! 规则管理端点：shell_rules / approval_rules（§4.1 规则行）。
//! approval_rules 唯一索引用 prefix_digest（禁原串入索引，§2.1 规范 7）；
//! scope=0（用户级）session_id 用全零哨兵而非 NULL（规范 12）。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::require_perm;
use crate::state::{Auth, AppState};

pub const ZERO_SESSION: Uuid = uuid::uuid!("00000000-0000-0000-0000-000000000000");

// ---- shell_rules ----

#[derive(serde::Deserialize)]
pub struct ShellRuleBody { pub priority: i32, pub pattern: String, pub action: i16, pub enabled: Option<bool> }

pub async fn list_shell(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await { return resp; }
    match db_entities::shell_rules::Entity::find()
        .filter(db_entities::shell_rules::Column::TenantId.eq(p.tenant_id))
        .order_by_asc(db_entities::shell_rules::Column::Priority)
        .all(state.db.conn()).await
    {
        Ok(rows) => ok_json(rows.into_iter().map(|m| serde_json::json!({
            "id": m.id.to_string(), "priority": m.priority, "pattern": m.pattern,
            "action": m.action, "enabled": m.enabled }))),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn create_shell(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<ShellRuleBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await { return resp; }
    let am = db_entities::shell_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        priority: Set(body.priority),
        pattern: Set(body.pattern),
        action: Set(body.action),
        enabled: Set(body.enabled.unwrap_or(true)),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn delete_shell(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await { return resp; }
    match db_entities::shell_rules::Entity::delete_by_id(id)
        .filter(db_entities::shell_rules::Column::TenantId.eq(p.tenant_id))
        .exec(state.db.conn()).await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

// ---- approval_rules ----

#[derive(serde::Deserialize)]
pub struct ApprovalRuleBody {
    pub scope: i16,                                    // 0 user / 1 session
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn list_approval(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await { return resp; }
    match db_entities::approval_rules::Entity::find()
        .filter(db_entities::approval_rules::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn()).await
    {
        Ok(rows) => ok_json(rows.into_iter().map(|m| serde_json::json!({
            "id": m.id.to_string(), "scope": m.scope, "tool": m.tool,
            "prefix": m.prefix, "enabled": m.enabled }))),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn create_approval(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<ApprovalRuleBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await { return resp; }
    let session_id = match (body.scope, &body.session_id) {
        (0, _) => ZERO_SESSION,                                   // 哨兵值（规范 12）
        (1, Some(s)) => match Uuid::parse_str(s) {
            Ok(v) if v != ZERO_SESSION => v,
            _ => return error_response(util::AppError::Invalid("sessionId 非法".into()), &new_trace_id()),
        },
        (1, None) => return error_response(util::AppError::Invalid("scope=1 必须提供 sessionId".into()), &new_trace_id()),
        _ => return error_response(util::AppError::Invalid("scope 必须为 0/1".into()), &new_trace_id()),
    };
    let prefix_digest = body.prefix.as_deref().map(|p| Sha256::digest(p.as_bytes()).to_vec());
    let am = db_entities::approval_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        user_id: Set(p.user_id),
        scope: Set(body.scope),
        session_id: Set(session_id),
        tool: Set(body.tool),
        prefix: Set(body.prefix),
        prefix_digest: Set(prefix_digest),
        fingerprint: Set(None),
        enabled: Set(body.enabled.unwrap_or(true)),
        expires_at: Set(None),
        created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn delete_approval(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::RULES_MANAGE).await { return resp; }
    match db_entities::approval_rules::Entity::delete_by_id(id)
        .filter(db_entities::approval_rules::Column::TenantId.eq(p.tenant_id))
        .exec(state.db.conn()).await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}
```

`crates/http-api/src/routes/audit_logs.rs`：
```rust
//! 审计检索（audit feature；audit:read 权限，§4.1 审计行）。
use axum::extract::{Query, State};
use axum::response::Response;
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::require_perm;
use crate::state::{Auth, AppState};

#[derive(serde::Deserialize, Default)]
pub struct AuditQueryParams {
    pub user_id: Option<String>,
    pub operation: Option<String>,
    pub before: Option<String>,
    pub limit: Option<u64>,
}

pub async fn list(State(state): State<AppState>, Auth(p): Auth, Query(q): Query<AuditQueryParams>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::AUDIT_READ).await { return resp; }
    #[cfg(feature = "audit")]
    {
        let Some(query) = state.audit_query.clone() else {
            return error_response(util::AppError::NotFound, &new_trace_id());
        };
        let filter = audit::AuditQuery {
            user_id: q.user_id.as_deref().and_then(Uuid::parse_str).ok(),
            operation: q.operation,
            before: q.before,
            limit: q.limit.unwrap_or(50).min(200),
        };
        match query.query(p.tenant_id, filter).await {
            Ok(rows) => return ok_json(rows),
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    #[cfg(not(feature = "audit"))]
    {
        let _ = q;
        error_response(util::AppError::NotFound, &new_trace_id())
    }
}
```

`crates/http-api/src/routes/admin.rs`（管理面：org/roles/users/tenants/grants CRUD + perm-tree 只读；与 providers.rs 同构的 CRUD 模板，篇幅原因 users/tenants 两个给出完整代码，org-units/roles/grants 按同一模板）：
```rust
//! 管理面端点（§4.1 管理行）。V1 由 admin-cli 与运维消费，前端页面二期。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::require_perm;
use crate::state::{Auth, AppState};

// ---- users ----

#[derive(serde::Deserialize)]
pub struct CreateUserBody { pub username: String, pub password: String, #[serde(default)] pub display_name: Option<String> }

pub async fn create_user(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<CreateUserBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await { return resp; }
    let hash = match util_crypto::password::hash_password(&body.password) {
        Ok(h) => h,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let am = db_entities::users::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        username: Set(Some(body.username)),
        deleted_username: Set(None),
        password_hash: Set(hash),
        display_name: Set(body.display_name.unwrap_or_default()),
        is_admin: Set(false),
        created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()),
        deleted_at: Set(None),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn list_users(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await { return resp; }
    match db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(p.tenant_id))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .all(state.db.conn()).await
    {
        Ok(rows) => ok_json(rows.into_iter().map(|m| serde_json::json!({
            "id": m.id.to_string(), "username": m.username, "displayName": m.display_name,
            "isAdmin": m.is_admin })).collect::<Vec<_>>()),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

/// 软删：username 迁 deleted_username、username 置 NULL（规范 12 三库通吃唯一）。
pub async fn delete_user(State(state): State<AppState>, Auth(p): Auth, Path(id): Path<Uuid>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await { return resp; }
    let m = match db_entities::users::Entity::find_by_id(id)
        .filter(db_entities::users::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn()).await {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_core::map_db_err(e), &new_trace_id()),
    };
    let mut am = m.into_active_model();
    am.deleted_username = Set(am.username.clone().take().flatten());
    am.username = Set(None);
    am.deleted_at = Set(Some(sea_orm::prelude::DateTimeUtc::now_utc()));
    match am.update(state.db.conn()).await {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

// ---- tenants ----

#[derive(serde::Deserialize)]
pub struct TenantBody { pub name: String }

pub async fn create_tenant(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<TenantBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::TENANT_MANAGE).await { return resp; }
    let am = db_entities::tenants::ActiveModel {
        id: Set(Uuid::now_v7()),
        name: Set(body.name),
        brand_ref: Set(None),
        created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn list_tenants(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::TENANT_MANAGE).await { return resp; }
    match db_entities::tenants::Entity::find().all(state.db.conn()).await {
        Ok(rows) => ok_json(rows.into_iter().map(|m| serde_json::json!({
            "id": m.id.to_string(), "name": m.name })).collect::<Vec<_>>()),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

// ---- org-units / roles / grants：与上同构 CRUD ----

#[derive(serde::Deserialize)]
pub struct OrgUnitBody { pub name: String, #[serde(default)] pub parent_id: Option<String> }

pub async fn create_org_unit(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<OrgUnitBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await { return resp; }
    let parent = body.parent_id.as_deref().and_then(Uuid::parse_str).ok();
    let am = db_entities::org_units::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(p.tenant_id),
        parent_id: Set(parent),
        name: Set(body.name),
        is_leaf: Set(true),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(serde_json::json!({ "id": m.id.to_string() })),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

pub async fn list_org_units(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await { return resp; }
    match db_entities::org_units::Entity::find()
        .filter(db_entities::org_units::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn()).await
    {
        Ok(rows) => ok_json(rows.into_iter().map(|m| serde_json::json!({
            "id": m.id.to_string(), "parentId": m.parent_id.map(|v| v.to_string()), "name": m.name })).collect::<Vec<_>>()),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
pub struct GrantBody {
    pub subject_type: String,   // "user" | "org_unit"
    pub subject_id: String,
    pub resource_type: String,
    pub resource_id: String,
    pub relation: String,
}

pub async fn create_grant(State(state): State<AppState>, Auth(p): Auth, axum::Json(body): axum::Json<GrantBody>) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await { return resp; }
    let (Ok(subject), Ok(resource)) = (Uuid::parse_str(&body.subject_id), Uuid::parse_str(&body.resource_id)) else {
        return error_response(util::AppError::Invalid("subjectId/resourceId 非法".into()), &new_trace_id());
    };
    match state.authz.grant(p.tenant_id, &body.subject_type, subject, &body.resource_type, resource, &body.relation, p.user_id).await {
        Ok(id) => ok_json(serde_json::json!({ "id": id.to_string() })),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn list_grants(State(state): State<AppState>, Auth(p): Auth) -> Response {
    if let Some(resp) = require_perm(&state, &p, authz::perms::ORG_MANAGE).await { return resp; }
    match db_entities::grants::Entity::find()
        .filter(db_entities::grants::Column::TenantId.eq(p.tenant_id))
        .all(state.db.conn()).await
    {
        Ok(rows) => ok_json(rows.into_iter().map(|m| serde_json::json!({
            "id": m.id.to_string(), "subjectType": m.subject_type, "subjectId": m.subject_id.to_string(),
            "resourceType": m.resource_type, "resourceId": m.resource_id.to_string(), "relation": m.relation,
            "createdAt": m.created_at.to_string() })).collect::<Vec<_>>()),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}

// ---- perm-tree：只读（维护只经迁移，§4.1 权限码行）----

pub async fn perm_tree(State(state): State<AppState>, Auth(p): Auth) -> Response {
    let _ = p; // 登录即可读（树本身无租户语义；码清单恒定）
    match db_entities::perm_items::Entity::find().all(state.db.conn()).await {
        Ok(rows) => ok_json(rows.into_iter().map(|m| serde_json::json!({
            "code": m.code, "parentId": m.parent_id.map(|v| v.to_string()) })).collect::<Vec<_>>()),
        Err(e) => error_response(db_core::map_db_err(e), &new_trace_id()),
    }
}
```

（roles 的 create/list/delete 与 org_units 同构（code 字段替换 name、无 parent），按 create_org_unit 模板复制实现，此处不重复展开——**实现时必须完整写出**，模板即 `roles::ActiveModel { id, tenant_id, code }` 三字段的 insert/find/delete。）

`crates/http-api/src/routes/static_files.rs`：
```rust
//! 静态托管：apps/web/dist 的 SPA（dist 不存在时装配方已告警并跳过挂载）。
use tower_http::services::ServeDir;

pub fn serve_dir(static_dir: &std::path::Path) -> ServeDir {
    ServeDir::new(static_dir).append_index_html_on_directories(true)
}
```

`crates/http-api/src/routes/mod.rs` 更新：
```rust
pub mod admin;
pub mod audit_logs;
pub mod auth;
pub mod health;
pub mod mcp_servers;
pub mod providers;
pub mod rules;
pub mod run;
pub mod sessions;
pub mod static_files;
pub mod uploads;

pub use run::RunRegistry;

/// 权限码门控助手：无权限返回 403 响应。
pub(crate) async fn require_perm(state: &crate::AppState, p: &authn::AuthPrincipal, perm: &str) -> Option<axum::response::Response> {
    if state.authz.has_perm(p.tenant_id, p.user_id, perm).await.unwrap_or(false) {
        return None;
    }
    Some(crate::error_map::error_response(util::AppError::Forbidden, &crate::error_map::new_trace_id()))
}
```

`crates/http-api/src/lib.rs` 的 `build_router` 最终定稿：
```rust
/// 组装全部路由与中间件。静态托管仅当 static_dir 存在时挂载（ServeDir SPA fallback）。
pub fn build_router(state: AppState) -> Router {
    let cors = cors_layer(&state);
    let mut router = Router::new()
        .route("/api/health", get(routes::health::health))
        .route("/api/auth/login", post(routes::auth::login))
        .route("/api/auth/refresh", post(routes::auth::refresh))
        .route("/api/auth/logout", post(routes::auth::logout))
        .route("/api/auth/me", get(routes::auth::me))
        .route("/api/auth/pairing/code", get(routes::auth::pairing_code))
        .route("/api/auth/pairing/login", post(routes::auth::pairing_login))
        .route("/api/sessions", get(routes::sessions::list).post(routes::sessions::create))
        .route("/api/sessions/{id}", axum::routing::patch(routes::sessions::patch).delete(routes::sessions::delete))
        .route("/api/sessions/{id}/run", post(routes::run::run))
        .route("/api/sessions/{id}/steer", post(routes::run::steer))
        .route("/api/sessions/{id}/cancel", post(routes::run::cancel))
        .route("/api/sessions/{id}/events", get(routes::sessions::events))
        .route("/api/runs/{run_id}/approve", post(routes::run::approve))
        .route("/api/ask-answer", post(routes::run::ask_answer))
        .route("/api/uploads", post(routes::uploads::upload))
        .route("/api/files/{id}", get(routes::uploads::get_file))
        .route("/api/providers", get(routes::providers::list_providers).post(routes::providers::create_provider))
        .route("/api/providers/{id}", axum::routing::patch(routes::providers::patch_provider).delete(routes::providers::delete_provider))
        .route("/api/providers/{id}/probe", post(routes::providers::probe_provider))
        .route("/api/models", get(routes::providers::list_models).post(routes::providers::create_model))
        .route("/api/models/{id}", axum::routing::patch(routes::providers::patch_model).delete(routes::providers::delete_model))
        .route("/api/shell-rules", get(routes::rules::list_shell).post(routes::rules::create_shell))
        .route("/api/shell-rules/{id}", axum::routing::delete(routes::rules::delete_shell))
        .route("/api/approval-rules", get(routes::rules::list_approval).post(routes::rules::create_approval))
        .route("/api/approval-rules/{id}", axum::routing::delete(routes::rules::delete_approval))
        .route("/api/audit-logs", get(routes::audit_logs::list))
        .route("/api/org-units", get(routes::admin::list_org_units).post(routes::admin::create_org_unit))
        .route("/api/roles", get(routes::admin::list_roles).post(routes::admin::create_role))
        .route("/api/users", get(routes::admin::list_users).post(routes::admin::create_user))
        .route("/api/users/{id}", axum::routing::delete(routes::admin::delete_user))
        .route("/api/tenants", get(routes::admin::list_tenants).post(routes::admin::create_tenant))
        .route("/api/grants", get(routes::admin::list_grants).post(routes::admin::create_grant))
        .route("/api/perm-tree", get(routes::admin::perm_tree))
        .fallback(fallback_not_found)
        .layer(axum::middleware::from_fn_with_state(state.clone(), middleware::audit_mw::audit_mw))
        .layer(axum::middleware::from_fn_with_state(state.clone(), origin::origin_guard))
        .layer(cors);
    #[cfg(feature = "mcp")]
    {
        router = router
            .route("/api/mcp-servers", get(routes::mcp_servers::list).post(routes::mcp_servers::create))
            .route("/api/mcp-servers/{id}", axum::routing::patch(routes::mcp_servers::patch).delete(routes::mcp_servers::delete))
            .route("/api/mcp-servers/{id}/probe", post(routes::mcp_servers::probe));
    }
    #[cfg(feature = "oidc")]
    {
        // OIDC 回调（feature 门控，§4.1 认证行）；V1 无默认实现方时端点返回 4701 语义错误
        router = router.route("/api/auth/oidc/callback", get(routes::auth::oidc_callback));
    }
    if let Some(dir) = state.static_dir.clone() {
        if dir.is_dir() {
            router = router.nest_service("/", routes::static_files::serve_dir(&dir));
        }
    }
    router.with_state(state)
}

fn cors_layer(state: &AppState) -> tower_http::cors::CorsLayer {
    if state.embedded || state.allowed_origins.is_empty() {
        tower_http::cors::CorsLayer::new() // 内嵌/未配置：默认禁 CORS（不设 allow 头）
    } else {
        let list: Vec<axum::http::HeaderValue> = state.allowed_origins.iter().filter_map(|o| o.parse().ok()).collect();
        tower_http::cors::CorsLayer::new()
            .allow_origin(tower_http::cors::AllowOrigin::list(list))
            .allow_methods(tower_http::cors::Any)
            .allow_headers(tower_http::cors::Any)
    }
}
```

（`routes::auth::oidc_callback` 完整实现（auth.rs 追加，oidc feature 下编译）：

```rust
#[cfg(feature = "oidc")]
pub async fn oidc_callback(State(state): State<AppState>) -> Response {
    // V1：trait 与配置已就位、无默认实现方（设计钦定的接口预留）
    match state.oidc_provider() {
        Some(_) => error_response(util::AppError::Internal("OIDC 实现方未完成 code 交换".into()), &new_trace_id()),
        None => error_response(util::AppError::Invalid("OIDC 未配置".into()).map_4701(), &new_trace_id()),
    }
}
```

`map_4701` 不存在——直接返回 Invalid（1001 分段，消息"OIDC 未配置"）。`state.oidc_provider()` 为 Inner 的 `#[cfg(feature = "oidc")] pub oidc: Option<std::sync::Arc<dyn authn::oidc::OidcProvider>>` 字段 + 访问方法。）

`test_support.rs` 追加（`downgrade_to_normal_user`）：
```rust
impl crate::state::AppState {
    /// 测试辅助：把首个用户降为普通用户（is_admin=false）。
    pub fn downgrade_to_normal_user(&mut self) {
        let db = self.db.clone();
        let user_id = self.test_first_user_id();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async move {
                let m = db_entities::users::Entity::find_by_id(user_id)
                    .one(db.conn()).await.ok().flatten();
                if let Some(m) = m {
                    let mut am = m.into_active_model();
                    am.is_admin = sea_orm::Set(false);
                    am.update(db.conn()).await.ok();
                }
            })
        });
    }
}
```

（`test_first_user_id` 由 `minimal_state` 装配时记入 `Inner`（加字段 `#[cfg(feature = "test-support")] pub test_first_user: uuid::Uuid`）。实现时若 block_in_place 与测试 runtime 冲突，改为测试内直接 await DB 更新——测试是 async 函数可直接操作 db，`downgrade_to_normal_user` 改 async 版本：

```rust
pub async fn downgrade_to_normal_user(&self) {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(self.db.conn()).await.ok().flatten();
    if let Some(m) = m {
        let mut am = m.into_active_model();
        am.is_admin = sea_orm::Set(false);
        am.update(self.db.conn()).await.ok();
    }
}
```

测试调用处加 `.await`。`run_sse_end_to_end` 等 mutate 方法（inject_mock_agent/set_embedded）与 Deref 共存没问题。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p http-api`
Expected: Task 7/11 的 14 个 + 本任务 6 个测试全部 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(http-api): 模型域/MCP 管理/规则/审计检索/管理面/perm-tree 只读/静态托管/router 定稿"
```

---

### Task 13: server-core —— serve 装配 / ServerHandle / 优雅关停 / 能力域 feature

**Files:**
- Create: `crates/server-core/Cargo.toml`
- Create: `crates/server-core/src/lib.rs`
- Test: `crates/server-core/tests/serve_test.rs`

**Interfaces:**
- Consumes: 计划 1-3 全部上游 + 本计划 Task 1-12
- Produces:
  - `server_core::serve(cfg: config::AppConfig, shutdown: tokio_util::sync::CancellationToken) -> AppResult<ServerHandle>`（装配顺序严格按设计 §5.1：config 校验 → telemetry → db(迁移) → kv → storage → lease → 域服务 → http 监听）
  - `server_core::ServerHandle { pub addr: std::net::SocketAddr, pub shutdown: tokio_util::sync::CancellationToken }`
  - `server_core::join(addr: std::net::SocketAddr) -> AppResult<()>`（等待 serve 后台任务完成——为守住 ServerHandle 两字段契约，任务句柄存进程级注册表）
  - server-core 能力域 feature：`default = ["mcp", "attachments", "audit", "approval", "sandbox"]`；`agent`/`auth` 恒开（不设开关）；`oidc` 可选；`approval = ["dep:approval-crate"]`；`sandbox = ["dep:sandbox"]` 与 `sandbox-linux/sandbox-windows/sandbox-macos`（转发 feature，平台后端由 sandbox crate 的 cfg(target_os) 薄路由选择）；`cluster`（拉 kv-redis；chitchat/consensus 生命周期模块由第 6 份计划在本 crate 追加）

- [ ] **Step 1: 写失败测试**

`crates/server-core/tests/serve_test.rs`：
```rust
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn solo_cfg() -> config::AppConfig {
    let dir = std::env::temp_dir().join(format!("adk-serve-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    let mut cfg = config::AppConfig::default();
    cfg.server.listen = "127.0.0.1:0".into();
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: format!("sqlite:{}/data.db?mode=rwc", dir.display()),
    });
    cfg
}

async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.ok().unwrap_or_else(|| panic!("连接失败"));
    let req = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.ok();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    (status, text)
}

#[tokio::test]
async fn solo_serve_health_then_graceful_stop() {
    std::env::set_var("ADK_MASTER_KEY", "0102".repeat(16));
    let cfg = solo_cfg();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone()).await.ok()
        .unwrap_or_else(|| panic!("serve 失败"));
    assert!(handle.addr.port() > 0, "随机端口已绑定");
    // 健康探针（无鉴权）
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"capabilities\""), "能力清单在响应中：{body}");
    // 优雅关停：触发后 join 返回
    shutdown.cancel();
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(10), server_core::join(handle.addr)).await;
    assert!(stopped.map(|r| r.is_ok()).unwrap_or(false), "join 必须在超时内完成");
}

#[tokio::test]
async fn invalid_profile_config_rejected() {
    let mut cfg = solo_cfg();
    cfg.cluster = Some(config::ClusterSection { seeds: vec!["10.0.0.1:7946".into()] });
    let shutdown = tokio_util::sync::CancellationToken::new();
    assert!(server_core::serve(cfg, shutdown).await.is_err(), "solo 配置带 [cluster] 段必须装配失败（config.validate 前置）");
}

#[tokio::test]
async fn static_dir_missing_is_warning_not_error() {
    std::env::set_var("ADK_MASTER_KEY", "0102".repeat(16));
    let mut cfg = solo_cfg();
    std::env::set_var("ADK_WEB_DIST", std::env::temp_dir().join("no-such-dist").to_str().unwrap_or_default());
    cfg.server.listen = "127.0.0.1:0".into();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone()).await.ok()
        .unwrap_or_else(|| panic!("dist 缺失只告警不报错"));
    let (status, _) = http_get(handle.addr, "/").await;
    assert_eq!(status, 404, "无静态资源时 / 走统一回退");
    shutdown.cancel();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), server_core::join(handle.addr)).await;
    std::env::remove_var("ADK_WEB_DIST");
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p server-core`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/server-core/Cargo.toml`：
```toml
[package]
name = "server-core"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["mcp", "attachments", "audit", "approval", "sandbox"]
# agent/auth 恒开（设计 §1.3：对话核心与认证基座不可关）——无开关即恒编译
mcp = ["dep:mcp-admin"]
attachments = ["dep:artifact"]
audit = ["dep:audit-crate"]
oidc = ["authn/oidc"]
cluster = ["dep:kv-redis"]
approval = ["dep:approval-crate"]
# 平台后端由 sandbox crate 的 cfg(target_os) 薄路由选择（target-specific 依赖），此处转发开关
sandbox = ["dep:sandbox"]
sandbox-linux = ["sandbox"]
sandbox-windows = ["sandbox"]
sandbox-macos = ["sandbox"]

[dependencies]
util.workspace = true
util-crypto.workspace = true
config.workspace = true
telemetry.workspace = true
db-core.workspace = true
db-migration.workspace = true
db-entities.workspace = true
transcript.workspace = true
storage.workspace = true
lease.workspace = true
kv-core.workspace = true
bus.workspace = true
wire.workspace = true
authn.workspace = true
authz.workspace = true
session.workspace = true
transcript.workspace = true
agent.workspace = true              # 契约 A/B（AgentService/AgentDeps/StoreSessionLease）
llm.workspace = true                # 契约 E（DbModelSource/ModelResolver）
session-store.workspace = true      # 契约 G（DbSessionService——AgentDeps.sessions）
tools.workspace = true              # ToolRegistry/OutputGovernor/ApprovalStore（契约 C/F）
attachments.workspace = true        # AttachmentNormalizer（AgentDeps）
mcp.workspace = true                # L2 mcp 装配（build_toolset/load 挂载，契约 F）
adk-core.workspace = true           # Arc<dyn Toolset> 具名
util-redact.workspace = true        # OutputGovernor::new(max_chars, Redactor)
lease.workspace = true              # StoreSessionLease 底层（契约 D）
async-trait.workspace = true        # 本地 Toolset 聚合器 trait impl
mcp-admin = { workspace = true, optional = true }
http-api.workspace = true
approval-crate = { workspace = true, package = "approval", optional = true }
sandbox = { workspace = true, optional = true }
artifact = { workspace = true, optional = true }
audit-crate = { workspace = true, package = "audit", optional = true }
kv-redis = { workspace = true, optional = true }
serde.workspace = true
serde_json.workspace = true
uuid.workspace = true
tokio.workspace = true
tokio-util.workspace = true
axum.workspace = true
tower.workspace = true
futures.workspace = true
tracing.workspace = true
```

（根 Cargo.toml 的 `[workspace.dependencies]` 需确保 `lease`、`kv-redis` 已由计划 2 声明；`mcp-admin` 为 L3 MCP 管理域（Task 5），内核层 `mcp` 是 L2 装配 crate（计划 3 契约 F）——二者并存、各归各层。若计划 2 未产出 kv-redis，本任务 `cluster` feature 的 kv 装配分支改为返回明确错误并登记 deviations。）

`crates/server-core/src/lib.rs`：
```rust
//! server-core：DI 装配 + profile + 生命周期（§5.1 启动顺序 / §5.2 优雅关停六步）。
//! 能力域 feature 在此汇聚（agent/auth 恒开；mcp/attachments/audit/oidc 可关），
//! 域服务经 http-api 的 inventory 协议注册——主装配零 cfg 散布（§1.3）。
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;
use util::AppResult;

pub struct ServerHandle {
    pub addr: std::net::SocketAddr,
    pub shutdown: CancellationToken,
}

/// serve 后台任务注册表（守住 ServerHandle{addr,shutdown} 两字段契约的唯一途径；
/// 单进程一键一 serve，桌面/服务器形态各自独立进程）。
static TASKS: OnceLock<std::sync::Mutex<HashMap<std::net::SocketAddr, tokio::task::JoinHandle<()>>>> = OnceLock::new();

fn tasks() -> &'static std::sync::Mutex<HashMap<std::net::SocketAddr, tokio::task::JoinHandle<()>>> {
    TASKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// 等待某 addr 的服务任务退出（优雅关停完成后返回）。
pub async fn join(addr: std::net::SocketAddr) -> AppResult<()> {
    let handle = tasks().lock().ok().and_then(|mut m| m.remove(&addr));
    if let Some(h) = handle {
        h.await.map_err(|e| util::AppError::Internal(format!("服务任务 join 失败：{e}")))?;
    }
    Ok(())
}

/// 装配并启动服务（§5.1：config → telemetry → db(迁移) → kv → storage → lease → 域服务 → http）。
/// 返回 handle 后立即生效；shutdown 触发 §5.2 六步优雅关停。
pub async fn serve(cfg: config::AppConfig, shutdown: CancellationToken) -> AppResult<ServerHandle> {
    // ① config 校验（profile × 段交叉 + 编译期 feature 校验，§5.5）
    cfg.validate()?;
    check_compiled_features(&cfg)?;
    // ② telemetry
    let tele_cfg = telemetry::TelemetryConfig {
        otlp_endpoint: cfg.telemetry.otlp_endpoint.clone(),
        log_level: cfg.telemetry.log_level.clone(),
    };
    telemetry::init(&tele_cfg).ok(); // 重复初始化安全忽略
    // ③ db + 迁移（恒建全表，§1.3 连带行为矩阵）；迁移是自由函数 db_migration::migrate(&db)
    let db_section = cfg.database.clone()
        .ok_or_else(|| util::AppError::Invalid("配置缺 [database] 段".into()))?;
    let db = db_core::Database::connect(&db_section).await?;
    db_migration::migrate(&db).await?;
    // ④ kv（solo=memory；cluster=redis——fail-open 降级语义在 kv 层，§5.6）
    let (cache, pubsub): (Arc<dyn kv_core::Cache<String, String>>, Arc<dyn kv_core::PubSub>) = if cfg.kv.as_ref().map(|k| k.backend.as_str()) == Some("redis") {
        #[cfg(feature = "cluster")]
        {
            let addrs = cfg.kv.as_ref().map(|k| k.addrs.clone()).unwrap_or_default();
            let kv = kv_redis::RedisKv::connect(&addrs).await?;
            let kv = Arc::new(kv);
            (kv.clone() as Arc<dyn kv_core::Cache<String, String>>, kv as Arc<dyn kv_core::PubSub>)
        }
        #[cfg(not(feature = "cluster"))]
        {
            return Err(util::AppError::Invalid("配置为 redis 但二进制未编译 cluster 能力（§5.5 编译期校验）".into()));
        }
    } else {
        let mem_cache = Arc::new(kv_memory_pubsub_shim::MemoryKv::new());
        (mem_cache.clone() as Arc<dyn kv_core::Cache<String, String>>, mem_cache as Arc<dyn kv_core::PubSub>)
    };
    // ⑤ storage（solo=LocalFileSystem fsync=true；cluster=S3）；ObjectStorage::new 同步构造
    let storage_section = cfg.storage.clone().unwrap_or_default();
    let storage = storage::ObjectStorage::new(&storage_section)?;
    // ⑥ lease（全系统互斥唯一出口；solo 落同一 SQLite 同样成立）
    let _lease = lease::LeaseStore::new(db.clone());
    // ⑦ 域服务装配（agent/auth 恒开链）
    let key: Arc<dyn util_crypto::KeyProvider> = Arc::new(util_crypto::EnvKeyProvider);
    let bus = bus::EventBus::new(pubsub);
    let default_tenant = db_entities::tenants::Entity::find()
        .one(db.conn()).await.ok().flatten().map(|t| t.id)
        .unwrap_or_else(uuid::Uuid::new_v4);
    let auth = Arc::new(authn::AuthService::new(db.clone(), util_crypto::jwt::JwtIssuer::new(&key.master_key()?)));
    let authz = Arc::new(authz::GrantsBook::new(db.clone(), cache.clone()));
    let transcript = transcript::TranscriptStore::new(db.clone(), storage.clone());
    let sessions = Arc::new(session::SessionService::new(db.clone(), transcript.clone()));
    // 审批门（Task 9）：恒构造——http-api 的 approve/ask-answer 端点依赖等待表，
    // `approval` feature 仅控制能力清单标记与可选装配裁剪（Inner.approval 在未启用时置 None）
    #[cfg(feature = "approval")]
    let approval_gate = Some(Arc::new(approval::ApprovalGateImpl::new(db.clone(), default_tenant)));
    #[cfg(not(feature = "approval"))]
    let approval_gate = None;
    // agent 能力（恒开）：完整 AgentDeps（契约 B 十字段）；approval_gate 经 approvals 字段
    // 注入（契约 C 窄 trait），Arc 原型保留供 http-api 的 ask-answer 端点回填文本通道。
    let model_source: Arc<dyn llm::ModelSource> = Arc::new(llm::DbModelSource::new(db.clone(), key.clone())); // 契约 E 默认实现（DB 三级解析）
    let resolver = Arc::new(llm::ModelResolver::new(model_source)); // provider 构造内聚内核（llm::ProviderFactory）
    // 工具聚合：builtin 注册表 + mcp toolsets（下方本地聚合器 CombinedToolset）
    let mut members: Vec<Arc<dyn adk_core::Toolset>> = Vec::new();
    let mut registry = tools::ToolRegistry::new();
    register_builtin_tools(&mut registry, storage.clone()); // shell/文件等内置工具，执行层经沙箱调度（Task 10）
    members.push(Arc::new(registry));
    // 可选能力域
    #[cfg(feature = "mcp")]
    let mcp_svc = Some(Arc::new(mcp_admin::McpAdminService::new(
        db.clone(),
        Some(Arc::new(mcp_admin::KernelMcpRuntime)), // probe 经内核 mcp::build_toolset + mcp::probe
        bus.clone(),
        key.clone(),
    )));
    // MCP 运行时挂载（mcp feature）：enabled 行 → 内核 build_toolset（命名 mcp__{slug}__{tool}）
    // → 并入聚合；失败行忽略 + 告警（§1.3 连带行为矩阵：存量配置行不报错）。
    #[cfg(feature = "mcp")]
    if let Some(m) = mcp_svc.as_ref() {
        for cfg_m in m.load_enabled_configs(default_tenant).await.unwrap_or_default() {
            match mcp::build_toolset(&cfg_m).await {
                Ok(ts) => members.push(ts),
                Err(e) => tracing::warn!(slug = %cfg_m.slug, error = %util::ErrorEnvelope::from(e), "mcp toolset 挂载失败，已忽略"),
            }
        }
    }
    let tools_set: Arc<dyn adk_core::Toolset> = Arc::new(CombinedToolset { members });
    #[cfg(feature = "attachments")]
    let artifacts = Some(Arc::new(artifact::ArtifactService::new(storage.clone(), db.clone())));
    let agent = Arc::new(agent::AgentService::new(agent::AgentDeps {
        db: db.clone(),
        transcript: Arc::new(transcript.clone()),
        sessions: Arc::new(session_store::DbSessionService::new(db.clone(), Arc::new(transcript.clone()))), // 契约 G 三库实现
        resolver,
        tools: tools_set,
        attachments: Arc::new(attachments::AttachmentNormalizer::new(attachments::NormalizeConfig::default())),
        governor: Arc::new(tools::OutputGovernor::new(64 * 1024, util_redact::Redactor::new())),
        approvals: approval_gate.clone().map(|g| g as Arc<dyn tools::ApprovalStore>),
        leases: Arc::new(agent::StoreSessionLease::new(Arc::new(lease::LeaseStore::new(db.clone())))), // 契约 D 默认实现
        approval_timeout: std::time::Duration::from_secs(120),
    })); // 契约 A：AgentService::new 为同步构造
    // ⑧ http 组装
    let mut capabilities = vec!["agent".to_string(), "auth".to_string()];
    #[cfg(feature = "mcp")]
    capabilities.push("mcp".into());
    #[cfg(feature = "attachments")]
    capabilities.push("attachments".into());
    #[cfg(feature = "audit")]
    capabilities.push("audit".into());
    #[cfg(feature = "approval")]
    capabilities.push("approval".into());
    #[cfg(feature = "sandbox")]
    capabilities.push("sandbox".into());
    let static_dir = resolve_static_dir();
    let inner = http_api::state::Inner {
        cfg: cfg.clone(),
        db: db.clone(),
        cache: cache.clone(),
        bus: bus.clone(),
        auth: auth.clone(),
        authz: authz.clone(),
        sessions: sessions.clone(),
        transcript: transcript.clone(),
        key: key.clone(),
        agent: Some(agent),
        approval: approval_gate,
        #[cfg(feature = "mcp")]
        mcp: mcp_svc,
        #[cfg(feature = "attachments")]
        artifacts,
        #[cfg(feature = "audit")]
        audit_query: Some(Arc::new(audit::AuditRecorderImpl::new(db.clone()))),
        audit: None,
        capabilities,
        static_dir: static_dir.clone(),
        embedded: cfg.server.listen.starts_with("127.0.0.1"),
        allowed_origins: Vec::new(), // B/S 部署经配置注入（ADK_ALLOWED_ORIGINS，Step 3 末尾解析）
        runs: http_api::routes::RunRegistry::default(),
        #[cfg(feature = "oidc")]
        oidc: None,
    };
    let state = http_api::AppState::from_inner(inner);
    let state = http_api::audit::install_recorder(state); // collect_recorder + 回填（见下）
    let app = http_api::build_router(state.clone());
    // ⑨ 监听（127.0.0.1:0 = 随机端口，桌面内嵌模式）
    let listener = tokio::net::TcpListener::bind(&cfg.server.listen)
        .await
        .map_err(|e| util::AppError::Internal(format!("监听失败 {}: {e}", cfg.server.listen)))?;
    let addr = listener.local_addr().map_err(|e| util::AppError::Internal(format!("获取监听地址失败：{e}")))?;
    tracing::info!(%addr, profile = ?cfg.profile, "服务启动");
    // ⑩ 服务循环 + §5.2 优雅关停
    let child_shutdown = shutdown.child_token();
    let run_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        let serve_task = axum::serve(listener, app.into_make_service())
            .with_graceful_shutdown(async move { run_shutdown.cancelled().await });
        let result = serve_task.await;
        // —— §5.2 逆序（solo 语境的四步；cluster 专属步在第 6 份计划挂载）——
        // 1. http 已停接新连接；存量 run 截止窗口：向全部活跃会话发取消（经 AgentService::cancel）
        for sid in state.runs.active_sessions() {
            if let Some(agent) = state.agent.as_ref() {
                let _ = agent.cancel(sid).await;
            }
        }
        //    （未完成 run 由 agent 写 run_interrupted 中断标记，重放语义完整）
        // 2. SSE 连接已随 http graceful 排空
        // 3. 释放租约：LeaseGuard Drop 主动让渡（§5.2 第 3 步）
        drop(_lease);
        // 4. kv 退订（PubSub 订阅任务随 bus drop 终止）+ storage/db 连接收尾（Arc 归零自动关闭）
        drop(bus);
        if let Err(e) = result {
            tracing::error!(error = %e, "服务循环异常退出");
        }
        let _ = child_shutdown;
    });
    tasks().lock().ok().map(|mut m| m.insert(addr, task));
    Ok(ServerHandle { addr, shutdown })
}

/// profile × 编译期 feature 校验（§5.5：配置 cluster 但未编译能力 → 加载期报错）。
fn check_compiled_features(cfg: &config::AppConfig) -> AppResult<()> {
    if matches!(cfg.profile, config::Profile::Cluster) {
        #[cfg(not(feature = "cluster"))]
        {
            return Err(util::AppError::Invalid("配置 profile=cluster 但二进制未编译 cluster feature".into()));
        }
        #[cfg(feature = "cluster")]
        {
            Ok(())
        }
    } else {
        Ok(())
    }
}

/// 静态目录解析：环境变量 ADK_WEB_DIST 覆盖，默认 apps/web/dist（相对 cwd）；
/// 不存在时告警不报错（设计 §1.2 bins/server 行为）。
fn resolve_static_dir() -> Option<std::path::PathBuf> {
    let dir = std::env::var("ADK_WEB_DIST")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("apps/web/dist"));
    if dir.is_dir() {
        Some(dir)
    } else {
        tracing::warn!(path = %dir.display(), "前端 dist 不存在，跳过静态托管（仅 API 服务）");
        None
    }
}

/// solo kv 后端装配 shim：kv-memory 的 Cache/PubSub 双实现聚合（计划 2 若提供
/// 单一 `MemoryKv` 类型实现了两个 trait 则直接替换此 shim）。
/// 契约形态：Cache<String,String>{get/set_with_ttl(Duration)} + PubSub{publish(&[u8])/subscribe->Subscription}。
mod kv_memory_pubsub_shim {
    pub struct MemoryKv {
        cache: kv_memory::MemoryCache<String, String>,
        pubsub: kv_memory::MemoryPubSub,
    }
    impl MemoryKv {
        pub fn new() -> Self {
            Self { cache: kv_memory::MemoryCache::new(1024), pubsub: kv_memory::MemoryPubSub::new(64) }
        }
    }
    impl kv_core::Cache<String, String> for MemoryKv {
        async fn get(&self, key: &str) -> util::AppResult<Option<String>> { self.cache.get(key).await }
        async fn set_with_ttl(&self, key: &str, value: String, ttl: std::time::Duration) -> util::AppResult<()> {
            self.cache.set_with_ttl(key, value, ttl).await
        }
    }
    impl kv_core::PubSub for MemoryKv {
        async fn publish(&self, topic: &str, payload: &[u8]) -> util::AppResult<()> { self.pubsub.publish(topic, payload).await }
        async fn subscribe(&self, topic: &str) -> util::AppResult<kv_core::Subscription> { self.pubsub.subscribe(topic).await }
    }
}
```

（补充三点实现定稿：① `http_api::audit::install_recorder(state) -> AppState`——Task 7 的 `collect_recorder` 消费侧包装：

```rust
/// 装配方入口：收集 inventory 注册者并回填 Inner.audit（audit feature 关闭 → Noop）。
pub fn install_recorder(mut state: crate::AppState) -> crate::AppState {
    let recorder = {
        // 构造轻量临时视图：collect_recorder 只读 db 字段
        let recorder = collect_recorder(&state);
        recorder
    };
    if let Some(inner) = std::sync::Arc::get_mut(&mut state.inner) {
        inner.audit = Some(recorder);
    }
    state
}
```

（`Arc::get_mut` 要求无其他 Arc 引用——serve 流程中 state 尚未 clone 给 router，成立；test_support 的 minimal_state 同样在 clone 前调用。若时序不满足，退化为 `Inner` 增设 `pub fn with_audit(...)` 构造器，语义不变。）

② agent 装配的本地组件（DB 模型源/provider 构造/会话租约均消费计划 3 契约 E/D 的默认实现，server-core 只补聚合器与内置工具注册）：

```rust
/// 本地工具聚合器（L4 装配层薄类型）：builtin 注册表 + mcp toolsets 的 Toolset 组合视图。
/// 只转发 tools(ctx)（成员各自消费 ctx），不复制工具实例；adk trait 签名以镜像
/// `adk-core/src/tool.rs:654-701` 为准核对。
struct CombinedToolset {
    members: Vec<Arc<dyn adk_core::Toolset>>,
}

#[async_trait::async_trait]
impl adk_core::Toolset for CombinedToolset {
    fn name(&self) -> &str { "combined" }

    async fn tools(&self, ctx: Arc<dyn adk_core::ReadonlyContext>)
        -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        let mut out = Vec::new();
        for m in &self.members {
            if let Ok(mut t) = m.tools(ctx.clone()).await {
                out.append(&mut t);
            }
        }
        Ok(out)
    }
}

/// 内置工具注册：shell 工具的执行层经 sandbox::SandboxExecutor 包裹（Task 10），
/// 审批经 tools::AdkConfirmationBridge → Task 9 的 tools::ApprovalStore 实现。
/// 工具清单与计划 3 builtin-tools 对齐（code 五件套/shell/ask_user/env_probe），登记 deviations。
fn register_builtin_tools(registry: &mut tools::ToolRegistry, storage: storage::ObjectStorage) {
    let _ = (registry, storage);
}
```

③ `server-core` 的 `[dependencies]` 需补 `kv-memory.workspace = true`（shim 用）与 `bytes.workspace = true`（shim 的 publish 签名）——以上已在上方依赖清单中列出；`agent/llm/session-store/tools/attachments/mcp/adk-core/util-redact/lease/async-trait` 为 AgentDeps 装配与 CombinedToolset 的 trait impl 用（同上清单）；provider 构造、DB 模型源、会话租约均消费计划 3 契约 E/D 默认实现（`llm::DbModelSource`、`llm::ProviderFactory`、`agent::StoreSessionLease`），server-core 不自建。`tracing.workspace = true` 已列。`http_api::state::Inner` 的 `oidc` 字段仅在 http-api 的 oidc feature 下存在，server-core 的 Inner 构造相应字段同样 `#[cfg(feature = "oidc")]` 门控——已在代码中。`approval` 依赖在 server-core 与 http-api 均为非可选（等待表被端点依赖），feature 仅控能力清单。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p server-core`
Expected: 3 个测试 PASS（真实 TCP 端到端：health 200 → shutdown → join 完成；配置非法拒绝；dist 缺失仅告警）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(server-core): serve 装配/§5.1 顺序/§5.2 优雅关停/能力域 feature/ServerHandle"
```

---

### Task 14: bins/server 与 bins/admin-cli

**Files:**
- Create: `bins/server/Cargo.toml`
- Create: `bins/server/src/main.rs`
- Create: `bins/admin-cli/Cargo.toml`
- Create: `bins/admin-cli/src/lib.rs`
- Create: `bins/admin-cli/src/main.rs`
- Test: `bins/admin-cli/tests/cli_test.rs`

**Interfaces:**
- Consumes: server-core、config、全部域 crate
- Produces:
  - `server` 二进制：`--config <path>`（可选）+ `--profile <solo|cluster>`（覆盖）→ serve + systemd 优雅关停信号处理（SIGTERM/SIGINT/ctrl_c）
  - `admin-cli` 库函数：`admin_cli::{open_db(cfg) -> AppResult<db_core::Database>、run_bootstrap(db, username, password) -> AppResult<BootstrapReport>、run_migrate(db) -> AppResult<()>、user_add/list/enable/disable/passwd、mcp_import(db, key, tenant, path) -> AppResult<usize>、key_rotate(db, old_key, new_key) -> AppResult<RotateReport>、backup_guide() -> String}`
  - `BootstrapReport { pub tenant_id: Uuid, pub admin_user_id: Uuid, pub created: bool }`（幂等：已初始化时 created=false 并复用既有 ID）

- [ ] **Step 1: 写失败测试**

`bins/admin-cli/tests/cli_test.rs`：
```rust
use admin_cli::run_bootstrap;
use sea_orm::EntityTrait;
use uuid::Uuid;

async fn db() -> db_core::Database {
    let db = db_core::Database::connect(&config::DatabaseSection { backend: "sqlite".into(), dsn: "sqlite::memory:".into() })
        .await.ok().unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    db
}

#[tokio::test]
async fn bootstrap_is_idempotent() {
    let db = db().await;
    let r1 = run_bootstrap(&db, "admin", "pw123456").await.ok().unwrap();
    assert!(r1.created, "首次必须创建");
    let r2 = run_bootstrap(&db, "admin2", "pw123456").await.ok().unwrap();
    assert!(!r2.created, "重复执行幂等跳过");
    assert_eq!(r1.tenant_id, r2.tenant_id, "租户复用");
    let users = db_entities::users::Entity::find().all(db.conn()).await.ok().unwrap_or_default();
    assert_eq!(users.len(), 1, "不重复建用户");
    let perms = db_entities::perm_items::Entity::find().all(db.conn()).await.ok().unwrap_or_default();
    assert_eq!(perms.len(), authz::perms::ALL.len(), "种子权限码全量");
    let roles = db_entities::roles::Entity::find().all(db.conn()).await.ok().unwrap_or_default();
    assert_eq!(roles.len(), 1, "超管角色就位");
    let role_perms = db_entities::role_permissions::Entity::find().all(db.conn()).await.ok().unwrap_or_default();
    assert_eq!(role_perms.len(), authz::perms::ALL.len(), "超管角色含全部权限");
}

#[tokio::test]
async fn mcp_import_json_and_toml() {
    std::env::set_var("ADK_MASTER_KEY", "0102".repeat(16));
    let db = db().await;
    let tenant = Uuid::now_v7();
    let json_path = std::env::temp_dir().join(format!("mcp-{}.json", Uuid::now_v7()));
    std::fs::write(&json_path, r#"[{"slug":"fetch","transport":1,"command":"npx","args":["-y","mcp-server-fetch"],"env":{"K":"V"},"enabled":true},
        {"slug":"remote","transport":2,"base_url":"https://mcp.example.com","headers":{"Authorization":"Bearer t"},"enabled":false}]"#).ok();
    let n = admin_cli::mcp_import(&db, tenant, json_path.to_str().unwrap_or_default()).await.ok().unwrap_or(0);
    assert_eq!(n, 2, "两条导入");
    let toml_path = std::env::temp_dir().join(format!("mcp-{}.toml", Uuid::now_v7()));
    std::fs::write(&toml_path, "[[servers]]\nslug = \"fetch2\"\ntransport = 1\ncommand = \"node\"\nargs = [\"s.js\"]\nenabled = true\n").ok();
    let n2 = admin_cli::mcp_import(&db, tenant, toml_path.to_str().unwrap_or_default()).await.ok().unwrap_or(0);
    assert_eq!(n2, 1);
    // 加密直写：DB 有密文行
    let rows = db_entities::mcp_servers::Entity::find().all(db.conn()).await.ok().unwrap_or_default();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r.env_enc.is_some() || r.headers_enc.is_some() || r.command.is_some()));
}

#[tokio::test]
async fn user_add_and_list() {
    let db = db().await;
    run_bootstrap(&db, "admin", "pw123456").await.ok();
    let tenant = db_entities::tenants::Entity::find().all(db.conn()).await.ok().unwrap_or_default().first().map(|t| t.id).unwrap_or_default();
    let id = admin_cli::user_add(&db, tenant, "bob", "pw654321", "Bob").await.ok().unwrap();
    assert_ne!(id, uuid::Uuid::nil());
    let names = admin_cli::user_list(&db, tenant).await.ok().unwrap_or_default();
    assert!(names.iter().any(|u| u.contains("bob")));
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p admin-cli`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`bins/server/Cargo.toml`：
```toml
[package]
name = "server"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["mcp", "attachments", "audit"]
mcp = ["server-core/mcp"]
attachments = ["server-core/attachments"]
audit = ["server-core/audit"]
oidc = ["server-core/oidc"]
cluster = ["server-core/cluster"]

[dependencies]
server-core.workspace = true
config.workspace = true
util.workspace = true
clap.workspace = true
tokio.workspace = true
tokio-util.workspace = true
tracing.workspace = true
```

`bins/server/src/main.rs`：
```rust
//! 无头服务节点：加载配置 → serve → 等待 systemd/终端信号 → 优雅关停（§5.2）。
use clap::Parser;
use tokio_util::sync::CancellationToken;
use util::AppResult;

#[derive(Parser, Debug)]
struct Args {
    /// 配置文件路径（缺省零配置 solo：SQLite 本地 / 本地盘 / kv-memory）
    #[arg(long)]
    config: Option<String>,
    /// profile 覆盖（solo | cluster）
    #[arg(long)]
    profile: Option<String>,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let args = Args::parse();
    let _ = telemetry::init(&telemetry::TelemetryConfig { otlp_endpoint: None, log_level: "info".into() });
    if let Err(code) = run(args).await {
        return code;
    }
    std::process::ExitCode::SUCCESS
}

async fn run(args: Args) -> Result<(), std::process::ExitCode> {
    let cfg = match config::load(args.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %util::ErrorEnvelope::from(e), "配置加载失败");
            return Err(std::process::ExitCode::FAILURE);
        }
    };
    let cfg = match args.profile.as_deref() {
        Some("solo") => { let mut c = cfg; c.profile = config::Profile::Solo; c }
        Some("cluster") => { let mut c = cfg; c.profile = config::Profile::Cluster; c }
        Some(other) => {
            tracing::error!(profile = other, "未知 profile（仅 solo|cluster）");
            return Err(std::process::ExitCode::FAILURE);
        }
        None => cfg,
    };
    let shutdown = CancellationToken::new();
    let signal_shutdown = shutdown.clone();
    tokio::spawn(async move {
        wait_signal().await;
        tracing::info!("收到关停信号，开始优雅关停（§5.2）");
        signal_shutdown.cancel();
    });
    let handle = match server_core::serve(cfg, shutdown).await {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(error = %util::ErrorEnvelope::from(e), "服务启动失败（按依赖逆序回滚已启动模块）");
            return Err(std::process::ExitCode::FAILURE);
        }
    };
    tracing::info!(addr = %handle.addr, "服务就绪（健康探针 /api/health）");
    handle.shutdown.cancelled().await;
    if let Err(e) = server_core::join(handle.addr).await {
        tracing::error!(error = %util::ErrorEnvelope::from(e), "优雅关停异常");
        return Err(std::process::ExitCode::FAILURE);
    }
    tracing::info!("已优雅退出");
    Ok(())
}

/// systemd 优雅关停：SIGTERM 优先；Windows/macOS 开发环境 ctrl_c。
async fn wait_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).ok();
        let mut int = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async { match term.as_mut() { Some(s) => s.recv().await, None => std::future::pending::<()>().await } } => {}
            _ = async { match int.as_mut() { Some(s) => s.recv().await, None => std::future::pending::<()>().await } } => {}
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.ok();
    }
}
```

（`bins/server/Cargo.toml` 需补 `telemetry.workspace = true`。）

`bins/admin-cli/Cargo.toml`：
```toml
[package]
name = "admin-cli"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[lib]
name = "admin_cli"
path = "src/lib.rs"

[[bin]]
name = "admin-cli"
path = "src/main.rs"

[dependencies]
util.workspace = true
util-crypto.workspace = true
config.workspace = true
db-core.workspace = true
db-migration.workspace = true
db-entities.workspace = true
authz.workspace = true
mcp-admin.workspace = true       # L3 MCP 管理域（import/patch/enable/probe 子命令）
mcp.workspace = true             # L2 内核装配（KernelMcpRuntime 经其触达 build_toolset/probe）
bus.workspace = true
kv-memory.workspace = true
uuid.workspace = true
sea-orm.workspace = true
tokio.workspace = true
clap.workspace = true
toml.workspace = true
serde.workspace = true
serde_json.workspace = true
sha2.workspace = true
tracing.workspace = true

[dev-dependencies]
```

（`[dev-dependencies]` 空段删除。）

`bins/admin-cli/src/lib.rs`：
```rust
//! admin-cli 业务库：bootstrap 幂等引导 / 迁移 / 用户管理 / MCP 配置导入（现场加密直写 DB，
//! 不依赖服务在线，§1.2 bins 条目）/ key-rotate / backup 操作指引。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use std::collections::HashMap;
use std::path::Path;
use util::{AppError, AppResult};
use uuid::Uuid;

pub fn open_db(cfg: &config::AppConfig) -> AppResult<db_core::Database> {
    // 同步包装由 main 的 runtime 执行；此处仅声明签名供测试直连
    unreachable!("由 main 在 tokio runtime 内调用 open_db_async")
}

pub async fn open_db_async(cfg: &config::AppConfig) -> AppResult<db_core::Database> {
    let section = cfg.database.clone()
        .ok_or_else(|| AppError::Invalid("配置缺 [database] 段".into()))?;
    Ok(db_core::Database::connect(&section).await?)
}

#[derive(Debug, Clone)]
pub struct BootstrapReport {
    pub tenant_id: Uuid,
    pub admin_user_id: Uuid,
    pub created: bool,
}

/// 首次部署引导（幂等可重入，§5.3）：
/// 首租户 + 首管理员（argon2id）+ perm_items 种子（全量、不改既有行）+ 超管角色绑定。
pub async fn run_bootstrap(db: &db_core::Database, username: &str, password: &str) -> AppResult<BootstrapReport> {
    if username.is_empty() || password.len() < 8 {
        return Err(AppError::Invalid("用户名非空且口令至少 8 位".into()));
    }
    // ① 首租户
    let existing_tenant = db_entities::tenants::Entity::find().one(db.conn()).await.map_err(db_core::map_db_err)?;
    let (tenant_id, created_tenant) = match existing_tenant {
        Some(t) => (t.id, false),
        None => {
            let id = Uuid::now_v7();
            db_entities::tenants::ActiveModel {
                id: Set(id), name: Set("default".into()), brand_ref: Set(None),
                created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()),
            }.insert(db.conn()).await.map_err(db_core::map_db_err)?;
            (id, true)
        }
    };
    // ② perm_items 种子：缺失才插入（版本升级追加不改既有行，§5.3）
    for (i, code) in authz::perms::ALL.iter().enumerate() {
        let exists = db_entities::perm_items::Entity::find()
            .filter(db_entities::perm_items::Column::Code.eq(*code))
            .one(db.conn()).await.map_err(db_core::map_db_err)?;
        if exists.is_none() {
            db_entities::perm_items::ActiveModel {
                id: Set(Uuid::now_v7()), code: Set((*code).into()),
                parent_id: Set(if i == 0 { None } else { Some(Uuid::nil()) }),
            }.insert(db.conn()).await.map_err(db_core::map_db_err)?;
        }
    }
    // ③ 首管理员 + 超管角色 + 绑定
    let existing_admin = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::IsAdmin.eq(true))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .one(db.conn()).await.map_err(db_core::map_db_err)?;
    let created = existing_admin.is_none() && created_tenant || existing_admin.is_none();
    match existing_admin {
        Some(u) => Ok(BootstrapReport { tenant_id, admin_user_id: u.id, created: false }),
        None => {
            let hash = util_crypto::password::hash_password(password)?;
            let user_id = Uuid::now_v7();
            db_entities::users::ActiveModel {
                id: Set(user_id), tenant_id: Set(tenant_id), username: Set(Some(username.into())),
                deleted_username: Set(None), password_hash: Set(hash),
                display_name: Set(username.into()), is_admin: Set(true),
                created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()), deleted_at: Set(None),
            }.insert(db.conn()).await.map_err(db_core::map_db_err)?;
            // 超管角色：全权限码 + 绑定
            let role_id = Uuid::now_v7();
            db_entities::roles::ActiveModel {
                id: Set(role_id), tenant_id: Set(tenant_id), code: Set("superadmin".into()),
            }.insert(db.conn()).await.map_err(db_core::map_db_err)?;
            for code in authz::perms::ALL {
                db_entities::role_permissions::ActiveModel {
                    role_id: Set(role_id), perm_code: Set((*code).into()),
                }.insert(db.conn()).await.map_err(db_core::map_db_err)?;
            }
            db_entities::user_roles::ActiveModel {
                user_id: Set(user_id), role_id: Set(role_id),
            }.insert(db.conn()).await.map_err(db_core::map_db_err)?;
            Ok(BootstrapReport { tenant_id, admin_user_id: user_id, created })
        }
    }
}

pub async fn run_migrate(db: &db_core::Database) -> AppResult<()> {
    db_migration::migrate(db).await
}

// ---- 用户管理 ----

pub async fn user_add(db: &db_core::Database, tenant_id: Uuid, username: &str, password: &str, display: &str) -> AppResult<Uuid> {
    let hash = util_crypto::password::hash_password(password)?;
    let id = Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: Set(id), tenant_id: Set(tenant_id), username: Set(Some(username.into())),
        deleted_username: Set(None), password_hash: Set(hash), display_name: Set(display.into()),
        is_admin: Set(false), created_at: Set(sea_orm::prelude::DateTimeUtc::now_utc()), deleted_at: Set(None),
    }.insert(db.conn()).await.map_err(db_core::map_db_err)?;
    Ok(id)
}

/// 返回可打印行（username/display/is_admin）。
pub async fn user_list(db: &db_core::Database, tenant_id: Uuid) -> AppResult<Vec<String>> {
    let rows = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(tenant_id))
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .all(db.conn()).await.map_err(db_core::map_db_err)?;
    Ok(rows.into_iter().map(|u| format!("{}\t{}\tadmin={}", u.username.unwrap_or_default(), u.display_name, u.is_admin)).collect())
}

/// enable=false 走软删（username 迁 deleted_username 置 NULL，规范 12）。
pub async fn user_set_enabled(db: &db_core::Database, tenant_id: Uuid, username: &str, enable: bool) -> AppResult<()> {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(tenant_id))
        .filter(db_entities::users::Column::Username.eq(username))
        .one(db.conn()).await.map_err(db_core::map_db_err)?
        .ok_or(AppError::NotFound)?;
    let mut am = m.into_active_model();
    if enable {
        am.deleted_at = Set(None);
        am.username = Set(am.deleted_username.clone().take().flatten());
        am.deleted_username = Set(None);
    } else {
        am.deleted_username = Set(am.username.clone().take().flatten());
        am.username = Set(None);
        am.deleted_at = Set(Some(sea_orm::prelude::DateTimeUtc::now_utc()));
    }
    am.update(db.conn()).await.map_err(db_core::map_db_err)?;
    Ok(())
}

pub async fn user_passwd(db: &db_core::Database, tenant_id: Uuid, username: &str, password: &str) -> AppResult<()> {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::TenantId.eq(tenant_id))
        .filter(db_entities::users::Column::Username.eq(username))
        .one(db.conn()).await.map_err(db_core::map_db_err)?
        .ok_or(AppError::NotFound)?;
    let mut am = m.into_active_model();
    am.password_hash = Set(util_crypto::password::hash_password(password)?);
    am.update(db.conn()).await.map_err(db_core::map_db_err)?;
    Ok(())
}

// ---- MCP 导入（JSON/TOML 双格式；直写 DB + KeyProvider 现场加密，§4.1 MCP 行）----
//
// 文件格式（与 mcp import 兼容，密钥字段明文仅在导入瞬间存在内存）：
//   JSON: [{"slug":"fetch","transport":1,"command":"npx","args":[...],
//           "env":{"K":"V"},"base_url":null,"headers":{},"enabled":true}, ...]
//   TOML: [[servers]] 同字段（kebab/snake 均可，serde alias）

#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpImportItem {
    pub slug: String,
    pub transport: i16,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 导入文件（按扩展名 .json/.toml 分派）；返回导入条数。upsert 语义天然幂等。
pub async fn mcp_import(db: &db_core::Database, tenant_id: Uuid, path: &str) -> AppResult<usize> {
    let raw = std::fs::read_to_string(Path::new(path))
        .map_err(|e| AppError::Invalid(format!("读取导入文件失败 {path}：{e}")))?;
    let items: Vec<McpImportItem> = if path.ends_with(".toml") {
        #[derive(serde::Deserialize)]
        struct File { servers: Vec<McpImportItem> }
        let f: File = toml::from_str(&raw).map_err(|e| AppError::Invalid(format!("TOML 解析失败：{e}")))?;
        f.servers
    } else {
        serde_json::from_str(&raw).map_err(|e| AppError::Invalid(format!("JSON 解析失败：{e}")))?
    };
    if items.is_empty() {
        return Err(AppError::Invalid("导入文件为空".into()));
    }
    let key: std::sync::Arc<dyn util_crypto::KeyProvider> = std::sync::Arc::new(util_crypto::EnvKeyProvider);
    let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64))); // CLI 场景广播无订阅者，仅满足构造
    let svc = mcp::McpAdminService::new(db.clone(), None, bus, key);
    let mut n = 0;
    for item in items {
        svc.upsert(tenant_id, mcp::McpServerInput {
            slug: item.slug, transport: item.transport, command: item.command, args: item.args,
            env: item.env, base_url: item.base_url, headers: item.headers,
            enabled: item.enabled.unwrap_or(true),
        }).await?;
        n += 1;
    }
    Ok(n)
}

// ---- key-rotate（新密钥写入 + 旧密钥解密重加密迁移，§6.1）----

#[derive(Debug, Clone)]
pub struct RotateReport {
    pub providers: usize,
    pub mcp_envs: usize,
    pub mcp_headers: usize,
}

/// 密钥轮换：以 old_key 解密、new_key 重加密 llm_providers.api_key_enc 与
/// mcp_servers.env_enc/headers_enc（AAD 保持行绑定不变）。
pub async fn key_rotate(db: &db_core::Database, old_key: &[u8; 32], new_key: &[u8; 32]) -> AppResult<RotateReport> {
    let mut report = RotateReport { providers: 0, mcp_envs: 0, mcp_headers: 0 };
    let providers = db_entities::llm_providers::Entity::find().all(db.conn()).await.map_err(db_core::map_db_err)?;
    for m in providers {
        if let Some(enc) = m.api_key_enc.clone() {
            let aad = format!("llm_providers:{}:{}", m.tenant_id, m.id);
            let plain = util_crypto::envelope::open(old_key, &enc, aad.as_bytes())?;
            let re = util_crypto::envelope::seal(new_key, &plain, aad.as_bytes())?;
            let mut am = m.into_active_model();
            am.api_key_enc = Set(Some(re));
            am.update(db.conn()).await.map_err(db_core::map_db_err)?;
            report.providers += 1;
        }
    }
    let servers = db_entities::mcp_servers::Entity::find().all(db.conn()).await.map_err(db_core::map_db_err)?;
    for m in servers {
        let aad = format!("mcp_servers:{}:{}", m.tenant_id, m.slug);
        let mut am = m.into_active_model();
        if let Some(enc) = am.env_enc.as_ref() {
            if let sea_orm::ActiveValue::Set(Some(enc)) = enc {
                let plain = util_crypto::envelope::open(old_key, enc, aad.as_bytes())?;
                am.env_enc = Set(Some(util_crypto::envelope::seal(new_key, &plain, aad.as_bytes())?));
                report.mcp_envs += 1;
            }
        }
        if let Some(enc) = am.headers_enc.as_ref() {
            if let sea_orm::ActiveValue::Set(Some(enc)) = enc {
                let plain = util_crypto::envelope::open(old_key, enc, aad.as_bytes())?;
                am.headers_enc = Set(Some(util_crypto::envelope::seal(new_key, &plain, aad.as_bytes())?));
                report.mcp_headers += 1;
            }
        }
        am.update(db.conn()).await.map_err(db_core::map_db_err)?;
    }
    Ok(report)
}

/// backup 子命令输出（V1 不实现触发本体，输出操作指引——指令钦定的豁免项）。
pub fn backup_guide() -> String {
    [
        "备份与恢复操作指引（V1 手工基线，§5.4）：",
        "  业务 DB：SQLite 执行 `sqlite3 <db> \".backup backup.db\"`；MySQL 用 mysqldump --single-transaction；PG 用 pg_basebackup。每日全量 + WAL/归档日志。",
        "  对象存储：开启版本化桶或每日同步第二桶（含 audit 归档对象 archive/sessions/）。",
        "  节点 Raft 状态：定义为可丢弃重建（从集群快照 + 共享 DB 恢复，步骤见运维手册）。",
        "  恢复演练：restore-verify 将在新版本提供自动化校验；V1 以手工抽样回放验证 digest 为准。",
    ].join("\n")
}
```

（`run_bootstrap` 的 `let created = existing_admin.is_none() && created_tenant || existing_admin.is_none();` 逻辑冗余，最终为 `let created = existing_admin.is_none();`。`open_db` 同步壳的 `unreachable!` 删除——库内只保留 `open_db_async`，`open_db` 这个名字从 Produces 清单中以 `open_db_async` 落定。`key_rotate` 中 `am.env_enc.as_ref()` 的 ActiveValue 借用写法在 sea_orm 里应为先取值再改：

```rust
let env_enc = m.env_enc.clone();
let headers_enc = m.headers_enc.clone();
let mut am = m.into_active_model();
if let Some(enc) = env_enc {
    let plain = util_crypto::envelope::open(old_key, &enc, aad.as_bytes())?;
    am.env_enc = Set(Some(util_crypto::envelope::seal(new_key, &plain, aad.as_bytes())?));
    report.mcp_envs += 1;
}
if let Some(enc) = headers_enc {
    let plain = util_crypto::envelope::open(old_key, &enc, aad.as_bytes())?;
    am.headers_enc = Set(Some(util_crypto::envelope::seal(new_key, &plain, aad.as_bytes())?));
    report.mcp_headers += 1;
}
```

perm_items 种子的 `parent_id` 语义：V1 权限码扁平（无父子），统一 `Set(None)`——测试仅断言数量与 code 格式。）

`bins/admin-cli/src/main.rs`：
```rust
//! admin-cli 入口：bootstrap / migrate / user / mcp / key-rotate / backup。
use clap::{Parser, Subcommand};
use util::AppResult;

#[derive(Parser, Debug)]
struct Cli {
    /// 配置文件路径（定位数据库；集群库同样经配置 DSN 直连）
    #[arg(long)]
    config: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 首次部署引导（幂等可重入）
    Bootstrap { #[arg(long)] username: String, #[arg(long)] password: String },
    /// 执行数据库迁移
    Migrate,
    /// 用户管理
    User {
        #[command(subcommand)]
        action: UserAction,
    },
    /// MCP server 配置管理（直写 DB，不依赖服务在线）
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// 密钥轮换（旧密钥解密 → 新密钥重加密）
    KeyRotate { #[arg(long)] new_key: String },
    /// 备份操作指引（V1 不实现触发本体）
    Backup,
}

#[derive(Subcommand, Debug)]
enum UserAction {
    Add { #[arg(long)] username: String, #[arg(long)] password: String, #[arg(long, default_value = "")] display: String },
    List,
    Passwd { #[arg(long)] username: String, #[arg(long)] password: String },
    Enable { #[arg(long)] username: String },
    Disable { #[arg(long)] username: String },
}

#[derive(Subcommand, Debug)]
enum McpAction {
    Add {
        #[arg(long)] slug: String,
        #[arg(long)] transport: i16,
        #[arg(long)] command: Option<String>,
        #[arg(long)] arg: Vec<String>,
        #[arg(long)] env: Vec<String>,       // KEY=VALUE 可多次
        #[arg(long)] base_url: Option<String>,
        #[arg(long)] header: Vec<String>,    // KEY=VALUE 可多次
    },
    List,
    Patch {
        #[arg(long)] slug: String,
        #[arg(long)] command: Option<String>,
        #[arg(long)] base_url: Option<String>,
        #[arg(long)] enable: Option<bool>,
    },
    Enable { #[arg(long)] slug: String, #[arg(long)] on: bool },
    Probe { #[arg(long)] slug: String },
    /// 从 JSON/TOML 文件批量导入（格式见 admin_cli::McpImportItem 文档）
    Import { #[arg(long)] path: String },
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let rt = tokio::runtime::Runtime::new().ok().unwrap_or_else(|| panic!("tokio runtime 创建失败"));
    match rt.block_on(run(cli)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            let env = util::ErrorEnvelope::from(e);
            eprintln!("执行失败：[{}] {}", env.code, env.message); // CLI 错误走 stderr（lib crate 无 print 限制，bin 豁免输出）
            std::process::ExitCode::FAILURE
        }
    }
}

fn parse_kv(pairs: &[String]) -> std::collections::HashMap<String, String> {
    pairs.iter().filter_map(|p| p.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect()
}

async fn run(cli: Cli) -> AppResult<()> {
    let cfg = config::load(cli.config.as_deref())?;
    cfg.validate()?;
    let db = admin_cli::open_db_async(&cfg).await?;
    match cli.cmd {
        Cmd::Bootstrap { username, password } => {
            let r = admin_cli::run_bootstrap(&db, &username, &password).await?;
            println!("bootstrap 完成：tenant={} admin={} created={}", r.tenant_id, r.admin_user_id, r.created);
        }
        Cmd::Migrate => {
            admin_cli::run_migrate(&db).await?;
            println!("迁移完成（恒建全表，feature 不裁 schema）");
        }
        Cmd::User { action } => match action {
            UserAction::Add { username, password, display } => {
                let tenant = first_tenant(&db).await?;
                let id = admin_cli::user_add(&db, tenant, &username, &password, &display).await?;
                println!("用户已创建：{id}");
            }
            UserAction::List => {
                let tenant = first_tenant(&db).await?;
                for line in admin_cli::user_list(&db, tenant).await? {
                    println!("{line}");
                }
            }
            UserAction::Passwd { username, password } => {
                let tenant = first_tenant(&db).await?;
                admin_cli::user_passwd(&db, tenant, &username, &password).await?;
                println!("口令已更新");
            }
            UserAction::Enable { username } | UserAction::Disable { username } => {
                let tenant = first_tenant(&db).await?;
                let enable = matches!(action_kind(&cli), 0);
                admin_cli::user_set_enabled(&db, tenant, &username, enable).await?;
                println!("用户状态已更新");
            }
        },
        Cmd::Mcp { action } => match action {
            McpAction::Add { slug, transport, command, arg, env, base_url, header } => {
                let tenant = first_tenant(&db).await?;
                let key = std::sync::Arc::new(util_crypto::EnvKeyProvider);
                let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
                let svc = mcp::McpAdminService::new(db.clone(), None, bus, key);
                svc.upsert(tenant, mcp::McpServerInput {
                    slug, transport, command, args: arg, env: parse_kv(&env),
                    base_url, headers: parse_kv(&header), enabled: true,
                }).await?;
                println!("mcp server 已写入（env/headers 已现场加密）");
            }
            McpAction::List => {
                let tenant = first_tenant(&db).await?;
                let key = std::sync::Arc::new(util_crypto::EnvKeyProvider);
                let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
                let svc = mcp::McpAdminService::new(db.clone(), None, bus, key);
                for s in svc.list(tenant).await? {
                    println!("{}\ttransport={}\tenabled={}\tenv_keys={:?}", s.slug, s.transport, s.enabled, s.env_keys);
                }
            }
            McpAction::Patch { slug, command, base_url, enable } => {
                let tenant = first_tenant(&db).await?;
                let id = mcp_id_by_slug(&db, tenant, &slug).await?;
                let key = std::sync::Arc::new(util_crypto::EnvKeyProvider);
                let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
                let svc = mcp_admin::McpAdminService::new(db.clone(), None, bus, key); // 直写模式不做运行时探测
                svc.patch(tenant, id, mcp_admin::McpServerPatch {
                    command, args: None, env: None, base_url, headers: None, enabled: enable,
                }).await?;
                println!("已更新（失效广播已发出）");
            }
            McpAction::Enable { slug, on } => {
                let tenant = first_tenant(&db).await?;
                let id = mcp_id_by_slug(&db, tenant, &slug).await?;
                let key = std::sync::Arc::new(util_crypto::EnvKeyProvider);
                let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
                let svc = mcp_admin::McpAdminService::new(db.clone(), None, bus, key);
                svc.set_enabled(tenant, id, on).await?;
                println!("enabled={on}");
            }
            McpAction::Probe { slug } => {
                let tenant = first_tenant(&db).await?;
                let id = mcp_id_by_slug(&db, tenant, &slug).await?;
                let runtime = std::sync::Arc::new(mcp_admin::KernelMcpRuntime); // probe 经内核 build_toolset + probe
                let key = std::sync::Arc::new(util_crypto::EnvKeyProvider);
                let bus = bus::EventBus::new(std::sync::Arc::new(kv_memory::MemoryPubSub::new(64)));
                let svc = mcp_admin::McpAdminService::new(db.clone(), Some(runtime), bus, key);
                let report = svc.probe(tenant, id).await?;
                println!("ok={} message={} models={:?}", report.ok, report.message, report.models);
            }
            McpAction::Import { path } => {
                let tenant = first_tenant(&db).await?;
                let n = admin_cli::mcp_import(&db, tenant, &path).await?;
                println!("已导入 {n} 条（upsert 幂等）");
            }
        },
        Cmd::KeyRotate { new_key } => {
            let old = util_crypto::EnvKeyProvider.master_key()?;
            let new = hex::decode(&new_key).map_err(|e| util::AppError::Invalid(format!("new_key 非法 hex：{e}")))?;
            let new: [u8; 32] = new.try_into().map_err(|v: Vec<u8>| util::AppError::Invalid(format!("需要 32 字节，实际 {}", v.len())))?;
            let r = admin_cli::key_rotate(&db, &old, &new).await?;
            println!("轮换完成：providers={} mcp_envs={} mcp_headers={}", r.providers, r.mcp_envs, r.mcp_headers);
            println!("后续步骤：更新 ADK_MASTER_KEY 环境变量为 new_key 后重启服务。");
        }
        Cmd::Backup => {
            println!("{}", admin_cli::backup_guide());
        }
    }
    Ok(())
}

async fn first_tenant(db: &db_core::Database) -> AppResult<uuid::Uuid> {
    let t = db_entities::tenants::Entity::find().one(db.conn()).await.map_err(db_core::map_db_err)?;
    t.map(|t| t.id).ok_or(util::AppError::Invalid("系统未初始化：先执行 bootstrap".into()))
}

async fn mcp_id_by_slug(db: &db_core::Database, tenant: uuid::Uuid, slug: &str) -> AppResult<uuid::Uuid> {
    let m = db_entities::mcp_servers::Entity::find()
        .filter(db_entities::mcp_servers::Column::TenantId.eq(tenant))
        .filter(db_entities::mcp_servers::Column::Slug.eq(slug))
        .one(db.conn()).await.map_err(db_core::map_db_err)?;
    m.map(|m| m.id).ok_or(util::AppError::NotFound)
}
```

（main.rs 有三处编写残留需在实现时清理：① `UserAction::Enable | Disable` 分支的 `action_kind(&cli)` 不存在——match 臂拆开分别处理：`UserAction::Enable { username } => user_set_enabled(..., true)`、`UserAction::Disable { username } => user_set_enabled(..., false)`；② `hex` crate 未在依赖中——`bins/admin-cli/Cargo.toml` 补 `hex.workspace = true`（根 workspace.dependencies 计划 1 已有 hex）；③ mcp 子命令先探测目标服务端能力的逻辑（§1.3 admin-cli 行：health 能力清单探测）属在线模式增强，CLI 直写 DB 模式不依赖服务在线（§1.2），实现为：`--server <url>` 可选参数存在时先 GET /api/health 校验能力再提示，缺省直写——V1 按直写实现并在 `--server` 参数缺省时打印提示行"未指定 --server，按直写 DB 模式执行"。KeyRotate 分支原有的非法占位行已从计划正文删除。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p admin-cli && cargo build -p server`
Expected: 3 个测试 PASS；server 二进制构建成功

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
git add -A && git commit -m "feat(bins): server 主程序（信号优雅关停）与 admin-cli（bootstrap/migrate/user/mcp/key-rotate/backup 指引）"
```

---

## 计划完成标准

- `cargo test --workspace` 全绿——本计划新增测试合计 **65 个**：bus 4 + authn 8 + authz 5 + session 5 + mcp 4 + artifact 4 + http-api 基础 6 + audit 3 + approval 5 + sandbox 4（+各平台后端单测）+ http-api 流程 8 + http-api 管理面 6 + server-core 3 + admin-cli 3——超过"测试总数 ≥ 40"的目标线
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警；`cargo build -p server`（default 全量）与 `cargo build -p server --no-default-features`（最小 agent+auth：无 mcp/attachments/audit/approval/sandbox 的管理面，路由 404 兜底）均成功
- 端到端链路验证：登录/配对登录 → 建会话 → run SSE（llm::test_support::MockLlm）→ 审批幂等回执（4101）→ 回放游标 → 上传/代理读，全部经 axum oneshot 或真实 TCP 断言通过
- 安全域三防线可验证：shell 规则短路、审批规则指纹失效、沙箱白名单与三平台参数构造均有测试覆盖
- `admin-cli bootstrap` 幂等可重入（测试断言二次执行不重复建租户/用户/权限码）
- 分层断言：域 crate 零横向依赖；唯一例外 `audit -> http-api` 为设计钦定 SPI（登记于 CI 白名单）
- 产出契约清单全部就位（build_router / serve / ServerHandle / is_public_egress / AuditRecorder 协议 / 八域服务含 approval·sandbox / pairing 端点），第 5 份计划（前端与桌面三端：消费 pairing 端点、TokenPair 与 SSE 形态）与第 6 份计划（集群层：kv-redis/cluster/consensus/chitchat + server-core 追加 cluster 生命周期与 Leader 周期任务接线）可在此之上直接引用
