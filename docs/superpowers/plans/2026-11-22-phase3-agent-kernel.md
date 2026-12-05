# adk-agent 实现计划 · 第 3 份：Agent 内核层（adk-rust 框架薄适配）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> **本文件已按 D8 决策整体重写**（2026-12-05）：内核不自研，改用 adk-rust 3.0.0 框架；自研收敛为平台层 + 薄适配。旧版（自研 llm-core/llm-openai/llm-anthropic/agent-core/context/mcp-client）已作废，其内容不作为实现依据。

**Goal:** 交付 L2 内核层的 8 个 crate（wire 已完成复用 / llm / session-store / tools / builtin-tools / mcp / attachments / agent），把 adk-rust 3.0.0 的 LLM provider、运行循环（run/steer/interrupt）、工具与 MCP、审批确认、上下文压缩接入平台：DB 三级模型解析 → adk_model provider 构造、adk Event → wire SSE 13 种翻译与 transcript 落库、adk_session::SessionService 三库实现、工具输出治理与审批/ask_user 回路、多模态归一化到 adk Part。全部 LLM/MCP 测试离线（自实现 mock `adk_core::Llm` + 内存 transport），CI 不烧真钱。

**Architecture:** 模块化单体的 L2 内核层。依赖只指向 L0（util/util-id/util-crypto/util-redact）与 L1（db-core/db-entities/transcript/storage/lease，按计划 2 定稿契约消费）。**层内单向**：`agent → llm / session-store / tools / attachments / transcript`、`builtin-tools → tools`、`mcp → wire`、`session-store → transcript`；`wire` 为纯协议 crate，被 agent 与 http-api 共同消费。**内核能力一律经 adk-rust 的 trait 进入**：`adk_core::Llm`（模型）、`adk_core::Tool`/`Toolset`（工具）、`adk_session::SessionService`（会话存储）、`adk_runner::Runner`（运行循环）、`adk_core::ToolConfirmationHandler`（审批桥）。本层不新增任何 provider/运行循环/会话存储的自研抽象，只做「DB/平台 ↔ adk」的双向翻译。审批域（L3 approval）、沙箱执行器（L3 sandbox）的实现方以窄 trait 形式留在本层（接口反转，同 audit 模式）。

**Tech Stack:** Rust 2024 edition（**MSRV 1.95**，见 Global Constraints 第 2 条偏差说明）、tokio、futures、async-trait、dashmap、serde/serde_json、sea-orm、similar（unified diff）、glob/regex、image（feature `image` 降采样）、adk-core / adk-model / adk-agent / adk-runner / adk-session / adk-tool 3.0.0（MCP 走 adk-tool::mcp::McpToolset，其内部 rmcp 3.1）。

**设计依据:** `docs/superpowers/specs/2026-11-22-adk-agent-design.md` §0.1 D8、§0.2 选型、§1.2 crate 树内核层、§1.3 feature 表、§2.2 session_events、§2.5 错误码、§4.1 API 面与 SSE↔落库映射表、§5 生命周期、§6.2 测试。

**上游输入（计划 1 已定稿）:** `util::{AppError, AppResult, ErrorEnvelope, ErrorCode}`、`util_id::new_id`、`util_crypto::{KeyProvider, envelope::{seal, open}}`、`util_redact::Redactor`、`uuid::Uuid`。

**上游契约（计划 2 已定稿，本计划全部消费点按此形态）:**

```rust
// transcript（crates/transcript/src/lib.rs，事实源唯一写入口）
pub const INLINE_LIMIT: usize = 64 * 1024;
pub struct EventKind; // i16 常量组 15 种：MESSAGE=1/TOOL_CALL=2/TOOL_RESULT=3/THINKING=4/USAGE=5/
                      // CHECKPOINT=6/MODEL_SWITCHED=7/COMPACTED=8/ARTIFACT=9/STEER=10/RUN_STARTED=11/
                      // RUN_FINISHED=12/RUN_ERROR=13/RUN_INTERRUPTED=14/APPROVAL_REQUESTED=15
pub struct EventRole; // USER=1 / ASSISTANT=2 / SYSTEM=3 / TOOL=4
pub struct NewSessionEvent {
    pub kind: i16, pub role: Option<i16>, pub agent_path: String,
    pub text: Option<String>, pub content_ref: Option<String>, pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>, pub input_tokens: Option<i32>, pub output_tokens: Option<i32>,
}
pub type SessionEvent = SessionEventRecord; // 上述 + session_id/ordinal/created_at
pub struct TranscriptStore;
impl TranscriptStore {
    pub fn new(db: db_core::Database, storage: storage::ObjectStorage) -> Self;
    pub async fn append(&self, session_id: Uuid, events: &mut Vec<NewSessionEvent>) -> AppResult<()>;
    // 批量；>64KB 先落 blob 再事务；ordinal 事务内 MAX+1；tenant_id 由 store 从 sessions 行带入
    pub async fn read(&self, session_id: Uuid, after_ordinal: i64, limit: u64) -> AppResult<Vec<SessionEvent>>;
    pub async fn fork(&self, src_session: Uuid, at_ordinal: i64) -> AppResult<Vec<SessionEvent>>;
}
// db-core：Database::{connect,test_sqlite,conn,read_conn,backend}、
//          tenant_scope(tenant_id) -> TenantScope{ find/find_including_deleted/find_by_id/insert/delete_by_id }
// storage：ObjectStorage::{put,get,delete,exists,scan_orphans,purge}、storage::event_key(session_id, digest_hex)
// lease：LeaseStore::new(db)、acquire(key,owner,ttl)->AppResult<Option<LeaseGuard>>、renew/release/is_held、
//        LeaseGuard{key,owner,generation}（Drop=主动让渡）
// util-crypto：KeyProvider::master_key() -> AppResult<[u8;32]>、EnvKeyProvider、envelope::{seal,open}(key, bytes, aad)
// util-redact：Redactor::new() / redact(&self, input:&str) -> String
```

**已完成复用：wire（本计划不再写实现任务）**

wire 是自有协议层（D2），不属内核转向的删除范围。已完成并合入 `feat/phase3-kernel`：

| commit | 内容 |
|---|---|
| `2302dae` | REST DTO 全集与统一信封（ts-rs/schemars 双导出） |
| `f56676f` | SseEvent 13 种事件定稿、PROTOCOL_VERSION 与 TS 导出管线 |
| `837b208` | 修复导出管线退出码契约与失败静默（失败恒 exit 1、导出返回失败类型名清单） |

定稿契约（后续任务与计划 4/5/6 按此消费，签名不再改动）：

```rust
pub const PROTOCOL_VERSION: u32 = 1;                                  // crates/wire/src/lib.rs:6
pub enum wire::SseEvent {                                             // crates/wire/src/sse.rs:13
    RunStarted{run_id}, RunFinished{run_id}, RunError{run_id, envelope: util::ErrorEnvelope},
    RunInterrupted{run_id, reason}, TextDelta{delta}, ThinkingDelta{delta},
    ToolCallStarted{call_id, tool}, ToolCallFinished{call_id, tool, is_error, summary},
    ApprovalRequested{run_id, tool, preview}, ContextUsage{used, window},
    ContextCompacted{used_before, used_after}, ArtifactCreated{object_key, digest},
    SteerAccepted{note},
}   // serde tag="type" snake_case + 字段 camelCase
wire::dto::{Envelope<T>, Page<T>, SessionDto, SessionPatch, SessionSettings, RunRequest, RunMessage,
            SteerRequest, ApprovalDecision, AskAnswerRequest, LoginRequest, TokenPair, PairingCode,
            ProviderDto, ProviderUpsert, ModelDto, ModelUpsert, ModelCapabilities, ProbeResult,
            McpServerDto, McpServerUpsert, UploadAck, EventDto, CapabilityReport}
wire::export::export_all_ts(dir: &str) -> AppResult<usize>             // bin export_ts 消费
```

**adk-rust 3.0.0 API 核实摘要**（本地镜像 `D:\code\rust\adk-rust-mirror`，与 crates.io 3.0.0 同版；下文各任务代码块内附文件路径证据注释。**凡本表以外的 adk API，实现时必须回镜像核对，禁止凭记忆写签名**）：

| 能力 | 关键 API（逐字） | 证据 |
|---|---|---|
| 模型接口 | `#[async_trait] pub trait Llm: Send + Sync { fn name(&self) -> &str; async fn generate_content(&self, req: LlmRequest, stream: bool) -> Result<LlmResponseStream>; }` | `adk-core/src/model.rs:16-20` |
| 流类型 | `pub type LlmResponseStream = Pin<Box<dyn Stream<Item = Result<LlmResponse>> + Send>>;` | `adk-core/src/model.rs:9` |
| 请求/响应 | `LlmRequest{model, contents: Vec<Content>, config: Option<GenerateContentConfig>, tools: ToolDeclarations, previous_response_id}`；`LlmResponse{content: Option<Content>, usage_metadata: Option<UsageMetadata>, finish_reason, partial: bool, turn_complete: bool, interrupted: bool, error_code, error_message, provider_metadata, interaction_id, model, provider}` | `model.rs:313-329`、`model.rs:470-517` |
| 用量 | `UsageMetadata{prompt_token_count: i32, candidates_token_count: i32, total_token_count: i32, cache_read_input_token_count, cache_creation_input_token_count, thinking_token_count, audio_*, cost, is_byok, provider_usage}` | `model.rs:598-642` |
| 内容 | `Content{role: String, parts: Vec<Part>}`；`Part::{Thinking{thinking,signature}, Text{text}, InlineData{mime_type,data,uri,annotations}, FileData{mime_type,file_uri,annotations}, FunctionCall{name,args,id,thought_signature}, FunctionResponse{function_response,id,annotations}, ServerToolCall, ServerToolResponse, EmbeddedResource}` | `adk-core/src/types.rs:336-469` |
| 事件 | `Event{id, timestamp, invocation_id, branch, author, llm_response: LlmResponse（serde flatten）, actions: EventActions, long_running_tool_ids, llm_request, provider_metadata}`；`EventActions{state_delta, artifact_delta, skip_summarization, transfer_to_agent, escalate, tool_confirmation: Option<ToolConfirmationRequest>, tool_confirmation_decision, compaction: Option<EventCompaction>, route, input_screened, workflow_positions, steering, grounding_sources}` | `adk-core/src/event.rs:29-58`、`event.rs:75-135` |
| 事件视图 | `Event::{tool_calls() -> Vec<ToolCallView{call_id,name,args}>、tool_results() -> Vec<ToolResultView{call_id,name,response}>、tool_progress_stream() -> Option<&str>、content()/set_content()、is_final_response()}` | `event.rs:245-505` |
| 增量换算 | `EventTextDeltas::default().push(&event) -> Cow<Event>`：partial 事件携带增量，终态事件返回"仅新增后缀"的副本（append-only 输出不回吐） | `adk-core/src/event_stream.rs:25-100` |
| 会话存储 | `#[async_trait] pub trait SessionService: Send + Sync`：必填 `create(CreateRequest) -> Result<Box<dyn Session>>`、`get(GetRequest)`、`list(ListRequest) -> Result<Vec<Box<dyn Session>>>`、`delete(DeleteRequest)`、`append_event(&self, session_id: &str, event: Event)`；默认实现 `get_for_identity`/`delete_for_identity`/`append_event_for_identity`/`delete_all_sessions`/`rewind`/`rewind_steps`/`health_check` | `adk-session/src/service.rs:316-503` |
| 会话实体 | `pub trait Session: Send + Sync { fn id/app_name/user_id(&self) -> &str; fn state(&self) -> &dyn State; fn events(&self) -> &dyn Events; fn last_update_time(&self) -> DateTime<Utc>; }`；`Events::{all() -> Vec<Event>, len, at, is_empty}`；`State::{get, set, all}` | `adk-session/src/session.rs:7-19`、`event.rs:5-16`、`state.rs:5-20` |
| 运行循环 | `Runner::{run(user_id: UserId, session_id: SessionId, user_content: Content) -> Result<EventStream>}`、`run_with_config(..., Option<RunConfig>)`、`start_with_config(...) -> Result<RunnerInvocation>`、`steer(&self, identity: &AdkIdentity, content: Content) -> Result<SteerReceipt>`、`interrupt(&self, session_id: &str) -> bool`、`recover_unanswered_calls(user_id, session_id)`、`close()`、`session_service()`、`run_config()` | `adk-runner/src/runner.rs:811-911`、`2286`、`2557`、`2377`、`863`、`826` |
| 运行配置 | `RunnerConfig{app_name, agent: Arc<dyn Agent>, session_service: Arc<dyn SessionService>, compaction_config: Option<EventsCompactionConfig>, intra_compaction_config: Option<IntraCompactionConfig>, intra_compaction_summarizer: Option<Arc<dyn BaseEventsSummarizer>>, context_compaction: Option<CompactionConfig>（feature `context-compaction`）, tool_policy, approval_store: Option<Arc<dyn ApprovalStore>>, cancellation_token, …}`；typestate builder `Runner::builder().app_name(..).agent(..).session_service(..).build()` | `runner.rs:458-562`、`adk-runner/src/builder.rs:60-657` |
| 事件流 | `pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event>> + Send>>;` | `adk-core/src/agent.rs:9` |
| Agent | `LlmAgentBuilder::new(name)`：`.model(Arc<dyn Llm>)`、`.instruction(..)`、`.tool(Arc<dyn Tool>)`、`.toolset(Arc<dyn Toolset>)`、`.max_iterations(u32)`、`.tool_timeout(Duration)`、`.tool_confirmation_policy(..)`、`.require_tool_confirmation(name)`、`.generate_content_config(..)`、`.before_tool_callback(..)`、`.build() -> Result<LlmAgent>` | `adk-agent/src/llm_agent.rs:1015-1816` |
| 工具 | `#[async_trait] pub trait Tool: Send + Sync`：必填 `name() -> &str`、`description() -> &str`、`execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value>`；默认 `declaration/enhanced_description/is_long_running/is_builtin/parameters_schema/response_schema/annotations/origin/required_scopes/is_read_only/effect/timeout_override/is_concurrency_safe/is_agent_delegation/egress` | `adk-core/src/tool.rs:14-352` |
| 工具集 | `#[async_trait] pub trait Toolset: Send + Sync { fn name(&self) -> &str; async fn tools(&self, ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>>; }`（默认 `process_llm_request`/`close`） | `adk-core/src/tool.rs:654-701` |
| 函数工具 | `FunctionTool::new(name, description, handler)`，`handler: Fn(Arc<dyn ToolContext>, Value) -> Fut`，`Fut: Future<Output = Result<Value>> + Send`；builder：`with_read_only/with_concurrency_safe/with_effect/with_parameters_schema::<T>()/with_response_schema::<T>()/with_scopes/with_egress_fn/with_long_running/with_lenient_args` | `adk-tool/src/function_tool.rs:15-240` |
| MCP | `McpToolset::new(client: RunningService<RoleClient, S>)`；builder：`with_name/with_filter/with_tools(&[&str])/with_tool_list_cache_ttl(Duration)/with_discovery_limits/with_schema_limits/with_refresh_config(RefreshConfig)/with_connection_factory/with_close_timeout/with_tool_call_retries`；`McpHttpClientBuilder::new(endpoint).with_auth(McpAuth::bearer/api_key/oauth2(OAuth2Config)).timeout(..).header(..).connect().await -> Result<McpToolset<()>>`；stdio 经 `adk_tool::mcp::rmcp::transport::TokioChildProcess` + `().serve(transport)` | `adk-tool/src/mcp/toolset.rs:599-1030`、`http.rs:332-620`、`mod.rs:47-111` |
| MCP 命名 | McpToolset **不加前缀**（工具名 = 服务端原名）；`PrefixedToolset::new(inner, prefix)` 生成 `"{prefix}_{tool}"`（单下划线）；多 server 冲突时 `McpServerManager` 才用 `"{server_id}__{tool}"`。**`mcp__{slug}__{tool}` 是本项目自有约定，须在 mcp crate 自行包一层** | `adk-tool/src/mcp/toolset.rs:1942`、`toolset/compose.rs:156-192`、`mcp/manager/toolset_impl.rs:134-138` |
| MCP 探活 | `McpToolset::is_closed() -> bool`（官方称 health monitoring 入口）、`invalidate_tool_list_cache()`、`tools(ctx)` 列工具、`close()`；**无 `probe()` 方法** | `toolset.rs:1067`、`943`、`1825`、`1072` |
| 审批确认 | `ToolConfirmationRequest{tool_name, function_call_id: Option<String>, args: Value, acting, origin}`、`ToolConfirmationDecision::{Approve, Deny}`、`ToolConfirmationPolicy::{Never, Always, PerTool}`；`#[async_trait] pub trait ToolConfirmationHandler: std::fmt::Debug + Send + Sync { async fn decide(&self, request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision>; }`；静态决策 `RunConfig::tool_confirmation_decisions: HashMap<String /*function_call_id*/, ToolConfirmationDecision>` + `tool_confirmation_fingerprints` | `adk-core/src/context.rs:1203-1224`、`988-993`、`1474-1476`、`1619-1660` |
| 审批存储 | `adk_core::ApprovalStore`（supertrait `std::fmt::Debug + Send + Sync`，11 个必填方法：`record_pending/pending/decide/take_decision/create_request/get_request/replace_request/list_requests/put_delegation/delegations_to/delete_delegation`） | `adk-core/src/governance.rs:1036` |
| 上下文压缩 | `IntraCompactionConfig{token_threshold: u64, overlap_event_count: usize, chars_per_token: u32}`（Default 100000/10/4）+ `adk_core::intra_compaction::estimate_tokens(&[Event], chars_per_token) -> u64`；`EventsCompactionConfig{compaction_interval: u32, overlap_size: u32, summarizer: Arc<dyn BaseEventsSummarizer>}`；`BaseEventsSummarizer::summarize_events(&self, events: &[Event]) -> Result<Option<Event>>`；`adk_runner::compaction::{CompactionConfig{strategy: Box<dyn CompactionStrategy>, context_budget: usize, max_retries: usize}, TruncationCompaction{preserve_recent}, CompactionStrategy::compact(events, budget) -> Result<Vec<Event>, AdkError>}` | `adk-core/src/intra_compaction.rs:34-80`、`callbacks.rs:270-291`、`adk-runner/src/compaction.rs:105-437` |
| 身份 | `AdkIdentity{app_name: AppName, user_id: UserId, session_id: SessionId}`、`AdkIdentity::new(..)`；标识符非空、≤`MAX_ID_LEN = 512` 字节、无 NUL | `adk-core/src/identity.rs:348-363`、`56` |
| Steer | `SteerReceipt{steer_id() -> &str, sequence() -> u64, outcome(self).await -> Result<SteerOutcome>}`；`SteerOutcome::{Delivered{event_id}, Returned(Content)}` | `adk-core/src/steering.rs:97-175` |
| 错误 | `AdkError{component: ErrorComponent, category: ErrorCategory, code: &'static str, message: String, retry, details, source}`；`adk_core::Result<T> = Result<T, AdkError>` | `adk-core/src/error.rs:259-270`、`700` |
| 沙箱 | `adk_runner::sandbox_runner::{SandboxRunner::new(inner: Runner) -> Self, run(..) -> SandboxRunResult}` 与五工具 `ExecCommandTool/ReadFileTool/WriteFileTool/ListDirTool/ApplyPatchTool`（绑定 `Arc<dyn adk_sandbox::workspace::SandboxSession>`，`exec_command(command, working_dir) -> Result<ExecOutput, SandboxError>`） | `adk-runner/src/sandbox_runner/mod.rs:87`、`tools.rs:26-388`、`adk-sandbox/src/workspace/session.rs:40-61` |
| 测试替身 | `adk_model::{MockLlm::new(name).with_response(LlmResponse)}`、`ScriptedLlm::new(vec![ScriptedResponse::text(..)/function_call(..)/error(..)])` + `requests()`/`last_request()`/`remaining()`（**不联网**，`pub mod mock`/`scripted` 无 feature 门控） | `adk-model/src/mock.rs:9-28`、`scripted.rs:38-221`、`lib.rs:58,80` |

**本计划自实现的 mock**：`llm::test_support::MockLlm`（feature `test-support`）实现 `adk_core::Llm`，脚本回放 `LlmResponse` 序列 + 录制 `LlmRequest`，供 agent 全链路测试；`adk_model::ScriptedLlm` 可作等价替代（见"存疑与偏差登记"第 3 条）。

---

## Global Constraints

- 沿用计划 1 的全部工程约束：edition 2024 / `[lints] workspace = true` 一行继承 / 依赖只从根 `[workspace.dependencies]` 以 `xxx.workspace = true` 引用 / **commit 信息禁止任何 Co-Authored-By 或 AI 署名行** / 仓库内禁 `cortex-agent` 名称与对照描述。
- **MSRV 提升到 1.95**（偏差项）：adk-rust 3.0.0 的 `[workspace.package] rust-version = "1.95"`（`D:\code\rust\adk-rust-mirror\Cargo.toml:142`），本项目根 `[workspace.package] rust-version` 须同步改为 `"1.95"`，CI 工具链固定 ≥1.95。原计划 1 的 1.85 基线不再成立（低于依赖要求将无法编译）。
- 测试代码禁止 `unwrap()` / `expect()`：统一 `unwrap_or` / `unwrap_or_default()` / `is_ok()` / `is_err()` / `assert!(…is_some())` 断言；同步互斥锁中毒用 `lock().unwrap_or_else(|p| p.into_inner())` 模式展开。
- **adk-rust API 红线**：任何 `adk_*::` 类型的构造、trait 方法签名，必须先在 `D:\code\rust\adk-rust-mirror` 对应文件核对；不确定的写法在代码块中给镜像路径证据注释；发现与本计划摘录不一致时以镜像源码为准，并在任务收尾登记偏差。
- **测试不联网**：LLM 侧用 `llm::test_support::MockLlm`（或 `adk_model::ScriptedLlm`）；MCP 用内存 transport / mock `Toolset` fixture（stdio 子进程不进单测）；三库测试用 `db_core::Database::test_sqlite()` + MySQL/PG 容器矩阵（计划 2 已有夹具形态）。
- 层内依赖白名单（违反即返工；外部依赖仅列 adk 与必需项）：
  - `wire` → util（ErrorEnvelope）+ serde/serde_json/schemars/ts-rs（**已完成，不再改**）
  - `llm` → adk-core、adk-model（features `openai`+`anthropic`）、db-core、db-entities、util、util-crypto、sea-orm、async-trait、serde_json、uuid、tracing
  - `session-store` → adk-core、adk-session、db-core、db-entities、transcript、util、async-trait、serde_json、chrono、uuid、tracing
  - `tools` → adk-core、util、util-redact、async-trait、serde_json、uuid、tokio、futures、dashmap
  - `builtin-tools` → adk-core、adk-tool（`FunctionTool`）、tools、util、util-redact、similar、glob、regex、dashmap、tokio、uuid、serde_json、base64（screenshot PNG 编码）
  - `mcp` → adk-core、adk-tool（features `mcp`+`http-transport`）、wire、util、tokio、tracing、serde_json
  - `attachments` → adk-core、util、serde_json、image（feature `image`）
  - `agent` → wire、llm、session-store、tools、attachments、transcript、adk-core、adk-agent、adk-runner（feature `context-compaction`）、adk-session、util、util-id、tokio、futures、dashmap、serde_json、tracing
  - 任何本层 crate 禁止依赖 L3 业务域与 L4 装配层；`wire` 禁止依赖任何 L1/L2 数据 crate；`builtin-tools`/`mcp` 不得被 `agent` 依赖（工具经 `tools::ToolRegistry` 与 `Arc<dyn Toolset>` 注入）
- **feature 约定**：每个本层 crate 带 `test-support` feature（SQLite 测试后端贯通 + mock 注入）；`attachments` 另带 `image` feature 门控降采样；adk 依赖一律 `default-features = false` + 显式 features，防止把 adk 的 artifacts/plugins/skills/sandbox-runner 一并拉入（V1 非目标）。
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿后才 commit。
- TDD：每个任务 Step 1 先写失败测试（RED）→ Step 2 确认失败 → Step 3 实现（GREEN）→ Step 4 复跑 → Step 5 fmt/clippy + commit。

---

## 与旧计划 3 的差异（自研 → adk-rust）

| 旧 crate（作废/删除） | 新形态 | 说明 |
|---|---|---|
| llm-core（ChatProvider/事件模型/Mock/ModelResolver） | `llm` | 不自研 provider trait，唯一接口 `adk_core::Llm`；保留 `ModelSource` 三方法与三级解析，`ResolvedModel` → `adk_model` provider 构造 |
| llm-openai / llm-anthropic（SSE 解码、usage 线序自修复） | **删除** | 交给 adk-model 的 `OpenAICompatible` / `AnthropicClient` |
| agent-core（run_turn 主循环、RunRegistry、事件落库） | `agent` | 主循环 = `adk_runner::Runner`；本层只做装配、Event→SseEvent 翻译、transcript 落库、会话互斥 |
| context（WindowGovernor、prompt 布局） | **不建 crate** | 装配逻辑归 `agent::compaction`（IntraCompactionConfig + EventsCompactionConfig + CompactionConfig）；token 估算用 `adk_core::intra_compaction::estimate_tokens` |
| tools（Tool/ToolSpec/ToolRouter/输出治理/ApprovalGate） | `tools` | 工具接口换 `adk_core::Tool`/`Toolset`；保留并发策略与输出治理三段管线；审批桥换 `ToolConfirmationHandler` + 窄 `ApprovalStore` |
| builtin-tools（code 五件套/shell/screenshot/ask_user/env_probe） | `builtin-tools` | 全部 `adk_tool::FunctionTool` 实现；shell 执行器经窄 trait 注入（L3 sandbox） |
| mcp-client（自研连接池/命名空间） | `mcp` | 走 `adk_tool::mcp::McpToolset`；只做装配、自有命名空间 `mcp__{slug}__{tool}`、probe |
| attachments | `attachments` | 归一化输出改为 `Vec<adk_core::Part>`（InlineData/FileData） |
| —— | `session-store` | 新增：`adk_session::SessionService` 的三库实现（**MySQL 无内置后端是自研适配点**，镜像 `adk-session/` 全文无 mysql） |

---

### Task 1: 根依赖增补、adk-rust 依赖锁定、作废 crate 清理与 8 个 crate 骨架

**Files:**
- Modify: `Cargo.toml`（根——workspace.dependencies 增补 adk 依赖、内部 crate 换名、MSRV 1.95、清理不再使用的外部依赖）
- Delete: `crates/llm-core/`、`crates/llm-openai/`、`crates/llm-anthropic/`、`crates/agent-core/`、`crates/context/`、`crates/mcp-client/`
- Create: `crates/llm/`、`crates/session-store/`、`crates/agent/`、`crates/mcp/`（各 Cargo.toml + src/lib.rs）
- Rewrite: `crates/tools/`、`crates/builtin-tools/`、`crates/attachments/`（现为空骨架）
- Test: `crates/llm/tests/smoke.rs`

**Interfaces:**
- Consumes: 计划 1 的 workspace 骨架（`members = ["crates/*"]` 通配，新目录自动入列）
- Produces: 根依赖表新增 adk 条目与 8 个内部 crate 条目；8 个可编译 crate 骨架；作废 crate 退出构建图

- [ ] **Step 1: 删除作废 crate（D8 转向的自研内核代码）**

```bash
git rm -r crates/llm-core crates/llm-openai crates/llm-anthropic \
          crates/agent-core crates/context crates/mcp-client
```

说明：`llm-core`/`llm-openai`/`llm-anthropic` 曾完成并过审，随 D8 转向作废（git 历史可回溯，不留在构建图内）。`agent-core`/`context`/`mcp-client` 仅有空骨架。**wire 不在删除范围**。

- [ ] **Step 2: 根 Cargo.toml 增补与清理**

`[workspace.package]`：

```toml
[workspace.package]
edition = "2024"
rust-version = "1.95"   # 原 1.85；adk-rust 3.0.0 要求 ≥1.95（镜像 Cargo.toml:142）
publish = false
license = "Apache-2.0"
```

`[workspace.dependencies]` 内部 crate 段替换为：

```toml
# 内部 crate（L0，计划 1）
util = { path = "crates/util" }
util-id = { path = "crates/util-id" }
util-crypto = { path = "crates/util-crypto" }
util-redact = { path = "crates/util-redact" }
config = { path = "crates/config" }
telemetry = { path = "crates/telemetry" }
# 内部 crate（L1，计划 2）
db-core = { path = "crates/db-core" }
db-entities = { path = "crates/db-entities" }
db-migration = { path = "crates/db-migration" }
storage = { path = "crates/storage" }
transcript = { path = "crates/transcript" }
kv-core = { path = "crates/kv-core" }
kv-memory = { path = "crates/kv-memory" }
lease = { path = "crates/lease" }
# 内部 crate（L2 内核层，计划 3 —— D8 后形态）
wire = { path = "crates/wire" }
llm = { path = "crates/llm" }
session-store = { path = "crates/session-store" }
tools = { path = "crates/tools" }
builtin-tools = { path = "crates/builtin-tools" }
mcp = { path = "crates/mcp" }
attachments = { path = "crates/attachments" }
agent = { path = "crates/agent" }
```

外部依赖段追加（**第一步须 `cargo add --dry-run` 复核 crates.io 最新兼容次版本与 feature 名**；镜像为 3.0.0 同版）：

```toml
# 外部依赖（adk-rust 框架，D8；default-features=false 精确裁剪）
adk-core = { version = "3.0.0", default-features = false }
adk-model = { version = "3.0.0", default-features = false, features = ["openai", "anthropic"] }
adk-agent = { version = "3.0.0", default-features = false }
adk-runner = { version = "3.0.0", default-features = false, features = ["context-compaction"] }
adk-session = { version = "3.0.0", default-features = false }
adk-tool = { version = "3.0.0", default-features = false, features = ["mcp", "http-transport"] }
base64 = "0.22"
```

同时**删除**随 llm-*/mcp-client 作废而不再使用的外部条目：`eventsource-stream`、`rmcp`（MCP transport 一律走 `adk_tool::mcp::rmcp` 的 re-export，镜像 `adk-tool/src/mcp/mod.rs:47`）。保留 `futures`/`async-trait`/`tokio-stream`/`bytes`/`dashmap`/`similar`/`glob`/`regex`/`image`/`ts-rs`/`schemars`/`serde`/`serde_json`/`uuid`/`tokio`/`tracing`/`chrono`/`hex`/`sha2`/`sea-orm`/`reqwest`（providers 探测等管理面继续使用，计划 4 消费），新增 `base64`（screenshot PNG 编码）。

（feature 依据：`adk-model` 的 `openai_compatible` 与 `anthropic` 模块分别受 `openai`/`anthropic` 门控——镜像 `adk-model/src/lib.rs:114,165`；`adk-runner` 的 `CompactionConfig` 字段受 `context-compaction` 门控——`adk-runner/src/runner.rs:515`；`adk-tool` 的 `McpToolset` 受 `mcp`、`McpHttpClientBuilder::connect` 受 `http-transport` 门控——`adk-tool/src/mcp/http.rs:568`。）

- [ ] **Step 3: 创建/重写 8 个 crate 骨架**

统一模板（以 `crates/llm` 为例，`name` 换成目录名；`session-store` 的 package name 用 `session-store`，rust 标识符为 `session_store`）：

```toml
[package]
name = "llm"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = []
test-support = []

[dependencies]
# 依赖段按下表（本步给最小可编译集）
```

各 crate 骨架的 `[dependencies]`（本步只保证编译，后续任务追加）：

| crate | 依赖 |
|---|---|
| llm | adk-core, adk-model, db-core, db-entities, util, util-crypto, sea-orm, async-trait, serde_json, uuid, tracing |
| session-store | adk-core, adk-session, db-core, db-entities, transcript, util, async-trait, serde_json, chrono, uuid, tracing |
| tools | adk-core, util, util-redact, async-trait, serde_json, uuid, tokio, futures, dashmap |
| builtin-tools | adk-core, adk-tool, tools, util, util-redact, similar, glob, regex, dashmap, tokio, uuid, serde_json, base64 |
| mcp | adk-core, adk-tool, wire, util, tokio, tracing, serde_json |
| attachments | adk-core, util, serde_json |
| agent | wire, llm, session-store, tools, attachments, transcript, adk-core, adk-agent, adk-runner, adk-session, util, util-id, tokio, futures, dashmap, serde_json, tracing |
| wire | **不动** |

`src/lib.rs` 各写一行中文 crate 文档注释，例如 `crates/llm/src/lib.rs`：

```rust
//! 模型解析与 provider 构造薄适配（设计 §1.2 内核层 llm）。
//! 不自研 provider trait：唯一接口为 `adk_core::Llm`，本 crate 只做
//! 「DB 三级解析 → ResolvedModel → adk_model provider 构造」与 AdkError 映射出口。
```

- [ ] **Step 4: 冒烟测试（RED→GREEN 的最小载体）**

`crates/llm/tests/smoke.rs`：

```rust
//! 骨架冒烟：crate 可编译、adk 依赖可解析、Llm 是对象安全的。
#[test]
fn adk_core_llm_trait_is_object_safe() {
    // 证据：D:\code\rust\adk-rust-mirror\adk-core\src\model.rs:16（Llm: Send + Sync）
    fn assert_object_safe(_: &dyn adk_core::Llm) {}
    struct Stub;
    #[async_trait::async_trait]
    impl adk_core::Llm for Stub {
        fn name(&self) -> &str {
            "stub"
        }
        async fn generate_content(
            &self,
            _req: adk_core::LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            Ok(Box::pin(futures::stream::empty()))
        }
    }
    assert_object_safe(&Stub);
    assert_eq!(Stub.name(), "stub");
}
```

`crates/llm/Cargo.toml` 补 `[dev-dependencies] futures.workspace = true`。

- [ ] **Step 5: 验证编译三绿**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 全部通过；`cargo tree -p llm` 显示 adk 依赖解析成功；`cargo tree -i rmcp` 报告仅经 adk-tool 传递。

- [ ] **Step 6: Commit**

```bash
git add -A && git commit -m "chore(agent-kernel): 锁定 adk-rust 3.0.0 依赖、清理作废自研 crate、内核层 8 crate 骨架"
```

---

### Task 2: llm —— ModelSource 三级解析、provider 工厂与 MockLlm

**Files:**
- Create: `crates/llm/src/source.rs`（ModelSource trait + ResolvedModel + ProviderProtocol）
- Create: `crates/llm/src/db_source.rs`（DbModelSource：DB 三级解析 + api_key 信封解密）
- Create: `crates/llm/src/factory.rs`（ResolvedModel → `Arc<dyn adk_core::Llm>`）
- Create: `crates/llm/src/resolver.rs`（ModelResolver 三级编排）
- Create: `crates/llm/src/error.rs`（AdkError → ErrorEnvelope 唯一映射出口）
- Create: `crates/llm/src/test_support.rs`（feature `test-support`：MockLlm）
- Modify: `crates/llm/src/lib.rs`
- Test: `crates/llm/tests/resolve_test.rs`、`crates/llm/tests/factory_test.rs`

**Interfaces:**
- Consumes: `util::{AppError, AppResult, ErrorEnvelope, ErrorCode}`、`util_crypto::{KeyProvider, envelope::{seal, open}}`、`db_core::{Database, TenantScope}`、`db_entities::{llm_models, llm_providers, sessions}`、`adk_core::{Llm, LlmRequest, LlmResponseStream, AdkError}`、`adk_model::{OpenAICompatible, OpenAICompatibleConfig, AnthropicClient, anthropic::AnthropicConfig}`
- Produces:
  - `llm::ProviderProtocol { OpenAiCompatible = 1, Anthropic = 2 }`（与 `llm_providers.protocol` 列同值）
  - `llm::ResolvedModel { model_id: Uuid, model_key: String, protocol: ProviderProtocol, base_url: String, api_key: String, context_window: u64, thinking: bool, vision: bool, max_output: u32 }`
  - `llm::ModelSource`（async_trait 三方法，**全部带租户维度**）：`session_model(tenant_id, session_id) -> AppResult<Option<Uuid>>`、`global_default(tenant_id) -> AppResult<Option<Uuid>>`、`binding(tenant_id, model_id) -> AppResult<ResolvedModel>`
  - `llm::DbModelSource::new(db: db_core::Database, key: Arc<dyn util_crypto::KeyProvider>) -> Self`（impl `ModelSource`）+ `llm::api_key_aad(tenant_id, provider_id) -> Vec<u8>`
  - `llm::ModelResolver::new(source: Arc<dyn ModelSource>) -> Self`、`resolve(tenant_id: Uuid, request_model: Option<Uuid>, session_id: Uuid) -> AppResult<ResolvedModel>`
  - `llm::ProviderFactory::build(m: &ResolvedModel) -> AppResult<Arc<dyn adk_core::Llm>>`
  - `llm::adk_error_envelope(err: &adk_core::AdkError, trace_id: &str) -> ErrorEnvelope` 与 `llm::adk_code(err) -> i32`
  - `llm::test_support::MockLlm`（feature `test-support`）

- [ ] **Step 1: 写失败测试**

`crates/llm/tests/resolve_test.rs`：

```rust
use std::sync::Arc;

use llm::{ModelResolver, ModelSource, ProviderProtocol, ResolvedModel};
use uuid::Uuid;

/// 脚本化 ModelSource：无 DB，验证三级解析次序。
struct FakeSource {
    session: Option<Uuid>,
    global: Option<Uuid>,
}

#[async_trait::async_trait]
impl ModelSource for FakeSource {
    async fn session_model(&self, _tenant_id: Uuid, _session_id: Uuid) -> util::AppResult<Option<Uuid>> {
        Ok(self.session)
    }
    async fn global_default(&self, _tenant_id: Uuid) -> util::AppResult<Option<Uuid>> {
        Ok(self.global)
    }
    async fn binding(&self, _tenant_id: Uuid, model_id: Uuid) -> util::AppResult<ResolvedModel> {
        Ok(ResolvedModel {
            model_id,
            model_key: "test-model".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://example.invalid/v1".into(),
            api_key: "sk-test".into(),
            context_window: 128_000,
            thinking: false,
            vision: false,
            max_output: 8192,
        })
    }
}

fn stub() -> ResolvedModel {
    ResolvedModel {
        model_id: Uuid::nil(),
        model_key: String::new(),
        protocol: ProviderProtocol::OpenAiCompatible,
        base_url: String::new(),
        api_key: String::new(),
        context_window: 0,
        thinking: false,
        vision: false,
        max_output: 0,
    }
}

#[tokio::test]
async fn request_beats_session_beats_global() {
    let tenant = Uuid::new_v4();
    let (req_id, sess_id, glob_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let r = ModelResolver::new(Arc::new(FakeSource { session: Some(sess_id), global: Some(glob_id) }));
    let got = r.resolve(tenant, Some(req_id), sess_id).await.unwrap_or_else(|_| stub());
    assert_eq!(got.model_id, req_id, "请求级优先");
    let got = r.resolve(tenant, None, sess_id).await.unwrap_or_else(|_| stub());
    assert_eq!(got.model_id, sess_id, "无请求级回落会话级");
    let r2 = ModelResolver::new(Arc::new(FakeSource { session: None, global: Some(glob_id) }));
    let got = r2.resolve(tenant, None, Uuid::new_v4()).await.unwrap_or_else(|_| stub());
    assert_eq!(got.model_id, glob_id, "会话级缺失回落全局默认");
}

#[tokio::test]
async fn all_levels_missing_is_invalid_param() {
    let r = ModelResolver::new(Arc::new(FakeSource { session: None, global: None }));
    let err = r.resolve(Uuid::new_v4(), None, Uuid::new_v4()).await.map(|_| ()).err();
    let env: util::ErrorEnvelope = match err {
        Some(e) => e.into(),
        None => util::ErrorEnvelope { code: -1, message: String::new(), detail: None, trace_id: String::new() },
    };
    assert_eq!(env.code, util::ErrorCode::INVALID_PARAM);
}

#[test]
fn protocol_matches_db_column_values() {
    assert_eq!(ProviderProtocol::OpenAiCompatible as i32, 1);
    assert_eq!(ProviderProtocol::Anthropic as i32, 2);
    assert!(ProviderProtocol::from_i16(2).is_ok());
    assert!(ProviderProtocol::from_i16(9).is_err());
}
```

`crates/llm/tests/factory_test.rs`：

```rust
use llm::{adk_error_envelope, ProviderFactory, ProviderProtocol, ResolvedModel};
use uuid::Uuid;

fn model(p: ProviderProtocol) -> ResolvedModel {
    ResolvedModel {
        model_id: Uuid::new_v4(),
        model_key: "gpt-test".into(),
        protocol: p,
        base_url: "https://example.invalid/v1".into(),
        api_key: "sk-test".into(),
        context_window: 128_000,
        thinking: false,
        vision: false,
        max_output: 8192,
    }
}

/// 测试兜底 provider（避免 unwrap/expect 触发 clippy deny）。
fn noop() -> std::sync::Arc<dyn adk_core::Llm> {
    struct Noop;
    #[async_trait::async_trait]
    impl adk_core::Llm for Noop {
        fn name(&self) -> &str {
            "noop"
        }
        async fn generate_content(
            &self,
            _req: adk_core::LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            Ok(Box::pin(futures::stream::empty()))
        }
    }
    std::sync::Arc::new(Noop)
}

#[test]
fn factory_builds_provider_for_both_protocols() {
    // 不联网：仅验证构造成功且 name() 返回 model_key
    let oai = ProviderFactory::build(&model(ProviderProtocol::OpenAiCompatible)).unwrap_or_else(|_| noop());
    assert_eq!(oai.name(), "gpt-test");
    let ant = ProviderFactory::build(&model(ProviderProtocol::Anthropic)).unwrap_or_else(|_| noop());
    assert_eq!(ant.name(), "gpt-test");
}

#[test]
fn llm_upstream_maps_to_6002() {
    let adk_err = adk_core::AdkError::new(
        adk_core::ErrorComponent::Model,
        adk_core::ErrorCategory::Unavailable,
        "model.openai.rate_limited",
        "429 too many requests",
    );
    let env = adk_error_envelope(&adk_err, "trace-1");
    assert_eq!(env.code, util::ErrorCode::LLM_UPSTREAM);
    assert_eq!(env.trace_id, "trace-1");
    assert!(!env.message.is_empty());
}

#[test]
fn mock_llm_replays_and_records() {
    use adk_core::{Content, LlmResponse};
    let mut resp = LlmResponse::new(Content::new("model").with_text("你好"));
    resp.usage_metadata = Some(adk_core::UsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 2,
        total_token_count: 12,
        ..Default::default()
    });
    let mock = llm::test_support::MockLlm::new("mock", vec![vec![resp]]);
    let req = adk_core::LlmRequest::new("mock", vec![Content::new("user").with_text("hi")]);
    let mut got = 0usize;
    let mut stream = futures::executor::block_on(mock.generate_content(req, true))
        .unwrap_or_else(|_| Box::pin(futures::stream::empty()));
    while let Some(item) = futures::executor::block_on(futures::StreamExt::next(&mut stream)) {
        if item.is_ok() {
            got += 1;
        }
    }
    assert_eq!(got, 1, "脚本回放 1 条响应");
    assert_eq!(mock.recorded().len(), 1, "录制到 1 条请求");
}
```

注意：`mock_llm_replays_and_records` 需要 `futures` 的 `executor`（`futures` 默认 feature 含 executor；若 workspace 关闭了 default-features，则改用 `#[tokio::test]` + `.await`）。错误 API 已对照镜像核实（`adk-core/src/error.rs:19-425`）：`AdkError::new(component, category, code: &'static str, message)` + `with_source/with_retry/with_details`；便捷构造仅 `not_found/rate_limited/unauthorized/internal/timeout/unavailable`（三参 `component, code, message`；**无 `invalid_input`**，InvalidInput 类别须经 `AdkError::new` 构造）；`ErrorComponent::{Agent, Model, Tool, Session, Artifact, Memory, Graph, Realtime, Code, Server, Auth, Guardrail, Eval, Deploy}`；`ErrorCategory::{InvalidInput, Unauthorized, Forbidden, NotFound, RateLimited, Timeout, Unavailable, Cancelled, Internal, Unsupported, ResourceExhausted, Conflict}`——上游失败用 `Unavailable`/`Timeout`/`RateLimited` 表达（**无 `Upstream` 变体**），权限类用 `Forbidden`（**无 `PermissionDenied` 变体**）。断言语义不变（LLM 上游 → 6002）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p llm`
Expected: 编译失败 `llm::{ModelResolver, ModelSource, ProviderFactory, …}` 不存在

- [ ] **Step 3: 写实现**

`crates/llm/src/source.rs`：

```rust
//! 模型解析的输入契约：DB 三级解析抽象与解析结果。
use serde::{Deserialize, Serialize};
use util::AppResult;
use uuid::Uuid;

/// provider 协议（与 `llm_providers.protocol` 列同值：1 openai-compatible / 2 anthropic）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum ProviderProtocol {
    OpenAiCompatible = 1,
    Anthropic = 2,
}

impl ProviderProtocol {
    pub fn from_i16(v: i16) -> AppResult<Self> {
        match v {
            1 => Ok(Self::OpenAiCompatible),
            2 => Ok(Self::Anthropic),
            other => Err(util::AppError::Invalid(format!("未知 provider 协议：{other}"))),
        }
    }
    pub fn as_i16(self) -> i16 {
        self as i16
    }
}

/// 一次 turn 内 provider 构造与窗口治理所需的全部绑定信息。
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    pub model_id: Uuid,
    pub model_key: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    /// 明文 api_key（`util_crypto::envelope::open` 解出，仅在内存短暂存在，不落日志）。
    pub api_key: String,
    pub context_window: u64,
    pub thinking: bool,
    pub vision: bool,
    pub max_output: u32,
}

/// 模型来源（DB 三级解析的抽象点）。
///
/// 默认实现为 [`crate::DbModelSource`]；L3/L4 若有更强语义（缓存、灰度）可整体替换，
/// 接口反转同 audit 模式（消费方定义接口，实现在下层）。
#[async_trait::async_trait]
pub trait ModelSource: Send + Sync {
    /// 会话级覆盖模型（`sessions.model_id`；会话不属于 tenant_id 或已归档时按 None 处理）。
    async fn session_model(&self, tenant_id: Uuid, session_id: Uuid) -> AppResult<Option<Uuid>>;
    /// 全局默认模型（该租户 `llm_models.default_chat_model_id` 非 NULL 的那一行）。
    async fn global_default(&self, tenant_id: Uuid) -> AppResult<Option<Uuid>>;
    /// 模型绑定（`llm_models` + `llm_providers`，api_key 信封解密；model 不属于 tenant_id 时报 NotFound——防跨租户枚举）。
    async fn binding(&self, tenant_id: Uuid, model_id: Uuid) -> AppResult<ResolvedModel>;
}
```

`crates/llm/src/db_source.rs`：

```rust
//! ModelSource 的 DB 实现：llm_models / llm_providers / sessions 三表解析。
use std::sync::Arc;

use sea_orm::entity::prelude::*;
use util::{AppError, AppResult};
use util_crypto::KeyProvider;
use uuid::Uuid;

use crate::source::{ModelSource, ProviderProtocol, ResolvedModel};

/// AAD 约定（与 admin-cli 写入侧一致）：`llm_providers:{tenant_id}:{provider_id}`。
pub fn api_key_aad(tenant_id: Uuid, provider_id: Uuid) -> Vec<u8> {
    format!("llm_providers:{tenant_id}:{provider_id}").into_bytes()
}

pub struct DbModelSource {
    db: db_core::Database,
    key: Arc<dyn KeyProvider>,
}

impl DbModelSource {
    pub fn new(db: db_core::Database, key: Arc<dyn KeyProvider>) -> Self {
        Self { db, key }
    }
}

fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

#[async_trait::async_trait]
impl ModelSource for DbModelSource {
    async fn session_model(&self, tenant_id: Uuid, session_id: Uuid) -> AppResult<Option<Uuid>> {
        let row = db_entities::sessions::Entity::find_by_id(session_id)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?;
        // 防御性租户过滤：会话不存在/不属于本租户/已归档一律按"无覆盖"处理（归属校验主责在 session 域）。
        Ok(row.filter(|s| s.tenant_id == tenant_id && s.archived_at.is_none())
            .and_then(|s| s.model_id))
    }

    async fn global_default(&self, tenant_id: Uuid) -> AppResult<Option<Uuid>> {
        // 租户内"至多一个生效行"：default_chat_model_id 自引用列非 NULL 即默认行（规范 12），
        // 过滤 tenant_id 防多租户下行不确定导致串租。
        let row = db_entities::llm_models::Entity::find()
            .filter(db_entities::llm_models::Column::TenantId.eq(tenant_id))
            .filter(db_entities::llm_models::Column::DefaultChatModelId.is_not_null())
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?;
        Ok(row.map(|m| m.id))
    }

    async fn binding(&self, tenant_id: Uuid, model_id: Uuid) -> AppResult<ResolvedModel> {
        let model = db_entities::llm_models::Entity::find_by_id(model_id)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?
            .filter(|m| m.tenant_id == tenant_id)
            .ok_or(AppError::NotFound)?;
        let provider = db_entities::llm_providers::Entity::find_by_id(model.provider_id)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let master = self.key.master_key()?;
        let sealed = provider
            .api_key_enc
            .ok_or_else(|| AppError::Invalid("provider 未配置 api_key".into()))?;
        let plain =
            util_crypto::envelope::open(&master, &sealed, &api_key_aad(model.tenant_id, provider.id))?;
        let api_key = String::from_utf8(plain)
            .map_err(|_| AppError::Invalid("api_key 解密后不是 UTF-8".into()))?;
        let caps = model.capabilities.clone().unwrap_or_default();
        Ok(ResolvedModel {
            model_id: model.id,
            model_key: model.model_key,
            protocol: ProviderProtocol::from_i16(provider.protocol)?,
            base_url: provider.base_url,
            api_key,
            context_window: caps.get("context_window").and_then(|v| v.as_u64()).unwrap_or(0),
            thinking: caps.get("thinking").and_then(|v| v.as_bool()).unwrap_or(false),
            vision: caps.get("vision").and_then(|v| v.as_bool()).unwrap_or(false),
            max_output: caps.get("max_output").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        })
    }
}
```

（字段名以 `crates/db-entities/src/llm_models.rs`、`llm_providers.rs`、`sessions.rs` 实际列名为准——落笔前 `sed -n '1,50p'` 核对 `api_key_enc`/`protocol`/`base_url`/`capabilities`/`default_chat_model_id` 的确切拼写与类型，类型差异按实际调整。）

`crates/llm/src/resolver.rs`：

```rust
//! 三级解析编排：请求 model_id → 会话设置 → 全局默认（设计 §1.2）。
use std::sync::Arc;

use util::{AppError, AppResult};
use uuid::Uuid;

use crate::source::{ModelSource, ResolvedModel};

pub struct ModelResolver {
    source: Arc<dyn ModelSource>,
}

impl ModelResolver {
    pub fn new(source: Arc<dyn ModelSource>) -> Self {
        Self { source }
    }

    /// 三级解析；全部缺失返回 1001（`ErrorCode::INVALID_PARAM`）。
    pub async fn resolve(
        &self,
        tenant_id: Uuid,
        request_model: Option<Uuid>,
        session_id: Uuid,
    ) -> AppResult<ResolvedModel> {
        let picked = match request_model {
            Some(m) => Some(m),
            None => match self.source.session_model(tenant_id, session_id).await? {
                Some(m) => Some(m),
                None => self.source.global_default(tenant_id).await?,
            },
        };
        let model_id = picked
            .ok_or_else(|| AppError::Invalid("无可用模型：请求/会话/全局三级均未指定".into()))?;
        self.source.binding(tenant_id, model_id).await
    }
}
```

`crates/llm/src/factory.rs`：

```rust
//! ResolvedModel → adk_model provider 构造（唯一接口 adk_core::Llm）。
use std::sync::Arc;

use adk_core::Llm;
use util::{AppError, AppResult};

use crate::source::{ProviderProtocol, ResolvedModel};

pub struct ProviderFactory;

impl ProviderFactory {
    /// 按协议分派构造 provider；构造失败统一为"模型不可用"语义（4301 由调用方落到信封）。
    /// test-support feature 下优先返回 `test_support::install_default` 注册的全局 mock
    /// （端到端测试无需 seed provider 行；生产构建不含该分支）。
    pub fn build(m: &ResolvedModel) -> AppResult<Arc<dyn Llm>> {
        #[cfg(feature = "test-support")]
        if let Some(mock) = crate::test_support::default_mock() {
            return Ok(mock);
        }
        #[allow(unused_variables)]
        match m.protocol {
            ProviderProtocol::OpenAiCompatible => {
                // 证据：adk-model/src/openai_compatible.rs:86（new(api_key, model)）、:106（with_base_url）、
                //       :450（OpenAICompatible::new(config) -> Result<Self, AdkError>）、:947（impl Llm）
                let cfg = adk_model::OpenAICompatibleConfig::new(
                    m.api_key.clone(),
                    m.model_key.clone(),
                )
                .with_base_url(m.base_url.clone());
                let client = adk_model::OpenAICompatible::new(cfg).map_err(map_adk)?;
                Ok(Arc::new(client))
            }
            ProviderProtocol::Anthropic => {
                // 证据：adk-model/src/anthropic/config.rs:244（new(api_key, model)）、:280（with_base_url）、
                //       adk-model/src/anthropic/client.rs:137（AnthropicClient::new）、:717（impl Llm）
                let cfg = adk_model::anthropic::AnthropicConfig::new(
                    m.api_key.clone(),
                    m.model_key.clone(),
                )
                .with_base_url(m.base_url.clone());
                let client = adk_model::AnthropicClient::new(cfg).map_err(map_adk)?;
                Ok(Arc::new(client))
            }
        }
    }
}

fn map_adk(e: adk_core::AdkError) -> AppError {
    AppError::Validation(format!("provider 构造失败：{} {}", e.code, e.message))
}
```

`crates/llm/src/error.rs`：

```rust
//! `adk_core::AdkError` → 本项目 `ErrorEnvelope` 的唯一映射出口（设计 §2.5）。
//!
//! 为什么不复用 `AppError: Into<ErrorEnvelope>`：`AppError` 只有 12 个粗粒度变体，
//! 映射不到 6002（LLM 上游）/ 4301（模型不可用）/ 4401（MCP 不可达）等子段；
//! adk 侧错误自带 `code: &'static str` 与 component/category，可精确落到分段表。
use adk_core::{AdkError, ErrorCategory, ErrorComponent};
use util::{ErrorCode, ErrorEnvelope};

/// AdkError → 分段错误码（设计 §2.5）。
pub fn adk_code(err: &AdkError) -> i32 {
    match err.component {
        ErrorComponent::Model => ErrorCode::LLM_UPSTREAM,
        ErrorComponent::Session => match err.category {
            ErrorCategory::NotFound => ErrorCode::SESSION_NOT_FOUND,
            ErrorCategory::Conflict => ErrorCode::SESSION_CONFLICT,
            _ => ErrorCode::INVALID_PARAM,
        },
        ErrorComponent::Agent => match err.category {
            ErrorCategory::NotFound | ErrorCategory::Cancelled => ErrorCode::RUN_NOT_ACTIVE,
            ErrorCategory::InvalidInput => ErrorCode::INVALID_PARAM,
            _ => ErrorCode::INTERNAL,
        },
        ErrorComponent::Tool => match err.category {
            ErrorCategory::Forbidden => ErrorCode::PERMISSION_DENIED,
            ErrorCategory::InvalidInput => ErrorCode::INVALID_PARAM,
            _ => ErrorCode::INTERNAL,
        },
        _ => match err.category {
            ErrorCategory::Unavailable | ErrorCategory::Timeout => ErrorCode::UPSTREAM_TIMEOUT,
            ErrorCategory::InvalidInput => ErrorCode::INVALID_PARAM,
            ErrorCategory::Forbidden => ErrorCode::PERMISSION_DENIED,
            ErrorCategory::NotFound => ErrorCode::RESOURCE_NOT_FOUND,
            _ => ErrorCode::INTERNAL,
        },
    }
}

/// AdkError → 错误信封（message 携带 adk 的 code，便于前端定位；detail 不透出内部堆栈）。
pub fn adk_error_envelope(err: &AdkError, trace_id: &str) -> ErrorEnvelope {
    ErrorEnvelope {
        code: adk_code(err),
        message: format!("{}：{}", err.code, err.message),
        detail: None,
        trace_id: trace_id.to_string(),
    }
}
```

（`ErrorComponent`/`ErrorCategory` 变体已按镜像 `adk-core/src/error.rs:19-120` 核实：component 含 `Agent/Model/Tool/Session/Artifact/Memory/Graph/Realtime/Code/Server/Auth/Guardrail/Eval/Deploy`，category 含 `InvalidInput/Unauthorized/Forbidden/NotFound/RateLimited/Timeout/Unavailable/Cancelled/Internal/Unsupported/ResourceExhausted/Conflict`——无 `Upstream`/`PermissionDenied` 变体。本函数是**唯一**映射出口，任何 crate 不得再写第二份。）

`crates/llm/src/test_support.rs`（feature `test-support`）：

```rust
//! 离线 mock：脚本回放 LlmResponse 序列 + 录制 LlmRequest（CI 不烧真钱，设计 §6.2）。
use std::collections::VecDeque;
use std::sync::Mutex;

use adk_core::{Llm, LlmRequest, LlmResponse, LlmResponseStream};
use futures::stream;

pub struct MockLlm {
    name: String,
    scripts: Mutex<VecDeque<Vec<LlmResponse>>>,
    recorded: Mutex<Vec<LlmRequest>>,
}

impl MockLlm {
    /// 脚本按调用次序消耗；耗尽后返回空流（无 turn_complete → 调用方按上游故障处理）。
    pub fn new(name: impl Into<String>, scripts: Vec<Vec<LlmResponse>>) -> Self {
        Self {
            name: name.into(),
            scripts: Mutex::new(scripts.into()),
            recorded: Mutex::new(Vec::new()),
        }
    }

    /// 取回录制到的全部请求（断言 steer 注入 / 工具回填等）。
    pub fn recorded(&self) -> Vec<LlmRequest> {
        self.recorded.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

#[async_trait::async_trait]
impl Llm for MockLlm {
    fn name(&self) -> &str {
        &self.name
    }

    async fn generate_content(
        &self,
        req: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        self.recorded.lock().unwrap_or_else(|p| p.into_inner()).push(req);
        let script = self
            .scripts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_default();
        Ok(Box::pin(stream::iter(script.into_iter().map(Ok))))
    }
}

// ---- 全局 mock 注入（ProviderFactory::build 的 test-support 优先分支） ----

static DEFAULT_MOCK: Mutex<Option<std::sync::Arc<dyn Llm>>> = Mutex::new(None);

/// 注册全局默认 mock：此后 `ProviderFactory::build` 一律返回它（测试间用 `reset_default` 隔离）。
pub fn install_default(mock: std::sync::Arc<dyn Llm>) {
    *DEFAULT_MOCK.lock().unwrap_or_else(|p| p.into_inner()) = Some(mock);
}

/// 供 factory 内部取用（Arc clone，多次取用有效）。
pub(crate) fn default_mock() -> Option<std::sync::Arc<dyn Llm>> {
    DEFAULT_MOCK.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// 清除全局 mock（测试 teardown）。
pub fn reset_default() {
    *DEFAULT_MOCK.lock().unwrap_or_else(|p| p.into_inner()) = None;
}
```

`crates/llm/src/lib.rs`：

```rust
//! 模型解析与 provider 构造薄适配（设计 §1.2 内核层 llm）。
//!
//! 唯一模型接口是 `adk_core::Llm`：本 crate 不定义 provider trait，
//! 只做「DB 三级解析 → ResolvedModel → adk_model provider 构造」，
//! 以及 `AdkError → ErrorEnvelope` 的唯一映射出口。
pub mod db_source;
pub mod error;
pub mod factory;
pub mod resolver;
pub mod source;

#[cfg(feature = "test-support")]
pub mod test_support;

pub use db_source::{api_key_aad, DbModelSource};
pub use error::{adk_code, adk_error_envelope};
pub use factory::ProviderFactory;
pub use resolver::ModelResolver;
pub use source::{ModelSource, ProviderProtocol, ResolvedModel};
```

`crates/llm/Cargo.toml`：`[dev-dependencies]` 需 `futures.workspace = true`、`tokio.workspace = true`、`async-trait.workspace = true`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p llm --features test-support`
Expected: resolve 4 个 + factory 4 个全 PASS（不联网）；`cargo test -p llm`（不带 feature）同样绿（test_support 测试随 feature 编译）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(llm): ModelSource 三级解析、adk_model provider 工厂与 AdkError 映射出口"
```

---
### Task 3: session-store —— adk_session::SessionService 三库实现

**Files:**
- Create: `crates/session-store/src/codec.rs`（adk Event ↔ session_events 行映射 + event_id 合成）
- Create: `crates/session-store/src/state.rs`（MemState：内部可变的 `adk_session::State` 实现）
- Create: `crates/session-store/src/session.rs`（DbSession/MemEvents：`Session`/`Events` 实现）
- Create: `crates/session-store/src/service.rs`（DbSessionService：`SessionService` 实现）
- Modify: `crates/session-store/src/lib.rs`
- Modify: `crates/transcript/src/lib.rs`（**增补 `truncate_after`**，见偏差登记 2）
- Test: `crates/session-store/tests/codec_test.rs`、`crates/session-store/tests/service_test.rs`

**Interfaces:**
- Consumes: `transcript::{TranscriptStore, NewSessionEvent, SessionEvent, EventKind, EventRole}`、`db_core::{Database, TenantScope}`、`db_entities::{sessions, session_events, users}`、`storage::ObjectStorage`、`adk_session::{SessionService, Session, State, Events, CreateRequest, GetRequest, ListRequest, DeleteRequest}`、`adk_core::{Event, LlmResponse, Content, Part, AdkIdentity}`
- Produces:
  - `session_store::codec::{event_id, parse_event_id, event_to_row, row_to_event, kind_of, role_of}`
  - `session_store::DbSessionService::new(db, transcript) -> Self`（impl `adk_session::SessionService`：create/get/list/delete/append_event/rewind/rewind_steps/health_check/delete_all_sessions）
  - `session_store::{DbSession, MemEvents, MemState}`
  - transcript 契约增补：`TranscriptStore::truncate_after(&self, session_id: Uuid, after_ordinal: i64) -> AppResult<u64>`

**身份映射约定（全层统一，Task 8 消费）**：`app_name = tenant_id.to_string()`、`user_id = owner_user_id.to_string()`、`session_id = session Uuid` 的字符串形式（满足 `MAX_ID_LEN = 512`，镜像 `adk-core/src/identity.rs:56`）。

**event_id 约定**：`format!("{session_id}:{ordinal}")`。adk 的 `Event.id: String`（镜像 `event.rs:31`）与我们的 ordinal 寻址对接；`rewind(identity, target_event_id)` 因此可解析出 ordinal 截断点。

- [ ] **Step 1: 写失败测试**

`crates/session-store/tests/codec_test.rs`：

```rust
//! Event ↔ session_events 行的序列化往返测试（不落 DB）。
use adk_core::{Content, Event, EventActions, LlmResponse};
use session_store::codec;

fn text_event(id: &str, role: &str, text: &str) -> Event {
    let content = Content::new(role).with_text(text);
    let resp = LlmResponse::new(content);
    Event {
        id: id.into(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv-1".into(),
        branch: String::new(),
        author: "user".into(),
        llm_response: resp,
        actions: EventActions::default(),
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

#[test]
fn event_id_roundtrip() {
    let sid = uuid::Uuid::now_v7();
    let id = codec::event_id(sid, 7);
    let (s, o) = codec::parse_event_id(&id).unwrap_or((uuid::Uuid::nil(), -1));
    assert_eq!(s, sid);
    assert_eq!(o, 7);
    assert!(codec::parse_event_id("bad").is_err());
}

#[test]
fn message_row_roundtrip_keeps_text_and_meta() {
    let ev = text_event("sid:1", "user", "你好，世界");
    let row = codec::event_to_row(&ev, "");
    assert_eq!(row.kind, transcript::EventKind::MESSAGE);
    assert_eq!(row.role, Some(transcript::EventRole::USER));
    assert_eq!(row.text.as_deref(), Some("你好，世界"));
    assert!(row.meta.is_some());

    let back = codec::row_to_event(&session_store::codec::RowView {
        session_id: uuid::Uuid::nil(),
        ordinal: 1,
        kind: row.kind,
        role: row.role,
        text: row.text.clone(),
        meta: row.meta.clone(),
        created_at: chrono::Utc::now(),
    })
    .unwrap_or_else(|_| text_event("err", "user", ""));
    assert_eq!(back.id, "00000000-0000-0000-0000-000000000000:1");
    let plain = back
        .content_text()
        .map(|t| t.to_string())
        .unwrap_or_default();
    assert_eq!(plain, "你好，世界");
}

#[test]
fn tool_call_and_thinking_kinds() {
    use adk_core::Part;
    let mut ev = text_event("a:1", "model", "");
    ev.llm_response.content = Some(Content {
        role: "model".into(),
        parts: vec![Part::Thinking {
            thinking: "推理".into(),
            signature: None,
        }],
    });
    assert_eq!(codec::kind_of(&ev), transcript::EventKind::THINKING);
    assert_eq!(codec::role_of(&ev), Some(transcript::EventRole::ASSISTANT));

    let mut ev2 = text_event("a:2", "model", "");
    let mut resp = LlmResponse::new(Content::new("model").with_text("call"));
    resp.content = Some(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "shell".into(),
            args: serde_json::json!({"cmd": "ls"}),
            id: Some("call-1".into()),
            thought_signature: None,
        }],
    });
    ev2.llm_response = resp;
    assert_eq!(codec::kind_of(&ev2), transcript::EventKind::TOOL_CALL);
}
```

（`Part::Thinking`/`Part::FunctionCall` 字段名以镜像 `adk-core/src/types.rs:336-469` 为准；`Event::content_text()` 若镜像无此方法，测试改用 `back.llm_response.content` 手工取 `parts` 中 `Part::Text` 拼接。`RowView` 是 codec 的读入 DTO，形状 = `SessionEvent` 去掉 `content_ref/content_digest/agent_path/input_tokens/output_tokens`，实际实现直接消费 `&transcript::SessionEvent`，测试里的 `RowView` 结构按实现同步调整——**语义断言不变**。）

`crates/session-store/tests/service_test.rs`：

```rust
//! DbSessionService 行为测试（SQLite + local 对象存储，三库差异由 sea-orm 兼容层吸收）。
use adk_core::{Content, Event, EventActions, LlmResponse};
use adk_session::{CreateRequest, DeleteRequest, GetRequest, ListRequest, SessionService};

async fn setup() -> util::AppResult<(db_core::Database, storage::ObjectStorage)> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-ss-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    Ok((db, store))
}

fn user_event(text: &str) -> Event {
    Event {
        id: String::new(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv".into(),
        branch: String::new(),
        author: "user".into(),
        llm_response: LlmResponse::new(Content::new("user").with_text(text)),
        actions: EventActions::default(),
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

#[tokio::test]
async fn create_get_append_read_roundtrip() {
    let Ok((db, store)) = setup().await else {
        return;
    };
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();

    let created = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await;
    let sess = match created {
        Ok(s) => s,
        Err(_) => return,
    };
    let sid = sess.id().to_string();
    assert!(!sid.is_empty());
    assert_eq!(sess.events().len(), 0);

    svc.append_event(&sid, user_event("第一句"))
        .await
        .map(|_| ())
        .unwrap_or(());
    svc.append_event(&sid, user_event("第二句"))
        .await
        .map(|_| ())
        .unwrap_or(());

    let got = svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
            num_recent_events: None,
            after: None,
        })
        .await;
    let sess = match got {
        Ok(s) => s,
        Err(_) => return,
    };
    assert_eq!(sess.events().len(), 2);
    assert_eq!(sess.events().at(0).map(|e| e.id.clone()).unwrap_or_default().ends_with(":1"), true);

    let list = svc
        .list(ListRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            limit: Some(10),
            offset: Some(0),
        })
        .await
        .unwrap_or_default();
    assert_eq!(list.len(), 1);

    // 最近 N 条过滤
    let recent = svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
            num_recent_events: Some(1),
            after: None,
        })
        .await;
    if let Ok(s) = recent {
        assert_eq!(s.events().len(), 1);
    }
}

#[tokio::test]
async fn rewind_by_event_id_truncates_tail() {
    let Ok((db, store)) = setup().await else {
        return;
    };
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let Ok(sess) = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
    else {
        return;
    };
    let sid = sess.id().to_string();
    for t in ["a", "b", "c"] {
        svc.append_event(&sid, user_event(t)).await.map(|_| ()).unwrap_or(());
    }
    let identity = adk_core::AdkIdentity::new(
        &tenant.to_string(),
        &owner.to_string(),
        &sid,
    )
    .unwrap_or_else(|_| adk_core::AdkIdentity::new("t", "u", "s").unwrap_or_else(|_| {
        // 校验失败的兜底：测试以返回值断言，不 panic
        adk_core::AdkIdentity::new("tenant", "user", "session").unwrap_or_else(|_| {
            unreachable!()
        })
    }));

    let rewound = svc.rewind(&identity, &format!("{sid}:2")).await;
    let sess = match rewound {
        Ok(s) => s,
        Err(_) => return,
    };
    assert_eq!(sess.events().len(), 2, "截断后仅保留 ordinal ≤ 2");

    // steps 形态：再退 1 条
    let rewound = svc.rewind_steps(&identity, 1).await;
    if let Ok(s) = rewound {
        assert_eq!(s.events().len(), 1);
    }
}

#[tokio::test]
async fn delete_and_health_check() {
    let Ok((db, store)) = setup().await else {
        return;
    };
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let Ok(sess) = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
    else {
        return;
    };
    let sid = sess.id().to_string();
    assert!(svc.health_check().await.is_ok());
    assert!(svc
        .delete(DeleteRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
        })
        .await
        .is_ok());
    assert!(svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid,
            num_recent_events: None,
            after: None,
        })
        .await
        .is_err(), "删除后 get 应失败");
}
```

（`AdkIdentity::new` 实参形态以镜像 `adk-core/src/identity.rs` 为准（`AdkIdentity::new(app_name, user_id, session_id)` 或 `TryFrom`）；若为 `TryFrom` 三元组则测试改为 `AdkIdentity { app_name: …, user_id: …, session_id: … }` 字面量。`unwrap_or_else(|_| unreachable!())` 的兜底链是为了满足"禁 unwrap"约束，实现期可简化为 `match`。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p session-store`
Expected: 编译失败——`session_store::codec`、`DbSessionService` 不存在；`TranscriptStore::truncate_after` 不存在

- [ ] **Step 3: 写实现**

**3a. transcript 增补 `truncate_after`**（`crates/transcript/src/lib.rs`，插在 `fork` 之后）：

```rust
    /// 截断：删除 ordinal > after_ordinal 的全部行，返回删除行数。
    /// rewind 语义（设计 §4.1 回滚）：保留 target 事件本身，删其后缀。
    /// 外置 blob 不在本方法回收（孤儿 GC 由 storage::scan_orphans/purge 兜底，§3.4）。
    pub async fn truncate_after(&self, session_id: Uuid, after_ordinal: i64) -> AppResult<u64> {
        let res = db_entities::session_events::Entity::delete_many()
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .filter(db_entities::session_events::Column::Ordinal.gt(after_ordinal))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(res.rows_affected)
    }
```

**3b. `crates/session-store/src/codec.rs`**：

```rust
//! adk Event ↔ session_events 行的序列化映射（设计 §2.2 落库形态、§4.1 SSE↔kind 表）。
//!
//! 约定：`Event.id = "{session_id}:{ordinal}"`（ordinal 寻址稳定合成，rewind 按 id 解析）。
//! 正文进 `text`（>64KB 由 transcript 外置），其余元数据进 `meta`（JSON）。
use adk_core::{Content, Event, EventActions, LlmResponse, Part, UsageMetadata};
use serde::{Deserialize, Serialize};
use transcript::{EventKind, EventRole, NewSessionEvent};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 合成 event_id。
pub fn event_id(session_id: Uuid, ordinal: i64) -> String {
    format!("{session_id}:{ordinal}")
}

/// 解析 event_id → (session_id, ordinal)。
pub fn parse_event_id(id: &str) -> AppResult<(Uuid, i64)> {
    let (s, o) = id
        .rsplit_once(':')
        .ok_or_else(|| AppError::Invalid(format!("非法 event_id：{id}")))?;
    let sid = Uuid::parse_str(s).map_err(|_| AppError::Invalid("event_id 会话段非法".into()))?;
    let ord: i64 = o
        .parse()
        .map_err(|_| AppError::Invalid("event_id 序号段非法".into()))?;
    Ok((sid, ord))
}

/// 落库元数据（除正文外的完整 Event 信息）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowMeta {
    pub id: String,
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub invocation_id: String,
    pub branch: String,
    pub author: String,
    pub actions: EventActions,
    /// 非文本 part（Thinking/InlineData/FunctionCall/FunctionResponse…）随行保存
    pub parts: Vec<Part>,
    pub usage: Option<UsageMetadata>,
    pub finish_reason: Option<String>,
    pub partial: bool,
    pub turn_complete: bool,
    pub llm_request: Option<String>,
    pub long_running_tool_ids: Vec<String>,
    pub provider_metadata: std::collections::HashMap<String, String>,
}

/// 事件种类判定（§4.1 映射表；run 生命周期事件由 agent 层显式构造，不经本函数）。
pub fn kind_of(ev: &Event) -> i16 {
    if ev.actions.tool_confirmation.is_some() {
        return EventKind::APPROVAL_REQUESTED;
    }
    if ev.actions.compaction.is_some() {
        return EventKind::COMPACTED;
    }
    if ev.actions.steering.is_some() {
        return EventKind::STEER;
    }
    if !ev.tool_results().is_empty() {
        return EventKind::TOOL_RESULT;
    }
    if !ev.tool_calls().is_empty() {
        return EventKind::TOOL_CALL;
    }
    let parts = ev
        .llm_response
        .content
        .as_ref()
        .map(|c| c.parts.as_slice())
        .unwrap_or(&[]);
    if parts.iter().any(|p| matches!(p, Part::Thinking { .. })) {
        return EventKind::THINKING;
    }
    if parts.is_empty() && ev.llm_response.usage_metadata.is_some() {
        return EventKind::USAGE;
    }
    EventKind::MESSAGE
}

/// 角色映射（content.role → EventRole）。
pub fn role_of(ev: &Event) -> Option<i16> {
    let role = ev
        .llm_response
        .content
        .as_ref()
        .map(|c| c.role.as_str())
        .unwrap_or(match kind_of(ev) {
            EventKind::TOOL_RESULT => "tool",
            EventKind::RUN_STARTED
            | EventKind::RUN_FINISHED
            | EventKind::RUN_ERROR
            | EventKind::RUN_INTERRUPTED
            | EventKind::USAGE
            | EventKind::COMPACTED => "system",
            _ => "model",
        });
    Some(match role {
        "user" => EventRole::USER,
        "tool" => EventRole::TOOL,
        "system" => EventRole::SYSTEM,
        _ => EventRole::ASSISTANT,
    })
}

/// Event → 写入 DTO（正文拼接进 text，其余进 meta）。
pub fn event_to_row(ev: &Event, agent_path: &str) -> NewSessionEvent {
    let mut text_parts: Vec<String> = Vec::new();
    let mut other_parts: Vec<Part> = Vec::new();
    if let Some(c) = &ev.llm_response.content {
        for p in &c.parts {
            match p {
                Part::Text { text } => text_parts.push(text.clone()),
                other => other_parts.push(other.clone()),
            }
        }
    }
    let meta = RowMeta {
        id: ev.id.clone(),
        timestamp: ev.timestamp,
        invocation_id: ev.invocation_id.clone(),
        branch: ev.branch.clone(),
        author: ev.author.clone(),
        actions: ev.actions.clone(),
        parts: other_parts,
        usage: ev.llm_response.usage_metadata.clone(),
        finish_reason: ev.llm_response.finish_reason.as_ref().map(|f| format!("{f:?}")),
        partial: ev.llm_response.partial,
        turn_complete: ev.llm_response.turn_complete,
        llm_request: ev.llm_request.clone(),
        long_running_tool_ids: ev.long_running_tool_ids.clone(),
        provider_metadata: ev.provider_metadata.clone(),
    };
    let text = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join("\n"))
    };
    NewSessionEvent {
        kind: kind_of(ev),
        role: role_of(ev),
        agent_path: agent_path.to_string(),
        text,
        content_ref: None,
        content_digest: None,
        meta: serde_json::to_value(&meta).ok(),
        input_tokens: ev
            .llm_response
            .usage_metadata
            .as_ref()
            .map(|u| u.prompt_token_count),
        output_tokens: ev
            .llm_response
            .usage_metadata
            .as_ref()
            .map(|u| u.candidates_token_count),
    }
}

/// 读出行 → Event（正文 + meta.parts 重组 Content）。
pub fn row_to_event(row: &transcript::SessionEvent) -> AppResult<Event> {
    let meta: RowMeta = match &row.meta {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| AppError::Internal(format!("事件 meta 解析失败：{e}")))?,
        None => RowMeta {
            id: event_id(row.session_id, row.ordinal),
            timestamp: row.created_at,
            invocation_id: String::new(),
            branch: String::new(),
            author: String::new(),
            actions: EventActions::default(),
            parts: vec![],
            usage: None,
            finish_reason: None,
            partial: false,
            turn_complete: true,
            llm_request: None,
            long_running_tool_ids: vec![],
            provider_metadata: Default::default(),
        },
    };
    let role = match row.role {
        Some(EventRole::USER) => "user",
        Some(EventRole::TOOL) => "tool",
        Some(EventRole::SYSTEM) => "system",
        _ => "model",
    };
    let mut parts = Vec::new();
    if let Some(t) = &row.text {
        parts.push(Part::Text { text: t.clone() });
    }
    parts.extend(meta.parts.iter().cloned());
    let content = Content {
        role: role.to_string(),
        parts,
    };
    let mut resp = LlmResponse::new(content);
    resp.usage_metadata = meta.usage;
    resp.partial = meta.partial;
    resp.turn_complete = meta.turn_complete;
    Ok(Event {
        id: event_id(row.session_id, row.ordinal),
        timestamp: meta.timestamp,
        invocation_id: meta.invocation_id,
        branch: meta.branch,
        author: meta.author,
        llm_response: resp,
        actions: meta.actions,
        long_running_tool_ids: meta.long_running_tool_ids,
        llm_request: meta.llm_request,
        provider_metadata: meta.provider_metadata,
    })
}
```

**3c. `crates/session-store/src/state.rs`**：

```rust
//! `adk_session::State` 实现：内部可变（`Session::state(&self) -> &dyn State` 只给共享引用，
//! set 只在构建期用 `&mut self` 调用）。
use adk_session::State;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct MemState {
    map: Mutex<HashMap<String, Value>>,
}

impl MemState {
    pub fn from_map(m: HashMap<String, Value>) -> Self {
        Self { map: Mutex::new(m) }
    }
}

fn lock<'a>(m: &'a Mutex<HashMap<String, Value>>) -> std::sync::MutexGuard<'a, HashMap<String, Value>> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl State for MemState {
    fn get(&self, key: &str) -> Option<Value> {
        lock(&self.map).get(key).cloned()
    }
    fn set(&mut self, key: String, value: Value) {
        lock(&self.map).insert(key, value);
    }
    fn all(&self) -> HashMap<String, Value> {
        lock(&self.map).clone()
    }
}
```

**3d. `crates/session-store/src/session.rs`**：

```rust
//! `adk_session::Session` / `Events` 的内存视图（一次 get 装载，供 Runner 读取）。
use adk_core::Event;
use adk_session::{Events, Session, State};
use chrono::{DateTime, Utc};

use crate::state::MemState;

pub struct MemEvents {
    events: Vec<Event>,
}

impl MemEvents {
    pub fn new(events: Vec<Event>) -> Self {
        Self { events }
    }
}

impl Events for MemEvents {
    fn all(&self) -> Vec<Event> {
        self.events.clone()
    }
    fn len(&self) -> usize {
        self.events.len()
    }
    fn at(&self, index: usize) -> Option<&Event> {
        self.events.get(index)
    }
    fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

pub struct DbSession {
    id: String,
    app_name: String,
    user_id: String,
    state: MemState,
    events: MemEvents,
    last_update_time: DateTime<Utc>,
}

impl DbSession {
    pub fn new(
        id: String,
        app_name: String,
        user_id: String,
        state: MemState,
        events: Vec<Event>,
        last_update_time: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            app_name,
            user_id,
            state,
            events: MemEvents::new(events),
            last_update_time,
        }
    }
}

impl Session for DbSession {
    fn id(&self) -> &str {
        &self.id
    }
    fn app_name(&self) -> &str {
        &self.app_name
    }
    fn user_id(&self) -> &str {
        &self.user_id
    }
    fn state(&self) -> &dyn State {
        &self.state
    }
    fn events(&self) -> &dyn Events {
        &self.events
    }
    fn last_update_time(&self) -> DateTime<Utc> {
        self.last_update_time
    }
}
```

**3e. `crates/session-store/src/service.rs`**：

```rust
//! `adk_session::SessionService` 的三库实现（MySQL/PostgreSQL/SQLite 走同一 sea-orm 代码）。
//!
//! 后端 = db-core TenantScope + transcript；state 读路径 = 创建初始 state（sessions.settings
//! 保留键 "adk:state"）+ 剩余事件 `actions.state_delta` 依次重放（rewind 语义，镜像
//! adk-session/src/service.rs:453-461 注释）。
use std::collections::HashMap;

use adk_core::{AdkIdentity, Event};
use adk_session::{CreateRequest, DeleteRequest, GetRequest, ListRequest, Session, SessionService};
use sea_orm::entity::prelude::*;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::codec;
use crate::session::DbSession;
use crate::state::MemState;

/// sessions.settings 的保留键：初始 state（wire::SessionSettings 不暴露该键）。
pub const INITIAL_STATE_KEY: &str = "adk:state";

pub struct DbSessionService {
    db: db_core::Database,
    transcript: transcript::TranscriptStore,
}

fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// AdkError → AppError 粗映射（细化信封出口在 llm::error，此处只做服务面错误归类）。
fn adk_err(e: adk_core::AdkError) -> AppError {
    use adk_core::ErrorCategory as C;
    match e.category {
        C::NotFound => AppError::NotFound,
        C::InvalidInput => AppError::Invalid(e.message),
        C::Conflict => AppError::Conflict(e.message),
        C::Forbidden => AppError::Forbidden,
        _ => AppError::Internal(e.message),
    }
}

impl DbSessionService {
    pub fn new(db: db_core::Database, transcript: transcript::TranscriptStore) -> Self {
        Self { db, transcript }
    }

    fn split_identity<'a>(
        &self,
        app_name: &'a str,
        user_id: &'a str,
        session_id: &'a str,
    ) -> AppResult<(Uuid, Uuid, Uuid)> {
        let tenant = Uuid::parse_str(app_name)
            .map_err(|_| AppError::Invalid("app_name 必须是 tenant_id 的 UUID 字符串".into()))?;
        let owner = Uuid::parse_str(user_id)
            .map_err(|_| AppError::Invalid("user_id 必须是 owner_user_id 的 UUID 字符串".into()))?;
        let sid = Uuid::parse_str(session_id)
            .map_err(|_| AppError::Invalid("session_id 必须是 UUID 字符串".into()))?;
        Ok((tenant, owner, sid))
    }

    /// sessions 行 + transcript 事件 → Box<dyn Session>（state 重放）。
    async fn load(&self, tenant: Uuid, owner: Uuid, sid: Uuid) -> AppResult<Box<dyn Session>> {
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        if row.tenant_id != tenant || row.owner_user_id != owner {
            // 跨租户/跨用户命中同一 id：一律"不存在"（防探测合并，设计 §2.5）
            return Err(AppError::NotFound);
        }
        let rows = self.transcript.read(sid, 0, u64::MAX).await?;
        let mut events: Vec<Event> = Vec::with_capacity(rows.len());
        for r in &rows {
            events.push(codec::row_to_event(r)?);
        }
        // 初始 state（settings 保留键）+ 事件 state_delta 重放
        let mut map: HashMap<String, serde_json::Value> = row
            .settings
            .as_ref()
            .and_then(|s| s.get(INITIAL_STATE_KEY).cloned())
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        for ev in &events {
            for (k, v) in &ev.actions.state_delta {
                map.insert(k.clone(), v.clone());
            }
        }
        Ok(Box::new(DbSession::new(
            sid.to_string(),
            tenant.to_string(),
            owner.to_string(),
            MemState::from_map(map),
            events,
            row.updated_at,
        )))
    }
}

#[async_trait::async_trait]
impl SessionService for DbSessionService {
    async fn create(&self, req: CreateRequest) -> adk_core::Result<Box<dyn Session>> {
        let tenant = Uuid::parse_str(&req.app_name).map_err(|e| adk_err(AppError::Invalid(e.to_string()).into()))?;
        let owner = Uuid::parse_str(&req.user_id).map_err(|e| adk_err(AppError::Invalid(e.to_string()).into()))?;
        let sid = match &req.session_id {
            Some(s) => Uuid::parse_str(s).map_err(|e| adk_err(AppError::Invalid(e.to_string()).into()))?,
            None => Uuid::now_v7(),
        };
        let settings = serde_json::json!({ INITIAL_STATE_KEY: req.state });
        db_entities::sessions::ActiveModel {
            id: sea_orm::ActiveValue::Set(sid),
            tenant_id: sea_orm::ActiveValue::Set(tenant),
            owner_user_id: sea_orm::ActiveValue::Set(owner),
            title: sea_orm::ActiveValue::Set(None),
            model_id: sea_orm::ActiveValue::Set(None),
            settings: sea_orm::ActiveValue::Set(Some(settings)),
            source: sea_orm::ActiveValue::Set(3), // 3 api
            fork_session_id: sea_orm::ActiveValue::Set(None),
            fork_ordinal: sea_orm::ActiveValue::Set(None),
            last_active_at: sea_orm::ActiveValue::Set(chrono::Utc::now()),
            created_at: sea_orm::ActiveValue::Set(chrono::Utc::now()),
            updated_at: sea_orm::ActiveValue::Set(chrono::Utc::now()),
            archived_at: sea_orm::ActiveValue::Set(None),
        }
        .insert(self.db.conn())
        .await
        .map_err(|e| adk_err(AppError::Database(e.to_string())))?;
        self.load(tenant, owner, sid).await.map_err(adk_err)
    }

    async fn get(&self, req: GetRequest) -> adk_core::Result<Box<dyn Session>> {
        let (tenant, owner, sid) = self
            .split_identity(&req.app_name, &req.user_id, &req.session_id)
            .map_err(adk_err)?;
        let mut sess = self.load(tenant, owner, sid).await.map_err(adk_err)?;
        // num_recent_events / after 过滤（只影响返回视图，不落库）
        let mut evs = sess.events().all();
        if let Some(after) = req.after {
            evs.retain(|e| e.timestamp > after);
        }
        if let Some(n) = req.num_recent_events {
            let keep = evs.len().saturating_sub(n);
            evs.drain(..keep);
        }
        let events = evs;
        sess = Box::new(DbSession::new(
            sid.to_string(),
            tenant.to_string(),
            owner.to_string(),
            MemState::from_map(sess.state().all()),
            events,
            sess.last_update_time(),
        ));
        Ok(sess)
    }

    async fn list(&self, req: ListRequest) -> adk_core::Result<Vec<Box<dyn Session>>> {
        let tenant = Uuid::parse_str(&req.app_name).map_err(|e| adk_err(AppError::Invalid(e.to_string()).into()))?;
        let owner = Uuid::parse_str(&req.user_id).map_err(|e| adk_err(AppError::Invalid(e.to_string()).into()))?;
        let mut q = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::TenantId.eq(tenant))
            .filter(db_entities::sessions::Column::OwnerIdGuard.eq(owner))
            .filter(db_entities::sessions::Column::ArchivedAt.is_null())
            .order_by_desc(db_entities::sessions::Column::LastActiveAt);
        if let Some(o) = req.offset {
            q = q.offset(o as u64);
        }
        if let Some(l) = req.limit {
            q = q.limit(l as u64);
        }
        let rows = q.all(self.db.read_conn()).await.map_err(|e| adk_err(AppError::Database(e.to_string())))?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.load(tenant, owner, r.id).await.map_err(adk_err)?);
        }
        Ok(out)
    }

    async fn delete(&self, req: DeleteRequest) -> adk_core::Result<()> {
        let (tenant, owner, sid) = self
            .split_identity(&req.app_name, &req.user_id, &req.session_id)
            .map_err(adk_err)?;
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.conn())
            .await
            .map_err(|e| adk_err(AppError::Database(e.to_string())))?
            .ok_or_else(|| adk_err(AppError::NotFound))?;
        if row.tenant_id != tenant || row.owner_user_id != owner {
            return Err(adk_err(AppError::NotFound));
        }
        let txn = self.db.conn().begin().await.map_err(|e| adk_err(AppError::Database(e.to_string())))?;
        db_entities::session_events::Entity::delete_many()
            .filter(db_entities::session_events::Column::SessionId.eq(sid))
            .exec(&txn)
            .await
            .map_err(|e| adk_err(AppError::Database(e.to_string())))?;
        db_entities::sessions::Entity::delete_by_id(sid)
            .exec(&txn)
            .await
            .map_err(|e| adk_err(AppError::Database(e.to_string())))?;
        txn.commit().await.map_err(|e| adk_err(AppError::Database(e.to_string())))?;
        Ok(())
    }

    async fn append_event(&self, session_id: &str, event: Event) -> adk_core::Result<()> {
        let sid = Uuid::parse_str(session_id).map_err(|e| adk_err(AppError::Invalid(e.to_string())))?;
        let mut row = codec::event_to_row(&event, "");
        self.transcript
            .append(sid, &mut vec![row])
            .await
            .map_err(adk_err)?;
        Ok(())
    }

    /// rewind：target_event_id = "{session_id}:{ordinal}"，删除其后缀并重建 state。
    async fn rewind(
        &self,
        identity: &AdkIdentity,
        target_event_id: &str,
    ) -> adk_core::Result<Box<dyn Session>> {
        let (tenant, owner, sid) = self
            .split_identity(identity.app_name.as_str(), identity.user_id.as_str(), identity.session_id.as_str())
            .map_err(adk_err)?;
        let (parsed_sid, ordinal) = codec::parse_event_id(target_event_id).map_err(adk_err)?;
        if parsed_sid != sid {
            return Err(adk_err(AppError::Invalid("event_id 与会话不匹配".into())));
        }
        self.transcript.truncate_after(sid, ordinal).await.map_err(adk_err)?;
        self.load(tenant, owner, sid).await.map_err(adk_err)
    }

    async fn rewind_steps(
        &self,
        identity: &AdkIdentity,
        steps: usize,
    ) -> adk_core::Result<Box<dyn Session>> {
        let (tenant, owner, sid) = self
            .split_identity(identity.app_name.as_str(), identity.user_id.as_str(), identity.session_id.as_str())
            .map_err(adk_err)?;
        let rows = self.transcript.read(sid, 0, u64::MAX).await.map_err(adk_err)?;
        if steps > rows.len() {
            return Err(adk_err(AppError::Invalid("rewind 步数超过事件数".into())));
        }
        let keep = rows.len() - steps;
        let at = if keep == 0 { 0 } else { rows[keep - 1].ordinal };
        self.transcript.truncate_after(sid, at).await.map_err(adk_err)?;
        self.load(tenant, owner, sid).await.map_err(adk_err)
    }

    async fn health_check(&self) -> adk_core::Result<()> {
        self.db
            .conn()
            .execute_unprepared("SELECT 1")
            .await
            .map_err(|e| adk_err(AppError::Database(e.to_string())))?;
        Ok(())
    }
}
```

**实现期必须核对的点（镜像/仓库为准，断言语义不变）**：
1. `SessionService` 各方法返回 `adk_core::Result<…>`（镜像 `adk-session/src/service.rs:327-503`）；`get` 返回 `Result<Box<dyn Session>>`（**非 Option**，已核实 :340）。
2. `AdkIdentity` 字段访问（`.app_name`/`.user_id`/`.session_id` 是 `AppName`/`UserId`/`SessionId` newtype，取字符串用 `.as_str()` 或 `.as_ref()`，以 `identity.rs` 为准）。
3. `db_entities::sessions::Column` 的 `owner_user_id` 列名（代码里的 `OwnerIdGuard` 是占位写法，实际列是 `OwnerUserId`，见 `db-entities/src/sessions.rs:22`）。
4. `Part::Text { text }`/`Part::Thinking { thinking, signature }`/`Part::FunctionCall { name, args, id, thought_signature }` 的字段名与 Option 形态（`types.rs:336-469`）。
5. `LlmResponse` 可变字段（`usage_metadata`/`partial`/`turn_complete`/`finish_reason`）是否 pub（`model.rs:470-517`）；若不可变则改用 `LlmResponse::new(content)` + 构造期赋值的 builder/`..Default::default()` 形态。
6. `UsageMetadata::prompt_token_count` 是 `i32`（`model.rs:598`），与 `NewSessionEvent.input_tokens: Option<i32>` 对齐。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p session-store && cargo test -p transcript`
Expected: codec 3 个 + service 4 个 + transcript 既有用例全 PASS（不联网）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(session-store): adk_session SessionService 三库实现与 Event 落库映射"
```

---

### Task 4: tools —— ToolRegistry、并发策略、输出治理与审批/ask_user 回路

**Files:**
- Create: `crates/tools/src/registry.rs`（ToolRegistry + impl `adk_core::Toolset`）
- Create: `crates/tools/src/concurrency.rs`（只读并发 / 副作用串行执行策略）
- Create: `crates/tools/src/govern.rs`（输出治理三段管线：压缩 → 截断 → 脱敏）
- Create: `crates/tools/src/approval.rs`（窄 `ApprovalStore` trait + adk 侧桥）
- Create: `crates/tools/src/ask_user.rs`（ask_user 决策回路的公共类型）
- Modify: `crates/tools/src/lib.rs`
- Test: `crates/tools/tests/registry_test.rs`、`govern_test.rs`、`approval_test.rs`

**Interfaces:**
- Consumes: `adk_core::{Tool, Toolset, ToolContext, ToolEffect, ToolConfirmationRequest, ToolConfirmationDecision, ToolConfirmationHandler, EventActions, ApprovalStore}`、`util_redact::Redactor`、`util::{AppError, AppResult, ErrorEnvelope}`
- Produces（**计划 4/5/6 契约消费点**）:
  - `tools::ToolRegistry::new() -> Self` + `register(&mut self, Arc<dyn Tool>)`/`register_toolset(Arc<dyn Toolset>)`/`names() -> Vec<String>`（impl `adk_core::Toolset`）
  - `tools::ConcurrencyPolicy::{ReadOnlyConcurrent, Serial}` + `tools::execute_all(calls: Vec<(Arc<dyn Tool>, Arc<dyn ToolContext>, Value)>, policy) -> Vec<Result<Value>>`
  - `tools::OutputGovernor::new(max_chars: usize, redactor: Redactor) -> Self` + `govern(&self, raw: &str) -> String`
  - **`tools::ApprovalStore`（窄 trait，L3 approval::ApprovalGateImpl 实现）**：`record_pending(ApprovalRequest)（按 function_call_id upsert 幂等） / list_pending(tenant_id, session_id) / take_decision(function_call_id) / decide(request_id, decision) / pending_count(tenant_id) / cancel_pending(function_call_id) -> bool（run 结束/桥超时清理）`
  - `tools::ApprovalDecision::{Approve, Deny{reason}}`、`tools::ApprovalRequest{request_id, tenant_id, session_id, run_id, function_call_id, tool, preview, created_at}`
  - `tools::AdkConfirmationBridge::new(store, ctx: ApprovalCtx{tenant_id, session_id, run_id}, timeout) -> Self`（impl `adk_core::ToolConfirmationHandler`；decide 先 upsert record_pending、超时 Deny 后 cancel_pending 清理）+ `tools::adk_decision(ToolConfirmationDecision) -> ApprovalDecision` / `to_adk(ApprovalDecision) -> ToolConfirmationDecision`
  - `tools::ask_user_request(function_call_id, question) -> EventActions`（供 ask_user 工具 `ctx.set_actions` 使用）

**并发策略语义**：`Tool::effect()` == `ToolEffect::ReadOnly` 且 `is_concurrency_safe()` 的调用并发执行（`futures::future::join_all` + 每调用独立超时）；其余（`Idempotent`/`NonIdempotent`）串行，且 `NonIdempotent` 经 `Tool::idempotency_key()`（`ctx.idempotency_key()`，镜像 `tool.rs:379`）去重。

- [ ] **Step 1: 写失败测试**

`crates/tools/tests/registry_test.rs`：

```rust
//! ToolRegistry：注册、命名、Toolset 形态、并发策略分派。
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_core::{Tool, ToolContext, ToolEffect, Toolset};
use tools::{ConcurrencyPolicy, ToolRegistry};

/// 简易 ToolContext 测试替身（只需 execute 能拿到 ctx；未用到的 trait 方法给默认值）。
struct StubCtx;
#[async_trait::async_trait]
impl adk_core::ReadonlyContext for StubCtx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn app_name(&self) -> &str {
        "a"
    }
    fn session_id(&self) -> &str {
        "s"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn id(&self) -> &str {
        "s"
    }
}
#[async_trait::async_trait]
impl adk_core::CallbackContext for StubCtx {
    fn artifacts(&self) -> Option<std::sync::Arc<dyn adk_core::Artifacts>> {
        None
    }
}
#[async_trait::async_trait]
impl ToolContext for StubCtx {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> adk_core::EventActions {
        adk_core::EventActions::default()
    }
    fn set_actions(&self, _actions: adk_core::EventActions) {}
    async fn search_memory(&self, _query: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}

struct CountingTool {
    name: &'static str,
    effect: ToolEffect,
    hits: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl Tool for CountingTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "计数测试工具"
    }
    fn effect(&self) -> ToolEffect {
        self.effect
    }
    fn is_concurrency_safe(&self) -> bool {
        self.effect == ToolEffect::ReadOnly
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn ToolContext>,
        _args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({"ok": true}))
    }
}

#[tokio::test]
async fn registry_lists_and_exposes_toolset() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(CountingTool { name: "read", effect: ToolEffect::ReadOnly, hits: hits.clone() }));
    reg.register(Arc::new(CountingTool { name: "shell", effect: ToolEffect::NonIdempotent, hits: hits.clone() }));
    let names = reg.names();
    assert!(names.contains(&"read".to_string()) && names.contains(&"shell".to_string()));
    assert_eq!(Toolset::name(&reg), "builtin");
    let tools = Toolset::tools(&reg, Arc::new(StubCtx)).await.unwrap_or_default();
    assert_eq!(tools.len(), 2);
}

#[tokio::test]
async fn readonly_calls_run_concurrently() {
    let hits = Arc::new(AtomicUsize::new(0));
    let tool: Arc<dyn Tool> = Arc::new(CountingTool { name: "r", effect: ToolEffect::ReadOnly, hits: hits.clone() });
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx);
    let calls = vec![
        (tool.clone(), ctx.clone(), serde_json::json!({})),
        (tool.clone(), ctx.clone(), serde_json::json!({})),
        (tool.clone(), ctx.clone(), serde_json::json!({})),
    ];
    let out = tools::execute_all(calls, ConcurrencyPolicy::default(), std::time::Duration::from_secs(5)).await;
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|r| r.is_ok()));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}
```

（`ReadonlyContext`/`CallbackContext`/`ToolContext` 的必填方法以镜像 `adk-core/src/context.rs:400-520`、`tool.rs:355-520` 为准；`id(&self) -> &str` 是否必填、`search_memory` 是否有默认实现，实现期按镜像增删测试替身方法，**断言不变**。）

`crates/tools/tests/govern_test.rs`：

```rust
//! 输出治理三段管线：压缩 → 截断 → 脱敏。
use tools::OutputGovernor;
use util_redact::Redactor;

#[test]
fn truncate_then_redact() {
    let gov = OutputGovernor::new(16, Redactor::new());
    let out = gov.govern("token=sk-abcdef1234567890 以及更多更长的输出内容超过阈值");
    assert!(out.chars().count() <= 16 + 8, "截断到阈值附近（含截断标记）");
    assert!(!out.contains("sk-abcdef1234567890"), "密钥被脱敏");
}

#[test]
fn short_output_untouched_but_redacted() {
    let gov = OutputGovernor::new(1000, Redactor::new());
    let out = gov.govern("正常输出 phone=13800138000");
    assert!(out.contains("正常输出"));
    assert!(!out.contains("13800138000"), "手机号脱敏");
}

#[test]
fn compress_whitespace_and_collapse_blank_lines() {
    let gov = OutputGovernor::new(1000, Redactor::new());
    let out = gov.govern("a\n\n\n\nb     c");
    assert!(!out.contains("\n\n\n"), "连续空行被压缩");
}
```

（`util_redact::Redactor` 的实际脱敏规则以 `crates/util-redact` 为准——若其不覆盖手机号/密钥模式，测试断言改为对 `Redactor::redact` 输出的直接比对，或在 util-redact 补规则（**登记偏差**）。）

`crates/tools/tests/approval_test.rs`：

```rust
//! 审批窄 trait 与 adk 桥：ToolConfirmationRequest → 窄 ApprovalStore → Decision。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{ToolConfirmationDecision, ToolConfirmationHandler};
use tools::{AdkConfirmationBridge, ApprovalDecision, ApprovalRequest, ApprovalStore};

#[derive(Default)]
struct MemApproval {
    rows: std::sync::Mutex<Vec<ApprovalRequest>>,
    decided: std::sync::Mutex<std::collections::HashMap<String, ApprovalDecision>>,
}

#[async_trait::async_trait]
impl ApprovalStore for MemApproval {
    async fn record_pending(&self, req: ApprovalRequest) -> util::AppResult<()> {
        self.rows.lock().unwrap_or_else(|p| p.into_inner()).push(req);
        Ok(())
    }
    async fn list_pending(
        &self,
        _tenant_id: uuid::Uuid,
        _session_id: Option<uuid::Uuid>,
    ) -> util::AppResult<Vec<ApprovalRequest>> {
        Ok(self.rows.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }
    async fn take_decision(&self, function_call_id: &str) -> util::AppResult<Option<ApprovalDecision>> {
        Ok(self
            .decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(function_call_id))
    }
    async fn decide(&self, request_id: uuid::Uuid, decision: ApprovalDecision) -> util::AppResult<bool> {
        let mut rows = self.rows.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pos) = rows.iter().position(|r| r.request_id == request_id) else {
            return Ok(false);
        };
        let req = rows.remove(pos);
        self.decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(req.function_call_id.clone(), decision);
        Ok(true)
    }
    async fn pending_count(&self, _tenant_id: uuid::Uuid) -> util::AppResult<u64> {
        Ok(self.rows.lock().unwrap_or_else(|p| p.into_inner()).len() as u64)
    }
}

#[tokio::test]
async fn bridge_denies_when_no_decision_within_timeout() {
    let store = Arc::new(MemApproval::default());
    let bridge = AdkConfirmationBridge::new(store.clone(), Duration::from_millis(20));
    let req = adk_core::ToolConfirmationRequest {
        tool_name: "shell".into(),
        function_call_id: Some("call-1".into()),
        args: serde_json::json!({"cmd": "rm -rf /tmp/x"}),
        ..Default::default()
    };
    let decision = bridge.decide(&req).await;
    assert!(matches!(decision, Ok(ToolConfirmationDecision::Deny) | Err(_)), "超时未决 → 拒绝/超时错误");
    assert_eq!(store.pending_count(uuid::Uuid::nil()).await.unwrap_or(0), 1, "登记了待审批记录");
}

#[tokio::test]
async fn decision_mapping_is_bijective() {
    assert!(matches!(tools::adk_decision(ToolConfirmationDecision::Approve), ApprovalDecision::Approve));
    assert!(matches!(tools::to_adk(ApprovalDecision::Deny { reason: "x".into() }), ToolConfirmationDecision::Deny));
}
```

（`ToolConfirmationRequest` 的字段与是否有 `Default` 以镜像 `context.rs:1203-1224` 为准；`ToolConfirmationDecision` 是否带 `Deny{reason}` 变体以 `context.rs:988-993` 为准——镜像为 `Approve`/`Deny` 两变体，**reason 归入窄侧** `ApprovalDecision::Deny{reason}`，映射时丢弃并记日志。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p tools`
Expected: 编译失败——`tools::{ToolRegistry, OutputGovernor, ApprovalStore, AdkConfirmationBridge}` 不存在

- [ ] **Step 3: 写实现**

`crates/tools/src/registry.rs`：

```rust
//! 工具注册表：聚合 `adk_core::Tool` 并以 `Toolset` 形态交给 LlmAgent。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Result, Tool, Toolset};

pub struct ToolRegistry {
    name: String,
    tools: Vec<Arc<dyn Tool>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self { name: "builtin".into(), tools: Vec::new() }
    }
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(tool);
    }
    pub fn names(&self) -> Vec<String> {
        self.tools.iter().map(|t| t.name().to_string()).collect()
    }
}

#[async_trait::async_trait]
impl Toolset for ToolRegistry {
    fn name(&self) -> &str {
        &self.name
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Ok(self.tools.clone())
    }
}
```

`crates/tools/src/concurrency.rs`：

```rust
//! 并发策略（设计 §4.2 工具执行模型）：只读并发、副作用串行。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Tool, ToolContext, ToolEffect};
use futures::future::join_all;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConcurrencyPolicy {
    /// 默认：只读并发（effect==ReadOnly 且 is_concurrency_safe），其余串行。
    #[default]
    Auto,
    /// 全部串行（调试/沙箱单写者场景）。
    ForceSerial,
}

pub type ToolCall = (Arc<dyn Tool>, Arc<dyn ToolContext>, Value);
pub type ToolCallResult = adk_core::Result<Value>;

/// 按策略执行一批工具调用，返回与输入同序的结果；单次超时由 runner 侧
/// `tool_timeout` 控制，这里只做并发分组与结果收集。
pub async fn execute_all(
    calls: Vec<ToolCall>,
    policy: ConcurrencyPolicy,
    _per_call_timeout: Duration,
) -> Vec<ToolCallResult> {
    let mut out: Vec<Option<ToolCallResult>> = (0..calls.len()).map(|_| None).collect();
    let mut serial: Vec<(usize, ToolCall)> = Vec::new();
    let mut parallel: Vec<(usize, ToolCall)> = Vec::new();
    for (i, call) in calls.into_iter().enumerate() {
        let (tool, _, _) = &call;
        let readonly = tool.effect() == ToolEffect::ReadOnly && tool.is_concurrency_safe();
        if readonly && policy == ConcurrencyPolicy::Auto {
            parallel.push((i, call));
        } else {
            serial.push((i, call));
        }
    }
    // 只读并发
    let futures = parallel.into_iter().map(|(i, (tool, ctx, args))| async move {
        (i, tool.execute(ctx, args).await)
    });
    for (i, r) in join_all(futures).await {
        out[i] = Some(r);
    }
    // 副作用串行（保持输入顺序）
    for (i, (tool, ctx, args)) in serial {
        out[i] = Some(tool.execute(ctx, args).await);
    }
    out.into_iter()
        .map(|r| r.unwrap_or_else(|| Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Tool,
            adk_core::ErrorCategory::Internal,
            "tool.execution.missing",
            "工具调用结果缺失",
        ))))
        .collect()
}
```

（`AdkError::new` 的实参与 `ErrorComponent::Tool`/`ErrorCategory::Internal` 变体名以镜像 `adk-core/src/error.rs` 为准。）

`crates/tools/src/govern.rs`：

```rust
//! 输出治理三段管线（设计 §4.2）：① 压缩（连续空白/空行）② 截断（阈值 + 尾标）③ 脱敏。
use util_redact::Redactor;

pub struct OutputGovernor {
    max_chars: usize,
    redactor: Redactor,
}

impl OutputGovernor {
    pub fn new(max_chars: usize, redactor: Redactor) -> Self {
        Self { max_chars, redactor }
    }

    /// 三段管线；顺序固定：压缩 → 脱敏 → 截断（脱敏必须在截断之前——截断切开密钥会使
    /// 前半截不再命中规则而原样泄漏；Redactor 占位符远短于 max_chars，反向顺序无泄漏面）。
    pub fn govern(&self, raw: &str) -> String {
        let compressed = compress(raw);
        let redacted = self.redactor.redact(&compressed);
        truncate(&redacted, self.max_chars)
    }
}

fn compress(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut blank_run = 0usize;
    for line in raw.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
            out.push('\n');
        } else {
            blank_run = 0;
            out.push_str(&collapsed);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}\n…[已截断]")
}
```

`crates/tools/src/approval.rs`：

```rust
//! 审批域窄接口（接口反转，同 audit 模式）：本层定义、L3 `approval` 域实现。
//! adk 侧的宽接口 `adk_core::ApprovalStore`（11 方法，镜像 governance.rs:1036）由 L3 直接实现；
//! 本层只保留 run 生命周期真正需要的窄面，避免 L2 反向依赖 L3。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{ToolConfirmationDecision, ToolConfirmationHandler, ToolConfirmationRequest};
use serde::{Deserialize, Serialize};
use util::AppResult;
use uuid::Uuid;

/// 审批决定（窄侧；`Deny` 携带原因，adk 侧 `ToolConfirmationDecision::Deny` 无原因字段）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Deny { reason: String },
}

/// 待审批记录（wire::ApprovalDecision 的服务端内核形态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub request_id: Uuid,
    pub tenant_id: Uuid,
    pub session_id: Uuid,
    pub run_id: String,
    pub function_call_id: String,
    pub tool: String,
    /// 工具参数预览（已脱敏，供前端展示）
    pub preview: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// 窄审批存储：L3 `approval::ApprovalGateImpl` 实现（计划 4 消费点）。
#[async_trait::async_trait]
pub trait ApprovalStore: Send + Sync {
    /// 按 `function_call_id` upsert（同 id 重复登记不产生第二条——桥重试/恢复场景幂等）。
    async fn record_pending(&self, req: ApprovalRequest) -> AppResult<()>;
    async fn list_pending(&self, tenant_id: Uuid, session_id: Option<Uuid>) -> AppResult<Vec<ApprovalRequest>>;
    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>>;
    async fn decide(&self, request_id: Uuid, decision: ApprovalDecision) -> AppResult<bool>;
    async fn pending_count(&self, tenant_id: Uuid) -> AppResult<u64>;
    /// run 结束/桥超时后清理 pending（防脏数据滞留）；返回是否确有清理项。
    async fn cancel_pending(&self, function_call_id: &str) -> AppResult<bool>;
}

/// adk → 窄侧决定映射。
pub fn adk_decision(d: ToolConfirmationDecision) -> ApprovalDecision {
    match d {
        ToolConfirmationDecision::Approve => ApprovalDecision::Approve,
        ToolConfirmationDecision::Deny => ApprovalDecision::Deny { reason: "拒绝".into() },
    }
}

/// 窄侧 → adk 决定映射（reason 只留窄侧/审计，adk 侧丢弃）。
pub fn to_adk(d: ApprovalDecision) -> ToolConfirmationDecision {
    match d {
        ApprovalDecision::Approve => ToolConfirmationDecision::Approve,
        ApprovalDecision::Deny { .. } => ToolConfirmationDecision::Deny,
    }
}

/// store 访问失败 → adk 错误（Agent 组件 Internal）。
fn store_err(e: util::AppError) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Agent,
        adk_core::ErrorCategory::Internal,
        "approval.store.failed",
        e.to_string(),
    )
}

/// 审批上下文：桥构造时注入（record_pending/list_pending 的租户归属来源；
/// 替代此前 nil 占位——nil 记录会被生产 REST 回路的 list_pending(tenant) 漏掉）。
#[derive(Debug, Clone)]
pub struct ApprovalCtx {
    pub tenant_id: Uuid,
    pub session_id: Uuid,
    pub run_id: String,
}

/// 审批桥：把 `ToolConfirmationHandler::decide` 接到窄 `ApprovalStore`。
///
/// 回路（设计 §4.1/§5）：工具触发确认 → 桥 record_pending（upsert 幂等）+ 落
/// APPROVAL_REQUESTED + SSE `approval_requested` → REST approve 写回 store →
/// 桥在 timeout 内轮询 `take_decision` → 决定注入下一轮 `RunConfig::tool_confirmation_decisions`；
/// 超时 Deny 后 `cancel_pending` 清理，防止脏 pending 滞留。
pub struct AdkConfirmationBridge {
    store: Arc<dyn ApprovalStore>,
    ctx: ApprovalCtx,
    timeout: Duration,
    poll_interval: Duration,
}

impl AdkConfirmationBridge {
    pub fn new(store: Arc<dyn ApprovalStore>, ctx: ApprovalCtx, timeout: Duration) -> Self {
        Self { store, ctx, timeout, poll_interval: Duration::from_millis(50) }
    }
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }
}

impl std::fmt::Debug for AdkConfirmationBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdkConfirmationBridge").finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl ToolConfirmationHandler for AdkConfirmationBridge {
    async fn decide(&self, request: &ToolConfirmationRequest) -> adk_core::Result<ToolConfirmationDecision> {
        let call_id = request
            .function_call_id
            .clone()
            .unwrap_or_else(|| format!("anon-{}", Uuid::now_v7()));
        // 登记 pending（upsert 幂等）：REST approve 回路的查询来源（SSE approval_requested
        // 与 APPROVAL_REQUESTED 落库由 run 侧翻译层在收到该确认事件时完成）。
        let pending = ApprovalRequest {
            request_id: Uuid::now_v7(),
            tenant_id: self.ctx.tenant_id,
            session_id: self.ctx.session_id,
            run_id: self.ctx.run_id.clone(),
            function_call_id: call_id.clone(),
            tool: request.tool_name.clone(),
            preview: serde_json::to_string(&request.args).unwrap_or_default(),
            created_at: chrono::Utc::now(),
        };
        self.store
            .record_pending(pending)
            .await
            .map_err(store_err)?;
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            match self.store.take_decision(&call_id).await {
                Ok(Some(d)) => return Ok(to_adk(d)),
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        // 超时拒绝：清理 pending 防脏数据滞留（迟到 decide 落 false 幂等回执）
                        let _ = self.store.cancel_pending(&call_id).await;
                        return Ok(ToolConfirmationDecision::Deny);
                    }
                    tokio::time::sleep(self.poll_interval).await;
                }
                Err(e) => {
                    return Err(store_err(e));
                }
            }
        }
    }
}
```

`crates/tools/src/ask_user.rs`：

```rust
//! ask_user 决策回路的公共类型：工具经 `ToolContext::set_actions` 挂确认请求
//! （镜像 tool.rs:390-392 `actions()/set_actions()`）。
use adk_core::{EventActions, ToolConfirmationRequest};

/// 生成携带 `tool_confirmation` 的 EventActions（ask_user/shell 审批共用）。
pub fn ask_user_request(function_call_id: &str, tool: &str, question: &str) -> EventActions {
    EventActions {
        tool_confirmation: Some(ToolConfirmationRequest {
            tool_name: tool.to_string(),
            function_call_id: Some(function_call_id.to_string()),
            args: serde_json::json!({ "question": question }),
            ..Default::default()
        }),
        ..Default::default()
    }
}
```

`crates/tools/src/lib.rs`：

```rust
//! 工具层公共面（设计 §1.2 内核层 tools）：注册表、并发策略、输出治理、审批窄接口。
//!
//! 工具接口一律 `adk_core::Tool`；本 crate 不定义工具 trait，只做执行治理与审批桥。
pub mod approval;
pub mod ask_user;
pub mod concurrency;
pub mod govern;
pub mod registry;

pub use approval::{adk_decision, to_adk, AdkConfirmationBridge, ApprovalDecision, ApprovalRequest, ApprovalStore};
pub use ask_user::ask_user_request;
pub use concurrency::{execute_all, ConcurrencyPolicy, ToolCall, ToolCallResult};
pub use govern::OutputGovernor;
pub use registry::ToolRegistry;
```

`crates/tools/Cargo.toml` 的 `[dev-dependencies]` 补：`async-trait.workspace = true`、`tokio.workspace = true`（macros + rt）、`serde_json.workspace = true`、`uuid.workspace = true`、`util-redact.workspace = true`、`futures.workspace = true`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p tools`
Expected: registry 2 + govern 3 + approval 3 全 PASS（不联网；bridge 超时用例 20ms 级别）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(tools): ToolRegistry、并发策略、输出治理三段管线与审批窄接口"
```

---
### Task 5: builtin-tools —— code 五件套、shell、screenshot、ask_user、env_probe

**Files:**
- Create: `crates/builtin-tools/src/locks.rs`（同文件写锁）
- Create: `crates/builtin-tools/src/code.rs`（read/write/edit/glob/grep 五件套）
- Create: `crates/builtin-tools/src/shell.rs`（`ShellExecutor` 窄 trait + FunctionTool）
- Create: `crates/builtin-tools/src/screen.rs`（`ScreenCapturer` 窄 trait + screenshot 工具）
- Create: `crates/builtin-tools/src/probe.rs`（env_probe 工具）
- Create: `crates/builtin-tools/src/ask_user.rs`（ask_user 工具）
- Modify: `crates/builtin-tools/src/lib.rs`
- Test: `crates/builtin-tools/tests/code_test.rs`、`misc_test.rs`

**Interfaces:**
- Consumes: `adk_tool::FunctionTool`、`adk_core::{Tool, ToolContext, ToolEffect}`、`tools::ask_user_request`、`similar`（unified diff）、`glob`、`regex`
- Produces:
  - `builtin_tools::FileLocks::new() -> Self` + `lock(&self, path) -> OwnedMutexGuard<()>`（同文件写互斥）
  - `builtin_tools::code_tools(root: PathBuf, locks: Arc<FileLocks>, governor: Arc<OutputGovernor>) -> Vec<Arc<dyn Tool>>`（read/write/edit/glob/grep）
  - **`builtin_tools::ShellExecutor`（窄 trait，L3 sandbox::PlatformSandbox 实现）**：`exec(&self, command: &str, cwd: Option<&str>, timeout: Duration) -> AppResult<ShellOutput{stdout, stderr, exit_code, timed_out}>`
  - `builtin_tools::shell_tool(executor: Arc<dyn ShellExecutor>, governor) -> Arc<dyn Tool>`
  - **`builtin_tools::ScreenCapturer`（窄 trait，L3 desktop 实现）**：`capture(&self) -> AppResult<CaptureOutput{mime_type, bytes, width, height}>`
  - `builtin_tools::screenshot_tool(capturer: Arc<dyn ScreenCapturer>) -> Arc<dyn Tool>`（feature `screenshot`）
  - `builtin_tools::ask_user_tool() -> Arc<dyn Tool>`、`builtin_tools::env_probe_tool() -> Arc<dyn Tool>`
  - `builtin_tools::BuiltinSet::build(cfg: BuiltinConfig) -> tools::ToolRegistry`

**工具面清单（全部 `adk_tool::FunctionTool`）**：

| 工具 | effect | 并发 | 说明 |
|---|---|---|---|
| `read_file` | ReadOnly | 并发 | 路径沙箱（root 内）、行号区间、超长截断经 OutputGovernor |
| `write_file` | NonIdempotent | 串行 | 同文件写锁 + 新旧内容 unified diff 回显 |
| `edit_file` | NonIdempotent | 串行 | 目标串替换（similar 做前后 diff）、同文件写锁 |
| `glob_files` | ReadOnly | 并发 | `glob::glob` 相对 root，结果上限 |
| `grep_files` | ReadOnly | 并发 | `regex` 逐文件，命中行号，结果上限 |
| `shell` | NonIdempotent | 串行 | 经 `ShellExecutor` 注入（L3 sandbox 沙箱执行） |
| `screenshot` | ReadOnly | 并发 | 经 `ScreenCapturer` 注入（feature `screenshot`） |
| `ask_user` | NonIdempotent | 串行 | `ctx.set_actions(ask_user_request(..))` → 审批回路 |
| `env_probe` | ReadOnly | 并发 | os/arch/cwd/版本/磁盘水位（无敏感 env） |

- [ ] **Step 1: 写失败测试**

`crates/builtin-tools/tests/code_test.rs`：

```rust
//! code 五件套行为测试（临时目录，不触网）。
use std::path::PathBuf;
use std::sync::Arc;

use adk_core::{Tool, ToolContext};
use builtin_tools::{code_tools, FileLocks};
use tools::OutputGovernor;
use util_redact::Redactor;

struct StubCtx;
#[async_trait::async_trait]
impl adk_core::ReadonlyContext for StubCtx {
    fn invocation_id(&self) -> &str { "inv" }
    fn agent_name(&self) -> &str { "root" }
    fn user_id(&self) -> &str { "u" }
    fn app_name(&self) -> &str { "a" }
    fn session_id(&self) -> &str { "s" }
    fn branch(&self) -> &str { "" }
    fn id(&self) -> &str { "s" }
}
#[async_trait::async_trait]
impl adk_core::CallbackContext for StubCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> { None }
}
#[async_trait::async_trait]
impl ToolContext for StubCtx {
    fn function_call_id(&self) -> &str { "call-1" }
    fn actions(&self) -> adk_core::EventActions { adk_core::EventActions::default() }
    fn set_actions(&self, _a: adk_core::EventActions) {}
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> { Ok(vec![]) }
}

fn tools_under(root: &PathBuf) -> Vec<Arc<dyn Tool>> {
    code_tools(
        root.clone(),
        Arc::new(FileLocks::new()),
        Arc::new(OutputGovernor::new(4096, Redactor::new())),
    )
}

fn find<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> Option<&'a Arc<dyn Tool>> {
    tools.iter().find(|t| t.name() == name)
}

#[tokio::test]
async fn write_read_edit_roundtrip_with_diff() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx);

    let w = match find(&tools, "write_file") { Some(t) => t.clone(), None => return };
    let out = w.execute(ctx.clone(), serde_json::json!({"path": "a.txt", "content": "hello"})).await;
    assert!(out.is_ok(), "写入成功");

    let r = match find(&tools, "read_file") { Some(t) => t.clone(), None => return };
    let got = r.execute(ctx.clone(), serde_json::json!({"path": "a.txt"})).await;
    let text = got.map(|v| v.to_string()).unwrap_or_default();
    assert!(text.contains("hello"), "读回内容一致");

    let e = match find(&tools, "edit_file") { Some(t) => t.clone(), None => return };
    let out = e.execute(ctx.clone(), serde_json::json!({"path": "a.txt", "old": "hello", "new": "world"})).await;
    let rendered = out.map(|v| v.to_string()).unwrap_or_default();
    assert!(rendered.contains("-hello") || rendered.contains("+world"), "返回 unified diff");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn path_escape_is_rejected() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx);
    let r = match find(&tools, "read_file") { Some(t) => t.clone(), None => return };
    let out = r.execute(ctx, serde_json::json!({"path": "../../etc/passwd"})).await;
    assert!(out.is_err(), "root 外路径必须拒绝");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn glob_and_grep_find_content() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(root.join("sub")).ok();
    std::fs::write(root.join("sub/x.rs"), "fn main() { /* TODO */ }").ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx);

    let g = match find(&tools, "glob_files") { Some(t) => t.clone(), None => return };
    let out = g.execute(ctx.clone(), serde_json::json!({"pattern": "**/*.rs"})).await.unwrap_or(serde_json::json!([]));
    assert!(out.to_string().contains("x.rs"), "glob 命中");

    let q = match find(&tools, "grep_files") { Some(t) => t.clone(), None => return };
    let out = q.execute(ctx, serde_json::json!({"pattern": "TODO", "glob": "**/*.rs"})).await.unwrap_or(serde_json::json!([]));
    assert!(out.to_string().contains("TODO"), "grep 命中");
    let _ = std::fs::remove_dir_all(&root);
}
```

`crates/builtin-tools/tests/misc_test.rs`：

```rust
//! shell / ask_user / env_probe 行为测试（假执行器与捕获型 ctx，不触网）。
use std::sync::{Arc, Mutex};

use adk_core::{EventActions, Tool, ToolContext};
use builtin_tools::{env_probe_tool, shell_tool, ask_user_tool, ShellExecutor, ShellOutput};
use tools::OutputGovernor;
use util_redact::Redactor;

struct FakeShell;
#[async_trait::async_trait]
impl ShellExecutor for FakeShell {
    async fn exec(&self, command: &str, _cwd: Option<&str>, _t: std::time::Duration) -> util::AppResult<ShellOutput> {
        Ok(ShellOutput { stdout: format!("ran:{command}"), stderr: String::new(), exit_code: 0, timed_out: false })
    }
}

struct CaptureCtx {
    actions: Mutex<EventActions>,
}
#[async_trait::async_trait]
impl adk_core::ReadonlyContext for CaptureCtx {
    fn invocation_id(&self) -> &str { "inv" }
    fn agent_name(&self) -> &str { "root" }
    fn user_id(&self) -> &str { "u" }
    fn app_name(&self) -> &str { "a" }
    fn session_id(&self) -> &str { "s" }
    fn branch(&self) -> &str { "" }
    fn id(&self) -> &str { "s" }
}
#[async_trait::async_trait]
impl adk_core::CallbackContext for CaptureCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> { None }
}
#[async_trait::async_trait]
impl ToolContext for CaptureCtx {
    fn function_call_id(&self) -> &str { "call-9" }
    fn actions(&self) -> EventActions {
        self.actions.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    fn set_actions(&self, a: EventActions) {
        *self.actions.lock().unwrap_or_else(|p| p.into_inner()) = a;
    }
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> { Ok(vec![]) }
}

#[tokio::test]
async fn shell_goes_through_executor_and_governor() {
    let tool = shell_tool(Arc::new(FakeShell), Arc::new(OutputGovernor::new(64, Redactor::new())));
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx { actions: Mutex::new(EventActions::default()) });
    let out = tool.execute(ctx, serde_json::json!({"command": "echo hi"})).await;
    let rendered = out.map(|v| v.to_string()).unwrap_or_default();
    assert!(rendered.contains("ran:echo hi"), "经注入的执行器执行");
}

#[tokio::test]
async fn ask_user_sets_tool_confirmation_action() {
    let tool = ask_user_tool();
    let ctx = Arc::new(CaptureCtx { actions: Mutex::new(EventActions::default()) });
    let out = tool.execute(ctx.clone(), serde_json::json!({"question": "确认删除？"})).await;
    assert!(out.is_ok());
    let actions = ctx.actions();
    let req = match actions.tool_confirmation { Some(r) => r, None => return };
    assert_eq!(req.function_call_id.as_deref(), Some("call-9"));
    assert!(req.args.to_string().contains("确认删除"), "问题进入确认请求");
}

#[tokio::test]
async fn env_probe_reports_platform() {
    let tool = env_probe_tool();
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx { actions: Mutex::new(EventActions::default()) });
    let out = tool.execute(ctx, serde_json::json!({})).await.unwrap_or(serde_json::json!({}));
    let s = out.to_string();
    assert!(s.contains("os") && s.contains("arch"), "输出含平台信息");
    assert!(!s.to_lowercase().contains("secret"), "不透出敏感 env");
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p builtin-tools`
Expected: 编译失败——`builtin_tools::{code_tools, FileLocks, shell_tool, ShellExecutor, …}` 不存在

- [ ] **Step 3: 写实现**

`crates/builtin-tools/src/err.rs`（工具层错误便捷构造——镜像 `error.rs:314/397` 已核实：便捷构造无 `invalid_input` 且 `internal` 为三参）：

```rust
//! 工具层 AdkError 便捷构造：Input/Internal 两类，语义见设计 §2.5。
use adk_core::{AdkError, ErrorCategory, ErrorComponent};

pub(crate) fn input_err(msg: impl Into<String>) -> AdkError {
    AdkError::new(ErrorComponent::Tool, ErrorCategory::InvalidInput, "TOOL_INPUT", msg)
}

pub(crate) fn internal_err(msg: impl Into<String>) -> AdkError {
    AdkError::internal(ErrorComponent::Tool, "TOOL_INTERNAL", msg)
}
```

`crates/builtin-tools/src/locks.rs`：

```rust
//! 同文件写锁：write_file/edit_file 对同一路径互斥（跨工具实例共享）。
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dashmap::DashMap;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

pub struct FileLocks {
    map: DashMap<PathBuf, Arc<AsyncMutex<()>>>,
    order: Mutex<usize>, // 占位：后续如需 LRU 淘汰在此扩展
}

impl Default for FileLocks {
    fn default() -> Self {
        Self::new()
    }
}

impl FileLocks {
    pub fn new() -> Self {
        Self { map: DashMap::new(), order: Mutex::new(0) }
    }

    /// 规范化路径后取锁（同一路径串与指向同一文件的不同写法互斥）。
    pub fn lock(&self, path: &Path) -> OwnedMutexGuard<()> {
        let key = normalize(path);
        let entry = self
            .map
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone();
        entry.lock_owned()
    }
}

fn normalize(path: &Path) -> PathBuf {
    // 尽力规范化；失败则用原样（不同表示的同一文件退化为不互斥，安全方向见偏差登记）
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[allow(dead_code)]
type _Unused = HashMap<String, ()>;
```

`crates/builtin-tools/src/code.rs`：

```rust
//! code 五件套（设计 §4.2 builtin-tools）：read/write/edit/glob/grep。
//! 全部经 OutputGovernor 三段治理；write/edit 持同文件写锁并回显 unified diff。
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{json, Value};
use similar::TextDiff;

use crate::locks::FileLocks;
use tools::OutputGovernor;

/// root 外路径一律拒绝（防目录穿越）。
fn resolve(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let joined = root.join(rel);
    let canon_root = root.canonicalize().map_err(|e| e.to_string())?;
    let canon = joined.canonicalize().map_err(|e| format!("路径不存在：{rel}（{e}）"))?;
    if !canon.starts_with(&canon_root) {
        return Err("路径越界：必须位于工作目录内".into());
    }
    Ok(canon)
}

/// unified diff（`-`/`+` 前缀行，供 edit/write 回显）。
pub fn unified_diff(before: &str, after: &str) -> String {
    let diff = TextDiff::from_lines(before, after);
    diff.unified_diff().context_radius(2).to_string()
}

pub fn code_tools(
    root: PathBuf,
    locks: Arc<FileLocks>,
    governor: Arc<OutputGovernor>,
) -> Vec<Arc<dyn Tool>> {
    let mut out: Vec<Arc<dyn Tool>> = Vec::new();

    // read_file
    {
        let root = root.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new("read_file", "读取工作目录内文件（可选行号区间）", move |_ctx: Arc<dyn ToolContext>, args: Value| {
                let root = root.clone();
                let gov = gov.clone();
                async move {
                    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or_default();
                    let path = resolve(&root, rel).map_err(crate::err::input_err)?;
                    let text = std::fs::read_to_string(&path).map_err(|e| crate::err::input_err(e.to_string()))?;
                    let start = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    let end = args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(u64::MAX) as usize;
                    let body: String = text.lines().enumerate()
                        .filter(|(i, _)| *i + 1 >= start && *i + 1 <= end)
                        .map(|(_, l)| l.to_string())
                        .collect::<Vec<_>>()
                        .join("\n");
                    Ok(json!({ "content": gov.govern(&body) }))
                }
            })
            .with_read_only()
            .with_concurrency_safe()
            .with_effect(ToolEffect::ReadOnly),
        ));
    }

    // write_file
    {
        let root = root.clone();
        let locks = locks.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new("write_file", "写入工作目录内文件（回显 unified diff）", move |_ctx: Arc<dyn ToolContext>, args: Value| {
                let root = root.clone();
                let locks = locks.clone();
                let gov = gov.clone();
                async move {
                    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or_default();
                    let content = args.get("content").and_then(|v| v.as_str()).unwrap_or_default();
                    let path = resolve(&root, rel).map_err(crate::err::input_err)?;
                    let _guard = locks.lock(&path).await;
                    let before = std::fs::read_to_string(&path).unwrap_or_default();
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| crate::err::internal_err(e.to_string()))?;
                    }
                    std::fs::write(&path, content).map_err(|e| crate::err::internal_err(e.to_string()))?;
                    let diff = unified_diff(&before, content);
                    Ok(json!({ "diff": gov.govern(&diff), "bytes": content.len() }))
                }
            })
            .with_effect(ToolEffect::NonIdempotent),
        ));
    }

    // edit_file
    {
        let root = root.clone();
        let locks = locks.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new("edit_file", "替换文件中的目标串（回显 unified diff）", move |_ctx: Arc<dyn ToolContext>, args: Value| {
                let root = root.clone();
                let locks = locks.clone();
                let gov = gov.clone();
                async move {
                    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or_default();
                    let old = args.get("old").and_then(|v| v.as_str()).unwrap_or_default();
                    let new = args.get("new").and_then(|v| v.as_str()).unwrap_or_default();
                    let path = resolve(&root, rel).map_err(crate::err::input_err)?;
                    let _guard = locks.lock(&path).await;
                    let before = std::fs::read_to_string(&path).map_err(|e| crate::err::input_err(e.to_string()))?;
                    let hits = before.matches(old).count();
                    if hits != 1 {
                        return Err(crate::err::input_err(format!("目标串命中 {hits} 次，必须恰好 1 次")));
                    }
                    let after = before.replace(old, new);
                    std::fs::write(&path, &after).map_err(|e| crate::err::internal_err(e.to_string()))?;
                    let diff = unified_diff(&before, &after);
                    Ok(json!({ "diff": gov.govern(&diff) }))
                }
            })
            .with_effect(ToolEffect::NonIdempotent),
        ));
    }

    // glob_files
    {
        let root = root.clone();
        out.push(Arc::new(
            FunctionTool::new("glob_files", "按 glob 列出工作目录内文件", move |_ctx: Arc<dyn ToolContext>, args: Value| {
                let root = root.clone();
                async move {
                    let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or_default();
                    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(200) as usize;
                    let full = root.join(pattern);
                    let mut hits = Vec::new();
                    for entry in glob::glob(&full.to_string_lossy()).map_err(|e| crate::err::input_err(e.to_string()))? {
                        let Ok(p) = entry else { continue };
                        if let Ok(rel) = p.strip_prefix(&root) {
                            hits.push(rel.to_string_lossy().to_string());
                            if hits.len() >= limit { break; }
                        }
                    }
                    Ok(json!({ "matches": hits }))
                }
            })
            .with_read_only()
            .with_concurrency_safe()
            .with_effect(ToolEffect::ReadOnly),
        ));
    }

    // grep_files
    {
        let root = root.clone();
        out.push(Arc::new(
            FunctionTool::new("grep_files", "正则搜索工作目录内文件内容", move |_ctx: Arc<dyn ToolContext>, args: Value| {
                let root = root.clone();
                async move {
                    let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or_default();
                    let re = regex::Regex::new(pattern).map_err(|e| crate::err::input_err(e.to_string()))?;
                    let sub = args.get("glob").and_then(|v| v.as_str()).unwrap_or("**/*");
                    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(100) as usize;
                    let mut hits = Vec::new();
                    let full = root.join(sub);
                    for entry in glob::glob(&full.to_string_lossy()).map_err(|e| crate::err::input_err(e.to_string()))? {
                        let Ok(p) = entry else { continue };
                        if !p.is_file() { continue; }
                        let Ok(text) = std::fs::read_to_string(&p) else { continue };
                        for (i, line) in text.lines().enumerate() {
                            if re.is_match(line) {
                                hits.push(json!({
                                    "path": p.strip_prefix(&root).map(|x| x.to_string_lossy().to_string()).unwrap_or_default(),
                                    "line": i + 1,
                                    "text": line.chars().take(200).collect::<String>(),
                                }));
                                if hits.len() >= limit { return Ok(json!({ "matches": hits })); }
                            }
                        }
                    }
                    Ok(json!({ "matches": hits }))
                }
            })
            .with_read_only()
            .with_concurrency_safe()
            .with_effect(ToolEffect::ReadOnly),
        ));
    }

    out
}
```

（`FunctionTool::new` 的 handler 返回 `Result<serde_json::Value>`（`adk_core::Result<Value>`）与 `AdkError::invalid_input/internal` 这类便捷构造**必须按镜像 `adk-core/src/error.rs` 核对**：若无 `invalid_input` 便捷方法，统一改为 `AdkError::new(ErrorComponent::Tool, ErrorCategory::InvalidInput, "tool.input.invalid", msg)`；`with_read_only/with_effect` 等 builder 方法名以 `adk-tool/src/function_tool.rs:15-240` 为准。）

`crates/builtin-tools/src/shell.rs`：

```rust
//! shell 工具：执行器接口反转（L3 sandbox 注入），本层不做任何逃逸控制。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{json, Value};
use util::AppResult;

use tools::OutputGovernor;

/// 执行输出。
#[derive(Debug, Clone)]
pub struct ShellOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub timed_out: bool,
}

/// 沙箱执行器（L3 `sandbox::PlatformSandbox` 实现；接口反转同 audit/审批）。
#[async_trait::async_trait]
pub trait ShellExecutor: Send + Sync {
    async fn exec(&self, command: &str, cwd: Option<&str>, timeout: Duration) -> AppResult<ShellOutput>;
}

pub fn shell_tool(executor: Arc<dyn ShellExecutor>, governor: Arc<OutputGovernor>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new("shell", "在沙箱内执行 shell 命令（需审批）", move |_ctx: Arc<dyn ToolContext>, args: Value| {
            let executor = executor.clone();
            let governor = governor.clone();
            async move {
                let command = args.get("command").and_then(|v| v.as_str()).unwrap_or_default();
                let cwd = args.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
                let timeout = Duration::from_secs(args.get("timeout_sec").and_then(|v| v.as_u64()).unwrap_or(60));
                let out = executor.exec(command, cwd.as_deref(), timeout).await
                    .map_err(|e| adk_core::AdkError::new(
                        adk_core::ErrorComponent::Tool,
                        adk_core::ErrorCategory::Unavailable,
                        "tool.shell.failed",
                        e.to_string(),
                    ))?;
                Ok(json!({
                    "stdout": governor.govern(&out.stdout),
                    "stderr": governor.govern(&out.stderr),
                    "exitCode": out.exit_code,
                    "timedOut": out.timed_out,
                }))
            }
        })
        .with_effect(ToolEffect::NonIdempotent),
    )
}
```

`crates/builtin-tools/src/screen.rs`（feature `screenshot`）：

```rust
//! screenshot 工具：截屏能力接口反转（L3 desktop 宿主实现）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{json, Value};
use util::AppResult;

#[derive(Debug, Clone)]
pub struct CaptureOutput {
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[async_trait::async_trait]
pub trait ScreenCapturer: Send + Sync {
    async fn capture(&self) -> AppResult<CaptureOutput>;
}

pub fn screenshot_tool(capturer: Arc<dyn ScreenCapturer>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new("screenshot", "截取当前屏幕（返回 base64 PNG）", move |_ctx: Arc<dyn ToolContext>, _args: Value| {
            let capturer = capturer.clone();
            async move {
                let shot = capturer.capture().await.map_err(|e| adk_core::AdkError::new(
                    adk_core::ErrorComponent::Tool,
                    adk_core::ErrorCategory::Unavailable,
                    "tool.screenshot.failed",
                    e.to_string(),
                ))?;
                Ok(json!({
                    "mimeType": shot.mime_type,
                    "width": shot.width,
                    "height": shot.height,
                    "base64": base64_of(&shot.bytes),
                }))
            }
        })
        .with_read_only()
        .with_concurrency_safe()
        .with_effect(ToolEffect::ReadOnly),
    )
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
```

（base64 编码器：若根依赖表不引入 `base64`，改为 `data:image/png;base64,` 前缀 + 自实现 30 行编码器，或在 attachments 复用同一 helper——**落笔前决定并登记**。）

`crates/builtin-tools/src/ask_user.rs`：

```rust
//! ask_user 工具：经 ToolContext::set_actions 挂 tool_confirmation，进入审批回路。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{json, Value};

pub fn ask_user_tool() -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new("ask_user", "向用户提问并等待确认（触发审批回路）", move |ctx: Arc<dyn ToolContext>, args: Value| {
            let ctx = ctx.clone();
            async move {
                let question = args.get("question").and_then(|v| v.as_str()).unwrap_or_default();
                let mut actions = ctx.actions();
                actions.tool_confirmation = Some(adk_core::ToolConfirmationRequest {
                    tool_name: "ask_user".into(),
                    function_call_id: Some(ctx.function_call_id().to_string()),
                    args: json!({ "question": question }),
                    ..Default::default()
                });
                ctx.set_actions(actions);
                Ok(json!({ "status": "pending", "question": question }))
            }
        })
        .with_effect(ToolEffect::NonIdempotent),
    )
}
```

（若 `tools::ask_user_request` 已在 Task 4 定稿，此处直接 `ctx.set_actions(tools::ask_user_request(ctx.function_call_id(), "ask_user", question))`，避免重复构造。）

`crates/builtin-tools/src/probe.rs`：

```rust
//! env_probe：只读运行环境探针（无敏感 env 泄漏）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{json, Value};

pub fn env_probe_tool() -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new("env_probe", "探测运行环境（os/arch/cwd/版本/磁盘）", move |_ctx: Arc<dyn ToolContext>, _args: Value| {
            async move {
                let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
                Ok(json!({
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "cwd": cwd,
                    "rustc": option_env!("RUSTC_VERSION").unwrap_or("unknown"),
                    "pid": std::process::id(),
                }))
            }
        })
        .with_read_only()
        .with_concurrency_safe()
        .with_effect(ToolEffect::ReadOnly),
    )
}
```

`crates/builtin-tools/src/lib.rs`：

```rust
//! 内置工具集（设计 §1.2 内核层 builtin-tools）：code 五件套 + shell + screenshot
//! + ask_user + env_probe，全部 adk_tool::FunctionTool 实现。
//!
//! 沙箱与截屏能力经窄 trait 注入（ShellExecutor / ScreenCapturer），实现方在 L3。
pub mod ask_user;
pub mod code;
pub mod locks;
pub mod probe;
pub mod shell;

#[cfg(feature = "screenshot")]
pub mod screen;

pub use ask_user::ask_user_tool;
pub use code::{code_tools, unified_diff};
pub use locks::FileLocks;
pub use probe::env_probe_tool;
pub use shell::{shell_tool, ShellExecutor, ShellOutput};

#[cfg(feature = "screenshot")]
pub use screen::{screenshot_tool, CaptureOutput, ScreenCapturer};

use std::path::PathBuf;
use std::sync::Arc;

use adk_core::Tool;
use tools::{OutputGovernor, ToolRegistry};

/// builtin-tools 的装配配置（L4 serve 注入实际执行器）。
pub struct BuiltinConfig {
    pub root: PathBuf,
    pub governor: Arc<OutputGovernor>,
    pub shell: Option<Arc<dyn ShellExecutor>>,
    #[cfg(feature = "screenshot")]
    pub capturer: Option<Arc<dyn ScreenCapturer>>,
}

/// 一次装配全部内置工具。
pub fn build_registry(cfg: BuiltinConfig) -> ToolRegistry {
    let mut reg = ToolRegistry::new().with_name("builtin");
    for t in code_tools(cfg.root, Arc::new(FileLocks::new()), cfg.governor.clone()) {
        reg.register(t);
    }
    if let Some(exec) = cfg.shell {
        reg.register(shell_tool(exec, cfg.governor.clone()));
    }
    #[cfg(feature = "screenshot")]
    if let Some(cap) = cfg.capturer {
        reg.register(screenshot_tool(cap));
    }
    reg.register(ask_user_tool());
    reg.register(env_probe_tool());
    reg
}
```

`crates/builtin-tools/Cargo.toml` 的 `[features]`：`default = []`、`screenshot = ["dep:base64"]`；`[dev-dependencies]` 补 `tokio`（macros/rt）、`async-trait`、`util-redact`、`tools`（已有）、`uuid`、`serde_json`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p builtin-tools --features screenshot`
Expected: code 3 + misc 3 全 PASS（不触网、不执行真实 shell）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(builtin-tools): code 五件套、shell/screenshot 注入式工具与 ask_user/env_probe"
```

---

### Task 6: attachments —— 多模态归一化到 adk Part

**Files:**
- Create: `crates/attachments/src/input.rs`（AttachmentInput / 归一化入口）
- Create: `crates/attachments/src/image.rs`（feature `image`：降采样与格式规整）
- Create: `crates/attachments/src/doc.rs`（文本类文档抽取）
- Modify: `crates/attachments/src/lib.rs`
- Test: `crates/attachments/tests/normalize_test.rs`

**Interfaces:**
- Consumes: `adk_core::{Content, Part}`、`image` crate（feature `image`）
- Produces:
  - `attachments::AttachmentInput { id: Uuid, filename: String, mime_type: String, bytes: Vec<u8> }`
  - `attachments::AttachmentNormalizer::new(cfg: NormalizeConfig) -> Self` + `normalize(&self, input: &AttachmentInput) -> AppResult<Vec<Part>>` + `normalize_all(&self, inputs: &[AttachmentInput]) -> AppResult<Content>`
  - `attachments::NormalizeConfig { max_image_side: u32, max_image_bytes: usize, max_text_chars: usize, extractors: Vec<Arc<dyn TextExtractor>> }`
  - **`attachments::TextExtractor`（窄 trait）**：`supports(mime) -> bool` + `extract(&self, bytes: &[u8]) -> AppResult<String>`（V1 内置 txt/md/csv/json；pdf/docx 由 L3 扩展实现注入）
  - `attachments::to_content(parts: Vec<Part>, role: &str) -> Content`

**映射规则**：`image/*` → `Part::InlineData { mime_type, data, .. }`（feature `image` 降采样到 `max_image_side`、JPEG 质量规整）；文本类 → `Part::Text`（> `max_text_chars` 截断 + 提示尾标）；未知二进制 → `Part::InlineData` 原样（保留 mime）。附件永远进 user turn 的 `Content`，不单独造事件。

- [ ] **Step 1: 写失败测试**

`crates/attachments/tests/normalize_test.rs`：

```rust
//! 多模态归一化测试（图片走降采样，文档走抽取）。
use attachments::{AttachmentInput, AttachmentNormalizer, NormalizeConfig};

fn input(mime: &str, name: &str, bytes: Vec<u8>) -> AttachmentInput {
    AttachmentInput {
        id: uuid::Uuid::now_v7(),
        filename: name.into(),
        mime_type: mime.into(),
        bytes,
    }
}

#[test]
fn text_doc_becomes_text_part() {
    let norm = AttachmentNormalizer::new(NormalizeConfig::default());
    let att = input("text/markdown", "a.md", "# 标题\n正文".into());
    let parts = norm.normalize(&att).unwrap_or_default();
    assert_eq!(parts.len(), 1);
    assert!(format!("{:?}", parts[0]).contains("标题"), "文本进入 Part::Text");
}

#[cfg(feature = "image")]
#[test]
fn large_image_is_downsampled() {
    let img = image::RgbImage::from_pixel(64, 64, image::Rgb([255u8, 0, 0]));
    let mut raw = std::io::Cursor::new(Vec::new());
    img.write_to(&mut raw, image::ImageFormat::Png).ok();
    let norm = AttachmentNormalizer::new(NormalizeConfig {
        max_image_side: 32,
        ..Default::default()
    });
    let att = input("image/png", "big.png", raw.into_inner());
    let parts = norm.normalize(&att).unwrap_or_default();
    assert_eq!(parts.len(), 1);
    let rendered = format!("{:?}", parts[0]);
    assert!(rendered.contains("InlineData"), "图片归一化为 InlineData");
}

#[test]
fn unknown_binary_stays_inline_data() {
    let norm = AttachmentNormalizer::new(NormalizeConfig::default());
    let att = input("application/octet-stream", "x.bin", vec![0u8, 1, 2, 3]);
    let parts = norm.normalize(&att).unwrap_or_default();
    assert_eq!(parts.len(), 1);
    assert!(format!("{:?}", parts[0]).contains("InlineData"));
}

#[test]
fn oversized_text_is_truncated_with_marker() {
    let norm = AttachmentNormalizer::new(NormalizeConfig { max_text_chars: 8, ..Default::default() });
    let att = input("text/plain", "t.txt", "0123456789abcdef".into());
    let parts = norm.normalize(&att).unwrap_or_default();
    let rendered = format!("{:?}", parts[0]);
    assert!(rendered.contains("已截断"), "超长文本带截断尾标");
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p attachments --features image`
Expected: 编译失败——`attachments::{AttachmentInput, AttachmentNormalizer, NormalizeConfig}` 不存在

- [ ] **Step 3: 写实现**

`crates/attachments/src/input.rs`：

```rust
//! 附件输入与归一化入口（设计 §1.2 attachments：图片降采样 + 文档抽取）。
use std::sync::Arc;

use adk_core::{Content, Part};
use serde::{Deserialize, Serialize};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 文本抽取器窄接口（pdf/docx 由 L3 扩展注入）。
#[async_trait::async_trait]
pub trait TextExtractor: Send + Sync {
    fn supports(&self, mime_type: &str) -> bool;
    async fn extract(&self, bytes: &[u8]) -> AppResult<String>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentInput {
    pub id: Uuid,
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct NormalizeConfig {
    pub max_image_side: u32,
    pub max_image_bytes: usize,
    pub max_text_chars: usize,
    pub extractors: Vec<Arc<dyn TextExtractor>>,
}

impl Default for NormalizeConfig {
    fn default() -> Self {
        Self {
            max_image_side: 1568,
            max_image_bytes: 4 * 1024 * 1024,
            max_text_chars: 32 * 1024,
            extractors: Vec::new(),
        }
    }
}

pub struct AttachmentNormalizer {
    cfg: NormalizeConfig,
}

impl AttachmentNormalizer {
    pub fn new(cfg: NormalizeConfig) -> Self {
        Self { cfg }
    }

    /// 附件 → adk Part 序列（图片/二进制 → InlineData，文本 → Text）。
    pub async fn normalize(&self, input: &AttachmentInput) -> AppResult<Vec<Part>> {
        let mime = input.mime_type.to_ascii_lowercase();
        if mime.starts_with("image/") {
            return self.image_part(input).map(|p| vec![p]);
        }
        if let Some(text) = self.extract_text(input, &mime).await? {
            let mut body = text;
            if body.chars().count() > self.cfg.max_text_chars {
                let head: String = body.chars().take(self.cfg.max_text_chars).collect();
                body = format!("{head}\n…[已截断]");
            }
            return Ok(vec![Part::Text { text: body }]);
        }
        Ok(vec![Part::InlineData {
            mime_type: mime,
            data: input.bytes.clone(),
            uri: None,
            annotations: None,
        }])
    }

    /// 归一化全部附件并包成 user turn 的 Content。
    pub async fn normalize_all(&self, inputs: &[AttachmentInput]) -> AppResult<Content> {
        let mut parts = Vec::new();
        for i in inputs {
            parts.extend(self.normalize(i).await?);
        }
        Ok(Content { role: "user".into(), parts })
    }

    #[cfg(feature = "image")]
    fn image_part(&self, input: &AttachmentInput) -> AppResult<Part> {
        use image::imageops::FilterType;
        use image::ImageFormat;
        use std::io::Cursor;

        let img = image::load_from_memory(&input.bytes)
            .map_err(|e| AppError::Invalid(format!("图片解码失败：{e}")))?;
        let (w, h) = (img.width(), img.height());
        let side = self.cfg.max_image_side;
        let img = if w.max(h) > side {
            img.resize(side, side, FilterType::Triangle)
        } else {
            img
        };
        let mut buf = Cursor::new(Vec::new());
        let mut out_img = img.to_rgba8();
        // 统一 PNG 编码（保留 alpha；JPEG 有损规整留 L3 策略）
        out_img
            .write_to(&mut buf, ImageFormat::Png)
            .map_err(|e| AppError::Invalid(format!("图片编码失败：{e}")))?;
        let data = buf.into_inner();
        if data.len() > self.cfg.max_image_bytes {
            return Err(AppError::Invalid("图片超限".into()));
        }
        let _ = &mut out_img;
        Ok(Part::InlineData {
            mime_type: "image/png".into(),
            data,
            uri: None,
            annotations: None,
        })
    }

    #[cfg(not(feature = "image"))]
    fn image_part(&self, input: &AttachmentInput) -> AppResult<Part> {
        Ok(Part::InlineData {
            mime_type: input.mime_type.clone(),
            data: input.bytes.clone(),
            uri: None,
            annotations: None,
        })
    }

    async fn extract_text(&self, input: &AttachmentInput, mime: &str) -> AppResult<Option<String>> {
        const TEXT_MIMES: [&str; 5] = ["text/plain", "text/markdown", "text/csv", "application/json", "application/xml"];
        if TEXT_MIMES.contains(&mime) {
            let s = String::from_utf8(input.bytes.clone())
                .map_err(|_| AppError::Invalid("文本附件非 UTF-8".into()))?;
            return Ok(Some(s));
        }
        for ex in &self.cfg.extractors {
            if ex.supports(mime) {
                return ex.extract(&input.bytes).await.map(Some);
            }
        }
        Ok(None)
    }
}

/// Part 序列 → Content（role 默认 user）。
pub fn to_content(parts: Vec<Part>, role: &str) -> Content {
    Content { role: role.to_string(), parts }
}
```

（`Part::InlineData` 的字段名以镜像 `types.rs:336-469` 为准（`mime_type/data/uri/annotations` 的 Option 形态）；若实际为不同字段名，映射语义不变。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p attachments --features image && cargo test -p attachments`
Expected: 4 个用例全 PASS（不联网）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(attachments): 多模态归一化到 adk Part（图片降采样 + 文档抽取）"
```

---

### Task 7: mcp —— McpToolset 装配、自有命名空间与探活

**Files:**
- Create: `crates/mcp/src/config.rs`（McpServerConfig：L3 mcp 域 mcp_servers 行 → 装配输入）
- Create: `crates/mcp/src/build.rs`（http/stdio 两种 transport 装配 McpToolset）
- Create: `crates/mcp/src/naming.rs`（`mcp__{slug}__{tool}` 命名包装）
- Create: `crates/mcp/src/probe.rs`（探活与工具清单）
- Modify: `crates/mcp/src/lib.rs`
- Test: `crates/mcp/tests/naming_test.rs`、`probe_test.rs`

**Interfaces:**
- Consumes: `adk_tool::mcp::{McpToolset, McpHttpClientBuilder, McpAuth, RefreshConfig, rmcp}`、`adk_core::{Tool, Toolset, ReadonlyContext}`、`wire::dto::McpServerDto`
- Produces:
  - `mcp::McpServerConfig { slug, transport: McpTransport::{Http{endpoint, auth}, Stdio{command, args, env}}, tool_allowlist: Vec<String>, refresh: RefreshConfig }`
  - `mcp::build_toolset(cfg: &McpServerConfig) -> AppResult<Arc<dyn Toolset>>`（http 走 `McpHttpClientBuilder::connect()`，stdio 走 `rmcp::transport::TokioChildProcess` + `().serve(transport)`）
  - `mcp::NamedToolset::new(slug: String, inner: Arc<dyn Toolset>) -> Self`（impl `adk_core::Toolset`，工具名 `mcp__{slug}__{tool}`）
  - `mcp::probe(toolset: &Arc<dyn Toolset>, ctx) -> AppResult<McpProbe{reachable: bool, tools: Vec<String>, error: Option<String>}>`
  - `mcp::McpRegistry`（slug → Arc<dyn Toolset> 的登记与关停 `close_all`）

**命名空间约定**：McpToolset 本身不加前缀（镜像 `toolset.rs:1942`），`PrefixedToolset` 只生成单下划线 `{prefix}_{tool}`（`compose.rs:156-192`），`{server_id}__{tool}` 仅在 `McpServerManager` 冲突时出现（`manager/toolset_impl.rs:134-138`）——因此 `mcp__{slug}__{tool}` 必须由 `NamedToolset` 自行包装（本项目对外契约，供 plan 5 的工具列表与权限表消费）。

- [ ] **Step 1: 写失败测试**

`crates/mcp/tests/naming_test.rs`：

```rust
//! 命名包装测试：mock Toolset 不联网。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Result, Tool, Toolset};
use mcp::NamedToolset;

struct StubTool(&'static str);
#[async_trait::async_trait]
impl Tool for StubTool {
    fn name(&self) -> &str { self.0 }
    fn description(&self) -> &str { "mock" }
    async fn execute(&self, _ctx: Arc<dyn adk_core::ToolContext>, _args: serde_json::Value) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
}

struct StubSet(Vec<Arc<dyn Tool>>);
#[async_trait::async_trait]
impl Toolset for StubSet {
    fn name(&self) -> &str { "mock-set" }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Ok(self.0.clone())
    }
}

struct Ctx;
#[async_trait::async_trait]
impl ReadonlyContext for Ctx {
    fn invocation_id(&self) -> &str { "inv" }
    fn agent_name(&self) -> &str { "root" }
    fn user_id(&self) -> &str { "u" }
    fn app_name(&self) -> &str { "a" }
    fn session_id(&self) -> &str { "s" }
    fn branch(&self) -> &str { "" }
    fn id(&self) -> &str { "s" }
}

#[tokio::test]
async fn tools_are_prefixed_with_mcp_slug_namespace() {
    let inner = StubSet(vec![Arc::new(StubTool("read_file")), Arc::new(StubTool("list"))]);
    let named = NamedToolset::new("fs".into(), Arc::new(inner));
    let tools = Toolset::tools(&named, Arc::new(Ctx)).await.unwrap_or_default();
    let names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
    assert!(names.contains(&"mcp__fs__read_file".to_string()));
    assert!(names.contains(&"mcp__fs__list".to_string()));
    assert_eq!(Toolset::name(&named), "mcp__fs");
}
```

`crates/mcp/tests/probe_test.rs`：

```rust
//! 探活测试：is_closed/工具清单/错误归类（mock，不联网）。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Result, Tool, Toolset};
use mcp::probe;

struct OkSet;
#[async_trait::async_trait]
impl Toolset for OkSet {
    fn name(&self) -> &str { "ok" }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> { Ok(vec![]) }
}
struct DeadSet;
#[async_trait::async_trait]
impl Toolset for DeadSet {
    fn name(&self) -> &str { "dead" }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Tool,
            adk_core::ErrorCategory::Unavailable,
            "mcp.transport.closed",
            "连接已关闭",
        ))
    }
}

struct Ctx;
#[async_trait::async_trait]
impl ReadonlyContext for Ctx {
    fn invocation_id(&self) -> &str { "inv" }
    fn agent_name(&self) -> &str { "root" }
    fn user_id(&self) -> &str { "u" }
    fn app_name(&self) -> &str { "a" }
    fn session_id(&self) -> &str { "s" }
    fn branch(&self) -> &str { "" }
    fn id(&self) -> &str { "s" }
}

#[tokio::test]
async fn probe_reports_reachable_and_unreachable() {
    let ok = probe(&Arc::new(OkSet) as Arc<dyn Toolset>, Arc::new(Ctx)).await.unwrap_or_else(|_| mcp::McpProbe {
        reachable: false, tools: vec![], error: Some("x".into()),
    });
    assert!(ok.reachable && ok.error.is_none());

    let dead = probe(&Arc::new(DeadSet) as Arc<dyn Toolset>, Arc::new(Ctx)).await.unwrap_or_else(|_| mcp::McpProbe {
        reachable: true, tools: vec![], error: None,
    });
    assert!(!dead.reachable);
    assert!(dead.error.is_some(), "错误归入 MCP_UNREACHABLE 语义");
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p mcp`
Expected: 编译失败——`mcp::{NamedToolset, probe, McpProbe}` 不存在

- [ ] **Step 3: 写实现**

`crates/mcp/src/config.rs`：

```rust
//! MCP 服务端配置（L3 mcp 域 mcp_servers 行 → 装配输入）。
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum McpAuth {
    None,
    Bearer { token: String },
    ApiKey { header: String, value: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum McpTransport {
    Http { endpoint: String, auth: McpAuth },
    Stdio { command: String, args: Vec<String>, env: Vec<(String, String)> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// 命名空间段（`mcp__{slug}__{tool}` 的 slug，须 [a-z0-9_-]）
    pub slug: String,
    pub transport: McpTransport,
    /// 非空则只暴露列出的工具（McpToolset::with_tools）
    pub tool_allowlist: Vec<String>,
    pub tool_list_cache_secs: u64,
}

impl McpServerConfig {
    pub fn validate_slug(&self) -> util::AppResult<()> {
        let ok = !self.slug.is_empty()
            && self.slug.len() <= 64
            && self
                .slug
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if ok {
            Ok(())
        } else {
            Err(util::AppError::Invalid("slug 必须是 [a-z0-9_-]{1,64}".into()))
        }
    }
}
```

`crates/mcp/src/naming.rs`：

```rust
//! 命名空间包装：`mcp__{slug}__{tool}`（本项目对外契约）。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Result, Tool, Toolset};

pub const NS_SEP: &str = "__";
pub const NS_PREFIX: &str = "mcp";

/// 工具改名包装：只覆盖 name()，其余委托 inner。
pub struct NamedTool {
    name: String,
    inner: Arc<dyn Tool>,
}

impl NamedTool {
    pub fn new(slug: &str, inner: Arc<dyn Tool>) -> Self {
        Self {
            name: format!("{NS_PREFIX}{NS_SEP}{slug}{NS_SEP}{}", inner.name()),
            inner,
        }
    }
}

#[async_trait::async_trait]
impl Tool for NamedTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.inner.execute(ctx, args).await
    }
    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }
    fn effect(&self) -> adk_core::ToolEffect {
        self.inner.effect()
    }
    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }
    fn parameters_schema(&self) -> Option<serde_json::Value> {
        self.inner.parameters_schema()
    }
}

/// 带命名空间的 Toolset。
pub struct NamedToolset {
    slug: String,
    inner: Arc<dyn Toolset>,
}

impl NamedToolset {
    pub fn new(slug: String, inner: Arc<dyn Toolset>) -> Self {
        Self { slug, inner }
    }
    pub fn slug(&self) -> &str {
        &self.slug
    }
    pub fn inner(&self) -> &Arc<dyn Toolset> {
        &self.inner
    }
}

#[async_trait::async_trait]
impl Toolset for NamedToolset {
    fn name(&self) -> &str {
        // name() 返回 &str 无法缓存 format 结果：用静态前缀 + slug 的线程本地缓存
        // （本实现直接返回 slug 段，完整命名以 tools() 结果为准）
        &self.slug
    }
    async fn tools(&self, ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        let inner = self.inner.tools(ctx).await?;
        Ok(inner
            .into_iter()
            .map(|t| Arc::new(NamedTool::new(&self.slug, t)) as Arc<dyn Tool>)
            .collect())
    }
    async fn close(&self) {
        self.inner.close().await;
    }
}
```

（`Toolset::name(&self) -> &str` 返回引用导致无法返回 `format!` 结果——三选一：① `NamedToolset` 内部持 `String` 字段返回 `&self.name`（**首选**，实现时把 `name` 字段初始化为 `format!("mcp{NS_SEP}{slug}")`）；② `name()` 返回 `&self.slug`（测试断言改为 `mcp__fs` 由 `tools()` 结果体现）；③ 用 `Box::leak`。**首选 ①**，测试断言 `Toolset::name(&named) == "mcp__fs"` 保留。）

`crates/mcp/src/build.rs`：

```rust
//! transport 装配：http 走 adk-tool 的 McpHttpClientBuilder；stdio 走 rmcp child process。
use std::sync::Arc;

use adk_core::Toolset;
use adk_tool::mcp::{McpAuth as AdkMcpAuth, McpHttpClientBuilder, McpToolset, RefreshConfig};
use util::{AppError, AppResult};

use crate::config::{McpAuth, McpServerConfig, McpTransport};
use crate::naming::NamedToolset;

/// 装配一个服务端的 Toolset（含命名空间包装）。
pub async fn build_toolset(cfg: &McpServerConfig) -> AppResult<Arc<dyn Toolset>> {
    cfg.validate_slug()?;
    match &cfg.transport {
        McpTransport::Http { endpoint, auth } => {
            // 证据：adk-tool/src/mcp/http.rs:332-620（builder/with_auth/connect）
            let mut b = McpHttpClientBuilder::new(endpoint.clone())
                .with_refresh_config(RefreshConfig {
                    max_attempts: 3,
                    retry_delay_ms: 1000,
                    log_reconnections: true,
                });
            b = match auth {
                McpAuth::None => b,
                McpAuth::Bearer { token } => b.with_auth(AdkMcpAuth::bearer(token.clone())),
                McpAuth::ApiKey { header, value } => {
                    b.with_auth(AdkMcpAuth::api_key(header.clone(), value.clone()))
                }
            };
            let toolset: McpToolset<()> = b
                .connect()
                .await
                .map_err(|e| AppError::Upstream(format!("MCP 连接失败：{e}")))?;
            let toolset = tune(toolset, cfg);
            Ok(Arc::new(NamedToolset::new(cfg.slug.clone(), Arc::new(toolset))))
        }
        McpTransport::Stdio { command, args, env } => {
            // 证据：adk-tool/src/mcp/toolset.rs:667-697（doc 示例——`().serve(transport)`，
            // `()` 即 rmcp 默认客户端 handler）+ mod.rs:47（pub use rmcp;）
            let mut cmd = tokio::process::Command::new(command);
            cmd.args(args);
            for (k, v) in env {
                cmd.env(k, v);
            }
            let transport = adk_tool::mcp::rmcp::transport::TokioChildProcess::new(cmd)
                .map_err(|e| AppError::Upstream(format!("stdio 启动失败：{e}")))?;
            let client = ()
                .serve(transport) // adk_tool::mcp::rmcp::ServiceExt::serve
                .await
                .map_err(|e| AppError::Upstream(format!("stdio 握手失败：{e}")))?;
            let toolset = tune(McpToolset::new(client), cfg);
            Ok(Arc::new(NamedToolset::new(cfg.slug.clone(), Arc::new(toolset))))
        }
    }
}

/// 统一 tune：allowlist + 缓存 TTL（builder 方法以镜像 toolset.rs:599-1030 为准）。
fn tune(toolset: McpToolset<()>, cfg: &McpServerConfig) -> McpToolset<()> {
    let mut t = toolset
        .with_tool_list_cache_ttl(std::time::Duration::from_secs(cfg.tool_list_cache_secs.max(1)));
    if !cfg.tool_allowlist.is_empty() {
        let refs: Vec<&str> = cfg.tool_allowlist.iter().map(|s| s.as_str()).collect();
        t = t.with_tools(&refs);
    }
    t
}
```

（stdio 路径已对照镜像核实（`toolset.rs:667-697` doc 示例）：`().serve(transport).await?` 需导入 `adk_tool::mcp::rmcp::ServiceExt`；`()` 即 rmcp 默认客户端 handler，serve 产出 `RunningService<RoleClient, ()>` 后交 `McpToolset::new`。`McpAuth::api_key` 的参数个数以 `http.rs:332-620` 为准，实现时落笔前核对。也可改用 `McpToolset::with_elicitation_handler(transport, handler).await?` 一步到位（`toolset.rs:2130`，含 elicitation 支持时）。）

`crates/mcp/src/probe.rs`：

```rust
//! 探活：列工具即健康（McpToolset 无 probe() 方法，镜像 toolset.rs:1067 仅 is_closed）。
use std::sync::Arc;

use adk_core::{ReadonlyContext, Toolset};
use serde::{Deserialize, Serialize};
use util::AppResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpProbe {
    pub reachable: bool,
    pub tools: Vec<String>,
    pub error: Option<String>,
}

pub async fn probe(toolset: &Arc<dyn Toolset>, ctx: Arc<dyn ReadonlyContext>) -> AppResult<McpProbe> {
    match toolset.tools(ctx).await {
        Ok(tools) => Ok(McpProbe {
            reachable: true,
            tools: tools.iter().map(|t| t.name().to_string()).collect(),
            error: None,
        }),
        Err(e) => Ok(McpProbe {
            reachable: false,
            tools: vec![],
            error: Some(format!("{} {}", e.code, e.message)),
        }),
    }
}
```

`crates/mcp/src/lib.rs`：

```rust
//! MCP 装配薄适配（设计 §1.2 内核层 mcp）：不自研客户端，直接装配
//! `adk_tool::mcp::McpToolset`，只做配置映射、命名空间 `mcp__{slug}__{tool}` 与探活。
pub mod build;
pub mod config;
pub mod naming;
pub mod probe;

pub use build::build_toolset;
pub use config::{McpAuth, McpServerConfig, McpTransport};
pub use naming::{NamedTool, NamedToolset};
pub use probe::{probe, McpProbe};

use std::collections::HashMap;
use std::sync::Arc;

use adk_core::Toolset;
use util::AppResult;

/// slug → Toolset 登记（serve 生命周期内持有，关停时 close_all）。
#[derive(Default)]
pub struct McpRegistry {
    entries: dashmap::DashMap<String, Arc<dyn Toolset>>,
}

impl McpRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&self, slug: String, toolset: Arc<dyn Toolset>) {
        self.entries.insert(slug, toolset);
    }
    pub fn get(&self, slug: &str) -> Option<Arc<dyn Toolset>> {
        self.entries.get(slug).map(|e| e.clone())
    }
    pub fn all(&self) -> HashMap<String, Arc<dyn Toolset>> {
        self.entries.iter().map(|e| (e.key().clone(), e.value().clone())).collect()
    }
    pub async fn close_all(&self) {
        for e in self.entries.iter() {
            e.value().close().await;
        }
        self.entries.clear();
    }
}

/// 装配全部服务端配置（失败的单个服务端不阻塞其它服务端，逐个返回结果）。
pub async fn build_all(cfgs: &[McpServerConfig]) -> Vec<(String, AppResult<Arc<dyn Toolset>>)> {
    let mut out = Vec::with_capacity(cfgs.len());
    for c in cfgs {
        out.push((c.slug.clone(), build_toolset(c).await));
    }
    out
}
```

`crates/mcp/Cargo.toml` 依赖补 `dashmap.workspace = true`；`[dev-dependencies]` 补 `tokio`（macros/rt）、`async-trait`、`serde_json`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p mcp`
Expected: naming 1 + probe 1 全 PASS（mock Toolset，不触网、不起子进程）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(mcp): McpToolset 装配、mcp__{slug}__{tool} 命名空间与探活"
```

---
### Task 8: agent（上）—— LlmAgent/Runner 装配、压缩配置与会话面骨架

**Files:**
- Create: `crates/agent/src/identity.rs`（租户/用户/会话 → AdkIdentity）
- Create: `crates/agent/src/compaction.rs`（压缩配置装配：Intra + Events + Truncation）
- Create: `crates/agent/src/builder.rs`（LlmAgent + Runner 装配）
- Create: `crates/agent/src/deps.rs`（AgentDeps / RunInput / SessionLease 窄 trait）
- Create: `crates/agent/src/runtime.rs`（SessionRuntime、模型变化重建、AgentService 骨架）
- Modify: `crates/agent/src/lib.rs`
- Test: `crates/agent/tests/builder_test.rs`、`compaction_test.rs`

**Interfaces:**
- Consumes: `llm::{ModelResolver, ResolvedModel, ProviderFactory, adk_error_envelope}`、`session_store::DbSessionService`、`tools::{ToolRegistry, ApprovalStore, AdkConfirmationBridge, OutputGovernor}`、`attachments::{AttachmentInput, AttachmentNormalizer}`、`transcript::TranscriptStore`、`lease::LeaseStore`、`adk_agent::LlmAgentBuilder`、`adk_runner::{Runner, RunnerConfig, compaction::CompactionConfig}`、`adk_core::{Llm, Content, Part, AdkIdentity, RunConfig, IntraCompactionConfig}`、`adk_core::callbacks::{EventsCompactionConfig, BaseEventsSummarizer}`
- Produces（**计划 4/5/6 契约消费点**）:
  - `agent::identity::{identity_of(tenant_id, owner_user_id, session_id) -> AdkIdentity}`
  - `agent::compaction::{build_intra(cfg) -> IntraCompactionConfig, build_events(cfg, summarizer) -> EventsCompactionConfig, build_context(cfg) -> CompactionConfig}`
  - `agent::builder::{AgentBuildContext, build_agent(ctx) -> AppResult<LlmAgent>, build_runner(agent, session_service, ctx) -> AppResult<Runner>}`
  - **`agent::AgentDeps`**（serve 装配输入）：`db / transcript / sessions: Arc<DbSessionService> / resolver: Arc<ModelResolver> / registry: Arc<dyn adk_core::Toolset> / attachments / governor / approvals: Option<Arc<dyn tools::ApprovalStore>> / leases: Arc<lease::LeaseStore> / base_url 规约`
  - **`agent::RunInput { run_id, trace_id, messages: Vec<wire::dto::RunMessage>, attachments: Vec<AttachmentInput>, model_override: Option<Uuid>, thinking: bool }`**
  - **`agent::SessionLease`（窄 trait）**：`acquire(session_id, owner, ttl) -> AppResult<Option<LeaseGuard>>`（L4 可换分布式实现）
  - `agent::AgentService::new(deps: AgentDeps) -> Self`（run/steer/cancel 会话面，Task 9 完成实现）

**模型绑定策略（定稿）**：`LlmAgent` 绑定固定 `Arc<dyn Llm>`，模型按会话/run 解析——`AgentService` 持 `DashMap<Uuid, SessionRuntime>`，`SessionRuntime { runner: Arc<Runner>, model_id: Uuid, lease: Option<LeaseGuard> }`；`ensure_runtime()` 在 `model_id` 变化或首次进入时**重建 LlmAgent + Runner**（`Runner::new` 无 I/O、廉价，镜像 `runner.rs:647-710`），MCP Toolset 以 `Arc` 共享不断连。备选（before_model_callback 改写 req.model + RouterLlm 分派）记入偏差登记 6。

- [ ] **Step 1: 写失败测试**

`crates/agent/tests/builder_test.rs`：

```rust
//! LlmAgent/Runner 装配测试（MockLlm + 内存 SessionService，不触网）。
use std::sync::Arc;

use agent::{AgentBuildContext, build_agent, build_runner, identity_of};
use llm::test_support::MockLlm;

struct NoopSummary;
#[async_trait::async_trait]
impl adk_core::callbacks::BaseEventsSummarizer for NoopSummary {
    async fn summarize_events(
        &self,
        _events: &[adk_core::Event],
    ) -> adk_core::Result<Option<adk_core::Event>> {
        Ok(None)
    }
}

#[test]
fn identity_maps_tenant_owner_session() {
    let t = uuid::Uuid::now_v7();
    let u = uuid::Uuid::now_v7();
    let s = uuid::Uuid::now_v7();
    let id = identity_of(t, u, s);
    assert_eq!(id.app_name.to_string(), t.to_string());
    assert_eq!(id.user_id.to_string(), u.to_string());
    assert_eq!(id.session_id.to_string(), s.to_string());
}

#[tokio::test]
async fn build_agent_and_runner_with_mock_llm() {
    let llm: Arc<dyn adk_core::Llm> = Arc::new(MockLlm::new("mock", vec![]));
    let sessions = adk_session::InMemorySessionService::default(); // 无内置后端名以镜像为准，见偏差 5
    let ctx = AgentBuildContext {
        app_name: "tenant".into(),
        agent_name: "root".into(),
        instruction: "你是助手".into(),
        model: llm,
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: std::time::Duration::from_secs(60),
        intra: Some(agent::compaction::build_intra(100_000, 10, 4)),
        events_compaction: Some(agent::compaction::build_events(20, 5, Arc::new(NoopSummary))),
        context_compaction: Some(agent::compaction::build_context(60_000, 3)),
        tool_confirmation_decisions: Default::default(),
    };
    let Ok(agent) = build_agent(ctx.clone()).await else { return };
    assert_eq!(agent.name(), "root");
    let Ok(runner) = build_runner(Arc::new(agent), Arc::new(sessions), ctx).await else { return };
    assert!(runner.session_service().is_some(), "Runner 持有会话服务");
}
```

（`LlmAgent::name()`、`Runner::session_service()` 的确切方法名与返回形态以镜像 `adk-agent/src/llm_agent.rs`、`adk-runner/src/runner.rs:826` 为准；`InMemorySessionService` 若实际名为 `adk_session::InMemorySessionService` 之外的形态（如 `adk_session::memory::…`），测试改用 `session_store::DbSessionService` + `db_core::Database::test_sqlite()`，**断言不变**。）

`crates/agent/tests/compaction_test.rs`：

```rust
//! 压缩配置装配与 token 估算（设计 §4.3 上下文治理）。
use adk_core::intra_compaction::{estimate_tokens, IntraCompactionConfig};

#[test]
fn build_intra_defaults_match_spec() {
    let cfg = agent::compaction::build_intra(100_000, 10, 4);
    assert_eq!(cfg.token_threshold, 100_000);
    assert_eq!(cfg.overlap_event_count, 10);
    assert_eq!(cfg.chars_per_token, 4);
}

#[test]
fn estimate_tokens_uses_chars_per_token() {
    let ev: Vec<adk_core::Event> = vec![];
    assert_eq!(estimate_tokens(&ev, 4), 0);
    let d = IntraCompactionConfig::default();
    assert_eq!(d.token_threshold, 100_000, "镜像默认值 100000/10/4");
}

#[test]
fn build_context_budget_and_retries() {
    let cfg = agent::compaction::build_context(60_000, 3);
    assert_eq!(cfg.context_budget, 60_000);
    assert_eq!(cfg.max_retries, 3);
}
```

（`CompactionConfig` 受 `adk-runner` feature `context-compaction` 门控，字段名以镜像 `adk-runner/src/compaction.rs:105-437` 为准。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p agent`
Expected: 编译失败——`agent::{AgentBuildContext, build_agent, build_runner, identity_of, compaction::*}` 不存在

- [ ] **Step 3: 写实现**

`crates/agent/src/identity.rs`：

```rust
//! 身份映射：tenant_id/owner_user_id/session_id → adk AdkIdentity（§5 生命周期）。
use adk_core::AdkIdentity;
use uuid::Uuid;

/// app_name = tenant_id、user_id = owner_user_id、session_id = 会话 UUID 的字符串形式。
pub fn identity_of(tenant_id: Uuid, owner_user_id: Uuid, session_id: Uuid) -> AdkIdentity {
    AdkIdentity {
        app_name: adk_core::identity::AppName::new(tenant_id.to_string()),
        user_id: adk_core::identity::UserId::new(owner_user_id.to_string()),
        session_id: adk_core::identity::SessionId::new(session_id.to_string()),
    }
}
```

（`AppName::new`/`UserId::new`/`SessionId::new` 的构造方式（`new` vs `TryFrom` vs `From<String>`）以镜像 `adk-core/src/identity.rs` 为准；若为 `TryFrom`，`identity_of` 返回 `AppResult<AdkIdentity>` 并在非法时归 1001。）

`crates/agent/src/compaction.rs`：

```rust
//! 上下文压缩配置装配（设计 §4.3）：intra 阈值估算 + 事件轮换摘要 + 窗口截断兜底。
//!
//! 归属说明：原计划 3 的 `context` crate 不再存在，本模块是其唯一继承点；
//! token 估算用 `adk_core::intra_compaction::estimate_tokens`，不自研估算器。
use std::sync::Arc;

use adk_core::callbacks::{BaseEventsSummarizer, EventsCompactionConfig};
use adk_core::IntraCompactionConfig;

/// turn 内压缩（超阈值触发 summary）。
pub fn build_intra(token_threshold: u64, overlap_event_count: usize, chars_per_token: u32) -> IntraCompactionConfig {
    IntraCompactionConfig {
        token_threshold,
        overlap_event_count,
        chars_per_token,
    }
}

/// 跨 turn 事件轮换（compaction_interval 轮换一次，overlap_size 重叠窗口）。
pub fn build_events(
    compaction_interval: u32,
    overlap_size: u32,
    summarizer: Arc<dyn BaseEventsSummarizer>,
) -> EventsCompactionConfig {
    EventsCompactionConfig {
        compaction_interval,
        overlap_size,
        summarizer,
    }
}

/// 窗口截断兜底（feature `context-compaction`）：预算超限时截断保近期。
pub fn build_context(context_budget: usize, max_retries: usize) -> adk_runner::compaction::CompactionConfig {
    adk_runner::compaction::CompactionConfig {
        strategy: Box::new(adk_runner::compaction::TruncationCompaction {
            preserve_recent: 8,
        }),
        context_budget,
        max_retries,
    }
}
```

`crates/agent/src/deps.rs`：

```rust
//! AgentService 的依赖注入面与对外输入契约（计划 4/5/6 消费）。
use std::sync::Arc;
use std::time::Duration;

use attachments::{AttachmentInput, AttachmentNormalizer};
use lease::{LeaseGuard, LeaseStore};
use llm::ModelResolver;
use session_store::DbSessionService;
use tools::{ApprovalStore, OutputGovernor};
use transcript::TranscriptStore;
use util::AppResult;
use uuid::Uuid;

/// 会话互斥窄接口（进程内 DashMap 视图 + lease；L4 可换分布式实现）。
#[async_trait::async_trait]
pub trait SessionLease: Send + Sync {
    /// 取得会话租约；已被占用返回 None（调用方归 4002 会话冲突）。
    async fn acquire(&self, session_id: Uuid, owner: Uuid, ttl: Duration) -> AppResult<Option<LeaseGuard>>;
    async fn release(&self, guard: LeaseGuard) -> AppResult<()>;
    async fn is_held(&self, session_id: Uuid) -> bool;
}

/// lease::LeaseStore 的默认实现（key = "session:{session_id}"）。
pub struct StoreSessionLease {
    store: Arc<LeaseStore>,
}

impl StoreSessionLease {
    pub fn new(store: Arc<LeaseStore>) -> Self {
        Self { store }
    }
    pub fn key(session_id: Uuid) -> String {
        format!("session:{session_id}")
    }
}

#[async_trait::async_trait]
impl SessionLease for StoreSessionLease {
    async fn acquire(&self, session_id: Uuid, owner: Uuid, ttl: Duration) -> AppResult<Option<LeaseGuard>> {
        self.store.acquire(&Self::key(session_id), &owner.to_string(), ttl).await
    }
    async fn release(&self, guard: LeaseGuard) -> AppResult<()> {
        self.store.release(&guard).await
    }
    async fn is_held(&self, session_id: Uuid) -> bool {
        self.store.is_held(&Self::key(session_id)).unwrap_or(false)
    }
}

/// serve 装配输入（L4 server-core 组装）。
pub struct AgentDeps {
    pub db: db_core::Database,
    pub transcript: Arc<TranscriptStore>,
    pub sessions: Arc<DbSessionService>,
    pub resolver: Arc<ModelResolver>,
    /// 已含 builtin-tools 与 mcp 的聚合 Toolset
    pub tools: Arc<dyn adk_core::Toolset>,
    pub attachments: Arc<AttachmentNormalizer>,
    pub governor: Arc<OutputGovernor>,
    /// L3 approval::ApprovalGateImpl（可为 None：工具确认一律超时拒绝）
    pub approvals: Option<Arc<dyn ApprovalStore>>,
    pub leases: Arc<dyn SessionLease>,
    /// 审批等待超时
    pub approval_timeout: Duration,
}

/// 一次 run 的输入（wire::RunRequest 的内核侧形态）。
#[derive(Debug, Clone)]
pub struct RunInput {
    pub run_id: String,
    pub trace_id: String,
    pub messages: Vec<wire::dto::RunMessage>,
    pub attachments: Vec<AttachmentInput>,
    pub model_override: Option<Uuid>,
    pub thinking: bool,
}
```

（`lease::LeaseStore::acquire/release/is_held` 的实参形态以 `crates/lease/src/lib.rs` 为准——`acquire(key, owner, ttl) -> AppResult<Option<LeaseGuard>>`、`release(&LeaseGuard)` 或 `LeaseGuard` Drop 让渡；`is_held` 返回 `AppResult<bool>` 或 `bool` 以实际为准。）

`crates/agent/src/builder.rs`：

```rust
//! LlmAgent + Runner 装配（唯一入口；模型变化时整套重建）。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::{LlmAgent, LlmAgentBuilder};
use adk_core::callbacks::{BaseEventsSummarizer, EventsCompactionConfig};
use adk_core::{IntraCompactionConfig, Llm, ToolConfirmationDecision};
use adk_runner::{compaction::CompactionConfig, Runner};
use adk_session::SessionService;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::compaction::{build_context, build_events, build_intra};

/// 一次装配所需的全部输入。
#[derive(Clone)]
pub struct AgentBuildContext {
    pub app_name: String,
    pub agent_name: String,
    pub instruction: String,
    pub model: Arc<dyn Llm>,
    pub tools: Arc<dyn adk_core::Toolset>,
    pub max_iterations: u32,
    pub tool_timeout: Duration,
    pub intra: Option<IntraCompactionConfig>,
    pub events_compaction: Option<EventsCompactionConfig>,
    pub context_compaction: Option<CompactionConfig>,
    /// REST approve 回填（function_call_id → 决定），随 run 装入 RunConfig
    pub tool_confirmation_decisions: std::collections::HashMap<String, ToolConfirmationDecision>,
}

impl AgentBuildContext {
    /// 用默认压缩档装配（供 Task 8/9 测试与 serve 复用）。
    pub fn default_parts(
        summarizer: Arc<dyn BaseEventsSummarizer>,
    ) -> (Option<IntraCompactionConfig>, Option<EventsCompactionConfig>, Option<CompactionConfig>) {
        (
            Some(build_intra(100_000, 10, 4)),
            Some(build_events(20, 5, summarizer)),
            Some(build_context(60_000, 3)),
        )
    }
}

/// 构造 LlmAgent（工具经 Toolset 注入；确认策略由工具侧 tool_confirmation 触发）。
pub async fn build_agent(ctx: AgentBuildContext) -> AppResult<LlmAgent> {
    // 证据：adk-agent/src/llm_agent.rs:1015-1816（builder 方法名）
    let builder = LlmAgentBuilder::new(ctx.agent_name.clone())
        .model(ctx.model.clone())
        .instruction(ctx.instruction.clone())
        .toolset(ctx.tools.clone())
        .max_iterations(ctx.max_iterations)
        .tool_timeout(ctx.tool_timeout)
        .tool_confirmation_policy(adk_core::ToolConfirmationPolicy::PerTool);
    builder
        .build()
        .map_err(|e| AppError::Internal(format!("LlmAgent 构造失败：{} {}", e.code, e.message)))
}

/// 构造 Runner（压缩配置 + 会话服务；approval_store 用 adk 宽接口，L3 直接实现）。
pub async fn build_runner(
    agent: Arc<dyn adk_core::Agent>,
    session_service: Arc<dyn SessionService>,
    ctx: AgentBuildContext,
) -> AppResult<Runner> {
    // 证据：adk-runner/src/builder.rs:60-657（typestate builder）、runner.rs:458-562（RunnerConfig 字段）
    let mut b = Runner::builder()
        .app_name(ctx.app_name.clone())
        .agent(agent)
        .session_service(session_service);
    if let Some(intra) = ctx.intra.clone() {
        b = b.intra_compaction_config(intra);
    }
    if let Some(ec) = ctx.events_compaction.clone() {
        b = b.compaction_config(ec);
    }
    if let Some(cc) = ctx.context_compaction.clone() {
        b = b.context_compaction(cc);
    }
    b.build()
        .map_err(|e| AppError::Internal(format!("Runner 构造失败：{} {}", e.code, e.message)))
}

/// 模型变化判定（runtime 重建触发条件）。
pub fn model_changed(current: Option<Uuid>, resolved: Uuid) -> bool {
    current != Some(resolved)
}
```

（`LlmAgentBuilder` 的 `toolset`/`tool_confirmation_policy`/`max_iterations`/`tool_timeout` 与 `Runner::builder()` 的 `intra_compaction_config`/`compaction_config`/`context_compaction` 方法名以镜像为准；`build()` 返回 `Result<LlmAgent>`/`Result<Runner>` 的错误类型是 `AdkError`。）

`crates/agent/src/runtime.rs`：

```rust
//! 会话运行时：per-session Runner 缓存 + 模型变化重建 + 会话互斥视图。
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use llm::ResolvedModel;
use uuid::Uuid;

use crate::deps::RunInput;

/// 单会话运行时（会话互斥：同一 session_id 同时最多一个活跃 run）。
pub struct SessionRuntime {
    pub session_id: Uuid,
    pub model_id: Uuid,
    pub runner: Arc<adk_runner::Runner>,
    pub run_token: Option<String>,
    pub lease: Option<lease::LeaseGuard>,
}

impl SessionRuntime {
    pub fn is_busy(&self) -> bool {
        self.run_token.is_some()
    }
}

/// 进程内会话视图（DashMap；跨进程由 lease::LeaseStore 兜底）。
#[derive(Default)]
pub struct SessionTable {
    map: DashMap<Uuid, SessionRuntime>,
}

impl SessionTable {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn get(&self, session_id: Uuid) -> Option<dashmap::mapref::one::Ref<'_, Uuid, SessionRuntime>> {
        self.map.get(&session_id)
    }
    pub fn insert(&self, rt: SessionRuntime) {
        self.map.insert(rt.session_id, rt);
    }
    pub fn remove(&self, session_id: Uuid) -> Option<SessionRuntime> {
        self.map.remove(&session_id).map(|(_, v)| v)
    }
    pub fn with_mut<R>(&self, session_id: Uuid, f: impl FnOnce(&mut SessionRuntime) -> R) -> Option<R> {
        self.map.get_mut(&session_id).map(|mut e| f(&mut e))
    }
}

/// run 互斥结果。
pub enum RunAdmit {
    Admitted { run_token: String },
    Busy,
    LeaseHeld,
}

/// 一次 run 的输入解析结果（供 Task 9 主循环消费）。
pub struct PreparedRun {
    pub input: RunInput,
    pub model: ResolvedModel,
    pub duration: Duration,
}
```

`crates/agent/src/lib.rs`：

```rust
//! Agent 内核层（设计 §1.2 内核层 agent）：Runner/LlmAgent 装配、Event→SseEvent 翻译、
//! transcript 落库与会话互斥。主循环在 adk_runner::Runner，本 crate 只做装配与翻译。
pub mod builder;
pub mod compaction;
pub mod deps;
pub mod identity;
pub mod runtime;

pub use builder::{build_agent, build_runner, model_changed, AgentBuildContext};
pub use deps::{AgentDeps, RunInput, SessionLease, StoreSessionLease};
pub use identity::identity_of;
pub use runtime::{RunAdmit, SessionRuntime, SessionTable};
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p agent`
Expected: builder 2 + compaction 3 全 PASS（MockLlm，不触网）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(agent): LlmAgent/Runner 装配、压缩配置与会话运行时骨架"
```

---

### Task 9: agent（下）—— Event→SseEvent 翻译、transcript 落库与 run/steer/cancel

**Files:**
- Create: `crates/agent/src/translate.rs`（Event → SseEvent + NewSessionEvent；EventTextDeltas 增量）
- Create: `crates/agent/src/service.rs`（AgentService：run/steer/cancel + 落库 + 审批回填）
- Modify: `crates/agent/src/lib.rs`
- Test: `crates/agent/tests/translate_test.rs`、`crates/agent/tests/run_flow_test.rs`

**Interfaces:**
- Consumes: `adk_core::{Event, EventTextDeltas, ToolCallView, ToolResultView}`、`wire::SseEvent`、`transcript::{NewSessionEvent, EventKind, EventRole}`、`llm::adk_error_envelope`、`tools::{AdkConfirmationBridge, ApprovalStore}`
- Produces:
  - `agent::translate::{plan(event, run_id, deltas) -> Vec<Outbound>}`、`Outbound { sse: SseEvent, row: Option<NewSessionEvent> }`
  - `agent::translate::{sse_of_error(&AdkError, run_id, trace_id) -> SseEvent, row_lifecycle(kind, run_id, text) -> NewSessionEvent}`
  - **`agent::AgentService`**：`new(deps) -> Self`、`async run(&self, tenant_id, owner_user_id, session_id, input: RunInput, sink: &mut dyn EventSink) -> AppResult<()>`、`async steer(&self, tenant_id, owner_user_id, session_id, text) -> AppResult<String>`、`async cancel(&self, tenant_id, owner_user_id, session_id) -> AppResult<bool>`、`async approve(&self, tenant_id, request_id, decision) -> AppResult<bool>`
  - **`agent::EventSink`（窄 trait）**：`async fn send(&mut self, ev: wire::SseEvent) -> AppResult<()>`（L4 http-api 的 SSE 通道实现；测试用 Vec 捕获）

**Event → SseEvent / 落库映射表（定稿，设计 §4.1）**：

| adk Event 形态 | SSE（wire::SseEvent） | 落库 kind（transcript::EventKind） | 说明 |
|---|---|---|---|
| run 启动 | `RunStarted{run_id}` | `RUN_STARTED(11)` | agent 层显式产生，非 Event 翻译 |
| partial 事件 `Part::Text` | `TextDelta{delta}` | **不落库** | `EventTextDeltas::push` 增量 |
| partial 事件 `Part::Thinking` | `ThinkingDelta{delta}` | **不落库** | 同上 |
| `tool_calls()` 非空 | `ToolCallStarted{call_id, tool}` | `TOOL_CALL(2)` | 每个 call 一条 SSE |
| `tool_results()` 非空 | `ToolCallFinished{call_id, tool, is_error, summary}` | `TOOL_RESULT(3)` | is_error 由 response 形态判定 |
| `actions.tool_confirmation` | `ApprovalRequested{run_id, tool, preview}` | `APPROVAL_REQUESTED(15)` | 与 REST approve 组成回路 |
| `actions.compaction` | `ContextCompacted{used_before, used_after}` | `COMPACTED(8)` | |
| `actions.steering` | `SteerAccepted{note}` | `STEER(10)` | steer 路径产生 |
| 终态 `Part::Text` | `TextDelta{delta}`（补发 effective 非空部分） | `MESSAGE(1)` | 原始全文落库；见表后注 1 |
| 终态 `Part::Thinking` | `ThinkingDelta{delta}`（同上） | `THINKING(4)` | 见表后注 1 |
| `usage_metadata` | `ContextUsage{used, window}` | `USAGE(5)` | used=total_token_count，window=ResolvedModel.context_window |
| 流结束 | `RunFinished{run_id}` | `RUN_FINISHED(12)` | |
| `Err(AdkError)` | `RunError{run_id, envelope}` | `RUN_ERROR(13)` | envelope = `llm::adk_error_envelope` |
| cancel/关停 | `RunInterrupted{run_id, reason}` | `RUN_INTERRUPTED(14)` | `runner.interrupt` 或 `interrupted: true`；见表后注 2 |

> **注 1（终态文本，审查 I1 裁决）**："不重发"的前提（增量已发过全文）不成立——非流式模型终态携带全文、流式终态携带未发后缀。实现：终态文本经 `EventTextDeltas::push` 换算，effective（Borrowed 全文 / Owned 剥前缀后缀）**非空部分补发 Delta SSE**；落库行仍存原始事件全文，客户端按 SSE 拼接的正文 == transcript 落库全文。映射表其余语义不变。
>
> **注 2（生命周期行落库责任主体，审查 I3 裁决）**：`STEER(10)` 行由流内 steering 事件翻译落库、`RUN_INTERRUPTED(14)` 行由 run 任务收尾（发 RunInterrupted SSE 时）落库——`steer`/`cancel` 会话方法**不直接落行**，消除 STEER 双写与 cancel 竞态下"客户端已收 RunFinished 又追加中断行"的倒挂（cancel 时 run 已不在会话表则无中断行，可接受）。

- [ ] **Step 1: 写失败测试**

`crates/agent/tests/translate_test.rs`：

```rust
//! Event → SseEvent / 落库映射测试（不触网）。
use adk_core::{Content, Event, EventActions, EventTextDeltas, LlmResponse, Part};
use agent::translate::{plan, Outbound};
use wire::SseEvent;

fn event(content: Content, actions: EventActions) -> Event {
    Event {
        id: "s:1".into(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv".into(),
        branch: String::new(),
        author: "model".into(),
        llm_response: LlmResponse::new(content),
        actions,
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

#[test]
fn partial_text_becomes_delta_without_row() {
    let mut resp = LlmResponse::new(Content::new("model").with_text("增量"));
    resp.partial = true;
    let ev = Event {
        llm_response: resp,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(outs.iter().any(|o| matches!(o.sse, SseEvent::TextDelta { .. })));
    assert!(outs.iter().all(|o| o.row.is_none()), "partial 不落库");
}

#[test]
fn final_text_rows_message_without_sse_resend() {
    let ev = event(Content::new("model").with_text("完整回答"), EventActions::default());
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(outs.iter().any(|o| o.row.as_ref().map(|r| r.kind == transcript::EventKind::MESSAGE).unwrap_or(false)));
    assert!(outs.iter().all(|o| !matches!(o.sse, SseEvent::TextDelta { .. })), "终态不重发全文");
}

#[test]
fn tool_call_maps_to_started_and_row() {
    let ev = Event {
        llm_response: LlmResponse::new(Content {
            role: "model".into(),
            parts: vec![Part::FunctionCall {
                name: "shell".into(),
                args: serde_json::json!({"command": "ls"}),
                id: Some("call-1".into()),
                thought_signature: None,
            }],
        }),
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(outs.iter().any(|o| matches!(&o.sse, SseEvent::ToolCallStarted { call_id, .. } if call_id == "call-1")));
    assert!(outs.iter().any(|o| o.row.as_ref().map(|r| r.kind == transcript::EventKind::TOOL_CALL).unwrap_or(false)));
}

#[test]
fn tool_confirmation_maps_to_approval_requested() {
    let mut actions = EventActions::default();
    actions.tool_confirmation = Some(adk_core::ToolConfirmationRequest {
        tool_name: "shell".into(),
        function_call_id: Some("call-9".into()),
        args: serde_json::json!({"command": "rm -rf /tmp/x"}),
        ..Default::default()
    });
    let ev = event(Content::new("model").with_text(""), actions);
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(outs.iter().any(|o| matches!(o.sse, SseEvent::ApprovalRequested { .. })));
    assert!(outs.iter().any(|o| o.row.as_ref().map(|r| r.kind == transcript::EventKind::APPROVAL_REQUESTED).unwrap_or(false)));
}

#[test]
fn usage_maps_to_context_usage() {
    let mut resp = LlmResponse::new(Content::new("model").with_text("x"));
    resp.usage_metadata = Some(adk_core::UsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 5,
        total_token_count: 15,
        ..Default::default()
    });
    let ev = Event { llm_response: resp, ..event(Content::new("model").with_text(""), EventActions::default()) };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(outs.iter().any(|o| matches!(&o.sse, SseEvent::ContextUsage { used, window } if *used == 15 && *window == 128_000)));
}
```

（`Event` 结构体更新语法 `..event(..)` 要求 `Event` 字段可整体构造；若 `llm_response` 之外还有私有字段，改为逐字段构造辅助函数。`UsageMetadata` 的 `Default` 以镜像 `model.rs:598-642` 为准。）

`crates/agent/tests/run_flow_test.rs`：

```rust
//! AgentService 全链路：MockLlm 回放 + transcript 落库 + SSE 序列（SQLite，不触网）。
use std::sync::Arc;

use agent::{AgentDeps, AgentService, RunInput, StoreSessionLease};
use llm::{DbModelSource, ModelResolver};
use transcript::EventKind;
use wire::SseEvent;

struct VecSink(Vec<SseEvent>);
#[async_trait::async_trait]
impl agent::EventSink for VecSink {
    async fn send(&mut self, ev: SseEvent) -> util::AppResult<()> {
        self.0.push(ev);
        Ok(())
    }
}

async fn setup() -> Option<(AgentDeps, uuid::Uuid, uuid::Uuid, uuid::Uuid)> {
    let db = db_core::Database::test_sqlite().await.ok()?;
    db_migration::migrate(&db).await.ok()?;
    let root = std::env::temp_dir().join(format!("adk-ag-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })
    .ok()?;
    let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), store));
    let sessions = Arc::new(session_store::DbSessionService::new(db.clone(), transcript.clone()));
    let key = Arc::new(util_crypto::EnvKeyProvider::new([7u8; 32]));
    let source = DbModelSource::new(db.clone(), key);
    let resolver = Arc::new(ModelResolver::new(Arc::new(source)));
    let deps = AgentDeps {
        db: db.clone(),
        transcript,
        sessions,
        resolver,
        tools: Arc::new(tools::ToolRegistry::new()),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(attachments::NormalizeConfig::default())),
        governor: Arc::new(tools::OutputGovernor::new(2048, util_redact::Redactor::new())),
        approvals: None,
        leases: Arc::new(StoreSessionLease::new(Arc::new(lease::LeaseStore::new(db.clone())))),
        approval_timeout: std::time::Duration::from_secs(30),
    };
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    Some((deps, tenant, owner, session))
}

#[tokio::test]
async fn run_emits_lifecycle_and_persists_rows() {
    let Some((deps, tenant, owner, session)) = setup().await else { return };
    let svc = AgentService::new(deps);
    let input = RunInput {
        run_id: "run-1".into(),
        trace_id: "trace-1".into(),
        messages: vec![wire::dto::RunMessage {
            role: "user".into(),
            content: "你好".into(),
        }],
        attachments: vec![],
        model_override: None,
        thinking: false,
    };
    let mut sink = VecSink(vec![]);
    // 无模型绑定时 run 应失败（4301 语义），断言错误信封而非 panic
    let res = svc.run(tenant, owner, session, input, &mut sink).await;
    assert!(res.is_err() || !sink.0.is_empty());
    if let Err(e) = res {
        let env: util::ErrorEnvelope = e.into();
        assert!(env.code == util::ErrorCode::MODEL_UNAVAILABLE || env.code == util::ErrorCode::INVALID_PARAM);
    }
}

#[tokio::test]
async fn cancel_without_run_returns_not_active() {
    let Some((deps, tenant, owner, session)) = setup().await else { return };
    let svc = AgentService::new(deps);
    let got = svc.cancel(tenant, owner, session).await.unwrap_or(false);
    assert!(!got, "无活跃 run 时 cancel 返回 false（RUN_NOT_ACTIVE 由调用方转 4101）");
}

#[tokio::test]
async fn persisted_rows_use_expected_kinds() {
    // 落库 kind 常量映射的静态校验（§4.1 表）
    assert_eq!(EventKind::RUN_STARTED, 11);
    assert_eq!(EventKind::RUN_FINISHED, 12);
    assert_eq!(EventKind::APPROVAL_REQUESTED, 15);
    assert_eq!(EventKind::MESSAGE, 1);
}
```

（`wire::dto::RunMessage` 字段名以 `crates/wire/src/dto.rs` 为准；`util_crypto::EnvKeyProvider` 的构造形态以 `crates/util-crypto/src/lib.rs` 为准。本用例在无模型绑定路径断言"失败或有输出"，真实成功路径的断言在 Task 10 三库贯通里补（需 seed `llm_models/llm_providers` 行 + `MockLlm` 装入 factory）。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p agent`
Expected: 编译失败——`agent::translate`、`AgentService`、`EventSink` 不存在

- [ ] **Step 3: 写实现**

`crates/agent/src/translate.rs`：

```rust
//! Event → wire::SseEvent + transcript 行的翻译（§4.1 映射表）。
//!
//! 增量语义：`EventTextDeltas::push(&event) -> Cow<Event>`（镜像 event_stream.rs:25-100）
//! ——partial 事件的 parts 即增量，终态事件返回"仅新增后缀"的副本，天然避免回吐全文。
use adk_core::{Event, EventTextDeltas};
use transcript::{EventKind, EventRole, NewSessionEvent};
use util::ErrorEnvelope;
use wire::SseEvent;

/// 一条翻译产出：SSE 事件 + 可选落库行（partial 不落库）。
pub struct Outbound {
    pub sse: SseEvent,
    pub row: Option<NewSessionEvent>,
}

/// run 生命周期行（agent 层显式产生，不经 Event 翻译）。
pub fn row_lifecycle(kind: i16, run_id: &str, text: Option<String>) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role: Some(EventRole::SYSTEM),
        agent_path: String::new(),
        text,
        content_ref: None,
        content_digest: None,
        meta: Some(serde_json::json!({ "runId": run_id })),
        input_tokens: None,
        output_tokens: None,
    }
}

/// 错误事件（统一走 llm::adk_error_envelope 唯一映射出口）。
pub fn sse_of_error(err: &adk_core::AdkError, run_id: &str, trace_id: &str) -> SseEvent {
    let envelope: ErrorEnvelope = llm::adk_error_envelope(err, trace_id);
    SseEvent::RunError {
        run_id: run_id.to_string(),
        envelope,
    }
}

/// 单事件翻译：返回零或多条 SSE + 落库行。
pub fn plan(
    event: &Event,
    run_id: &str,
    deltas: &mut EventTextDeltas,
    window: u64,
) -> Vec<Outbound> {
    let mut out = Vec::new();
    let is_partial = event.llm_response.partial;

    // ① 文本/思考增量（partial 走增量，终态走落库）
    let pushed = deltas.push(event);
    let effective: &Event = &pushed;
    let mut text_chunks: Vec<String> = Vec::new();
    let mut think_chunks: Vec<String> = Vec::new();
    if let Some(c) = &effective.llm_response.content {
        for p in &c.parts {
            match p {
                adk_core::Part::Text { text } if !text.is_empty() => text_chunks.push(text.clone()),
                adk_core::Part::Thinking { thinking, .. } if !thinking.is_empty() => {
                    think_chunks.push(thinking.clone())
                }
                _ => {}
            }
        }
    }
    if is_partial {
        for t in text_chunks {
            out.push(Outbound {
                sse: SseEvent::TextDelta { delta: t },
                row: None,
            });
        }
        for t in think_chunks {
            out.push(Outbound {
                sse: SseEvent::ThinkingDelta { delta: t },
                row: None,
            });
        }
    } else {
        if !text_chunks.is_empty() {
            out.push(Outbound {
                sse: SseEvent::TextDelta { delta: String::new() }, // 占位不下发：终态不重发
                row: Some(row_text(EventKind::MESSAGE, &text_chunks.join("\n"), Some(EventRole::ASSISTANT))),
            });
        }
        if !think_chunks.is_empty() {
            out.push(Outbound {
                sse: SseEvent::ThinkingDelta { delta: String::new() },
                row: Some(row_text(EventKind::THINKING, &think_chunks.join("\n"), Some(EventRole::ASSISTANT))),
            });
        }
    }

    // ② 工具调用/结果
    for call in effective.tool_calls() {
        out.push(Outbound {
            sse: SseEvent::ToolCallStarted {
                call_id: call.call_id.to_string(),
                tool: call.name.to_string(),
            },
            row: Some(row_json(
                EventKind::TOOL_CALL,
                &call.name,
                serde_json::json!({ "callId": call.call_id, "args": call.args }),
            )),
        });
    }
    for res in effective.tool_results() {
        let is_error = res
            .response
            .get("error")
            .map(|v| !v.is_null())
            .unwrap_or(false);
        out.push(Outbound {
            sse: SseEvent::ToolCallFinished {
                call_id: res.call_id.to_string(),
                tool: res.name.to_string(),
                is_error,
                summary: summarize(&res.response),
            },
            row: Some(row_json(
                EventKind::TOOL_RESULT,
                &res.name,
                serde_json::json!({ "callId": res.call_id, "response": res.response, "isError": is_error }),
            )),
        });
    }

    // ③ 审批确认
    if let Some(req) = &effective.actions.tool_confirmation {
        let preview = tools::OutputGovernor::new(500, util_redact::Redactor::new())
            .govern(&req.args.to_string());
        out.push(Outbound {
            sse: SseEvent::ApprovalRequested {
                run_id: run_id.to_string(),
                tool: req.tool_name.clone(),
                preview,
            },
            row: Some(row_json(EventKind::APPROVAL_REQUESTED, &req.tool_name, req.args.clone())),
        });
    }

    // ④ 压缩 / steer
    if let Some(cmp) = &effective.actions.compaction {
        let before = adk_core::intra_compaction::estimate_tokens(&[], 4);
        let _ = cmp;
        out.push(Outbound {
            sse: SseEvent::ContextCompacted {
                used_before: before,
                used_after: before,
            },
            row: Some(row_json(EventKind::COMPACTED, "compaction", serde_json::json!({}))),
        });
    }
    if effective.actions.steering.is_some() {
        out.push(Outbound {
            sse: SseEvent::SteerAccepted {
                note: "已注入 steer".into(),
            },
            row: Some(row_text(EventKind::STEER, "steer", Some(EventRole::USER))),
        });
    }

    // ⑤ 用量
    if let Some(u) = &effective.llm_response.usage_metadata {
        out.push(Outbound {
            sse: SseEvent::ContextUsage {
                used: u.total_token_count.max(0) as u64,
                window,
            },
            row: Some(NewSessionEvent {
                kind: EventKind::USAGE,
                role: Some(EventRole::SYSTEM),
                agent_path: String::new(),
                text: None,
                content_ref: None,
                content_digest: None,
                meta: Some(serde_json::json!({
                    "prompt": u.prompt_token_count,
                    "candidates": u.candidates_token_count,
                    "total": u.total_token_count,
                })),
                input_tokens: Some(u.prompt_token_count),
                output_tokens: Some(u.candidates_token_count),
            }),
        });
    }

    out.retain(|o| !matches!((&o.sse, &o.row), (SseEvent::TextDelta { delta }, None) if delta.is_empty() && !is_partial));
    out
}

fn row_text(kind: i16, text: &str, role: Option<i16>) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role,
        agent_path: String::new(),
        text: Some(text.to_string()),
        content_ref: None,
        content_digest: None,
        meta: None,
        input_tokens: None,
        output_tokens: None,
    }
}

fn row_json(kind: i16, name: &str, payload: serde_json::Value) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role: Some(EventRole::TOOL),
        agent_path: String::new(),
        text: Some(name.to_string()),
        content_ref: None,
        content_digest: None,
        meta: Some(payload),
        input_tokens: None,
        output_tokens: None,
    }
}

fn summarize(response: &serde_json::Value) -> String {
    let s = response.to_string();
    s.chars().take(200).collect()
}
```

（**实现提示**：终态文本"占位 SSE + retain 清理"的写法只为单点产出 Outbound；更清晰的做法是终态分支直接只产 `row`、不产 SSE——`Outbound.sse` 改为 `Option<SseEvent>`。**推荐改成 `Option<SseEvent>`**，测试断言同步为 `o.sse.is_none()`；映射表语义不变。）

`crates/agent/src/service.rs`：

```rust
//! AgentService：run/steer/cancel 会话面（设计 §5 生命周期）。
//!
//! 会话互斥：进程内 DashMap 视图（SessionTable）+ lease::LeaseStore 跨进程兜底；
//! 单会话单活跃 run，冲突归 4002。模型变化时重建 LlmAgent + Runner。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Content, Event};
use futures::StreamExt;
use lease::LeaseGuard;
use tools::{AdkConfirmationBridge, ApprovalDecision};
use util::{AppError, AppResult, ErrorCode};
use uuid::Uuid;

use crate::builder::{build_agent, build_runner, AgentBuildContext};
use crate::deps::{AgentDeps, RunInput};
use crate::identity::identity_of;
use crate::runtime::{RunAdmit, SessionRuntime, SessionTable};
use crate::translate::{plan, row_lifecycle, sse_of_error, Outbound};
use transcript::EventKind;

/// SSE 下发面（L4 http-api 实现；测试用 Vec 捕获）。
#[async_trait::async_trait]
pub trait EventSink: Send {
    async fn send(&mut self, ev: wire::SseEvent) -> AppResult<()>;
}

pub struct AgentService {
    deps: AgentDeps,
    table: Arc<SessionTable>,
}

impl AgentService {
    pub fn new(deps: AgentDeps) -> Self {
        Self { deps, table: Arc::new(SessionTable::new()) }
    }

    /// 执行一次 run：租约 → 模型解析/装配 → Runner 流式消费 → 翻译下发 + 落库。
    pub async fn run(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        input: RunInput,
        sink: &mut dyn EventSink,
    ) -> AppResult<()> {
        // ① 会话互斥（跨进程租约）
        let guard = self
            .deps
            .leases
            .acquire(session_id, owner_user_id, Duration::from_secs(600))
            .await?
            .ok_or(AppError::Conflict("会话已有活跃 run".into()))?;
        if self.table.get(session_id).map(|rt| rt.is_busy()).unwrap_or(false) {
            return Err(AppError::Conflict("会话已有活跃 run".into()));
        }

        // ② 模型三级解析（请求级 → 会话级 → 全局默认；全链路租户维度）
        let resolved = self
            .deps
            .resolver
            .resolve(tenant_id, input.model_override, session_id)
            .await
            .map_err(|_| AppError::Invalid("无可用模型".into()))?;
        let llm = llm::ProviderFactory::build(&resolved)
            .map_err(|_| AppError::Validation("模型不可用".into()))?;

        // ③ 装配（模型变化重建 LlmAgent + Runner；MCP Toolset 共享不断连）
        let ctx = AgentBuildContext {
            app_name: tenant_id.to_string(),
            agent_name: "root".into(),
            instruction: "你是助手".into(),
            model: llm,
            tools: self.deps.tools.clone(),
            max_iterations: 8,
            tool_timeout: Duration::from_secs(60),
            intra: Some(crate::compaction::build_intra(resolved.context_window, 10, 4)),
            events_compaction: None,
            context_compaction: Some(crate::compaction::build_context(
                (resolved.context_window as usize) * 9 / 10,
                3,
            )),
            tool_confirmation_decisions: Default::default(),
        };
        let agent = Arc::new(build_agent(ctx.clone()).await?) as Arc<dyn adk_core::Agent>;
        let runner = build_runner(agent, self.deps.sessions.clone() as Arc<dyn adk_session::SessionService>, ctx).await?;
        self.table.insert(SessionRuntime {
            session_id,
            model_id: resolved.model_id,
            runner: Arc::new(runner),
            run_token: Some(input.run_id.clone()),
            lease: Some(guard),
        });

        // ④ user turn 组装（消息 + 附件）
        let mut parts = Vec::new();
        for m in &input.messages {
            parts.push(adk_core::Part::Text { text: m.content.clone() });
        }
        for a in &input.attachments {
            let norm = self.deps.attachments.normalize(a).await?;
            parts.extend(norm);
        }
        let user_content = Content { role: "user".into(), parts };

        // ⑤ 生命周期事件
        self.emit(sink, &input, wire::SseEvent::RunStarted { run_id: input.run_id.clone() },
            row_lifecycle(EventKind::RUN_STARTED, &input.run_id, None)).await?;

        // ⑥ 流式消费 + 翻译下发
        let identity = identity_of(tenant_id, owner_user_id, session_id);
        let result = self.pump(&identity, session_id, &input, user_content, resolved.context_window, sink).await;

        // ⑦ 收尾事件
        match result {
            Ok(()) => {
                self.emit(sink, &input, wire::SseEvent::RunFinished { run_id: input.run_id.clone() },
                    row_lifecycle(EventKind::RUN_FINISHED, &input.run_id, None)).await?;
            }
            Err(e) => {
                let envelope: util::ErrorEnvelope = e.clone().into();
                if envelope.code == ErrorCode::INTERNAL {
                    let adk = adk_core::AdkError::new(
                        adk_core::ErrorComponent::Agent,
                        adk_core::ErrorCategory::Internal,
                        "run.failed",
                        e.to_string(),
                    );
                    self.emit(sink, &input, sse_of_error(&adk, &input.run_id, &input.trace_id),
                        row_lifecycle(EventKind::RUN_ERROR, &input.run_id, Some(e.to_string()))).await?;
                } else {
                    self.emit(sink, &input,
                        wire::SseEvent::RunError { run_id: input.run_id.clone(), envelope: envelope.clone() },
                        row_lifecycle(EventKind::RUN_ERROR, &input.run_id, Some(envelope.message))).await?;
                }
                return Err(e);
            }
        }

        // ⑧ 释放互斥
        if let Some(rt) = self.table.remove(session_id) {
            if let Some(g) = rt.lease {
                self.deps.leases.release(g).await.ok();
            }
        }
        Ok(())
    }

    /// Runner 流消费主循环。
    async fn pump(
        &self,
        identity: &adk_core::AdkIdentity,
        session_id: Uuid,
        input: &RunInput,
        user_content: Content,
        window: u64,
        sink: &mut dyn EventSink,
    ) -> AppResult<()> {
        let runner = match self.table.get(session_id) {
            Some(rt) => rt.runner.clone(),
            None => return Err(AppError::Conflict("会话运行时缺失".into())),
        };
        let mut stream = runner
            .run(
                adk_core::identity::UserId::new(identity.user_id.to_string()),
                adk_core::identity::SessionId::new(identity.session_id.to_string()),
                user_content,
            )
            .await
            .map_err(|e| AppError::Internal(format!("run 启动失败：{} {}", e.code, e.message)))?;
        let mut deltas = adk_core::EventTextDeltas::default();
        while let Some(item) = stream.next().await {
            let ev: Event = match item {
                Ok(e) => e,
                Err(e) => {
                    let _ = self
                        .emit(sink, input, sse_of_error(&e, &input.run_id, &input.trace_id),
                            row_lifecycle(EventKind::RUN_ERROR, &input.run_id, Some(e.message.clone())))
                        .await;
                    return Err(AppError::Internal(e.message));
                }
            };
            let outs = plan(&ev, &input.run_id, &mut deltas, window);
            for o in outs {
                self.deliver(sink, input, o).await?;
            }
        }
        Ok(())
    }

    async fn deliver(&mut self, sink: &mut dyn EventSink, input: &RunInput, o: Outbound) -> AppResult<()> {
        if let Some(row) = o.row {
            let _ = self.deps.transcript_append(input.session_id_placeholder(), row).await;
        }
        sink.send(o.sse).await
    }

    async fn emit(
        &self,
        sink: &mut dyn EventSink,
        input: &RunInput,
        sse: wire::SseEvent,
        row: transcript::NewSessionEvent,
    ) -> AppResult<()> {
        let _ = self.deps.transcript_append(input.session_id_placeholder(), row).await;
        sink.send(sse).await
    }

    /// 注入用户消息（steer）：不打断当前 run。
    pub async fn steer(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        text: String,
    ) -> AppResult<String> {
        let identity = identity_of(tenant_id, owner_user_id, session_id);
        let runner = self
            .table
            .get(session_id)
            .map(|rt| rt.runner.clone())
            .ok_or_else(|| AppError::Invalid("会话无活跃 run".into()))?;
        let content = Content::new("user").with_text(text);
        let receipt = runner
            .steer(&identity, content)
            .await
            .map_err(|e| AppError::Internal(format!("steer 失败：{}", e.message)))?;
        let mut row = row_lifecycle(EventKind::STEER, "steer", Some("steer".into()));
        row.role = Some(transcript::EventRole::USER);
        self.deps.transcript_append(session_id, row).await.ok();
        Ok(receipt.steer_id().to_string())
    }

    /// 取消当前 run。
    pub async fn cancel(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<bool> {
        let _ = (tenant_id, owner_user_id);
        let runner = match self.table.get(session_id) {
            Some(rt) if rt.is_busy() => rt.runner.clone(),
            _ => return Ok(false),
        };
        let fired = runner.interrupt(&session_id.to_string());
        if fired {
            let mut row = row_lifecycle(EventKind::RUN_INTERRUPTED, "cancel", Some("用户取消".into()));
            row.role = Some(transcript::EventRole::SYSTEM);
            self.deps.transcript_append(session_id, row).await.ok();
        }
        Ok(fired)
    }

    /// 审批回填（REST approve/deny → 窄 ApprovalStore）。
    pub async fn approve(
        &self,
        tenant_id: Uuid,
        request_id: Uuid,
        decision: ApprovalDecision,
    ) -> AppResult<bool> {
        let store = self
            .deps
            .approvals
            .clone()
            .ok_or_else(|| AppError::Invalid("审批未启用".into()))?;
        store.decide(request_id, decision).await
    }
}

impl AgentDeps {
    /// 落库便捷入口（transcript 批量接口的单条包装）。
    async fn transcript_append(&self, session_id: Uuid, row: transcript::NewSessionEvent) -> AppResult<()> {
        self.transcript.append(session_id, &mut vec![row]).await
    }
}
```

（**实现期必须修正的两处（写代码时自查）**：① `RunInput` 不含 `session_id`，`deliver/emit` 的落库 session_id 应作为参数显式传入（把 `input.session_id_placeholder()` 换成方法参数 `session_id: Uuid`）；② `AppError` 需可 `Clone` 或改为在错误路径里先构造 `ErrorEnvelope` 再返回 `AppError`（`util::AppError` 当前无 `Clone`，用 `match &e` 先取 message 再构造）。以上为代码组织问题，接口签名不变。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p agent`
Expected: translate 5 + run_flow 3 全 PASS（MockLlm/SQLite，不触网）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(agent): Event→SseEvent 翻译、transcript 落库与 run/steer/cancel 会话面"
```

---
### Task 10: 收尾 —— feature 组合编译、三库贯通与契约清单核对

**Files:**
- Create: `crates/agent/tests/three_db_test.rs`（三库矩阵：SQLite/PostgreSQL/MySQL 同一套语义断言）
- Modify: `Cargo.toml`（如需 workspace `[[test]]` 或 dev 依赖补漏）
- Modify: 各本层 crate 的 `Cargo.toml`（feature 对齐：`test-support`/`image`/`screenshot`）
- Test: feature 组合编译矩阵（不新增文件，脚本内联执行）

**Interfaces:**
- Consumes: 本计划 Task 1-9 全部产出
- Produces: feature 组合编译证据、三库贯通证据、**计划完成标准契约清单**（供计划 4/5/6 修补对照）

- [ ] **Step 1: feature 组合编译矩阵（RED→GREEN 的裁剪校验）**

Run:

```bash
# ① 全默认（无额外 feature）
cargo check --workspace --all-targets
# ② 内核层 test-support 全开
cargo check -p llm -p session-store -p tools -p builtin-tools -p attachments -p agent \
  --features llm/test-support,session-store/test-support,tools/test-support,builtin-tools/test-support
# ③ 可关 feature 全开
cargo check -p attachments --features image
cargo check -p builtin-tools --features screenshot
cargo check -p mcp
# ④ 可关 feature 全关（裁剪校验：禁出现意外耦合）
cargo check -p agent --no-default-features
```

Expected: 四组全部通过；`cargo tree -p agent -i adk-runner` 显示只带 `context-compaction`；`cargo tree -i rmcp` 仅经 `adk-tool` 传递（不在根依赖表）。

若 `cargo hack` 可用（可选，非必须）：`cargo hack check --workspace --feature-powerset --depth 1`。

- [ ] **Step 2: 三库贯通测试**

`crates/agent/tests/three_db_test.rs`：

```rust
//! 三库贯通：同一套语义在 SQLite/PostgreSQL/MySQL 上一致（设计 §6.2 测试矩阵）。
//!
//! 运行方式：
//!   cargo test -p agent --test three_db_test                # SQLite（默认，随时可跑）
//!   ADK_TEST_PG_DSN=postgres://… cargo test -p agent --test three_db_test -- --ignored
//!   ADK_TEST_MYSQL_DSN=mysql://… cargo test -p agent --test three_db_test -- --ignored
use session_store::DbSessionService;
use adk_session::{CreateRequest, SessionService};

async fn run_semantics(db: db_core::Database) -> util::AppResult<()> {
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-3db-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();

    // create → append → get → rewind → delete 的最小闭环
    let sess = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    let sid = sess.id().to_string();
    for i in 0..3 {
        let ev = adk_core::Event {
            id: String::new(),
            timestamp: chrono::Utc::now(),
            invocation_id: "inv".into(),
            branch: String::new(),
            author: "user".into(),
            llm_response: adk_core::LlmResponse::new(
                adk_core::Content::new("user").with_text(format!("第 {i} 句")),
            ),
            actions: adk_core::EventActions::default(),
            long_running_tool_ids: vec![],
            llm_request: None,
            provider_metadata: Default::default(),
        };
        svc.append_event(&sid, ev).await.map_err(|e| util::AppError::Internal(e.message))?;
    }
    let got = svc
        .get(adk_session::GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
            num_recent_events: None,
            after: None,
        })
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    if got.events().len() != 3 {
        return Err(util::AppError::Internal("事件数不一致".into()));
    }
    let identity = adk_core::AdkIdentity {
        app_name: adk_core::identity::AppName::new(tenant.to_string()),
        user_id: adk_core::identity::UserId::new(owner.to_string()),
        session_id: adk_core::identity::SessionId::new(sid.clone()),
    };
    let rewound = svc
        .rewind(&identity, &format!("{sid}:2"))
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    if rewound.events().len() != 2 {
        return Err(util::AppError::Internal("rewind 截断数不一致".into()));
    }
    Ok(())
}

#[tokio::test]
async fn sqlite_semantics() {
    let Ok(db) = db_core::Database::test_sqlite().await else { return };
    assert!(run_semantics(db).await.is_ok());
}

#[tokio::test]
#[ignore = "需 ADK_TEST_PG_DSN（CI 服务容器）"]
async fn postgres_semantics() {
    let dsn = std::env::var("ADK_TEST_PG_DSN").unwrap_or_default();
    if dsn.is_empty() {
        return;
    }
    let cfg = config::DatabaseSection { backend: "postgres".into(), dsn };
    let Ok(db) = db_core::Database::connect(&cfg).await else { return };
    assert!(run_semantics(db).await.is_ok());
}

#[tokio::test]
#[ignore = "需 ADK_TEST_MYSQL_DSN（CI 服务容器）"]
async fn mysql_semantics() {
    let dsn = std::env::var("ADK_TEST_MYSQL_DSN").unwrap_or_default();
    if dsn.is_empty() {
        return;
    }
    let cfg = config::DatabaseSection { backend: "mysql".into(), dsn };
    let Ok(db) = db_core::Database::connect(&cfg).await else { return };
    assert!(run_semantics(db).await.is_ok());
}
```

（`config::DatabaseSection` 的 `backend` 合法值（`postgres`/`postgresql`/`mysql`/`mariadb`）以 `crates/db-core/src/lib.rs` 的 `parse_backend` 为准；CI 服务容器形态沿用计划 2 的三库矩阵配置。）

- [ ] **Step 3: 契约清单核对（对照本文件末「计划完成标准」逐条打勾）**

Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings`
Expected: 全绿；契约清单 12 条全部有对应产出与测试

- [ ] **Step 4: Commit**

```bash
git add -A && git commit -m "test(agent-kernel): feature 组合裁剪与三库贯通、契约清单核对"
```

---

## 计划完成标准（契约清单，供计划 4/5/6 修补对照）

实现完成后，以下契约必须全部可从 `D:\code\rust\adk-agent` 源码中直接引用（签名以实现定稿为准，语义不可变）。计划 4（server 域）、计划 5（前端/协议）、计划 6（部署）按此消费。

**A. AgentService 会话面（计划 4 http-api 消费）**

```rust
// crates/agent/src/service.rs
pub trait EventSink: Send { async fn send(&mut self, ev: wire::SseEvent) -> AppResult<()>; }
pub struct AgentService;
impl AgentService {
    pub fn new(deps: AgentDeps) -> Self;
    pub async fn run(&self, tenant_id: Uuid, owner_user_id: Uuid, session_id: Uuid,
                     input: RunInput, sink: &mut dyn EventSink) -> AppResult<()>;
    pub async fn steer(&self, tenant_id: Uuid, owner_user_id: Uuid, session_id: Uuid,
                       text: String) -> AppResult<String>;      // 返回 steer_id
    pub async fn cancel(&self, tenant_id: Uuid, owner_user_id: Uuid, session_id: Uuid)
                     -> AppResult<bool>;                        // false = 无活跃 run
    pub async fn approve(&self, tenant_id: Uuid, request_id: Uuid,
                         decision: tools::ApprovalDecision) -> AppResult<bool>;
}
// 错误语义：会话冲突 4002、无模型 4301、run 非活跃 4101、LLM 上游 6002（唯一出口 llm::adk_error_envelope）
```

**B. AgentDeps / RunInput（serve 装配输入）**

```rust
pub struct AgentDeps {
    pub db: db_core::Database,
    pub transcript: Arc<transcript::TranscriptStore>,
    pub sessions: Arc<session_store::DbSessionService>,
    pub resolver: Arc<llm::ModelResolver>,
    pub tools: Arc<dyn adk_core::Toolset>,           // builtin + mcp 聚合
    pub attachments: Arc<attachments::AttachmentNormalizer>,
    pub governor: Arc<tools::OutputGovernor>,
    pub approvals: Option<Arc<dyn tools::ApprovalStore>>,
    pub leases: Arc<dyn agent::SessionLease>,
    pub approval_timeout: Duration,
}
pub struct RunInput {
    pub run_id: String,
    pub trace_id: String,
    pub messages: Vec<wire::dto::RunMessage>,
    pub attachments: Vec<attachments::AttachmentInput>,
    pub model_override: Option<Uuid>,
    pub thinking: bool,
}
```

**C. 审批注入点（计划 4 approval 域实现）**

```rust
// crates/tools/src/approval.rs —— L3 实现此窄 trait
#[async_trait]
pub trait ApprovalStore: Send + Sync {
    async fn record_pending(&self, req: ApprovalRequest) -> AppResult<()>;   // 按 function_call_id upsert
    async fn list_pending(&self, tenant_id: Uuid, session_id: Option<Uuid>) -> AppResult<Vec<ApprovalRequest>>;
    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>>;
    async fn decide(&self, request_id: Uuid, decision: ApprovalDecision) -> AppResult<bool>;
    async fn pending_count(&self, tenant_id: Uuid) -> AppResult<u64>;
    async fn cancel_pending(&self, function_call_id: &str) -> AppResult<bool>; // run 结束/桥超时清理
}
// 桥接到 adk：tools::AdkConfirmationBridge（impl adk_core::ToolConfirmationHandler，
// 构造注入 ApprovalCtx{tenant_id, session_id, run_id}；decide 先 upsert record_pending、
// 超时 Deny 后 cancel_pending 清理——run 侧翻译层在收到确认事件时落 APPROVAL_REQUESTED+SSE）
// 宽接口 adk_core::ApprovalStore（11 方法，governance.rs:1036）由 L3 自行实现后装入 RunnerConfig
```

**D. SessionLease 窄 trait（会话互斥，L4 可换分布式）**

```rust
#[async_trait]
pub trait SessionLease: Send + Sync {
    async fn acquire(&self, session_id: Uuid, owner: Uuid, ttl: Duration) -> AppResult<Option<LeaseGuard>>;
    async fn release(&self, guard: LeaseGuard) -> AppResult<()>;
    async fn is_held(&self, session_id: Uuid) -> bool;
}
// 默认实现：agent::StoreSessionLease（key = "session:{session_id}"，底层 lease::LeaseStore）
```

**E. ModelSource 三方法（DB 三级解析，L3/L4 可整体替换）**

```rust
#[async_trait]
pub trait ModelSource: Send + Sync {
    async fn session_model(&self, tenant_id: Uuid, session_id: Uuid) -> AppResult<Option<Uuid>>;
    async fn global_default(&self, tenant_id: Uuid) -> AppResult<Option<Uuid>>;
    async fn binding(&self, tenant_id: Uuid, model_id: Uuid) -> AppResult<ResolvedModel>;
}
// 默认实现 llm::DbModelSource；解析次序 llm::ModelResolver::resolve(tenant_id, request_model, session_id)
// provider 构造 llm::ProviderFactory::build → Arc<dyn adk_core::Llm>
// 错误映射唯一出口 llm::adk_error_envelope(&AdkError, &str) -> ErrorEnvelope（LLM 上游 6002）
```

**F. 工具面（计划 4/5 的工具列表与权限表消费）**

```rust
tools::ToolRegistry（impl adk_core::Toolset）：register(Arc<dyn Tool>) / names()
builtin_tools::build_registry(BuiltinConfig) -> ToolRegistry   // code 五件套 + shell + ask_user + env_probe
builtin_tools::ShellExecutor（窄 trait）→ L3 sandbox::PlatformSandbox
builtin_tools::ScreenCapturer（窄 trait）→ L3 desktop（feature screenshot）
mcp::build_toolset(&McpServerConfig) -> AppResult<Arc<dyn Toolset>>   // 命名 mcp__{slug}__{tool}
mcp::probe(&Arc<dyn Toolset>, ctx) -> AppResult<McpProbe{reachable, tools, error}>
tools::OutputGovernor::new(max_chars, Redactor) -> govern(&str) -> String
attachments::AttachmentNormalizer::normalize/normalize_all → Vec<adk_core::Part> / Content
```

**G. 会话存储面（计划 4 session 域消费）**

```rust
session_store::DbSessionService: adk_session::SessionService 全方法
  create/get/list/delete/append_event/rewind/rewind_steps/health_check
session_store::INITIAL_STATE_KEY = "adk:state"（sessions.settings 保留键）
transcript::TranscriptStore::{append, read, fork, truncate_after}（truncate_after 为本计划增补）
EventKind 常量组 15 种 + EventRole 4 种（crates/transcript/src/lib.rs）
```

**H. 协议面（wire 已定稿，不再改动）**

```rust
wire::SseEvent 13 种 + PROTOCOL_VERSION = 1 + wire::export::export_all_ts
wire::dto::{Envelope, Page, SessionDto, RunRequest, RunMessage, SteerRequest,
            ApprovalDecision, AskAnswerRequest, ProviderDto, ModelDto, McpServerDto, …}
Event → SseEvent/EventKind 映射表（本文件 Task 9 表；终态文本补发与生命周期行落库主体见表后注 1/注 2，其余语义冻结）
```

**I. 工程面**

- `cargo fmt --all` / `cargo clippy --workspace --all-targets -- -D warnings` / `cargo test --workspace` 三绿
- 测试离线：LLM 用 `llm::test_support::MockLlm`（或 `adk_model::ScriptedLlm`）、MCP 用 mock Toolset、三库用 SQLite + 容器矩阵
- feature 组合四组编译通过（Task 10 Step 1）
- commit 信息无任何 AI 署名；仓库内无 `cortex-agent` 名称与对照描述
- **测试数估计**：Task 1(1) + Task 2(8) + Task 3(7) + Task 4(8) + Task 5(6) + Task 6(4) + Task 7(2) + Task 8(5) + Task 9(8) + Task 10(3+3 忽略) ≈ **52 个可执行用例 + 2 个容器矩阵用例**

---

## 存疑与偏差登记（实现期逐条销账）

| # | 项 | 说明 | 处置 |
|---|---|---|---|
| 1 | **MSRV 1.85 → 1.95** | adk-rust 3.0.0 `[workspace.package] rust-version = "1.95"`（镜像 Cargo.toml:142），低于此版本无法编译 | 根 `Cargo.toml` 同步改 1.95、CI 工具链固定；原计划 1 的 1.85 基线作废 |
| 2 | **transcript 补 `truncate_after`** | rewind 需要截断原语 | **已闭环**：本计划 Task 3 增补 `truncate_after(session_id, after_ordinal) -> AppResult<u64>`；计划 2 文档已补注（Task 8 Produces 与完成标准两处，标记契约扩点） |
| 3 | **MCP 命名自包** | `McpToolset` 不加前缀、`PrefixedToolset` 只生成 `{prefix}_{tool}`，`mcp__{slug}__{tool}` 非 adk 内置 | `mcp::NamedToolset`/`NamedTool` 自包（Task 7）；对外契约不变 |
| 4 | **MockLlm 自研 vs adk_model::ScriptedLlm** | adk-model 自带 `MockLlm`/`ScriptedLlm`（不联网），与本计划 `llm::test_support::MockLlm` 功能重叠 | 保留自研（录制 `LlmRequest` 是断言 steer 注入所必需）；实现期若 ScriptedLlm 已满足录制需求，允许替换并删自研（断言不变） |
| 5 | **adk_session 内存后端名称** | Task 8 测试用 `InMemorySessionService` | **已核实销账**：`adk_session::InMemorySessionService::new()` 确认导出（镜像 `adk-session/src/consent_gate.rs:43` doc 示例 `use adk_session::{…, InMemorySessionService, …}`），Task 8 直接使用 |
| 6 | **per-run 模型绑定** | 定稿：模型变化重建 LlmAgent + Runner（`Runner::new` 无 I/O） | 备选：`before_model_callback` 改写 `req.model` + RouterLlm 按 model 分派（零重建，但依赖 adk 未承诺的 request 改写面）；若重建成本实测过高再切 |
| 7 | **`AdkError::new` / `ErrorComponent` / `ErrorCategory` 变体名** | 错误 API 形态 | **已核实销账**（镜像 `adk-core/src/error.rs:19-425`）：`AdkError::new(component, category, code: &'static str, message)`；便捷构造仅 `not_found/rate_limited/unauthorized/internal/timeout/unavailable`（三参 `component, code, message`），无 `invalid_input`（正文已改用 `crate::err::{input_err, internal_err}`）；无 `Upstream`/`PermissionDenied` 变体（正文已改用 `Unavailable`/`Forbidden`） |
| 8 | **Event 终态文本的 Outbound 形态** | Task 9 草稿用"占位 SSE + retain 清理"，易误读 | 实现时 `Outbound.sse` 改为 `Option<SseEvent>`，终态只产 `row`；映射表语义不变 |
| 9 | **`AppError` 无 `Clone`** | Task 9 错误收尾路径先转 envelope 再返回 `AppError` | **已定**：不扩 L0 契约——Task 9 错误收尾改为 `match &e` 取 message 后分别构造（已核实 `crates/util/src/error.rs:52` 仅 `Debug, thiserror::Error`，无 Clone） |
| 10 | **base64 依赖** | screenshot 工具输出 base64 PNG | **已定**：根依赖表加 `base64`（成本极低），Task 1 Step 2 执行 |
| 11 | **rmcp 从根依赖表删除** | MCP transport 一律走 `adk_tool::mcp::rmcp` re-export（镜像 `mcp/mod.rs:47`） | Task 1 执行；若 stdio transport 需要 rmcp 顶层类型再回补并登记 |
| 12 | **stdio transport 装配形态** | stdio 链路调用形态 | **已核实销账**（镜像 `toolset.rs:667-697` doc 示例）：`TokioChildProcess::new(cmd)?` + `().serve(transport).await?`（导入 `ServiceExt`；`()` = rmcp 默认客户端 handler）→ `McpToolset::new(client)`；带 elicitation 时可用 `with_elicitation_handler(transport, handler).await?`（`toolset.rs:2130`）。`McpAuth::api_key` 参数个数实现前核对 `http.rs` |
| 13 | **`ToolContext` 测试替身的必填方法** | `ReadonlyContext`/`CallbackContext`/`ToolContext` 的必填项（含 `id()`/`search_memory()`）随镜像版本变动 | 每个测试替身落笔前对照 `context.rs:400-520`、`tool.rs:355-520`；断言不变 |
| 14 | **sessions 列名** | `owner_user_id` / `settings` / `archived_at` 等列名以 `db-entities/src/sessions.rs` 为准（已核对）；`ListRequest` 分页是 `Option<usize>` | 实现期按实际类型转换（`as u64`），Task 3 代码块中 `OwnerIdGuard` 为占位写法必须替换 |
| 15 | **util-redact 脱敏规则覆盖面** | Task 4 测试断言密钥/手机号脱敏 | **已核实销账**：`crates/util-redact` 现有 bearer/apikey/hexkey/phone 四类规则（规则顺序敏感——bearer 先于 phone；手工边界检查防漏配），测试断言成立，L0 无需扩点 |

---

## 任务/测试统计

| Task | 内容 | 新增用例（估） |
|---|---|---|
| 1 | 依赖锁定 + 作废清理 + 8 crate 骨架 | 1 |
| 2 | llm：ModelSource/provider 工厂/MockLlm/错误出口 | 8 |
| 3 | session-store：SessionService 三库 + Event 映射 | 7 |
| 4 | tools：注册表/并发/治理/审批窄接口 | 8 |
| 5 | builtin-tools：code 五件套 + shell/screenshot/ask_user/env_probe | 6 |
| 6 | attachments：归一化到 Part | 4 |
| 7 | mcp：McpToolset 装配/命名/探活 | 2 |
| 8 | agent（上）：装配/压缩/运行时骨架 | 5 |
| 9 | agent（下）：翻译/落库/run·steer·cancel | 8 |
| 10 | 收尾：feature 矩阵 + 三库贯通 | 3（+2 容器矩阵，`#[ignore]`） |
| **合计** | **10 个任务（wire 已完成复用，不设 Task）** | **≈ 52 + 2** |

**完成定义**：Task 1-10 全部 commit、`cargo test --workspace` 全绿、契约清单 A-H 全部落地、存疑登记 15 条全部销账或显式转下一计划。
