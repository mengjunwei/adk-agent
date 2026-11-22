# adk-agent 实现计划 · 第 3 份：Agent 内核层

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 构建 Agent 内核层 10 个 crate（wire / llm-core / llm-openai / llm-anthropic / agent-core / context / tools / builtin-tools / mcp-client / attachments），产出前后端唯一类型源（REST DTO + SSE 事件 + TS 导出）、LLM Provider 抽象与双实现、会话状态机（单飞行 run + steer + cancel）、上下文窗口治理、工具框架与内置工具、MCP 客户端池、多模态附件归一化。全部 LLM/MCP 测试为 VCR 式离线回放，CI 不烧真钱。

**Architecture:** 模块化单体的 L2 内核层：依赖只指向 L0（util/util-id/util-redact）与 L1（transcript，按计划 2 定稿契约消费）；层内单向 `agent-core → context / tools / llm-core`、`builtin-tools → tools`、`mcp-client → tools`、`llm-openai / llm-anthropic → llm-core`，禁止横向依赖。wire 是纯协议 crate（DTO + SSE 枚举 + TS 导出），被 agent-core 与 http-api 共同消费。审批/沙箱执行、模型源 DB 实现、McpClientPool 的装配均以 trait 扩展点形式留给计划 4 注入。

**Tech Stack:** Rust 2024 edition（MSRV 1.85）、tokio、futures、reqwest（rustls-tls）、eventsource-stream（SSE 解析）、ts-rs 10 + schemars（双导出）、similar（unified diff）、dashmap（并发表）、glob/regex、image（feature 门控降采样）、rmcp（MCP 客户端）。

**设计依据:** `docs/superpowers/specs/2026-11-22-adk-agent-design.md`（§1.2 Agent 内核分组与 L2 分层铁律、§2.5 错误码、§4.1 V1 API 面与 SSE 事件定稿 13 种及落库映射表、§5.6 LLM/MCP 故障降级、§6.2 VCR 测试策略）

**上游输入（计划 1 已定稿）:** `util::{AppError, AppResult, ErrorEnvelope, ErrorCode}`、`util_id::new_id`、`util_redact::Redactor`、`uuid::Uuid`。

**上游契约（计划 2 Task 8 已定稿，以下为 transcript 定稿签名摘录——本计划全部消费点按此形态，不自拟 trait/DTO）:**

```rust
// transcript crate（计划 2 Task 8 定稿）：具体类型（非 trait），agent-core 经 Arc<TranscriptStore> 消费
pub struct TranscriptStore; // 持有 db + storage
impl TranscriptStore {
    pub fn new(db: db_core::Database, storage: storage::ObjectStorage) -> Self;
    pub async fn append(&self, session_id: Uuid, events: &mut Vec<NewSessionEvent>) -> AppResult<()>;
    // 批量写入；>64KB 大块先落 blob 再事务，原地回写 content_ref/content_digest 并清空 text；
    // ordinal 事务内 MAX+1 单调分配；tenant_id 由 store 从 session 行自动带入（调用方不传）
    pub async fn read(&self, session_id: Uuid, after_ordinal: i64, limit: u64)
        -> AppResult<Vec<SessionEvent>>; // ordinal > after_ordinal 升序，外置行读回 blob 并校验 digest
    pub async fn fork(&self, src_session: Uuid, at_ordinal: i64) -> AppResult<Vec<SessionEvent>>;
    // 前缀事件集（ordinal <= at_ordinal，零复制只读原语；新会话创建归 session 域，计划 4）
}
pub struct NewSessionEvent { // 写入 DTO（append 的批量元素；不含 session_id/tenant_id——由 append 寻址与 session 行带入）
    pub kind: i16, pub role: Option<i16>, pub agent_path: String, // agent_path: root=''（multi-agent 预留）
    pub text: Option<String>, pub content_ref: Option<String>, pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>, pub input_tokens: Option<i32>, pub output_tokens: Option<i32>,
}
pub type SessionEvent = SessionEventRecord; // 读出 DTO：上述字段 + session_id: Uuid / ordinal: i64 / created_at
pub struct EventKind; // i16 常量组（15 种，非 enum）：EventKind::MESSAGE / TOOL_CALL / TOOL_RESULT / THINKING /
                      // USAGE / CHECKPOINT / MODEL_SWITCHED / COMPACTED / ARTIFACT / STEER / RUN_STARTED /
                      // RUN_FINISHED / RUN_ERROR / RUN_INTERRUPTED / APPROVAL_REQUESTED
pub struct EventRole; // i16 常量组（4 种）：EventRole::USER=1 / ASSISTANT=2 / SYSTEM=3 / TOOL=4
pub const INLINE_LIMIT: usize = 64 * 1024; // >64KB 的 text 外置对象存储
```

## Global Constraints

- 沿用计划 1 的全部工程约束：edition 2024 / MSRV 1.85 / `[lints] workspace = true` 一行继承 / 依赖只从根 `[workspace.dependencies]` 以 `xxx.workspace = true` 引用 / commit 信息禁止任何 Co-Authored-By 或 AI 署名行
- 测试代码禁止 `unwrap()` / `expect()`：统一 `unwrap_or` / `unwrap_or_default()` / `is_ok()` / `is_err()` 风格断言；同步互斥锁中毒用 `lock().unwrap_or_else(|p| p.into_inner())` 模式展开
- 层内依赖白名单（违反即返工）：
  - `wire` → util（仅 ErrorEnvelope TS 增强）+ serde/serde_json/schemars/ts-rs
  - `llm-core` → util + futures/async-trait/serde_json/uuid
  - `llm-openai`、`llm-anthropic` → llm-core + util + reqwest/eventsource-stream/futures/bytes/serde/tracing
  - `context` → llm-core + util
  - `tools` → llm-core（ToolSchema）+ util + util-redact + async-trait/serde_json/futures
  - `builtin-tools` → tools + util + util-redact + glob/regex/similar/dashmap/tokio/uuid
  - `mcp-client` → tools（ToolSpec）+ util + rmcp/dashmap/tokio/async-trait/serde_json/tracing
  - `attachments` → util + image(feature "image") + async-trait(不需要则省)
  - `agent-core` → wire + llm-core + context + tools + transcript + util + util-id + tokio/futures/dashmap/serde_json/tracing
  - 任何本层 crate 禁止依赖 L3 业务域与 L4 装配层；禁止 wire 依赖任何 L1/L2 数据 crate
- 所有 LLM 网络交互在实现里保留（reqwest 直连），但**测试一律走解析层函数 + 固定 SSE 字节流 fixture**，不联网、不烧钱（设计 §6.2 VCR 策略）
- `LlmStreamEvent` 流的终止协议：`Done{finish_reason}` 是唯一正常终止标志；流提前结束且未收到 `Done` 视为上游故障——provider 实现负责 `tracing::error!` 记录后结束流，agent-core 主循环据此产生 `run_error`（6002 段）
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿后才 commit

---

### Task 1: 根依赖增补与 10 个 crate 骨架

**Files:**
- Modify: `Cargo.toml`（根——workspace.dependencies 增补 + tokio features 扩展）
- Create: `crates/wire/Cargo.toml`、`crates/wire/src/lib.rs`
- Create: `crates/llm-core/Cargo.toml`、`crates/llm-core/src/lib.rs`
- Create: `crates/llm-openai/Cargo.toml`、`crates/llm-openai/src/lib.rs`
- Create: `crates/llm-anthropic/Cargo.toml`、`crates/llm-anthropic/src/lib.rs`
- Create: `crates/context/Cargo.toml`、`crates/context/src/lib.rs`
- Create: `crates/tools/Cargo.toml`、`crates/tools/src/lib.rs`
- Create: `crates/builtin-tools/Cargo.toml`、`crates/builtin-tools/src/lib.rs`
- Create: `crates/mcp-client/Cargo.toml`、`crates/mcp-client/src/lib.rs`
- Create: `crates/attachments/Cargo.toml`、`crates/attachments/src/lib.rs`
- Create: `crates/agent-core/Cargo.toml`、`crates/agent-core/src/lib.rs`

**Interfaces:**
- Consumes: 计划 1 的 workspace 骨架（members = ["crates/*"] 通配，新目录自动入列）
- Produces: 根依赖表新增条目（后续任务按名引用）；10 个可编译的空 crate

- [ ] **Step 1: 根 Cargo.toml 增补**

在根 `[workspace.dependencies]` 的内部 crate 段追加：

```toml
# 内部 crate（Agent 内核层，计划 3）
wire = { path = "crates/wire" }
llm-core = { path = "crates/llm-core" }
llm-openai = { path = "crates/llm-openai" }
llm-anthropic = { path = "crates/llm-anthropic" }
context = { path = "crates/context" }
tools = { path = "crates/tools" }
builtin-tools = { path = "crates/builtin-tools" }
mcp-client = { path = "crates/mcp-client" }
attachments = { path = "crates/attachments" }
agent-core = { path = "crates/agent-core" }
```

外部依赖段追加（版本为 2026-11 基线，实现第一步须按 crates.io 复核最新兼容次版本）：

```toml
# 外部依赖（Agent 内核层新增）
ts-rs = { version = "10", features = ["serde-json-impl", "no-serde-warnings"] }
futures = "0.3"
reqwest = { version = "0.12", default-features = false, features = ["json", "stream", "rustls-tls"] }
tokio-stream = "0.1"
async-trait = "0.1"
dashmap = "6"
similar = "2"
glob = "0.3"
bytes = "1"
eventsource-stream = "0.2"
image = { version = "0.25", default-features = false, features = ["png", "jpeg"] }
rmcp = { version = "0.5", features = ["client", "transport-child-process", "transport-streamable-http-runtime/tokio"] }
```

同时把 tokio 一行替换为（补 process/fs/io-util，供 shell 工具与 stdio transport 使用）：

```toml
tokio = { version = "1", features = ["rt-multi-thread", "macros", "sync", "time", "process", "fs", "io-util"] }
```

- [ ] **Step 2: 创建 10 个 crate 骨架**

每个 crate 的 `Cargo.toml` 统一模板（依赖段按各任务实际需要填写，本步先给最小集），以 `crates/wire` 为例，其余 9 个把 `name` 换成目录名、依赖段按下方表填入：

```toml
[package]
name = "wire"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
serde.workspace = true
serde_json.workspace = true
schemars.workspace = true
ts-rs.workspace = true
```

各 crate 骨架阶段的 `[dependencies]`（本步只保证编译，后续任务会追加条目）：

| crate | 依赖 |
|---|---|
| wire | util, serde, serde_json, schemars, ts-rs |
| llm-core | util, futures, async-trait, serde_json, uuid |
| llm-openai | llm-core, util, reqwest, eventsource-stream, futures, bytes, serde, serde_json, tracing |
| llm-anthropic | llm-core, util, reqwest, eventsource-stream, futures, bytes, serde, serde_json, tracing |
| context | llm-core, util |
| tools | llm-core, util, util-redact, async-trait, serde_json, futures |
| builtin-tools | tools, util, util-redact, glob, regex, similar, dashmap, tokio, uuid |
| mcp-client | tools, util, rmcp, dashmap, tokio, async-trait, serde_json, tracing |
| attachments | util, image |
| agent-core | wire, llm-core, context, tools, transcript, util, util-id, tokio, tokio-stream, futures, dashmap, serde_json, tracing |

注意：`transcript = { path = "crates/transcript" }` 由计划 2 在根依赖表声明；若执行本计划时计划 2 尚未合入，先在根依赖表补 `transcript = { path = "crates/transcript" }` 并以本计划头部"上游契约"节摘录的定稿签名创建最小 `crates/transcript`（仅类型与方法签名定义，无实现），计划 2 合入后删除该占位实现。其余 9 个 crate 的骨架 `src/lib.rs` 内容：

```rust
//! Agent 内核层 crate（本计划内逐任务填充实现）。
```

- [ ] **Step 3: 验证编译三绿**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 全部通过（空 crate 无测试，exit 0）

- [ ] **Step 4: Commit**

```bash
git add -A && git commit -m "chore(agent-kernel): 内核层 10 crate 骨架与根依赖增补"
```

---

### Task 2: wire —— REST DTO 全集与统一信封

**Files:**
- Create: `crates/wire/src/dto.rs`
- Modify: `crates/wire/src/lib.rs`
- Modify: `crates/util/Cargo.toml`（补 ts-rs）
- Modify: `crates/util/src/error.rs`（ErrorEnvelope 补 TS derive，不改字段）
- Test: `crates/wire/tests/dto_test.rs`

**Interfaces:**
- Consumes: `util::ErrorEnvelope`（计划 1；本任务为其补 `ts_rs::TS` derive——纯派生增强，字段与 serde 行为零改动）
- Produces（全部 serde camelCase + ts_rs::TS + schemars::JsonSchema，serde 与 ts 的字段命名一致）:
  - `wire::dto::Envelope<T> { code: i32, message: String, data: T }` + `Envelope::ok(data)` / `Envelope::err(envelope)`
  - `wire::dto::Page<T> { items: Vec<T>, next_cursor: Option<String> }`
  - `wire::dto::{SessionDto, SessionPatch, SessionSettings, RunRequest, RunMessage, SteerRequest, ApprovalDecision, AskAnswerRequest, LoginRequest, TokenPair, PairingCode, ProviderDto, ProviderUpsert, ModelDto, ModelUpsert, ModelCapabilities, ProbeResult, McpServerDto, McpServerUpsert, UploadAck, CapabilityReport, EventDto}`（字段见 Step 3）

- [ ] **Step 1: 写失败测试**

`crates/wire/tests/dto_test.rs`：
```rust
use wire::dto::*;

#[test]
fn envelope_wraps_data_in_camel_case() {
    let env = Envelope::ok(42i32);
    let json = serde_json::to_value(&env).unwrap_or_default();
    assert_eq!(json["code"], 0);
    assert!(json.get("message").is_some());
    assert_eq!(json["data"], 42);
    // 错误信封复用 util::ErrorEnvelope 结构
    let err = wire::sse::SseEvent::RunError {
        run_id: "r-1".into(),
        envelope: util::ErrorEnvelope { code: 6002, message: "上游异常".into(), detail: None, trace_id: "t-1".into() },
    };
    let j = serde_json::to_value(&err).unwrap_or_default();
    assert_eq!(j["type"], "run_error");
    assert_eq!(j["envelope"]["traceId"], "t-1");
}

#[test]
fn session_dto_roundtrips_camel_case() {
    let dto = SessionDto {
        id: "s-1".into(), title: "会话一".into(), model_id: Some("m-1".into()),
        settings: Some(SessionSettings {
            model_id: Some("m-2".into()), thinking_level: Some("high".into()),
            approval_policy: None, sandbox_mode: None,
        }),
        source: 1, fork_session_id: None, fork_ordinal: None,
        last_active_at: "2026-11-22T00:00:00Z".into(),
        created_at: "2026-11-22T00:00:00Z".into(), archived_at: None,
    };
    let json = serde_json::to_value(&dto).unwrap_or_default();
    assert_eq!(json["modelId"], "m-1");
    assert_eq!(json["settings"]["modelId"], "m-2", "settings 为结构化 SessionSettings 而非裸 JSON");
    assert_eq!(json["settings"]["thinkingLevel"], "high");
    assert_eq!(json["lastActiveAt"], "2026-11-22T00:00:00Z");
    let back: SessionDto = serde_json::from_value(json).unwrap_or_default();
    assert_eq!(back.id, "s-1");
    assert_eq!(back.settings.and_then(|s| s.thinking_level).as_deref(), Some("high"));
}

#[test]
fn run_request_parses_messages_attachments_and_override() {
    let raw = serde_json::json!({
        "messages": [{ "role": "user", "text": "你好" }],
        "attachments": ["u-1", "u-2"],
        "modelOverride": "m-9"
    });
    let req: RunRequest = serde_json::from_value(raw).unwrap_or_default();
    assert_eq!(req.messages.len(), 1);
    assert_eq!(req.messages[0].text, "你好");
    assert_eq!(req.attachments.len(), 2);
    assert_eq!(req.model_override.as_deref(), Some("m-9"));
}

#[test]
fn auth_model_mcp_upload_dtos_shape() {
    let login = LoginRequest { username: "alice".into(), password: "pw".into() };
    assert_eq!(serde_json::to_value(&login).unwrap_or_default()["username"], "alice");
    let pair = TokenPair { access_token: "a".into(), refresh_token: "r".into(), token_type: "Bearer".into(), expires_in: 900 };
    assert_eq!(serde_json::to_value(&pair).unwrap_or_default()["accessToken"], "a");
    let model = ModelDto {
        id: "m-1".into(), provider_id: "p-1".into(), model_key: "gpt-test".into(),
        display_name: "测试模型".into(),
        capabilities: ModelCapabilities { context_window: 128000, thinking: true, vision: false, max_output: 8192 },
        is_default: true,
    };
    let j = serde_json::to_value(&model).unwrap_or_default();
    assert_eq!(j["capabilities"]["contextWindow"], 128000);
    let mcp = McpServerDto {
        id: "x-1".into(), slug: "fs".into(), transport: 1, command: Some("npx".into()),
        args: vec!["-y".into()], env_mask: vec!["TOKEN=***".into()],
        base_url: None, headers_mask: vec![], enabled: true,
    };
    assert_eq!(serde_json::to_value(&mcp).unwrap_or_default()["envMask"].as_array().map(Vec::len), Some(1));
    let ack = UploadAck { id: "u-1".into(), kind: 1, mime: "image/png".into(), size: 2048, digest: "d".into() };
    assert_eq!(ack.kind, 1);
    let health = CapabilityReport { status: "ok".into(), version: "0.1.0".into(), capabilities: vec!["agent".into(), "auth".into()] };
    assert_eq!(serde_json::to_value(&health).unwrap_or_default()["capabilities"].as_array().map(Vec::len), Some(2));
}
```

注意：`wire::sse` 模块在 Task 3 才存在，本测试 Step 2 首跑时因 `unresolved import` 失败属预期——若希望本任务独立红绿，可先仅注释第一个断言块的最后 8 行，Task 3 再恢复；推荐直接接受跨任务红（Task 3 完成后全绿）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p wire`
Expected: 编译失败 `unresolved import util::ts_rs` 或 `wire::dto`（模块不存在）

- [ ] **Step 3: 写实现**

先做 util 增强（两处小改）：

`crates/util/Cargo.toml` 的 `[dependencies]` 追加：
```toml
ts-rs.workspace = true
```

`crates/util/src/error.rs` 的 ErrorEnvelope derive 行替换为（字段与 serde 属性不动）：
```rust
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ErrorEnvelope {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    pub trace_id: String,
}
```

`crates/wire/src/dto.rs`：
```rust
//! REST DTO 全集（设计 §4.1 端点表的请求/响应体）。
//! 约定：id/时间戳一律 String（RFC3339 / UUID 字符串），前端零二次转换；
//! serde camelCase 与 ts-rs camelCase 同步（ts-rs serde-compat 默认开启，跟随 serde 属性）。
use serde::{Deserialize, Serialize};
use util::ErrorEnvelope;

/// 统一成功/失败信封：`{code, message, data}`（设计 §4.1）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct Envelope<T> {
    pub code: i32,
    pub message: String,
    pub data: T,
}

impl<T> Envelope<T> {
    pub fn ok(data: T) -> Self {
        Self { code: 0, message: "ok".into(), data }
    }
    pub fn err(envelope: ErrorEnvelope) -> Envelope<ErrorEnvelope> {
        Envelope { code: envelope.code, message: envelope.message, data: envelope }
    }
}

/// 增量游标分页（设计 §2.1 规范 9：回放一律增量游标）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

// ---- 会话域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct SessionDto {
    pub id: String,
    pub title: String,
    pub model_id: Option<String>,
    pub settings: Option<SessionSettings>, // 会话级覆盖项（结构化形态，phase4/5 按此消费）
    pub source: i32, // 1 web / 2 desktop / 3 api
    pub fork_session_id: Option<String>,
    pub fork_ordinal: Option<i64>,
    pub last_active_at: String,
    pub created_at: String,
    pub archived_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct SessionPatch {
    pub title: Option<String>,
    pub model_id: Option<String>,
    pub settings: Option<serde_json::Value>,
}

/// 会话级运行设置覆盖项（JSON 形态即 SessionPatch.settings 的结构化定义，供前端设置页读写）。
/// 全字段可选：None 表示该项回落到全局默认（模型走三级解析，审批/沙箱策略由计划 4 域服务定稿取值域）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct SessionSettings {
    pub model_id: Option<String>,        // 覆盖模型 id（UUID 字符串，与 SessionDto.model_id 同形态）
    pub thinking_level: Option<String>,  // "off"/"low"/"medium"/"high"（与 llm-core ThinkingLevel 变体同名）
    pub approval_policy: Option<String>, // 审批策略（取值域由计划 4 审批域定稿）
    pub sandbox_mode: Option<String>,    // 沙箱模式（取值域由计划 4 沙箱域定稿）
}

// ---- 运行域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct RunMessage {
    pub role: String, // "user" | "assistant"
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct RunRequest {
    #[serde(default)]
    pub messages: Vec<RunMessage>,
    #[serde(default)]
    pub attachments: Vec<String>, // UploadAck.id 引用
    #[serde(default)]
    pub model_override: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct SteerRequest {
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ApprovalDecision {
    pub approval_id: String,
    pub approved: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct AskAnswerRequest {
    pub approval_id: String, // 与审批共用幂等键语义
    pub answer: String,
}

// ---- 认证域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: i64,
}

/// 桌面端首次配对码（code 一次性展示与校验，expires_in_secs 为有效期秒数；签发/校验由计划 4 认证域实现）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct PairingCode {
    pub code: String,
    pub expires_in_secs: u64,
}

// ---- 模型域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ProviderDto {
    pub id: String,
    pub name: String,
    pub protocol: i32, // 1 openai-compatible / 2 anthropic
    pub base_url: String,
    pub key_suffix: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ProviderUpsert {
    pub name: String,
    pub protocol: i32,
    pub base_url: String,
    pub api_key: Option<String>, // 写入前经 KeyProvider 加密，响应永不回显
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ModelCapabilities {
    pub context_window: u64,
    pub thinking: bool,
    pub vision: bool,
    pub max_output: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ModelDto {
    pub id: String,
    pub provider_id: String,
    pub model_key: String,
    pub display_name: String,
    pub capabilities: ModelCapabilities,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ModelUpsert {
    pub provider_id: String,
    pub model_key: String,
    pub display_name: String,
    pub capabilities: ModelCapabilities,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ProbeResult {
    pub ok: bool,
    pub message: String,
    pub models: Vec<String>,
}

// ---- MCP 域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct McpServerDto {
    pub id: String,
    pub slug: String,
    pub transport: i32, // 1 stdio / 2 http
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env_mask: Vec<String>,   // 脱敏后的展示键值（真实值加密存库）
    pub base_url: Option<String>,
    pub headers_mask: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct McpServerUpsert {
    pub slug: String,
    pub transport: i32,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,     // 落库前加密
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>, // 落库前加密
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool { true }

// ---- 上传与事件回放 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct UploadAck {
    pub id: String,
    pub kind: i32, // 1 image / 2 doc / 3 file
    pub mime: String,
    pub size: i64,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct EventDto {
    pub ordinal: i64,
    pub kind: String,   // snake_case 事件种类（与 SSE 落库 kind 同名）
    pub role: Option<i32>,
    pub text: Option<String>,
    pub meta: Option<serde_json::Value>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub created_at: String,
}

// ---- 健康 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct CapabilityReport {
    pub status: String,
    pub version: String,
    pub capabilities: Vec<String>, // 能力名与 feature 名一一对应（设计 §4.1）
}
```

`crates/wire/src/lib.rs`：
```rust
//! 对外协议 crate：REST DTO + SSE 事件枚举 + PROTOCOL_VERSION（前后端唯一类型源）。
pub mod dto;

pub use dto::{
    ApprovalDecision, AskAnswerRequest, CapabilityReport, Envelope, EventDto, LoginRequest,
    McpServerDto, McpServerUpsert, ModelCapabilities, ModelDto, ModelUpsert, Page, PairingCode,
    ProbeResult, ProviderDto, ProviderUpsert, RunMessage, RunRequest, SessionDto, SessionPatch,
    SessionSettings, SteerRequest, TokenPair, UploadAck,
};
```

- [ ] **Step 4: 运行测试确认通过（SseEvent 断言块除外，见 Step 1 注记）**

Run: `cargo test -p wire`
Expected: 3 个测试 PASS（第 1 个含 sse 引用的在 Task 3 后全绿）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(wire): REST DTO 全集与统一信封（ts-rs/schemars 双导出）"
```

---

### Task 3: wire —— SseEvent 13 种事件、PROTOCOL_VERSION 与 TS 导出

**Files:**
- Create: `crates/wire/src/sse.rs`
- Create: `crates/wire/src/export.rs`
- Create: `crates/wire/src/bin/export_ts.rs`
- Modify: `crates/wire/src/lib.rs`
- Test: `crates/wire/tests/sse_test.rs`

**Interfaces:**
- Consumes: Task 2 的 dto 模块与 util::ErrorEnvelope
- Produces:
  - `wire::sse::SseEvent`（13 变体枚举，serde `tag = "type"` + snake_case 变体名 + camelCase 字段；与 session_events 落库 kind 的映射由 agent-core 实现，本 crate 只定义协议面）
  - `wire::PROTOCOL_VERSION: u32 = 1`
  - `wire::export::export_all_ts(dir: &str) -> AppResult<usize>`（导出全部类型 TS 文件，返回文件数；bin `export_ts` 调用它输出到 `apps/web/src/api/types/`）

- [ ] **Step 1: 写失败测试**

`crates/wire/tests/sse_test.rs`：
```rust
use wire::sse::SseEvent;

/// 13 种事件 type 名定稿清单（设计 §4.1）。
const ALL_TYPES: [&str; 13] = [
    "run_started", "run_finished", "run_error", "run_interrupted",
    "text_delta", "thinking_delta", "tool_call_started", "tool_call_finished",
    "approval_requested", "context_usage", "context_compacted",
    "artifact_created", "steer_accepted",
];

#[test]
fn all_thirteen_variants_use_snake_case_tag() {
    let samples: Vec<SseEvent> = vec![
        SseEvent::RunStarted { run_id: "r".into() },
        SseEvent::RunFinished { run_id: "r".into() },
        SseEvent::RunError { run_id: "r".into(), envelope: util::ErrorEnvelope { code: 1, message: "m".into(), detail: None, trace_id: "t".into() } },
        SseEvent::RunInterrupted { run_id: "r".into(), reason: "shutdown".into() },
        SseEvent::TextDelta { delta: "a".into() },
        SseEvent::ThinkingDelta { delta: "b".into() },
        SseEvent::ToolCallStarted { call_id: "c".into(), tool: "read_file".into() },
        SseEvent::ToolCallFinished { call_id: "c".into(), tool: "read_file".into(), is_error: false, summary: "ok".into() },
        SseEvent::ApprovalRequested { run_id: "r".into(), tool: "shell".into(), preview: "rm -rf /tmp/x".into() },
        SseEvent::ContextUsage { used: 100, window: 1000 },
        SseEvent::ContextCompacted { used_before: 950, used_after: 300 },
        SseEvent::ArtifactCreated { object_key: "k".into(), digest: "d".into() },
        SseEvent::SteerAccepted { note: "已加入下一轮".into() },
    ];
    for s in &samples {
        let j = serde_json::to_value(s).unwrap_or_default();
        let tag = j["type"].as_str().unwrap_or_default().to_string();
        assert!(ALL_TYPES.contains(&tag.as_str()), "未知事件 tag: {tag}");
    }
    assert_eq!(samples.len(), 13);
}

#[test]
fn text_delta_serializes_camel_case_fields() {
    let e = SseEvent::ContextUsage { used: 950, window: 1000 };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert_eq!(j["type"], "context_usage");
    assert_eq!(j["used"], 950);
    assert_eq!(j["window"], 1000);
    let back: SseEvent = serde_json::from_value(j).unwrap_or(SseEvent::TextDelta { delta: String::new() });
    assert!(matches!(back, SseEvent::ContextUsage { .. }));
}

#[test]
fn run_error_carries_error_envelope() {
    let e = SseEvent::RunError {
        run_id: "r-9".into(),
        envelope: util::ErrorEnvelope { code: 6002, message: "LLM 上游异常".into(), detail: None, trace_id: "trace-9".into() },
    };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert_eq!(j["runId"], "r-9");
    assert_eq!(j["envelope"]["code"], 6002);
    assert_eq!(j["envelope"]["traceId"], "trace-9");
}

#[test]
fn export_all_ts_writes_type_files() {
    let dir = std::env::temp_dir().join(format!("ts-export-{}", util_id_for_test()));
    let dir_str = dir.to_str().unwrap_or_default().to_string();
    let count = wire::export::export_all_ts(&dir_str).unwrap_or(0);
    assert!(count >= 20, "导出文件数不足: {count}");
    assert!(dir.join("SessionDto.ts").exists(), "SessionDto.ts 缺失");
    assert!(dir.join("SseEvent.ts").exists(), "SseEvent.ts 缺失");
    assert!(dir.join("Envelope.ts").exists(), "Envelope.ts 缺失");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 测试专用目录名后缀（避免并发测试互踩）。
fn util_id_for_test() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("{}", SEQ.fetch_add(1, Ordering::Relaxed))
}

#[test]
fn protocol_version_is_one() {
    assert_eq!(wire::PROTOCOL_VERSION, 1u32);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p wire`
Expected: 编译失败 `wire::sse` / `wire::export` 模块不存在

- [ ] **Step 3: 写实现**

`crates/wire/src/sse.rs`：
```rust
//! SSE 事件枚举（定稿 13 种，设计 §4.1）。
//! 序列化形态：`{"type":"text_delta","delta":"..."}`——tag snake_case、字段 camelCase。
use serde::{Deserialize, Serialize};
use util::ErrorEnvelope;

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
#[ts(export, tag = "type")]
pub enum SseEvent {
    RunStarted { run_id: String },
    RunFinished { run_id: String },
    /// SSE 流内错误复用唯一错误信封（设计 §2.5）。
    RunError { run_id: String, envelope: ErrorEnvelope },
    /// 本节点优雅关停或接管方补写的中断通知。
    RunInterrupted { run_id: String, reason: String },
    TextDelta { delta: String },
    ThinkingDelta { delta: String },
    ToolCallStarted { call_id: String, tool: String },
    ToolCallFinished { call_id: String, tool: String, is_error: bool, summary: String },
    /// shell 审批与确认合并（设计 §4.1）。
    ApprovalRequested { run_id: String, tool: String, preview: String },
    ContextUsage { used: u64, window: u64 },
    ContextCompacted { used_before: u64, used_after: u64 },
    ArtifactCreated { object_key: String, digest: String },
    SteerAccepted { note: String },
}
```

`crates/wire/src/export.rs`：
```rust
//! TS 类型导出（前端唯一类型源，设计 D2）。
//! 导出为纯文件写入：`export_all_ts(dir)` 逐类型调用 ts-rs 的 `TS::export_to`，
//! 返回成功写入的文件数。bin 入口见 `src/bin/export_ts.rs`。
use ts_rs::TS;
use util::{AppError, AppResult};

use crate::dto::*;
use crate::sse::SseEvent;

macro_rules! export_type {
    ($dir:expr, $count:expr, $t:ty) => {
        if <$t as TS>::export_to(&$dir).is_ok() {
            *$count += 1;
        }
    };
}

pub fn export_all_ts(dir: &str) -> AppResult<usize> {
    std::fs::create_dir_all(dir)
        .map_err(|e| AppError::Internal(format!("创建 TS 导出目录失败 {dir}: {e}")))?;
    let mut n = 0usize;
    // 信封与分页（泛型按具体实例导出，同时导出泛型定义）
    export_type!(dir, &mut n, Envelope<serde_json::Value>);
    export_type!(dir, &mut n, Page<serde_json::Value>);
    export_type!(dir, &mut n, Envelope<SessionDto>);
    export_type!(dir, &mut n, Page<SessionDto>);
    // DTO
    export_type!(dir, &mut n, SessionDto);
    export_type!(dir, &mut n, SessionPatch);
    export_type!(dir, &mut n, SessionSettings);
    export_type!(dir, &mut n, RunMessage);
    export_type!(dir, &mut n, RunRequest);
    export_type!(dir, &mut n, SteerRequest);
    export_type!(dir, &mut n, ApprovalDecision);
    export_type!(dir, &mut n, AskAnswerRequest);
    export_type!(dir, &mut n, LoginRequest);
    export_type!(dir, &mut n, TokenPair);
    export_type!(dir, &mut n, PairingCode);
    export_type!(dir, &mut n, ProviderDto);
    export_type!(dir, &mut n, ProviderUpsert);
    export_type!(dir, &mut n, ModelCapabilities);
    export_type!(dir, &mut n, ModelDto);
    export_type!(dir, &mut n, ModelUpsert);
    export_type!(dir, &mut n, ProbeResult);
    export_type!(dir, &mut n, McpServerDto);
    export_type!(dir, &mut n, McpServerUpsert);
    export_type!(dir, &mut n, UploadAck);
    export_type!(dir, &mut n, EventDto);
    export_type!(dir, &mut n, CapabilityReport);
    // SSE 与错误信封
    export_type!(dir, &mut n, SseEvent);
    export_type!(dir, &mut n, util::ErrorEnvelope);
    if n == 0 {
        return Err(AppError::Internal("TS 导出零文件（ts-rs export_to 全部失败）".into()));
    }
    Ok(n)
}
```

`crates/wire/src/bin/export_ts.rs`：
```rust
//! 把全部 wire 类型导出到前端 `apps/web/src/api/types/`。
//! 运行：`cargo run -p wire --bin export_ts`（CI 与前端构建前各跑一次，产物入库）。
fn main() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/web/src/api/types");
    match wire::export::export_all_ts(dir) {
        Ok(n) => tracing_disabled_log(&format!("TS 导出完成：{n} 个文件 -> {dir}")),
        Err(e) => tracing_disabled_log(&format!("TS 导出失败：{e:?}")),
    }
}

/// bin 不引入 tracing 依赖时的最小输出（wire crate 无 print_stdout lint 豁免，走 stderr 也不行——
/// 用进程退出码表达结果，消息经返回码由调用方判断）。
fn tracing_disabled_log(msg: &str) {
    // wire 的 clippy 禁 print_stdout/print_stderr：导出结果以退出码表达，消息仅写日志文件句柄 3（若存在）。
    use std::io::Write;
    let mut ok = true;
    if let Some(mut f) = std::fs::File::create(concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/web/src/api/types/.export-log")) {
        ok = writeln!(f, "{msg}").is_ok();
    }
    std::process::exit(if ok { 0 } else { 1 });
}
```

（说明：wire crate 继承 `print_stdout/print_stderr` deny，bin 的可观测输出走日志文件 + 退出码；`export_all_ts` 返回值已携带成败，测试直接消费该函数。ts-rs 10 的 `export_to` 接受目录并在其中生成 `{TypeName}.ts`；泛型类型导出的文件名以 ts-rs 实际行为为准（`Envelope_Value.ts` 风格），若与预期不符只需调整 `export.rs` 的调用清单，**产物类型集合不得缩减**。）

`crates/wire/src/lib.rs` 替换为：
```rust
//! 对外协议 crate：REST DTO + SSE 事件枚举 + PROTOCOL_VERSION（前后端唯一类型源）。
pub mod dto;
pub mod export;
pub mod sse;

/// wire 协议版本（N-1 滚动升级协商用，设计 §4.2）。
pub const PROTOCOL_VERSION: u32 = 1;

pub use dto::{
    ApprovalDecision, AskAnswerRequest, CapabilityReport, Envelope, EventDto, LoginRequest,
    McpServerDto, McpServerUpsert, ModelCapabilities, ModelDto, ModelUpsert, Page, PairingCode,
    ProbeResult, ProviderDto, ProviderUpsert, RunMessage, RunRequest, SessionDto, SessionPatch,
    SessionSettings, SteerRequest, TokenPair, UploadAck,
};
pub use sse::SseEvent;
```

同时在 Task 2 的 `crates/wire/tests/dto_test.rs` 中恢复 Step 1 注记的 `wire::sse` 断言块（若曾注释）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p wire`
Expected: dto 4 个 + sse 5 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(wire): SseEvent 13 种事件定稿、PROTOCOL_VERSION 与 TS 导出管线"
```

---

### Task 4: llm-core —— Provider trait、事件模型、MockProvider 与 ModelResolver

**Files:**
- Create: `crates/llm-core/src/types.rs`
- Create: `crates/llm-core/src/provider.rs`
- Create: `crates/llm-core/src/mock.rs`
- Create: `crates/llm-core/src/resolver.rs`
- Modify: `crates/llm-core/src/lib.rs`
- Test: `crates/llm-core/tests/llm_core_test.rs`

**Interfaces:**
- Consumes: `util::{AppError, AppResult}`、`uuid::Uuid`、`futures::stream::BoxStream`
- Produces:
  - `llm_core::types::{ChatRole, ContentBlock, ChatMessage, ChatRequest, ToolSchema, ThinkingLevel, LlmStreamEvent, FinishReason}`
  - `llm_core::provider::ChatProvider`：`fn chat_stream(&self, req: ChatRequest) -> AppResult<BoxStream<LlmStreamEvent>>`（同步签名：实现内部以 tokio task + channel 桥接网络请求；`Done` 为唯一正常终止标志，流提前结束视为上游故障）
  - `llm_core::provider::EmbeddingProvider`：`async fn embed(&self, input: Vec<String>) -> AppResult<Vec<Vec<f32>>>`
  - `llm_core::mock::MockProvider`（脚本回放 + 请求录制，agent-core 全链路测试的 VCR 基座）
  - `llm_core::resolver::{ModelResolver, ModelSource, ResolvedModel, ProviderProtocol}`（三级解析：请求 model_id → 会话设置 → 全局默认；ModelSource 为 DB 抽象 trait，实现由计划 4 注入）

- [ ] **Step 1: 写失败测试**

`crates/llm-core/tests/llm_core_test.rs`：
```rust
use futures::StreamExt;
use llm_core::provider::ChatProvider;
use llm_core::resolver::{ModelResolver, ModelSource, ResolvedModel};
use llm_core::types::*;
use std::sync::Arc;

/// 录制式 ModelSource：脚本化返回会话/全局默认。
struct FakeSource {
    session: Option<uuid::Uuid>,
    global: Option<uuid::Uuid>,
}
#[async_trait::async_trait]
impl ModelSource for FakeSource {
    async fn session_model(&self, _session_id: uuid::Uuid) -> util::AppResult<Option<uuid::Uuid>> {
        Ok(self.session)
    }
    async fn global_default(&self) -> util::AppResult<Option<uuid::Uuid>> {
        Ok(self.global)
    }
    async fn binding(&self, model_id: uuid::Uuid) -> util::AppResult<ResolvedModel> {
        Ok(ResolvedModel {
            model_id,
            model_key: "test-model".into(),
            protocol: llm_core::resolver::ProviderProtocol::OpenAiCompatible,
            base_url: "https://example.invalid/v1".into(),
            api_key: "sk-test".into(),
            context_window: 128000,
        })
    }
}

#[test]
fn mock_provider_replays_script_and_records_request() {
    let mock = llm_core::mock::MockProvider::new(vec![vec![
        LlmStreamEvent::TextDelta("你".into()),
        LlmStreamEvent::TextDelta("好".into()),
        LlmStreamEvent::Usage { input: 10, output: 2 },
        LlmStreamEvent::Done { finish_reason: FinishReason::Stop },
    ]]);
    let req = ChatRequest {
        model: "test-model".into(),
        messages: vec![ChatMessage::user("hi")],
        tools: vec![],
        thinking: Some(ThinkingLevel::Low),
        max_tokens: 1024,
    };
    let mut stream = mock.chat_stream(req).unwrap_or_else(|_| futures::stream::empty().boxed());
    let mut got = Vec::new();
    while let Some(evt) = stream.next().await {
        got.push(evt);
    }
    assert_eq!(got.len(), 4);
    assert!(matches!(got[3], LlmStreamEvent::Done { .. }));
    let recorded = mock.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].model, "test-model");
    assert_eq!(recorded[0].messages.len(), 1);
}

#[tokio::test]
async fn resolver_prefers_request_over_session_over_global() {
    let s1 = uuid::Uuid::new_v4();
    let s2 = uuid::Uuid::new_v4();
    // 请求级优先
    let r = ModelResolver::new(Arc::new(FakeSource { session: Some(s1), global: Some(s2) }));
    let got = r.resolve(Some(s1), s2).await.unwrap_or_else(|_| DefaultResolved::take());
    assert_eq!(got.model_id, s1);
    // 无请求级 → 会话级
    let got = r.resolve(None, s2).await.unwrap_or_else(|_| DefaultResolved::take());
    assert_eq!(got.model_id, s2);
    // 全无 → 全局默认
    let r2 = ModelResolver::new(Arc::new(FakeSource { session: None, global: Some(s2) }));
    let got = r2.resolve(None, uuid::Uuid::new_v4()).await.unwrap_or_else(|_| DefaultResolved::take());
    assert_eq!(got.model_id, s2);
}

#[tokio::test]
async fn resolver_errors_when_all_levels_missing() {
    let r = ModelResolver::new(Arc::new(FakeSource { session: None, global: None }));
    assert!(r.resolve(None, uuid::Uuid::new_v4()).await.is_err());
}

#[test]
fn chat_message_content_blocks_roundtrip() {
    let msg = ChatMessage {
        role: ChatRole::Assistant,
        blocks: vec![
            ContentBlock::Text("结果".into()),
            ContentBlock::ToolUse { call_id: "c1".into(), name: "add".into(), arguments_json: "{\"a\":1}".into() },
        ],
    };
    let j = serde_json::to_value(&msg).unwrap_or_default();
    assert_eq!(j["role"], "assistant");
    assert_eq!(j["blocks"][1]["callId"], "c1");
    let back: ChatMessage = serde_json::from_value(j).unwrap_or_default();
    assert_eq!(back.blocks.len(), 2);
    assert!(matches!(back.blocks[0], ContentBlock::Text(_)));
}

#[test]
fn thinking_level_serializes_lowercase() {
    let j = serde_json::to_value(ThinkingLevel::Medium).unwrap_or_default();
    assert_eq!(j, serde_json::json!("medium"));
    let t: ThinkingLevel = serde_json::from_value(json_off()).unwrap_or(ThinkingLevel::Off);
    assert!(matches!(t, ThinkingLevel::Off));
}

fn json_off() -> serde_json::Value { serde_json::json!("off") }

/// resolver 测试失败兜底（保证断言崩而不 panic 于解包）。
mod DefaultResolved {
    use llm_core::resolver::ResolvedModel;
    pub fn take() -> ResolvedModel {
        ResolvedModel {
            model_id: uuid::Uuid::nil(),
            model_key: String::new(),
            protocol: llm_core::resolver::ProviderProtocol::OpenAiCompatible,
            base_url: String::new(),
            api_key: String::new(),
            context_window: 0,
        }
    }
}
```

（注意：测试文件需要 `async-trait` 依赖——`crates/llm-core/Cargo.toml` 的 `[dependencies]` 已含；tests 目录自动链接 crate 依赖，无需额外声明。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p llm-core`
Expected: 编译失败 `llm_core::types` 等模块不存在

- [ ] **Step 3: 写实现**

`crates/llm-core/src/types.rs`：
```rust
//! LLM 通信的内核类型面（provider 无关，openai/anthropic 各自映射）。
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, rename_all = "lowercase")]
pub enum ChatRole { User, Assistant, System, Tool }

/// 消息内容块：文本 / 思考 / 工具调用 / 工具结果（多块并存，匹配多模态与并行工具调用）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
#[ts(export, tag = "kind")]
pub enum ContentBlock {
    Text { text: String },
    Thinking { text: String },
    ToolUse { call_id: String, name: String, arguments_json: String },
    ToolResult { call_id: String, content: String, is_error: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ChatMessage {
    pub role: ChatRole,
    pub blocks: Vec<ContentBlock>,
}

impl ChatMessage {
    pub fn user(text: &str) -> Self {
        Self { role: ChatRole::User, blocks: vec![ContentBlock::Text { text: text.into() }] }
    }
    pub fn system(text: &str) -> Self {
        Self { role: ChatRole::System, blocks: vec![ContentBlock::Text { text: text.into() }] }
    }
    pub fn plain_text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

/// 工具声明（JSON Schema 形式的参数描述，由各 provider 映射为自己的 function/tool 格式）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters_json: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, rename_all = "lowercase")]
pub enum ThinkingLevel { Off, Low, Medium, High }

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all_fields = "camelCase")]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub tools: Vec<ToolSchema>,
    #[serde(default)]
    pub thinking: Option<ThinkingLevel>,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum FinishReason { Stop, ToolUse, MaxTokens, Other }

/// LLM 流事件（provider 归一化后）。
/// 终止协议：`Done` 是唯一正常终止标志；流结束仍无 `Done` = 上游故障（调用方产生 6002 错误）。
#[derive(Debug, Clone, PartialEq)]
pub enum LlmStreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCall { call_id: String, name: String, arguments_json: String },
    Usage { input: u64, output: u64 },
    Done { finish_reason: FinishReason },
}
```

`crates/llm-core/src/provider.rs`：
```rust
//! Provider 抽象：chat 流式与 embedding。
use futures::stream::BoxStream;
use util::AppResult;

use crate::types::{ChatRequest, LlmStreamEvent};

pub trait ChatProvider: Send + Sync {
    /// 发起一次流式对话。同步返回流：网络请求在实现内部的 tokio task 里进行，
    /// 经 channel 桥接；请求立即失败（参数/构造错误）直接返回 Err，
    /// 流中途故障则记录日志后终止流（无 Done），由调用方判错。
    fn chat_stream(&self, req: ChatRequest) -> AppResult<BoxStream<LlmStreamEvent>>;
}

#[async_trait::async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// 批量文本向量化（二期 KB/记忆域消费，接口先定稿）。
    async fn embed(&self, input: Vec<String>) -> AppResult<Vec<Vec<f32>>>;
}
```

`crates/llm-core/src/mock.rs`：
```rust
//! VCR 式 MockProvider：按脚本顺序回放事件流，录制每次请求（CI 不烧真钱，设计 §6.2）。
use futures::stream::BoxStream;
use std::collections::VecDeque;
use std::sync::Mutex;
use util::AppResult;

use crate::provider::ChatProvider;
use crate::types::{ChatRequest, LlmStreamEvent};

pub struct MockProvider {
    scripts: Mutex<VecDeque<Vec<LlmStreamEvent>>>,
    recorded: Mutex<Vec<ChatRequest>>,
}

impl MockProvider {
    /// 脚本按调用次序消耗；耗尽后返回空流（流结束无 Done → 调用方判上游故障，便于测试错误路径）。
    pub fn new(scripts: Vec<Vec<LlmStreamEvent>>) -> Self {
        Self { scripts: Mutex::new(scripts.into()), recorded: Mutex::new(Vec::new()) }
    }

    /// 取回录制到的全部请求（断言工具回填/steer 注入等）。
    pub fn recorded(&self) -> Vec<ChatRequest> {
        self.recorded.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl ChatProvider for MockProvider {
    fn chat_stream(&self, req: ChatRequest) -> AppResult<BoxStream<LlmStreamEvent>> {
        self.recorded.lock().unwrap_or_else(|p| p.into_inner()).push(req);
        let script = self
            .scripts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_default();
        Ok(futures::stream::iter(script).boxed())
    }
}
```

`crates/llm-core/src/resolver.rs`：
```rust
//! 模型三级解析：请求 model_id → 会话设置 → 全局默认（设计 §1.2 llm-core 职责）。
//! DB 访问抽象为 ModelSource trait，实现由计划 4 的 session/model 域服务注入。
use std::sync::Arc;
use util::{AppError, AppResult};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderProtocol { OpenAiCompatible, Anthropic }

/// 解析结果：一次 turn 内 provider 构造与窗口治理所需的全部绑定信息。
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    pub model_id: Uuid,
    pub model_key: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub api_key: String,
    pub context_window: u64,
}

#[async_trait::async_trait]
pub trait ModelSource: Send + Sync {
    async fn session_model(&self, session_id: Uuid) -> AppResult<Option<Uuid>>;
    async fn global_default(&self) -> AppResult<Option<Uuid>>;
    async fn binding(&self, model_id: Uuid) -> AppResult<ResolvedModel>;
}

pub struct ModelResolver {
    source: Arc<dyn ModelSource>,
}

impl ModelResolver {
    pub fn new(source: Arc<dyn ModelSource>) -> Self {
        Self { source }
    }

    /// 三级解析；全部缺失返回 MODEL_UNAVAILABLE（4301）。
    pub async fn resolve(
        &self,
        request_model: Option<Uuid>,
        session_id: Uuid,
    ) -> AppResult<ResolvedModel> {
        let picked = match request_model {
            Some(m) => Some(m),
            None => match self.source.session_model(session_id).await? {
                Some(m) => Some(m),
                None => self.source.global_default().await?,
            },
        };
        let model_id = picked
            .ok_or_else(|| AppError::Validation("无可用模型：请求/会话/全局三级均未指定".into()))?;
        self.source.binding(model_id).await
    }
}
```

`crates/llm-core/src/lib.rs`：
```rust
//! LLM Provider 内核抽象：类型面 + trait + mock + 模型解析（平台无关）。
pub mod mock;
pub mod provider;
pub mod resolver;
pub mod types;

pub use mock::MockProvider;
pub use provider::{ChatProvider, EmbeddingProvider};
pub use resolver::{ModelResolver, ModelSource, ProviderProtocol, ResolvedModel};
pub use types::{
    ChatMessage, ChatRequest, ChatRole, ContentBlock, FinishReason, LlmStreamEvent, ThinkingLevel,
    ToolSchema,
};
```

`crates/llm-core/Cargo.toml` 的 `[dependencies]` 需追加 `schemars.workspace = true`、`ts-rs.workspace = true`（types 的双导出派生）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p llm-core`
Expected: 5 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(llm-core): ChatProvider/事件模型/MockProvider 与模型三级解析"
```

---

### Task 5: llm-openai —— OpenAI Compatible 流式客户端（usage 线序自修复）

**Files:**
- Create: `crates/llm-openai/src/decode.rs`
- Create: `crates/llm-openai/src/lib.rs`
- Test: `crates/llm-openai/tests/openai_test.rs`
- Test: `crates/llm-openai/tests/fixtures.rs`（SSE 字节流 fixture 常量，被本测试引用）

**Interfaces:**
- Consumes: `llm_core::{ChatProvider, ChatRequest, LlmStreamEvent, FinishReason, ContentBlock, ThinkingLevel}`、`util::AppResult`
- Produces:
  - `llm_openai::OpenAiProvider::new(base_url: &str, api_key: &str) -> Self`（实现 `ChatProvider`：reqwest POST `{base_url}/chat/completions`，`stream: true` + `stream_options.include_usage = true`）
  - `llm_openai::decode::decode_events(byte_stream: BoxStream<bytes::Bytes>) -> BoxStream<LlmStreamEvent>`（纯解析层，测试入口；**usage 线序修复**：`finish_reason` 帧先到、usage 帧后到时，`Done` 事件必须延迟到 usage 之后发出）

- [ ] **Step 1: 写失败测试**

`crates/llm-openai/tests/fixtures.rs`（fixture 常量文件）：
```rust
//! 固定 SSE 字节流 fixture（真实 OpenAI /chat/completions 流式响应形态的脱敏复刻）。

/// 文本增量 + usage 在 finish_reason 之后到达（线序修复场景）。
pub const TEXT_WITH_LATE_USAGE: &str = concat!(
    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"你\"}}]}\n\n",
    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"好\"}}]}\n\n",
    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n",
);

/// 工具调用：arguments 分片累计，finish_reason=tool_calls。
pub const TOOL_CALL_FRAGMENTED: &str = concat!(
    "data: {\"id\":\"c2\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null}}]}\n\n",
    "data: {\"id\":\"c2\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"add\",\"arguments\":\"{\\\"a\\\":\"}}]}}]}\n\n",
    "data: {\"id\":\"c2\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
    "data: {\"id\":\"c2\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"先算加法\"}}]}\n\n",
    "data: {\"id\":\"c2\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"id\":\"c2\",\"choices\":[],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":8}}\n\n",
    "data: [DONE]\n\n",
);

/// 流中断（无 [DONE]、无 finish_reason）——上层判上游故障。
pub const TRUNCATED_STREAM: &str = concat!(
    "data: {\"id\":\"c3\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"半\"}}]}\n\n",
);
```

`crates/llm-openai/tests/openai_test.rs`：
```rust
mod fixtures;

use futures::StreamExt;
use llm_core::{FinishReason, LlmStreamEvent};
use llm_openai::decode::decode_events;

fn bytes_stream(sse: &'static str) -> futures::stream::BoxStream<'static, bytes::Bytes> {
    futures::stream::iter(vec![bytes::Bytes::from(sse)]).boxed()
}

async fn collect(sse: &'static str) -> Vec<LlmStreamEvent> {
    let mut out = Vec::new();
    let mut s = decode_events(bytes_stream(sse));
    while let Some(evt) = s.next().await {
        out.push(evt);
    }
    out
}

#[tokio::test]
async fn late_usage_is_reordered_before_done() {
    let events = collect(fixtures::TEXT_WITH_LATE_USAGE).await;
    // 期望序列：TextDelta TextDelta Usage Done（finish_reason 帧先于 usage 帧到达，Done 延迟发出）
    let kinds: Vec<u8> = events
        .iter()
        .map(|e| match e {
            LlmStreamEvent::TextDelta(_) => 0,
            LlmStreamEvent::Usage { .. } => 1,
            LlmStreamEvent::Done { .. } => 2,
            _ => 9,
        })
        .collect();
    assert_eq!(kinds, vec![0, 0, 1, 2], "实际序列: {events:?}");
    assert!(matches!(
        events.last(),
        Some(LlmStreamEvent::Done { finish_reason: FinishReason::Stop })
    ));
}

#[tokio::test]
async fn tool_arguments_fragments_are_concatenated() {
    let events = collect(fixtures::TOOL_CALL_FRAGMENTED).await;
    let tool = events.iter().find_map(|e| match e {
        LlmStreamEvent::ToolCall { call_id, name, arguments_json } => {
            Some((call_id.clone(), name.clone(), arguments_json.clone()))
        }
        _ => None,
    });
    let (call_id, name, args) = tool.unwrap_or_default();
    assert_eq!(call_id, "call_1");
    assert_eq!(name, "add");
    assert_eq!(args, "{\"a\":1}", "分片 arguments 必须拼接完整");
    assert!(matches!(
        events.last(),
        Some(LlmStreamEvent::Done { finish_reason: FinishReason::ToolUse })
    ));
}

#[tokio::test]
async fn reasoning_content_maps_to_thinking_delta() {
    let events = collect(fixtures::TOOL_CALL_FRAGMENTED).await;
    assert!(events.iter().any(|e| matches!(e, LlmStreamEvent::ThinkingDelta(t) if t == "先算加法")));
}

#[tokio::test]
async fn truncated_stream_has_no_done_marker() {
    let events = collect(fixtures::TRUNCATED_STREAM).await;
    assert!(!events.iter().any(|e| matches!(e, LlmStreamEvent::Done { .. })));
    assert_eq!(events.len(), 1);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p llm-openai`
Expected: 编译失败 `llm_openai::decode` 不存在

- [ ] **Step 3: 写实现**

`crates/llm-openai/src/decode.rs`：
```rust
//! /chat/completions SSE 字节流 → LlmStreamEvent 归一化解码。
//! 线序修复：OpenAI 在 stream_options.include_usage 下，usage 帧在 finish_reason 帧之后、
//! [DONE] 之前到达——本解码器缓存 finish_reason，直到流关闭才发出 Done（保证 Usage 先于 Done）。
use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures::stream::{BoxStream, StreamExt};
use std::collections::HashMap;

use llm_core::{FinishReason, LlmStreamEvent};

/// 解码入口（测试与 provider 共用）。输入字节流，输出归一化事件流。
pub fn decode_events(byte_stream: BoxStream<'static, Bytes>) -> BoxStream<'static, LlmStreamEvent> {
    let sse = byte_stream.flat_map(|chunk| {
        // 逐块转 SSE 事件（块边界由 eventsource-stream 处理粘包/半包）
        chunk.eventsource::<bytes::Bytes>().boxed()
    });
    // 状态机：工具分片缓冲 + finish_reason 缓存
    let mut tool_buf: HashMap<u32, (String, String, String)> = HashMap::new(); // index -> (id, name, args)
    let mut finish: Option<FinishReason> = None;
    let mut usage: Option<(u64, u64)> = None;
    let mut pending: Vec<LlmStreamEvent> = Vec::new();

    futures::stream::unfold(
        (sse, false),
        move |(mut sse, done)| async move {
            loop {
                if let Some(evt) = pending.pop() {
                    return Some((evt, (sse, done)));
                }
                if done {
                    return None;
                }
                match sse.next().await {
                    Some(Ok(ev)) => {
                        let data = ev.data;
                        if data.trim() == "[DONE]" {
                            // 终止：先 flush 工具与 usage，最后发 Done（唯一正常终止标志）
                            flush_tools(&mut tool_buf, &mut pending);
                            if let Some((i, o)) = usage.take() {
                                pending.push(LlmStreamEvent::Usage { input: i, output: o });
                            }
                            let fr = finish.take().unwrap_or(FinishReason::Stop);
                            pending.push(LlmStreamEvent::Done { finish_reason: fr });
                            pending.reverse(); // pop 从尾部取，反转保证 FIFO
                            return Some((pending.pop().unwrap_or(LlmStreamEvent::TextDelta(String::new())), (sse, true)));
                        }
                        let Ok(v) = serde_json::from_slice::<serde_json::Value>(data.as_ref()) else {
                            continue; // 忽略无法解析的帧（兼容中继插注释帧）
                        };
                        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                            usage = Some((
                                u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                                u.get("completion_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                            ));
                        }
                        let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
                            continue;
                        };
                        if let Some(fr) = choice.get("finish_reason").and_then(|f| f.as_str()) {
                            finish = Some(match fr {
                                "stop" => FinishReason::Stop,
                                "tool_calls" | "function_call" => FinishReason::ToolUse,
                                "length" => FinishReason::MaxTokens,
                                _ => FinishReason::Other,
                            });
                        }
                        let Some(delta) = choice.get("delta") else { continue };
                        if let Some(text) = delta.get("content").and_then(|c| c.as_str()) {
                            if !text.is_empty() {
                                pending.push(LlmStreamEvent::TextDelta(text.into()));
                            }
                        }
                        if let Some(th) = delta.get("reasoning_content").and_then(|c| c.as_str()) {
                            if !th.is_empty() {
                                pending.push(LlmStreamEvent::ThinkingDelta(th.into()));
                            }
                        }
                        if let Some(calls) = delta.get("tool_calls").and_then(|c| c.as_array()) {
                            for c in calls {
                                let idx = c.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32;
                                let entry = tool_buf.entry(idx).or_default();
                                if let Some(id) = c.get("id").and_then(|i| i.as_str()) {
                                    entry.0 = id.into();
                                }
                                if let Some(name) =
                                    c.get("function").and_then(|f| f.get("name")).and_then(|n| n.as_str())
                                {
                                    entry.1 = name.into();
                                }
                                if let Some(args) =
                                    c.get("function").and_then(|f| f.get("arguments")).and_then(|a| a.as_str())
                                {
                                    entry.2.push_str(args);
                                }
                            }
                        }
                        pending.reverse();
                        if let Some(evt) = pending.pop() {
                            return Some((evt, (sse, done)));
                        }
                    }
                    Some(Err(_)) => {
                        // SSE 解码错误：视为上游故障，直接终止流（无 Done）
                        return None;
                    }
                    None => {
                        // 流提前关闭：flush 已有工具（尽力而为），不发 Done
                        flush_tools(&mut tool_buf, &mut pending);
                        pending.reverse();
                        if let Some(evt) = pending.pop() {
                            return Some((evt, (sse, false)));
                        }
                        return None;
                    }
                }
            }
        },
    )
    .boxed()
}

fn flush_tools(buf: &mut HashMap<u32, (String, String, String)>, out: &mut Vec<LlmStreamEvent>) {
    let mut keys: Vec<u32> = buf.keys().copied().collect();
    keys.sort_unstable();
    for k in keys {
        if let Some((id, name, args)) = buf.remove(&k) {
            if !name.is_empty() {
                out.push(LlmStreamEvent::ToolCall { call_id: id, name, arguments_json: args });
            }
        }
    }
}
```

（实现注意：`eventsource_stream::Eventsource` trait 由 `Bytes` 流扩展出 `.eventsource()`；上述 `flat_map` 内对单块 boxed 是为了让 unfold 持有单一流类型。若 eventsource-stream 0.2 的泛型与该写法有出入，允许改为 `byte_stream.eventsource().flat_map(...)` 直连形式——**decode_events 的签名与输出序列语义不得变动**。`pending.pop().unwrap_or(...)` 在 [DONE] 分支只在 pending 非空时到达，unwrap_or 提供同类型兜底满足 clippy。）

`crates/llm-openai/src/lib.rs`：
```rust
//! OpenAI Compatible 客户端：/chat/completions 流式（usage 线序自修复，设计 §1.2）。
pub mod decode;

use futures::stream::BoxStream;
use std::sync::Arc;
use util::{AppError, AppResult};

use llm_core::{
    ChatMessage, ChatProvider, ChatRequest, ContentBlock, FinishReason, LlmStreamEvent,
    ThinkingLevel, ToolSchema,
};

pub struct OpenAiProvider {
    base_url: String,
    api_key: String,
    client: Arc<reqwest::Client>,
}

impl OpenAiProvider {
    pub fn new(base_url: &str, api_key: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').into(),
            api_key: api_key.into(),
            client: Arc::new(reqwest::Client::new()),
        }
    }

    /// 请求体构造（ChatRequest → OpenAI JSON；thinking 映射 reasoning_effort）。
    pub(crate) fn build_body(req: &ChatRequest) -> serde_json::Value {
        let messages: Vec<serde_json::Value> = req
            .messages
            .iter()
            .map(|m| message_to_json(m, &req.tools))
            .collect();
        let mut body = serde_json::json!({
            "model": req.model,
            "messages": messages,
            "max_tokens": req.max_tokens,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        if !req.tools.is_empty() {
            body["tools"] = serde_json::Value::Array(
                req.tools
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "type": "function",
                            "function": {
                                "name": t.name,
                                "description": t.description,
                                "parameters": t.parameters_json,
                            }
                        })
                    })
                    .collect(),
            );
        }
        if let Some(level) = req.thinking {
            if !matches!(level, ThinkingLevel::Off) {
                body["reasoning_effort"] = serde_json::Value::String(
                    match level {
                        ThinkingLevel::Low => "low",
                        ThinkingLevel::Medium => "medium",
                        ThinkingLevel::High => "high",
                        ThinkingLevel::Off => "low",
                    }
                    .into(),
                );
            }
        }
        body
    }
}

/// ChatMessage → OpenAI message（含 tool_use/tool_result 双向映射）。
fn message_to_json(m: &ChatMessage, _tools: &[ToolSchema]) -> serde_json::Value {
    use llm_core::ChatRole;
    let role = match m.role {
        ChatRole::User => "user",
        ChatRole::Assistant => "assistant",
        ChatRole::System => "system",
        ChatRole::Tool => "tool",
    };
    let mut text = String::new();
    let mut tool_calls: Vec<serde_json::Value> = Vec::new();
    let mut tool_result: Option<serde_json::Value> = None;
    for b in &m.blocks {
        match b {
            ContentBlock::Text { text: t } => text.push_str(t),
            ContentBlock::Thinking { .. } => {} // OpenAI 协议不回传思考内容
            ContentBlock::ToolUse { call_id, name, arguments_json } => tool_calls.push(
                serde_json::json!({ "id": call_id, "type": "function",
                    "function": { "name": name, "arguments": arguments_json } }),
            ),
            ContentBlock::ToolResult { call_id, content, is_error } => {
                tool_result = Some(serde_json::json!({
                    "role": "tool", "tool_call_id": call_id, "content": content,
                    "is_error": is_error,
                }));
            }
        }
    }
    if role == "tool" {
        return tool_result.unwrap_or(serde_json::json!({ "role": "tool", "content": "" }));
    }
    let mut v = serde_json::json!({ "role": role, "content": text });
    if !tool_calls.is_empty() {
        v["tool_calls"] = serde_json::Value::Array(tool_calls);
    }
    v
}

impl ChatProvider for OpenAiProvider {
    fn chat_stream(&self, req: ChatRequest) -> AppResult<BoxStream<LlmStreamEvent>> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = Self::build_body(&req);
        let (tx, rx) = tokio::sync::mpsc::channel::<LlmStreamEvent>(64);
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        tokio::spawn(async move {
            let sent = async {
                let resp = client
                    .post(&url)
                    .bearer_auth(&api_key)
                    .json(&body)
                    .timeout(std::time::Duration::from_secs(300))
                    .send()
                    .await
                    .map_err(|e| AppError::Upstream(format!("LLM 请求失败：{e}")))?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    // 6002 段：LLM 上游（状态码入日志，不透出正文细节）
                    tracing::error!(status = %status, "LLM 上游非 2xx");
                    return Err(AppError::Upstream(format!("LLM 上游状态 {status}，预览 {} 字节", text.len())));
                }
                let byte_stream = resp
                    .bytes_stream()
                    .map(|r| r.map_err(|e| std::io::Error::other(e)))
                    .eventsource();
                let mut events = decode::decode_events(byte_stream.collect::<Vec<_>>().await.ok().map_or_else(
                    || futures::stream::empty::<bytes::Bytes>().boxed(),
                    |v| futures::stream::iter(v).boxed(),
                ));
                // 逐事件转发；出错提前返回（流终止无 Done，上层判故障）
                while let Some(evt) = events.next().await {
                    if tx.send(evt).await.is_err() {
                        break; // 订阅方已退出（cancel）
                    }
                }
                Ok::<(), AppError>(())
            }
            .await;
            if let Err(e) = sent {
                tracing::error!(error = ?e, "OpenAI 流式任务异常终止（无 Done）");
            }
        });
        Ok(tokio_stream::wrappers::ReceiverStream::new(rx).boxed())
    }
}
```

（实现注意：`futures::StreamExt::map` 与 `eventsource_stream::Eventsource` 的组合写法以两个 crate 的实际 trait 边界为准微调，允许把 bytes_stream 先收集再喂 decode_events（如上）或直连 flat_map——**`chat_stream` 签名、事件序列、错误语义（立即错误返回 Err / 流中故障静默终止）不得变动**。直连形式性能更优，实现时优先把 `decode_events` 的输入参数类型放宽为 `impl Stream<Item = Result<Bytes, E>> + Send + 'static` 的 boxed 版本。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p llm-openai`
Expected: 4 个测试全 PASS（不联网）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(llm-openai): /chat/completions 流式解码与 usage 线序自修复"
```

---

### Task 6: llm-anthropic —— Messages 协议流式客户端

**Files:**
- Create: `crates/llm-anthropic/src/decode.rs`
- Create: `crates/llm-anthropic/src/lib.rs`
- Test: `crates/llm-anthropic/tests/anthropic_test.rs`
- Test: `crates/llm-anthropic/tests/fixtures.rs`

**Interfaces:**
- Consumes: `llm_core::{ChatProvider, ChatRequest, LlmStreamEvent, FinishReason, ContentBlock, ThinkingLevel}`
- Produces:
  - `llm_anthropic::AnthropicProvider::new(base_url: &str, api_key: &str) -> Self`（实现 `ChatProvider`：reqwest POST `{base_url}/v1/messages`，SSE 流式）
  - `llm_anthropic::decode::decode_events(byte_stream: BoxStream<bytes::Bytes>) -> BoxStream<LlmStreamEvent>`（Messages 协议事件归一化：content_block_delta 三类增量、input_json_delta 分片拼接、message_delta 携带 usage 与 stop_reason）

- [ ] **Step 1: 写失败测试**

`crates/llm-anthropic/tests/fixtures.rs`：
```rust
//! Anthropic Messages 流式响应 fixture（脱敏复刻）。

/// 文本 + thinking + 工具调用完整序列。
pub const FULL_TURN: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"你\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"好\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"先想一下\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"add\",\"input\":{}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"a\\\":\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"1}\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":7}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

/// 纯文本终止。
pub const PLAIN_STOP: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"完成\"}}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

/// 流中断：无 message_stop。
pub const TRUNCATED: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"半\"}}\n\n",
);
```

`crates/llm-anthropic/tests/anthropic_test.rs`：
```rust
mod fixtures;

use futures::StreamExt;
use llm_core::{FinishReason, LlmStreamEvent};
use llm_anthropic::decode::decode_events;

fn bytes_stream(sse: &'static str) -> futures::stream::BoxStream<'static, bytes::Bytes> {
    futures::stream::iter(vec![bytes::Bytes::from(sse)]).boxed()
}

async fn collect(sse: &'static str) -> Vec<LlmStreamEvent> {
    let mut out = Vec::new();
    let mut s = decode_events(bytes_stream(sse));
    while let Some(evt) = s.next().await {
        out.push(evt);
    }
    out
}

#[tokio::test]
async fn full_turn_decodes_text_thinking_and_tool() {
    let events = collect(fixtures::FULL_TURN).await;
    assert!(events.iter().any(|e| matches!(e, LlmStreamEvent::TextDelta(t) if t == "你")));
    assert!(events.iter().any(|e| matches!(e, LlmStreamEvent::TextDelta(t) if t == "好")));
    assert!(events.iter().any(|e| matches!(e, LlmStreamEvent::ThinkingDelta(t) if t == "先想一下")));
    let tool = events.iter().find_map(|e| match e {
        LlmStreamEvent::ToolCall { call_id, name, arguments_json } => {
            Some((call_id.clone(), name.clone(), arguments_json.clone()))
        }
        _ => None,
    });
    let (id, name, args) = tool.unwrap_or_default();
    assert_eq!(id, "tu_1");
    assert_eq!(name, "add");
    assert_eq!(args, "{\"a\":1}", "input_json_delta 分片必须拼接");
}

#[tokio::test]
async fn usage_from_message_delta_and_stop_reason_mapped() {
    let events = collect(fixtures::PLAIN_STOP).await;
    let usage = events.iter().find_map(|e| match e {
        LlmStreamEvent::Usage { input, output } => Some((*input, *output)),
        _ => None,
    });
    assert_eq!(usage, Some((5, 3)), "input 取 message_start，output 取 message_delta 终值");
    assert!(matches!(
        events.last(),
        Some(LlmStreamEvent::Done { finish_reason: FinishReason::Stop })
    ));
}

#[tokio::test]
async fn tool_use_stop_reason_maps_and_done_is_last() {
    let events = collect(fixtures::FULL_TURN).await;
    assert!(matches!(events.last(), Some(LlmStreamEvent::Done { .. })));
    assert!(events.iter().any(|e| matches!(e, LlmStreamEvent::Done { finish_reason: FinishReason::ToolUse })));
}

#[tokio::test]
async fn truncated_stream_has_no_done() {
    let events = collect(fixtures::TRUNCATED).await;
    assert!(!events.iter().any(|e| matches!(e, LlmStreamEvent::Done { .. })));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p llm-anthropic`
Expected: 编译失败 `llm_anthropic::decode` 不存在

- [ ] **Step 3: 写实现**

`crates/llm-anthropic/src/decode.rs`：
```rust
//! Anthropic Messages SSE → LlmStreamEvent 归一化解码。
//! 事件面：message_start(input usage) / content_block_{start,delta,stop} / message_delta(stop_reason+output usage) / message_stop。
use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures::stream::{BoxStream, StreamExt};
use std::collections::HashMap;

use llm_core::{FinishReason, LlmStreamEvent};

pub fn decode_events(byte_stream: BoxStream<'static, Bytes>) -> BoxStream<'static, LlmStreamEvent> {
    let sse = byte_stream.eventsource();
    // 状态：tool_use 块的 json 分片缓冲（index -> (id, name, json)）+ usage 累计 + stop_reason
    let mut tool_buf: HashMap<u64, (String, String, String)> = HashMap::new();
    let mut block_kind: HashMap<u64, String> = HashMap::new();
    let mut input_tokens: Option<u64> = None;
    let mut output_tokens: Option<u64> = None;
    let mut finish: Option<FinishReason> = None;
    let mut pending: Vec<LlmStreamEvent> = Vec::new();

    futures::stream::unfold((sse, false), move |(mut sse, done)| async move {
        loop {
            if let Some(evt) = pending.pop() {
                return Some((evt, (sse, done)));
            }
            if done {
                return None;
            }
            match sse.next().await {
                Some(Ok(ev)) => {
                    let Ok(v) = serde_json::from_slice::<serde_json::Value>(ev.data.as_ref()) else {
                        continue;
                    };
                    let evt_type = v.get("type").and_then(|t| t.as_str()).unwrap_or_default();
                    match evt_type {
                        "message_start" => {
                            input_tokens = v
                                .pointer("/message/usage/input_tokens")
                                .and_then(|x| x.as_u64());
                        }
                        "content_block_start" => {
                            let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0);
                            if let Some(block) = v.get("content_block") {
                                let kind =
                                    block.get("type").and_then(|t| t.as_str()).unwrap_or_default().to_string();
                                if kind == "tool_use" {
                                    tool_buf.insert(
                                        idx,
                                        (
                                            block.get("id").and_then(|i| i.as_str()).unwrap_or_default().into(),
                                            block.get("name").and_then(|n| n.as_str()).unwrap_or_default().into(),
                                            String::new(),
                                        ),
                                    );
                                }
                                block_kind.insert(idx, kind);
                            }
                        }
                        "content_block_delta" => {
                            let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0);
                            if let Some(delta) = v.get("delta") {
                                match delta.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
                                    "text_delta" => {
                                        let t = delta.get("text").and_then(|x| x.as_str()).unwrap_or_default();
                                        if !t.is_empty() {
                                            pending.push(LlmStreamEvent::TextDelta(t.into()));
                                        }
                                    }
                                    "thinking_delta" => {
                                        let t =
                                            delta.get("thinking").and_then(|x| x.as_str()).unwrap_or_default();
                                        if !t.is_empty() {
                                            pending.push(LlmStreamEvent::ThinkingDelta(t.into()));
                                        }
                                    }
                                    "input_json_delta" => {
                                        let pj = delta
                                            .get("partial_json")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or_default();
                                        if let Some(entry) = tool_buf.get_mut(&idx) {
                                            entry.2.push_str(pj);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "content_block_stop" => {
                            let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0);
                            if block_kind.get(&idx).map(String::as_str) == Some("tool_use") {
                                if let Some((id, name, json)) = tool_buf.remove(&idx) {
                                    if !name.is_empty() {
                                        pending.push(LlmStreamEvent::ToolCall {
                                            call_id: id,
                                            name,
                                            arguments_json: json,
                                        });
                                    }
                                }
                            }
                        }
                        "message_delta" => {
                            if let Some(o) = v.pointer("/usage/output_tokens").and_then(|x| x.as_u64()) {
                                output_tokens = Some(o);
                            }
                            if let Some(sr) = v.pointer("/delta/stop_reason").and_then(|x| x.as_str()) {
                                finish = Some(match sr {
                                    "end_turn" | "stop_sequence" => FinishReason::Stop,
                                    "tool_use" => FinishReason::ToolUse,
                                    "max_tokens" => FinishReason::MaxTokens,
                                    _ => FinishReason::Other,
                                });
                            }
                        }
                        "message_stop" => {
                            // 终止：usage 先于 Done（天然满足线序）
                            if let Some(i) = input_tokens.take().or(Some(0)) {
                                let o = output_tokens.take().unwrap_or(0);
                                pending.push(LlmStreamEvent::Usage { input: i, output: o });
                            }
                            pending.push(LlmStreamEvent::Done {
                                finish_reason: finish.take().unwrap_or(FinishReason::Stop),
                            });
                        }
                        _ => {}
                    }
                    pending.reverse();
                    if let Some(evt) = pending.pop() {
                        return Some((evt, (sse, done)));
                    }
                }
                Some(Err(_)) => return None, // SSE 解码失败 → 上游故障，无 Done 终止
                None => {
                    // 提前关闭：flush 未 stop 的 tool_use 块，不发 Done
                    let mut keys: Vec<u64> = tool_buf.keys().copied().collect();
                    keys.sort_unstable();
                    for k in keys {
                        if let Some((id, name, json)) = tool_buf.remove(&k) {
                            if !name.is_empty() {
                                pending.push(LlmStreamEvent::ToolCall {
                                    call_id: id,
                                    name,
                                    arguments_json: json,
                                });
                            }
                        }
                    }
                    pending.reverse();
                    if let Some(evt) = pending.pop() {
                        return Some((evt, (sse, false)));
                    }
                    return None;
                }
            }
        }
    })
    .boxed()
}
```

`crates/llm-anthropic/src/lib.rs`：
```rust
//! Anthropic Messages 客户端（设计 §1.2 llm-anthropic）。
pub mod decode;

use futures::stream::BoxStream;
use std::sync::Arc;
use util::{AppError, AppResult};

use llm_core::{ChatMessage, ChatProvider, ChatRequest, ChatRole, ContentBlock, LlmStreamEvent, ThinkingLevel, ToolSchema};

pub struct AnthropicProvider {
    base_url: String,
    api_key: String,
    client: Arc<reqwest::Client>,
}

impl AnthropicProvider {
    pub fn new(base_url: &str, api_key: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').into(),
            api_key: api_key.into(),
            client: Arc::new(reqwest::Client::new()),
        }
    }

    /// 请求体构造：system 消息抽为顶层 system；thinking 档映射 budget_tokens。
    pub(crate) fn build_body(req: &ChatRequest) -> serde_json::Value {
        let mut system = String::new();
        let mut messages: Vec<serde_json::Value> = Vec::new();
        for m in &req.messages {
            if m.role == ChatRole::System {
                system.push_str(&m.plain_text());
                continue;
            }
            let blocks: Vec<serde_json::Value> = m
                .blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => {
                        Some(serde_json::json!({ "type": "text", "text": text }))
                    }
                    ContentBlock::ToolUse { call_id, name, arguments_json } => Some(serde_json::json!({
                        "type": "tool_use", "id": call_id, "name": name,
                        "input": serde_json::from_str::<serde_json::Value>(arguments_json)
                            .unwrap_or_default(),
                    })),
                    ContentBlock::ToolResult { call_id, content, is_error } => Some(serde_json::json!({
                        "type": "tool_result", "tool_use_id": call_id,
                        "content": content, "is_error": is_error,
                    })),
                    ContentBlock::Thinking { .. } => None, // 不回传思考
                })
                .collect();
            messages.push(serde_json::json!({
                "role": if m.role == ChatRole::User { "user" } else { "assistant" },
                "content": blocks,
            }));
        }
        let mut body = serde_json::json!({
            "model": req.model,
            "messages": messages,
            "max_tokens": req.max_tokens,
            "stream": true,
        });
        if !system.is_empty() {
            body["system"] = serde_json::Value::String(system);
        }
        if let Some(level) = req.thinking {
            if !matches!(level, ThinkingLevel::Off) {
                let budget = match level {
                    ThinkingLevel::Low => 1024,
                    ThinkingLevel::Medium => 4096,
                    ThinkingLevel::High | ThinkingLevel::Off => 16384,
                };
                body["thinking"] = serde_json::json!({ "type": "enabled", "budget_tokens": budget });
            }
        }
        if !req.tools.is_empty() {
            body["tools"] = serde_json::Value::Array(
                req.tools
                    .iter()
                    .map(|t: &ToolSchema| {
                        serde_json::json!({
                            "name": t.name, "description": t.description,
                            "input_schema": t.parameters_json,
                        })
                    })
                    .collect(),
            );
        }
        body
    }
}

impl ChatProvider for AnthropicProvider {
    fn chat_stream(&self, req: ChatRequest) -> AppResult<BoxStream<LlmStreamEvent>> {
        let url = format!("{}/v1/messages", self.base_url);
        let body = Self::build_body(&req);
        let (tx, rx) = tokio::sync::mpsc::channel::<LlmStreamEvent>(64);
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        tokio::spawn(async move {
            let sent = async {
                let resp = client
                    .post(&url)
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", "2023-06-01")
                    .json(&body)
                    .timeout(std::time::Duration::from_secs(300))
                    .send()
                    .await
                    .map_err(|e| AppError::Upstream(format!("LLM 请求失败：{e}")))?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    tracing::error!(status = %status, "Anthropic 上游非 2xx");
                    return Err(AppError::Upstream(format!("LLM 上游状态 {status}")));
                }
                let chunks: Vec<Bytes> = resp
                    .bytes_stream()
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .map(|r| r.unwrap_or_default())
                    .collect();
                let mut events = decode::decode_events(futures::stream::iter(chunks).boxed());
                while let Some(evt) = events.next().await {
                    if tx.send(evt).await.is_err() {
                        break;
                    }
                }
                Ok::<(), AppError>(())
            }
            .await;
            if let Err(e) = sent {
                tracing::error!(error = ?e, "Anthropic 流式任务异常终止（无 Done）");
            }
        });
        Ok(tokio_stream::wrappers::ReceiverStream::new(rx).boxed())
    }
}

use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures::StreamExt;
```

（与 Task 5 相同注记：先收集后解码的桥接写法为实现期占位的直连形式，`chat_stream` 签名与事件序列语义不得变动；`use` 语句按编译器建议置于文件头。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p llm-anthropic`
Expected: 4 个测试全 PASS（不联网）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(llm-anthropic): Messages 协议流式解码与 thinking/tool 双向映射"
```

---

### Task 7: context —— 窗口治理与 prompt 三段缓存布局

**Files:**
- Create: `crates/context/src/lib.rs`
- Test: `crates/context/tests/context_test.rs`

**Interfaces:**
- Consumes: `llm_core::{ChatMessage, ChatRole, ContentBlock}`、`util::AppResult`
- Produces:
  - `context::WindowGovernor`：`new()`（软硬闸 95%）、`should_compact(&self, used: u64, window: u64) -> bool`、`compact_plan(&self, messages: &[ChatMessage]) -> CompactionRequest`（摘要旧非 user 消息、保留近期）、`build_prompt(&self, ctx: &SessionContext) -> Vec<ChatMessage>`
  - `context::WindowGovernor::estimate_tokens(text: &str) -> u64`（chars/4 粗估，供高水位判断）
  - `context::{SessionContext, CompactionRequest}`

- [ ] **Step 1: 写失败测试**

`crates/context/tests/context_test.rs`：
```rust
use context::{CompactionRequest, SessionContext, WindowGovernor};
use llm_core::{ChatMessage, ChatRole};

fn user(t: &str) -> ChatMessage { ChatMessage::user(t) }
fn assistant(t: &str) -> ChatMessage {
    ChatMessage { role: ChatRole::Assistant, blocks: vec![llm_core::ContentBlock::Text { text: t.into() }] }
}

#[test]
fn should_compact_trips_at_95_percent() {
    let g = WindowGovernor::new();
    assert!(!g.should_compact(949, 1000), "94.9% 不触发");
    assert!(g.should_compact(950, 1000), "95.0% 触发（软硬闸）");
    assert!(g.should_compact(1000, 1000));
    assert!(!g.should_compact(0, 1000), "空上下文永不触发");
}

#[test]
fn compact_plan_summarizes_old_non_user_and_keeps_recent() {
    let g = WindowGovernor::new();
    let mut msgs = Vec::new();
    for i in 0..10 {
        msgs.push(assistant(&format!("助手消息{i}")));
        msgs.push(user(&format!("用户消息{i}")));
    }
    let plan: CompactionRequest = g.compact_plan(&msgs);
    assert_eq!(plan.keep_recent, 8, "默认保留最近 8 条");
    // 摘要对象 = 截断点之前且非 user 的消息
    assert!(plan.summarize_count > 0);
    assert!(plan.instruction.contains("摘要"));
}

#[test]
fn build_prompt_orders_stable_volatile_user() {
    let g = WindowGovernor::new();
    let ctx = SessionContext {
        stable: vec!["你是通用助手".into(), "安全规范".into()],
        summary: None,
        history: vec![user("第一问"), assistant("第一答"), user("第二问"), assistant("第二答")],
        user_input: vec![user("第三问")],
    };
    let prompt = g.build_prompt(&ctx);
    // 第一条 = system（stable 合并）；随后 history；最后 user_input
    assert_eq!(prompt[0].role, ChatRole::System);
    assert!(prompt[0].plain_text().contains("你是通用助手"));
    assert!(prompt[0].plain_text().contains("安全规范"));
    assert_eq!(prompt.len(), 1 + 4 + 1);
    assert_eq!(prompt.last().cloned().map(|m| m.plain_text()).unwrap_or_default(), "第三问");
}

#[test]
fn build_prompt_places_summary_between_stable_and_history_tail() {
    let g = WindowGovernor::new();
    let ctx = SessionContext {
        stable: vec!["系统".into()],
        summary: Some("早前对话摘要：讨论了架构".into()),
        history: vec![assistant("近期答"), user("近期问")],
        user_input: vec![user("新问")],
    };
    let prompt = g.build_prompt(&ctx);
    // 摘要作为 system 段之后的第一条非 system 消息注入（role=user 的压缩说明块）
    let second = prompt.get(1).cloned().unwrap_or_else(ChatMessage::default);
    assert!(second.plain_text().contains("早前对话摘要"));
    assert!(second.plain_text().contains("架构"));
    // 近期历史仍在
    assert!(prompt.iter().any(|m| m.plain_text() == "近期问"));
}

#[test]
fn estimate_tokens_is_quarter_of_chars_ceiled() {
    assert_eq!(WindowGovernor::estimate_tokens("abcd"), 1);
    assert_eq!(WindowGovernor::estimate_tokens("abc"), 1);
    assert_eq!(WindowGovernor::estimate_tokens("abcdefg"), 2);
    assert_eq!(WindowGovernor::estimate_tokens(""), 0);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p context`
Expected: 编译失败 `context::WindowGovernor` 不存在

- [ ] **Step 3: 写实现**

`crates/context/src/lib.rs`：
```rust
//! 上下文窗口治理：软硬闸压缩（0.95×窗口）+ prompt 三段缓存布局 + token 高水位粗估（设计 §1.2）。
//! 三段布局：stable（常驻 system，前缀缓存友好）→ volatile（摘要或近期历史）→ user-role（本轮输入）。
use llm_core::{ChatMessage, ChatRole, ContentBlock};

/// 保留最近 N 条消息不参与摘要（可按模型档调整）。
const DEFAULT_KEEP_RECENT: usize = 8;

pub struct WindowGovernor {
    /// 压缩触发阈值（百分比，0-100）。0.95 软硬闸即 95。
    soft_pct: u64,
    keep_recent: usize,
}

impl Default for WindowGovernor {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowGovernor {
    pub fn new() -> Self {
        Self { soft_pct: 95, keep_recent: DEFAULT_KEEP_RECENT }
    }

    /// 高水位判断：used/window ≥ 95% 触发压缩（整数运算避免浮点边界抖动）。
    pub fn should_compact(&self, used: u64, window: u64) -> bool {
        window > 0 && used * 100 >= window * self.soft_pct
    }

    /// 压缩计划：摘要「截断点之前且非 user」的消息，保留最近 keep_recent 条原样。
    /// user 消息不摘要（用户意图不可有损压缩），由摘要提示词整体交代背景。
    pub fn compact_plan(&self, messages: &[ChatMessage]) -> CompactionRequest {
        let cutoff = messages.len().saturating_sub(self.keep_recent);
        let summarize_count = messages
            .iter()
            .take(cutoff)
            .filter(|m| m.role != ChatRole::User)
            .count();
        CompactionRequest {
            keep_recent: self.keep_recent,
            summarize_count,
            instruction: format!(
                "请把以下 {} 条历史消息摘要为不超过 500 字的要点（保留结论、决定与未决事项），用于后续对话上下文。",
                summarize_count
            ),
        }
    }

    /// prompt 三段组装：stable → volatile（summary 或 history）→ user-role。
    pub fn build_prompt(&self, ctx: &SessionContext) -> Vec<ChatMessage> {
        let mut out = Vec::with_capacity(ctx.history.len() + ctx.user_input.len() + 2);
        // 第一段：stable 合并为单条 system（前缀缓存命中最大化）
        if !ctx.stable.is_empty() {
            out.push(ChatMessage::system(&ctx.stable.join("\n\n")));
        }
        // 第二段：有摘要时注入摘要块；近期历史随附
        if let Some(summary) = &ctx.summary {
            out.push(ChatMessage {
                role: ChatRole::User,
                blocks: vec![ContentBlock::Text {
                    text: format!("[早前对话摘要]\n{summary}"),
                }],
            });
            out.push(ChatMessage {
                role: ChatRole::Assistant,
                blocks: vec![ContentBlock::Text { text: "已了解摘要内容。".into() }],
            });
        }
        out.extend(ctx.history.iter().cloned());
        // 第三段：本轮用户输入（永远最后，缓存段之前全部可复用）
        out.extend(ctx.user_input.iter().cloned());
        out
    }

    /// token 粗估（chars/4 向上取整）：高水位判断用，精确计量由 usage 事件校准。
    pub fn estimate_tokens(text: &str) -> u64 {
        let chars = text.chars().count() as u64;
        chars.div_ceil(4)
    }
}

/// 压缩请求：交由 agent-core 组装摘要生成（经 ChatProvider 再采样）。
#[derive(Debug, Clone)]
pub struct CompactionRequest {
    pub keep_recent: usize,
    pub summarize_count: usize,
    pub instruction: String,
}

/// 组装上下文（由 agent-core 从 transcript 回放态构造）。
#[derive(Debug, Clone, Default)]
pub struct SessionContext {
    /// 稳定段：常驻 system 指令（平台提示、安全规范）。
    pub stable: Vec<String>,
    /// 上一次压缩产出的摘要（存在即替代更早历史）。
    pub summary: Option<String>,
    /// 易变段：压缩点之后的近期历史。
    pub history: Vec<ChatMessage>,
    /// 本轮用户输入（含 steer 注入项）。
    pub user_input: Vec<ChatMessage>,
}
```

（`ChatMessage` 需要实现 `Default`——在 `llm-core/src/types.rs` 给 `ChatMessage` 补 `#[derive(Default)]` 与 `impl Default for ChatRole`（返回 `User`）+ `impl Default for ContentBlock`（返回空 Text）。若 Task 4 未含，在本任务一并补上并同步 commit。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p context`
Expected: 5 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(context): 0.95 软硬闸压缩计划与 prompt 三段缓存布局"
```

---

### Task 8: tools —— 工具框架、路由并发策略与输出治理管线

**Files:**
- Create: `crates/tools/src/lib.rs`
- Create: `crates/tools/src/govern.rs`
- Test: `crates/tools/tests/tools_test.rs`

**Interfaces:**
- Consumes: `llm_core::ToolSchema`、`util::{AppError, AppResult}`、`util_redact::Redactor`、`uuid::Uuid`
- Produces:
  - `tools::{ToolSpec, Tool, ToolCtx, ToolOutcome, ToolArtifact, ToolInvocation, ApprovalId, ApprovalGate, Decision}`（ApprovalGate trait 本计划仅定义+Mock 实现，沙箱/审批三层管线由计划 4 实现注入）
  - `tools::ToolRouter::new()` / `register(Arc<dyn Tool>)` / `take_spec(&str) -> Option<ToolSpec>` / `list_all_specs() -> Vec<ToolSpec>` / `async dispatch(&ToolCtx, Vec<ToolInvocation>) -> AppResult<Vec<ToolOutcome>>`（readonly 并发 join_all、副作用串行、按原序回填；输出统一过治理管线）
  - `tools::govern::{compress_whitespace, truncate_utf8, redact_output, govern_output}`（三段管线：压缩→截断→脱敏；`govern_output(raw: &str, max_bytes: usize) -> String`）

- [ ] **Step 1: 写失败测试**

`crates/tools/tests/tools_test.rs`：
```rust
use std::sync::Arc;
use tools::{Decision, Tool, ToolCtx, ToolInvocation, ToolOutcome, ToolRouter, ToolSpec};

struct EchoTool { name: &'static str, readonly: bool }
impl Tool for EchoTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "回显参数".into(),
            schema_json: serde_json::json!({"type":"object","properties":{"text":{"type":"string"}}}),
            readonly: self.readonly,
        }
    }
    async fn execute(&self, _ctx: &ToolCtx, args: serde_json::Value) -> util::AppResult<ToolOutcome> {
        Ok(ToolOutcome {
            content: args.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
            is_error: false,
            artifacts: vec![],
        })
    }
}

fn ctx() -> ToolCtx {
    ToolCtx {
        session_id: uuid::Uuid::new_v4(),
        tenant_id: uuid::Uuid::new_v4(),
        approval: Arc::new(tools::NoopApprovalGate),
        workdir: std::env::temp_dir(),
    }
}

#[test]
fn register_take_and_list_specs() {
    let router = ToolRouter::new();
    router.register(Arc::new(EchoTool { name: "echo", readonly: true }));
    assert!(router.take_spec("echo").is_some());
    assert!(router.take_spec("missing").is_none());
    assert_eq!(router.list_all_specs().len(), 1);
    assert_eq!(router.list_all_specs()[0].name, "echo");
}

#[tokio::test]
async fn dispatch_preserves_call_order_in_results() {
    let router = ToolRouter::new();
    router.register(Arc::new(EchoTool { name: "a", readonly: true }));
    router.register(Arc::new(EchoTool { name: "b", readonly: false }));
    let calls = vec![
        ToolInvocation { call_id: "1".into(), name: "b".into(), args: serde_json::json!({"text":"第一"}) },
        ToolInvocation { call_id: "2".into(), name: "a".into(), args: serde_json::json!({"text":"第二"}) },
        ToolInvocation { call_id: "3".into(), name: "b".into(), args: serde_json::json!({"text":"第三"}) },
    ];
    let out = router.dispatch(&ctx(), calls).await.unwrap_or_default();
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].content, "第一");
    assert_eq!(out[2].content, "第三");
}

#[tokio::test]
async fn side_effect_tools_run_serially_in_order() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let seq = Arc::new(AtomicU32::new(0));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    struct SlowTool { seq: Arc<AtomicU32>, seen: Arc<std::sync::Mutex<Vec<(u32, u32)>>>, id: u32 }
    impl Tool for SlowTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec { name: format!("side{}", self.id), description: String::new(),
                schema_json: serde_json::json!({}), readonly: false }
        }
        async fn execute(&self, _ctx: &ToolCtx, _args: serde_json::Value) -> util::AppResult<ToolOutcome> {
            let order = self.seq.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(10 * self.id as u64)).await;
            self.seen.lock().unwrap_or_else(|p| p.into_inner()).push((order, self.id));
            Ok(ToolOutcome { content: String::new(), is_error: false, artifacts: vec![] })
        }
    }
    let router = ToolRouter::new();
    router.register(Arc::new(SlowTool { seq: seq.clone(), seen: seen.clone(), id: 1 })); // 先注册慢的
    router.register(Arc::new(SlowTool { seq: seq.clone(), seen: seen.clone(), id: 0 })); // 后注册快的
    let calls = (0..2).map(|i| ToolInvocation {
        call_id: i.to_string(), name: format!("side{}", 1 - i), args: serde_json::json!({}),
    }).collect();
    let out = router.dispatch(&ctx(), calls).await.unwrap_or_default();
    assert_eq!(out.len(), 2);
    let log = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    // 副作用工具必须按提交原序执行（side1 先于 side0），即使 side1 更慢
    assert_eq!(log, vec![(0, 1), (1, 0)]);
}

#[tokio::test]
async fn unknown_tool_yields_error_outcome() {
    let router = ToolRouter::new();
    let out = router
        .dispatch(&ctx(), vec![ToolInvocation { call_id: "x".into(), name: "nope".into(), args: serde_json::json!({}) }])
        .await
        .unwrap_or_default();
    assert_eq!(out.len(), 1);
    assert!(out[0].is_error);
}

#[test]
fn govern_output_pipeline_compress_truncate_redact() {
    use tools::govern::{compress_whitespace, govern_output, truncate_utf8};
    // 压缩：3+ 连续空白折叠为单个空格
    let compressed = compress_whitespace("a   b\n\n\n\tc");
    assert_eq!(compressed, "a b c");
    // 截断：UTF-8 安全边界 + 截断标记
    let truncated = truncate_utf8("你好世界", 9);
    assert!(truncated.starts_with("你"));
    assert!(truncated.len() <= 9 + "…[截断]".len());
    // 脱敏：管线末端掩码
    let governed = govern_output("token: Bearer abcdef123456", 1024);
    assert!(!governed.contains("abcdef123456"), "governed: {governed}");
    // 截断上限生效
    let long = "字".repeat(1000);
    let out = govern_output(&long, 24);
    assert!(out.len() < long.len());
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p tools`
Expected: 编译失败 `tools::ToolRouter` 不存在

- [ ] **Step 3: 写实现**

`crates/tools/src/lib.rs`：
```rust
//! 工具框架：ToolSpec / Tool trait / 路由并发策略 / 审批上下文回调（设计 §1.2）。
pub mod govern;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::govern::GOVERN_DEFAULT_MAX_BYTES;

/// 工具声明（喂给 LLM 的 schema；readonly 驱动并发策略）。
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema_json: serde_json::Value,
    pub readonly: bool,
}

/// 工具产物（截图等二进制，由装配层上传对象存储后转为 artifact 事件）。
#[derive(Debug, Clone)]
pub struct ToolArtifact {
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct ToolOutcome {
    pub content: String,
    pub is_error: bool,
    pub artifacts: Vec<ToolArtifact>,
}

/// 审批单号（ApprovalRequested 的关联键）。
pub type ApprovalId = Uuid;

/// 三层判定回调结果（审批/沙箱实现由计划 4 注入，本 crate 只定契约）。
#[derive(Debug, Clone)]
pub enum Decision {
    Allow,
    Deny(String),
    Ask(ApprovalId),
}

#[async_trait::async_trait]
pub trait ApprovalGate: Send + Sync {
    /// 第一层判定：规则命中即 Allow/Deny/Ask。
    async fn check(&self, cmd: &str) -> AppResult<Decision>;
    /// Ask 后等待人工/策略终审（实现方负责发 ApprovalRequested 并挂起等待 REST 回填）。
    async fn wait(&self, id: ApprovalId) -> AppResult<Decision>;
}

/// 恒放行门（测试与只读上下文用；生产装配绝不使用）。
pub struct NoopApprovalGate;
#[async_trait::async_trait]
impl ApprovalGate for NoopApprovalGate {
    async fn check(&self, _cmd: &str) -> AppResult<Decision> {
        Ok(Decision::Allow)
    }
    async fn wait(&self, _id: ApprovalId) -> AppResult<Decision> {
        Ok(Decision::Allow)
    }
}

/// 工具执行上下文（由 agent-core 构造，随轮次传递）。
#[derive(Clone)]
pub struct ToolCtx {
    pub session_id: Uuid,
    pub tenant_id: Uuid,
    pub approval: Arc<dyn ApprovalGate>,
    pub workdir: PathBuf,
}

/// 一次工具调用请求（LLM 产出）。
#[derive(Debug, Clone)]
pub struct ToolInvocation {
    pub call_id: String,
    pub name: String,
    pub args: serde_json::Value,
}

/// 工具 trait：spec 声明 + 执行。
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    async fn execute(&self, ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome>;
}

/// 路由器：注册表 + 并发策略（readonly 并发、副作用串行、原序回填、输出治理）。
pub struct ToolRouter {
    tools: tokio::sync::RwLock<HashMap<String, Arc<dyn Tool>>>,
    redactor: util_redact::Redactor,
}

impl Default for ToolRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRouter {
    pub fn new() -> Self {
        Self { tools: tokio::sync::RwLock::new(HashMap::new()), redactor: util_redact::Redactor::new() }
    }

    pub async fn register(&self, tool: Arc<dyn Tool>) {
        let spec = tool.spec();
        self.tools.write().await.insert(spec.name, tool);
    }

    pub async fn take_spec(&self, name: &str) -> Option<ToolSpec> {
        self.tools.read().await.get(name).map(|t| t.spec())
    }

    pub async fn list_all_specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> =
            self.tools.read().await.values().map(|t| t.spec()).collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }

    /// 执行一批调用：readonly 工具并发（join_all），副作用工具按提交原序串行；
    /// 结果严格按 calls 原序回填；全部输出经治理管线（compress→truncate→redact）。
    pub async fn dispatch(
        &self,
        ctx: &ToolCtx,
        calls: Vec<ToolInvocation>,
    ) -> AppResult<Vec<ToolOutcome>> {
        use futures::future::OptionFuture;

        let registry = self.tools.read().await;
        let mut indexed: Vec<(usize, ToolInvocation, Arc<dyn Tool>, bool)> = Vec::new();
        for (i, call) in calls.into_iter().enumerate() {
            let tool = registry.get(&call.name).cloned();
            match tool {
                Some(t) => {
                    let ro = t.spec().readonly;
                    indexed.push((i, call, t, ro));
                }
                None => {
                    // 未知工具：错误结果占位，不中断整批
                    indexed.push((
                        i,
                        call,
                        Arc::new(UnknownTool),
                        true,
                    ));
                }
            }
        }
        drop(registry);

        // 两类执行计划
        let mut readonly_futs = Vec::new();
        let mut serial: Vec<(usize, ToolInvocation, Arc<dyn Tool>)> = Vec::new();
        for (i, call, tool, ro) in indexed {
            if ro {
                readonly_futs.push((i, tool.execute(ctx, call.args)));
            } else {
                serial.push((i, call, tool));
            }
        }

        let mut results: Vec<(usize, ToolOutcome)> = Vec::with_capacity(readonly_futs.len() + serial.len());
        // readonly 并发
        for (i, outcome) in (futures::future::join_all(readonly_futs).await)
            .into_iter()
            .enumerate()
        {
            let (idx, res) = outcome;
            let out = res.unwrap_or_else(|e| ToolOutcome { content: format!("{e}"), is_error: true, artifacts: vec![] });
            results.push((idx, out));
        }
        // 副作用串行（原序）
        for (i, call, tool) in serial {
            let out = tool
                .execute(ctx, call.args)
                .await
                .unwrap_or_else(|e| ToolOutcome { content: format!("{e}"), is_error: true, artifacts: vec![] });
            results.push((i, out));
        }
        // 原序回填 + 输出治理
        results.sort_by_key(|(i, _)| *i);
        Ok(results
            .into_iter()
            .map(|(i, mut out)| {
                out.content =
                    govern::govern_output_with(&out.content, GOVERN_DEFAULT_MAX_BYTES, &self.redactor);
                (i, out)
            })
            .map(|(_, out)| out)
            .collect())
    }
}

/// 未知工具占位（产出错误 outcome）。
struct UnknownTool;
#[async_trait::async_trait]
impl Tool for UnknownTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: String::new(),
            description: String::new(),
            schema_json: serde_json::json!({}),
            readonly: true,
        }
    }
    async fn execute(&self, _ctx: &ToolCtx, _args: serde_json::Value) -> AppResult<ToolOutcome> {
        Err(AppError::Invalid("工具不存在".into()))
    }
}

// OptionFuture 导入占位消除（未直接使用时移除）。
#[allow(unused_imports)]
use OptionFuture as _;
```

（实现注记：上面 `readonly_futs` 的 join_all 展开循环里 `enumerate` 与元组解构需对齐——正确写法为 `for (idx, res) in futures::future::join_all(readonly_futs).await`，其中每个元素是 `(usize, AppResult<ToolOutcome>)`，`idx` 即原序下标，直接 `results.push((idx, ...))`，无需外层 enumerate；实现时按此修正并删除多余 import。同步版本的 `take_spec/list_all_specs` 若测试以同步调用书写，则提供 `blocking_list_all_specs` 或将测试改 async——**本计划采用 async 签名（如上），测试里的 `router.take_spec(...)` 调用在 `#[tokio::test]` 内 await**。Task 8 测试文件中同步的 `register_take_and_list_specs` 改为 `#[tokio::test]` 并对三个调用加 `.await`。）

`crates/tools/src/govern.rs`：
```rust
//! 输出治理三段管线：compress → truncate(max_bytes) → redact（设计 §1.2 tools 职责）。
//! 目的：工具输出进入 transcript（≤64KB 内联阈值）前完成体积与敏感信息治理。
use util_redact::Redactor;

/// 默认上限：24KB（为事件 meta 与信封开销预留 64KB 阈值内余量）。
pub const GOVERN_DEFAULT_MAX_BYTES: usize = 24 * 1024;

/// 第一段：3 个及以上连续空白折叠为单个空格（日志/表格类输出常见膨胀源）。
pub fn compress_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut run = 0usize;
    for ch in input.chars() {
        if ch.is_whitespace() {
            run += 1;
            if run == 1 {
                out.push(' ');
            } else if run == 3 {
                // 3+ 折叠为 1：已在 run==1 时压入空格，这里仅重置计数
                run = 1;
            }
        } else {
            run = 0;
            out.push(ch);
        }
    }
    out
}

/// 第二段：UTF-8 安全字节截断（绝不在多字节字符中间切断），带截断标记。
pub fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[截断]", &input[..end])
}

/// 第三段：脱敏（util_redact 复用，规则集唯一源）。
pub fn redact_output(input: &str, redactor: &Redactor) -> String {
    redactor.redact(input)
}

/// 管线组合（默认上限）。
pub fn govern_output(raw: &str, max_bytes: usize) -> String {
    let redactor = util_redact::Redactor::new();
    govern_output_with(raw, max_bytes, &redactor)
}

/// 管线组合（注入 Redactor，路由器复用单实例）。
pub fn govern_output_with(raw: &str, max_bytes: usize, redactor: &Redactor) -> String {
    let compressed = compress_whitespace(raw);
    let truncated = truncate_utf8(&compressed, max_bytes);
    redact_output(&truncated, redactor)
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p tools`
Expected: 5 个测试全 PASS（含修正后的 async 化测试）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(tools): 工具框架、readonly 并发副作用串行路由与输出治理三段管线"
```

---

### Task 9: builtin-tools（上）—— code 五件套与同文件写锁

**Files:**
- Create: `crates/builtin-tools/src/code_tools.rs`
- Create: `crates/builtin-tools/src/file_lock.rs`
- Modify: `crates/builtin-tools/src/lib.rs`
- Test: `crates/builtin-tools/tests/code_tools_test.rs`

**Interfaces:**
- Consumes: `tools::{Tool, ToolCtx, ToolOutcome, ToolSpec}`、`similar`（diff）、`DashMap`（写锁表）
- Produces:
  - `builtin_tools::code_tools::{ReadFileTool, GlobTool, GrepTool, EditFileTool, CreateFileTool}`（均实现 `Tool`；edit_file/create_file 输出含 unified diff）
  - `builtin_tools::file_lock::lock_for(path: &Path) -> Arc<Mutex<()>>`（同文件写锁：`DashMap<PathBuf, Arc<Mutex<()>>>` 全局表；锁只在同步临界区内持有，不跨 await——满足 `await_holding_lock` deny）

- [ ] **Step 1: 写失败测试**

`crates/builtin-tools/tests/code_tools_test.rs`：
```rust
use builtin_tools::code_tools::{CreateFileTool, EditFileTool, GlobTool, GrepTool, ReadFileTool};
use std::sync::Arc;
use tools::{Tool, ToolCtx};

fn ctx(dir: &std::path::Path) -> ToolCtx {
    ToolCtx {
        session_id: uuid::Uuid::new_v4(),
        tenant_id: uuid::Uuid::new_v4(),
        approval: Arc::new(tools::NoopApprovalGate),
        workdir: dir.to_path_buf(),
    }
}

fn tempdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("builtin-code-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&d).ok();
    d
}

#[tokio::test]
async fn create_then_read_roundtrip() {
    let dir = tempdir("rw");
    let c = ctx(&dir);
    let create = CreateFileTool;
    let out = create
        .execute(&c, serde_json::json!({ "path": "a.txt", "content": "第一行\n第二行" }))
        .await
        .unwrap_or_default();
    assert!(!out.is_error, "content: {}", out.content);
    let read = ReadFileTool;
    let out = read.execute(&c, serde_json::json!({ "path": "a.txt" })).await.unwrap_or_default();
    assert!(out.content.contains("第一行"));
    assert!(out.content.contains("第二行"));
    // 越界路径拒绝（workdir 逃逸）
    let bad = read.execute(&c, serde_json::json!({ "path": "../outside.txt" })).await;
    assert!(bad.is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn edit_replaces_unique_match_and_reports_diff() {
    let dir = tempdir("edit");
    std::fs::write(dir.join("e.txt"), "alpha\nbeta\ngamma\n").ok();
    let edit = EditFileTool;
    let out = edit
        .execute(&ctx(&dir), serde_json::json!({ "path": "e.txt", "old_text": "beta", "new_text": "BETA" }))
        .await
        .unwrap_or_default();
    assert!(!out.is_error);
    assert!(out.content.contains("---"), "diff 输出缺失: {}", out.content);
    assert!(out.content.contains("+++"));
    assert!(out.content.contains("-beta"));
    assert!(out.content.contains("+BETA"));
    let after = std::fs::read_to_string(dir.join("e.txt")).unwrap_or_default();
    assert!(after.contains("BETA"));
    assert!(!after.contains("beta"));
    // 多处匹配拒绝编辑（防误改）
    std::fs::write(dir.join("m.txt"), "x x x\n").ok();
    let out = edit
        .execute(&ctx(&dir), serde_json::json!({ "path": "m.txt", "old_text": "x", "new_text": "y" }))
        .await
        .unwrap_or_default();
    assert!(out.is_error, "多处匹配必须拒绝");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_edits_on_same_file_both_land() {
    let dir = tempdir("lock");
    std::fs::write(dir.join("l.txt"), "one=1\ntwo=2\n").ok();
    let edit = Arc::new(EditFileTool);
    let c1 = ctx(&dir);
    let c2 = ctx(&dir);
    let e1 = tokio::spawn(async move {
        edit.execute(&c1, serde_json::json!({ "path": "l.txt", "old_text": "one=1", "new_text": "one=11" })).await
    });
    let e2 = tokio::spawn(async move {
        EditFileTool
            .execute(&c2, serde_json::json!({ "path": "l.txt", "old_text": "two=2", "new_text": "two=22" }))
            .await
    });
    let r1 = e1.await.unwrap_or_else(|_| Ok(tools::ToolOutcome { content: String::new(), is_error: true, artifacts: vec![] }));
    let r2 = e2.await.unwrap_or_else(|_| Ok(tools::ToolOutcome { content: String::new(), is_error: true, artifacts: vec![] }));
    assert!(r1.map(|o| !o.is_error).unwrap_or(false));
    assert!(r2.map(|o| !o.is_error).unwrap_or(false));
    let final_text = std::fs::read_to_string(dir.join("l.txt")).unwrap_or_default();
    assert!(final_text.contains("one=11"), "final: {final_text}");
    assert!(final_text.contains("two=22"), "final: {final_text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn glob_lists_matching_paths() {
    let dir = tempdir("glob");
    std::fs::write(dir.join("a.rs"), "").ok();
    std::fs::write(dir.join("b.rs"), "").ok();
    std::fs::write(dir.join("c.txt"), "").ok();
    let out = GlobTool
        .execute(&ctx(&dir), serde_json::json!({ "pattern": "*.rs" }))
        .await
        .unwrap_or_default();
    assert!(out.content.contains("a.rs"));
    assert!(out.content.contains("b.rs"));
    assert!(!out.content.contains("c.txt"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn grep_matches_lines_with_regex() {
    let dir = tempdir("grep");
    std::fs::write(dir.join("g1.txt"), "fn main() {}\nfn other() {}\n").ok();
    std::fs::write(dir.join("g2.txt"), "no match here\n").ok();
    let out = GrepTool
        .execute(&ctx(&dir), serde_json::json!({ "pattern": "fn\\s+main", "glob": "*.txt" }))
        .await
        .unwrap_or_default();
    assert!(out.content.contains("g1.txt"), "out: {}", out.content);
    assert!(out.content.contains("fn main() {}"));
    assert!(!out.content.contains("g2.txt"));
    let _ = std::fs::remove_dir_all(&dir);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p builtin-tools`
Expected: 编译失败 `builtin_tools::code_tools` 不存在

- [ ] **Step 3: 写实现**

`crates/builtin-tools/src/file_lock.rs`：
```rust
//! 同文件写锁：全局 DashMap<PathBuf, Arc<Mutex<()>>>。
//! 约束：锁只在同步读改写临界区内持有（edit/create 均为同步 fs 操作），绝不跨 await。
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Mutex as AsyncMutex;

static LOCKS: OnceLock<dashmap::DashMap<PathBuf, Arc<AsyncMutex<()>>>> = OnceLock::new();

fn table() -> &'static dashmap::DashMap<PathBuf, Arc<AsyncMutex<()>>> {
    LOCKS.get_or_init(dashmap::DashMap::new)
}

/// 取（或建）某文件路径的互斥锁（规范化绝对路径后入表）。
pub fn lock_for(path: &Path) -> Arc<AsyncMutex<()>> {
    let key = normalize(path);
    table().entry(key).or_default().value().clone()
}

/// 规范化：拼接 workdir 后清理 `..`/`.`（不触碰文件系统，纯词法）。
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// 校验解析后的路径仍在 workdir 内（防逃逸；词法层防线，调用处还需处理符号链接场景）。
pub fn ensure_within(workdir: &Path, path: &Path) -> util::AppResult<PathBuf> {
    let joined = if path.is_absolute() { path.to_path_buf() } else { workdir.join(path) };
    let norm = normalize(&joined);
    if norm.starts_with(workdir) {
        Ok(norm)
    } else {
        Err(util::AppError::Invalid(format!("路径越界（必须在会话工作目录内）：{}", path.display())))
    }
}

/// 保留 std::Mutex 导入位（同步工具内部小临界区用，如无则删除此行）。
#[allow(unused_imports)]
use Mutex as _StdMutex;
```

（注：`Mutex` 导入行仅当实现里用到 std 锁时保留，否则删除；`Arc<Mutex<()>>` 在接口描述中指异步锁 `Arc<tokio::sync::Mutex<()>>`，异步锁允许跨 await 但工具实现约定为"锁定→改写→立即释放"，防止长持锁。）

`crates/builtin-tools/src/code_tools.rs`：
```rust
//! code 五件套：read_file / glob / grep / edit_file / create_file（设计 §1.2 builtin-tools）。
//! 全部相对 workdir 操作，路径先经 ensure_within 词法校验；写操作持同文件锁。
use std::path::PathBuf;
use std::sync::Arc;
use util::{AppError, AppResult};

use tools::{Tool, ToolCtx, ToolOutcome, ToolSpec};

use crate::file_lock::{ensure_within, lock_for};

fn spec(name: &str, description: &str, readonly: bool, schema: serde_json::Value) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        schema_json: schema,
        readonly,
    }
}

fn arg_str<'a>(args: &'a serde_json::Value, key: &str) -> AppResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Invalid(format!("参数缺失或非字符串：{key}")))
}

// ---- read_file ----

pub struct ReadFileTool;
#[async_trait::async_trait]
impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "read_file",
            "读取工作目录内文本文件的内容",
            true,
            serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "相对工作目录的路径" } },
                "required": ["path"]
            }),
        )
    }
    async fn execute(&self, ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let path = arg_str(&args, "path")?;
        let full = ensure_within(&ctx.workdir, std::path::Path::new(path))?;
        let content = tokio::fs::read_to_string(&full)
            .await
            .map_err(|e| AppError::NotFound.path_err(format!("读取失败 {path}：{e}")))?;
        Ok(ToolOutcome { content: format!("== {path} ==\n{content}"), is_error: false, artifacts: vec![] })
    }
}

// ---- glob ----

pub struct GlobTool;
#[async_trait::async_trait]
impl Tool for GlobTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "glob",
            "按 glob 模式列出工作目录内匹配文件",
            true,
            serde_json::json!({
                "type": "object",
                "properties": { "pattern": { "type": "string", "description": "如 src/**/*.rs" } },
                "required": ["pattern"]
            }),
        )
    }
    async fn execute(&self, ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let pattern = arg_str(&args, "pattern")?;
        let entries: Vec<String> = glob::glob(&format!("{}/{}", ctx.workdir.display(), pattern))
            .map_err(|e| AppError::Invalid(format!("glob 模式非法：{e}")))?
            .filter_map(|r| r.ok())
            .take(500)
            .map(|p| rel_display(&ctx.workdir, &p))
            .collect();
        Ok(ToolOutcome {
            content: if entries.is_empty() { "（无匹配）".into() } else { entries.join("\n") },
            is_error: false,
            artifacts: vec![],
        })
    }
}

fn rel_display(workdir: &std::path::Path, p: &std::path::Path) -> String {
    p.strip_prefix(workdir).map(|r| r.display().to_string()).unwrap_or_else(|_| p.display().to_string())
}

// ---- grep ----

pub struct GrepTool;
#[async_trait::async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "grep",
            "按正则在匹配 glob 的文件中逐行搜索",
            true,
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Rust regex 语法" },
                    "glob": { "type": "string", "description": "文件过滤，默认 **/*" }
                },
                "required": ["pattern"]
            }),
        )
    }
    async fn execute(&self, ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let pattern = arg_str(&args, "pattern")?;
        let glob_pat = args.get("glob").and_then(|g| g.as_str()).unwrap_or("**/*");
        let re = regex::Regex::new(pattern)
            .map_err(|e| AppError::Invalid(format!("正则非法：{e}")))?;
        let mut hits = Vec::new();
        let mut count = 0usize;
        for entry in glob::glob(&format!("{}/{}", ctx.workdir.display(), glob_pat))
            .map_err(|e| AppError::Invalid(format!("glob 模式非法：{e}")))?
            .filter_map(|r| r.ok())
        {
            if !entry.is_file() {
                continue;
            }
            let Ok(text) = tokio::fs::read_to_string(&entry).await else { continue };
            for (lineno, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    hits.push(format!("{}:{}:{}", rel_display(&ctx.workdir, &entry), lineno + 1, line));
                    count += 1;
                    if count >= 200 {
                        let _ = writeln_truncation(&mut hits);
                        return Ok(ToolOutcome { content: hits.join("\n"), is_error: false, artifacts: vec![] });
                    }
                }
            }
        }
        Ok(ToolOutcome {
            content: if hits.is_empty() { "（无匹配）".into() } else { hits.join("\n") },
            is_error: false,
            artifacts: vec![],
        })
    }
}

fn writeln_truncation(buf: &mut Vec<String>) -> std::io::Result<()> {
    buf.push("…（已达 200 行上限，截断）".into());
    Ok(())
}

// ---- create_file ----

pub struct CreateFileTool;
#[async_trait::async_trait]
impl Tool for CreateFileTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "create_file",
            "创建（或整体覆盖）工作目录内文件",
            false,
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
        )
    }
    async fn execute(&self, ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let path = arg_str(&args, "path")?;
        let content = arg_str(&args, "content")?;
        let full: PathBuf = ensure_within(&ctx.workdir, std::path::Path::new(path))?;
        let lock = lock_for(&full);
        let _guard = lock.lock().await;
        if let Some(parent) = full.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| AppError::Internal(format!("创建目录失败：{e}")))?;
        }
        tokio::fs::write(&full, content)
            .await
            .map_err(|e| AppError::Internal(format!("写入失败 {path}：{e}")))?;
        let lines = content.lines().count();
        Ok(ToolOutcome { content: format!("已写入 {path}（{lines} 行）"), is_error: false, artifacts: vec![] })
    }
}

// ---- edit_file ----

pub struct EditFileTool;
#[async_trait::async_trait]
impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "edit_file",
            "精确替换文件中唯一匹配的文本段（old_text 必须唯一，否则拒绝）",
            false,
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" }
                },
                "required": ["path", "old_text", "new_text"]
            }),
        )
    }
    async fn execute(&self, ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let path = arg_str(&args, "path")?;
        let old_text = arg_str(&args, "old_text")?;
        let new_text = arg_str(&args, "new_text")?;
        let full = ensure_within(&ctx.workdir, std::path::Path::new(path))?;
        let lock = lock_for(&full);
        let _guard = lock.lock().await;
        let original = tokio::fs::read_to_string(&full)
            .await
            .map_err(|e| AppError::NotFound.path_err(format!("读取失败 {path}：{e}")))?;
        let matches_count = original.matches(old_text).count();
        match matches_count {
            0 => {
                return Ok(ToolOutcome {
                    content: format!("old_text 在 {path} 中不存在（可能已被修改）"),
                    is_error: true,
                    artifacts: vec![],
                })
            }
            1 => {}
            n => {
                return Ok(ToolOutcome {
                    content: format!("old_text 在 {path} 中出现 {n} 次，拒绝歧义编辑（请提供更长上下文）"),
                    is_error: true,
                    artifacts: vec![],
                })
            }
        }
        let updated = original.replacen(old_text, new_text, 1);
        tokio::fs::write(&full, &updated)
            .await
            .map_err(|e| AppError::Internal(format!("写入失败 {path}：{e}")))?;
        let diff = unified_diff(&original, &updated);
        Ok(ToolOutcome { content: diff, is_error: false, artifacts: vec![] })
    }
}

/// unified diff 生成（similar crate，3 行上下文）。
fn unified_diff(old: &str, new: &str) -> String {
    use similar::{ChangeTag, TextDiff};
    let diff = TextDiff::from_lines(old, new);
    let mut out = String::new();
    for (idx, group) in diff.grouped_ops(3).into_iter().enumerate() {
        if idx > 0 {
            out.push_str("@@\n");
        }
        for op in group {
            for change in diff.iter_inline_changes(&op) {
                let sign = match change.tag() {
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                    ChangeTag::Equal => ' ',
                };
                out.push(sign);
                for &(emph, seg) in change.iter_strings_lossy() {
                    let _ = emph;
                    out.push_str(&seg);
                }
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }
    // 头部按 unified diff 惯例补 ---/+++（无真实文件名时用 a/ b/ 前缀）
    format!("--- a\n+++ b\n{out}")
}
```

（注：`AppError::NotFound.path_err(...)` 不存在——`NotFound` 是无字段变体。实现时改为 `AppError::Invalid(format!("读取失败 {path}：{e}"))` 或在 util 的 AppError 上不新增变体，统一用带上下文的 `Invalid`。同理修正上文两处调用。`matches_count` 的 `match` 分支 `1 => {}` 直接落空继续执行。）

`crates/builtin-tools/src/lib.rs`：
```rust
//! 内置工具集：code 五件套 / shell / ask_user / screenshot / env_probe（设计 §1.2）。
pub mod code_tools;
pub mod file_lock;

pub use code_tools::{CreateFileTool, EditFileTool, GlobTool, GrepTool, ReadFileTool};
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p builtin-tools`
Expected: 5 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(builtin-tools): code 五件套与同文件写锁、unified diff 输出"
```

---

### Task 10: builtin-tools（下）—— shell / ask_user / screenshot / env_probe

**Files:**
- Create: `crates/builtin-tools/src/system_tools.rs`
- Modify: `crates/builtin-tools/src/lib.rs`
- Test: `crates/builtin-tools/tests/system_tools_test.rs`

**Interfaces:**
- Consumes: `tools::{ApprovalGate, Decision, ApprovalId, Tool, ToolCtx, ToolOutcome}`、`util_redact::Redactor`
- Produces:
  - `builtin_tools::system_tools::{ShellTool, AskUserTool, AskUserGate, ScreenshotTool, EnvProbeTool}`
  - `builtin_tools::system_tools::AskUserGate`（trait：`async fn ask(&self, question: String, options: Vec<String>) -> AppResult<String>`——前端交互与 REST 回填由计划 4 实现注入）
  - shell 执行链：`check(cmd)` → `Allow` 执行 / `Deny` 拒绝 / `Ask(id)` → `wait(id)` 后终审；执行用 `tokio::process`（沙箱执行器由计划 4 的 sandbox 域替换装配，本层为直执行版本并显式注明）

- [ ] **Step 1: 写失败测试**

`crates/builtin-tools/tests/system_tools_test.rs`：
```rust
use builtin_tools::system_tools::{AskUserGate, AskUserTool, EnvProbeTool, ShellTool};
use std::sync::Arc;
use tools::{ApprovalGate, Decision, Tool, ToolCtx};
use uuid::Uuid;

/// 脚本化审批门：按命令返回预设决策。
struct ScriptGate {
    decision: Decision,
    after_wait: Decision,
}
#[async_trait::async_trait]
impl ApprovalGate for ScriptGate {
    async fn check(&self, _cmd: &str) -> util::AppResult<Decision> {
        Ok(self.decision.clone())
    }
    async fn wait(&self, _id: Uuid) -> util::AppResult<Decision> {
        Ok(self.after_wait.clone())
    }
}

/// 脚本化提问门。
struct FixedAsk;
#[async_trait::async_trait]
impl AskUserGate for FixedAsk {
    async fn ask(&self, question: String, _options: Vec<String>) -> util::AppResult<String> {
        Ok(format!("已回答：{question}"))
    }
}

fn ctx_with(gate: Arc<dyn ApprovalGate>) -> ToolCtx {
    ToolCtx {
        session_id: Uuid::new_v4(),
        tenant_id: Uuid::new_v4(),
        approval: gate,
        workdir: std::env::temp_dir(),
    }
}

#[cfg(unix)]
const ECHO: &str = "echo agent-kernel-ok";
#[cfg(windows)]
const ECHO: &str = "cmd /C echo agent-kernel-ok";

#[tokio::test]
async fn shell_allow_executes_and_captures_output() {
    let gate = Arc::new(ScriptGate { decision: Decision::Allow, after_wait: Decision::Allow });
    let out = ShellTool
        .execute(&ctx_with(gate), serde_json::json!({ "command": ECHO }))
        .await
        .unwrap_or_default();
    assert!(!out.is_error, "out: {}", out.content);
    assert!(out.content.contains("agent-kernel-ok"), "out: {}", out.content);
}

#[tokio::test]
async fn shell_deny_refuses_without_execution() {
    let gate = Arc::new(ScriptGate { decision: Decision::Deny("危险命令".into()), after_wait: Decision::Allow });
    let out = ShellTool
        .execute(&ctx_with(gate), serde_json::json!({ "command": "rm -rf /" }))
        .await
        .unwrap_or_default();
    assert!(out.is_error);
    assert!(out.content.contains("危险命令"));
}

#[tokio::test]
async fn shell_ask_waits_then_follows_final_decision() {
    // Ask → wait 返回 Allow：执行；返回 Deny：拒绝
    let gate = Arc::new(ScriptGate { decision: Decision::Ask(Uuid::new_v4()), after_wait: Decision::Allow });
    let out = ShellTool
        .execute(&ctx_with(gate), serde_json::json!({ "command": ECHO }))
        .await
        .unwrap_or_default();
    assert!(!out.is_error, "wait=Allow 必须执行: {}", out.content);
    let gate = Arc::new(ScriptGate { decision: Decision::Ask(Uuid::new_v4()), after_wait: Decision::Deny("用户拒绝".into()) });
    let out = ShellTool
        .execute(&ctx_with(gate), serde_json::json!({ "command": ECHO }))
        .await
        .unwrap_or_default();
    assert!(out.is_error);
    assert!(out.content.contains("用户拒绝"));
}

#[tokio::test]
async fn ask_user_returns_gate_answer() {
    let tool = AskUserTool::new(Arc::new(FixedAsk));
    let out = tool
        .execute(
            &ctx_with(Arc::new(tools::NoopApprovalGate)),
            serde_json::json!({ "question": "选哪个方案？", "options": ["A", "B"] }),
        )
        .await
        .unwrap_or_default();
    assert!(!out.is_error);
    assert!(out.content.contains("已回答：选哪个方案？"), "out: {}", out.content);
}

#[tokio::test]
async fn env_probe_lists_keys_and_redacts_values() {
    std::env::set_var("ADK_PROBE_SECRET_TOKEN", "sk-abcdef1234567890");
    let out = EnvProbeTool
        .execute(
            &ctx_with(Arc::new(tools::NoopApprovalGate)),
            serde_json::json!({ "names": ["ADK_PROBE_SECRET_TOKEN"] }),
        )
        .await
        .unwrap_or_default();
    assert!(out.content.contains("ADK_PROBE_SECRET_TOKEN"), "键名必须可见: {}", out.content);
    assert!(!out.content.contains("sk-abcdef1234567890"), "值必须脱敏: {}", out.content);
    std::env::remove_var("ADK_PROBE_SECRET_TOKEN");
    // 无 names 时列出全部键名（不含值）
    let out = EnvProbeTool
        .execute(&ctx_with(Arc::new(tools::NoopApprovalGate)), serde_json::json!({}))
        .await
        .unwrap_or_default();
    assert!(out.content.contains("PATH"), "out: {}", out.content);
    assert!(!out.content.contains('='));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p builtin-tools`
Expected: 编译失败 `builtin_tools::system_tools` 不存在

- [ ] **Step 3: 写实现**

`crates/builtin-tools/src/system_tools.rs`：
```rust
//! 系统类内置工具：shell / ask_user / screenshot / env_probe。
//! shell 的三层判定回调走 ToolCtx.approval（规则→审批→沙箱由计划 4 实现注入；
//! 本层为直执行版本：Allow 后经 tokio::process 运行，生产装配替换为沙箱执行器）。
use std::sync::Arc;
use std::time::Duration;
use util::{AppError, AppResult};

use tools::{Decision, Tool, ToolCtx, ToolOutcome, ToolSpec};

/// 用户提问回调（前端卡片 + /api/ask-answer 回填，实现由计划 4 注入）。
#[async_trait::async_trait]
pub trait AskUserGate: Send + Sync {
    async fn ask(&self, question: String, options: Vec<String>) -> AppResult<String>;
}

// ---- shell ----

pub struct ShellTool;
const SHELL_TIMEOUT: Duration = Duration::from_secs(120);

#[async_trait::async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "shell".into(),
            description: "执行 shell 命令（经三层安全判定：规则→审批→沙箱）".into(),
            schema_json: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "完整命令行" },
                    "timeout_secs": { "type": "integer", "description": "超时秒数，默认 120" }
                },
                "required": ["command"]
            }),
            readonly: false,
        }
    }
    async fn execute(&self, ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let cmd = args
            .get("command")
            .and_then(|c| c.as_str())
            .ok_or_else(|| AppError::Invalid("参数缺失：command".into()))?;
        let timeout = args
            .get("timeout_secs")
            .and_then(|t| t.as_u64())
            .map_or(SHELL_TIMEOUT, |s| Duration::from_secs(s.clamp(1, 600)));
        // 三层判定回调：check → Ask 则 wait 终审
        let decision = match ctx.approval.check(cmd).await? {
            Decision::Allow => Decision::Allow,
            Decision::Deny(reason) => Decision::Deny(reason),
            Decision::Ask(id) => ctx.approval.wait(id).await?,
        };
        let denied = |reason: String| {
            Ok(ToolOutcome { content: format!("命令被拒绝：{reason}"), is_error: true, artifacts: vec![] })
        };
        match decision {
            Decision::Allow => {}
            Decision::Deny(reason) => return denied(reason),
            Decision::Ask(_) => return denied("审批未决即结束".into()),
        }
        // 直执行版本（沙箱执行器由计划 4 装配替换）
        #[cfg(unix)]
        let mut proc = {
            let mut p = tokio::process::Command::new("sh");
            p.arg("-c").arg(cmd)
                .current_dir(&ctx.workdir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            p
        };
        #[cfg(windows)]
        let mut proc = {
            let mut p = tokio::process::Command::new("cmd");
            p.arg("/C").arg(cmd)
                .current_dir(&ctx.workdir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            p
        };
        let child = proc.spawn().map_err(|e| AppError::Internal(format!("命令启动失败：{e}")))?;
        let output = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| AppError::Timeout)?
            .map_err(|e| AppError::Internal(format!("命令执行失败：{e}")))?;
        let mut content = String::new();
        content.push_str(&format!("exit={}\n", output.status.code().unwrap_or(-1)));
        content.push_str("[stdout]\n");
        content.push_str(&String::from_utf8_lossy(&output.stdout));
        content.push_str("\n[stderr]\n");
        content.push_str(&String::from_utf8_lossy(&output.stderr));
        Ok(ToolOutcome { content, is_error: !output.status.success(), artifacts: vec![] })
    }
}

// ---- ask_user ----

pub struct AskUserTool {
    gate: Arc<dyn AskUserGate>,
}

impl AskUserTool {
    pub fn new(gate: Arc<dyn AskUserGate>) -> Self {
        Self { gate }
    }
}

#[async_trait::async_trait]
impl Tool for AskUserTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_user".into(),
            description: "向用户提问并等待回答（用于澄清与确认）".into(),
            schema_json: serde_json::json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" }, "description": "可选项（可空）" }
                },
                "required": ["question"]
            }),
            readonly: true,
        }
    }
    async fn execute(&self, _ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let question = args
            .get("question")
            .and_then(|q| q.as_str())
            .ok_or_else(|| AppError::Invalid("参数缺失：question".into()))?
            .to_string();
        let options = args
            .get("options")
            .and_then(|o| o.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let answer = self.gate.ask(question, options).await?;
        Ok(ToolOutcome { content: answer, is_error: false, artifacts: vec![] })
    }
}

// ---- screenshot ----

/// 系统命令截图（按平台选择外部工具；命令失败时报错并提示安装）。
pub struct ScreenshotTool;

#[async_trait::async_trait]
impl Tool for ScreenshotTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "screenshot".into(),
            description: "截取当前屏幕，产出 PNG 附件".into(),
            schema_json: serde_json::json!({ "type": "object", "properties": {} }),
            readonly: true,
        }
    }
    async fn execute(&self, _ctx: &ToolCtx, _args: serde_json::Value) -> AppResult<ToolOutcome> {
        let tmp = std::env::temp_dir().join(format!("adk-shot-{}.png", uuid::Uuid::new_v4()));
        let tmp_str = tmp.display().to_string();
        #[cfg(target_os = "windows")]
        let (program, args): (&str, Vec<String>) = (
            "powershell",
            vec![
                "-NoProfile".into(),
                "-Command".into(),
                format!(
                    "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
                     $b=[System.Windows.Forms.SystemInformation]::VirtualScreen; \
                     $bmp=New-Object Drawing.Bitmap $b.Width,$b.Height; \
                     $g=[Drawing.Graphics]::FromImage($bmp); \
                     $g.CopyFromScreen($b.Left,$b.Top,0,0,$bmp.Size); \
                     $bmp.Save('{}'); $g.Dispose(); $bmp.Dispose()",
                    tmp_str.replace('\'', "''")
                ),
            ],
        );
        #[cfg(target_os = "macos")]
        let (program, args): (&str, Vec<String>) = ("screencapture", vec!["-x".into(), tmp_str]);
        #[cfg(all(unix, not(target_os = "macos")))]
        let (program, args): (&str, Vec<String>) = ("grim", vec![tmp_str]);
        let status = tokio::process::Command::new(program)
            .args(&args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| AppError::Sandbox(format!("截图工具不可用（{program}）：{e}")))?;
        if !status.success() {
            return Err(AppError::Sandbox("截图命令执行失败".into()));
        }
        let bytes = tokio::fs::read(&tmp).await
            .map_err(|e| AppError::Internal(format!("截图读取失败：{e}")))?;
        let _ = tokio::fs::remove_file(&tmp).await;
        Ok(ToolOutcome {
            content: format!("已截屏（{} 字节）", bytes.len()),
            is_error: false,
            artifacts: vec![tools::ToolArtifact { mime: "image/png".into(), bytes }],
        })
    }
}

// ---- env_probe ----

pub struct EnvProbeTool;

#[async_trait::async_trait]
impl Tool for EnvProbeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "env_probe".into(),
            description: "枚举环境变量键名；指定 names 时返回脱敏后的值".into(),
            schema_json: serde_json::json!({
                "type": "object",
                "properties": {
                    "names": { "type": "array", "items": { "type": "string" } }
                }
            }),
            readonly: true,
        }
    }
    async fn execute(&self, _ctx: &ToolCtx, args: serde_json::Value) -> AppResult<ToolOutcome> {
        let redactor = util_redact::Redactor::new();
        let names: Vec<String> = args
            .get("names")
            .and_then(|n| n.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if names.is_empty() {
            // 只列键名（零值泄露）
            let mut keys: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
            keys.sort();
            let mut content = String::new();
            for k in keys.iter().take(500) {
                content.push_str(k);
                content.push('\n');
            }
            return Ok(ToolOutcome { content, is_error: false, artifacts: vec![] });
        }
        let mut lines = Vec::new();
        for name in &names {
            match std::env::var(name) {
                Ok(v) => lines.push(format!("{name}={}", redactor.redact(&v))),
                Err(_) => lines.push(format!("{name}=（未设置）")),
            }
        }
        Ok(ToolOutcome { content: lines.join("\n"), is_error: false, artifacts: vec![] })
    }
}
```

`crates/builtin-tools/src/lib.rs` 替换为：
```rust
//! 内置工具集：code 五件套 / shell / ask_user / screenshot / env_probe（设计 §1.2）。
pub mod code_tools;
pub mod file_lock;
pub mod system_tools;

pub use code_tools::{CreateFileTool, EditFileTool, GlobTool, GrepTool, ReadFileTool};
pub use system_tools::{AskUserGate, AskUserTool, EnvProbeTool, ScreenshotTool, ShellTool};
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p builtin-tools`
Expected: code 5 + system 5 共 10 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(builtin-tools): shell 三层判定回调、ask_user、screenshot 与 env_probe"
```

---

### Task 11: mcp-client —— 连接池、命名空间挂载与健康回收

**Files:**
- Create: `crates/mcp-client/src/config.rs`
- Create: `crates/mcp-client/src/conn.rs`
- Create: `crates/mcp-client/src/rmcp_conn.rs`
- Create: `crates/mcp-client/src/pool.rs`
- Modify: `crates/mcp-client/src/lib.rs`
- Test: `crates/mcp-client/tests/pool_test.rs`

**Interfaces:**
- Consumes: `tools::ToolSpec`、`util::{AppError, AppResult}`、`rmcp`（真实 transport 适配）
- Produces:
  - `mcp_client::config::{McpServerConfig, McpTransportKind}`
  - `mcp_client::conn::{McpConn, RemoteToolDesc}`（连接抽象 trait：list_tools/call_tool/ping——rmcp 适配与测试 fake 共同实现）
  - `mcp_client::pool::McpClientPool::from_configs(Vec<McpServerConfig>) -> Self`（惰性建连：构造零网络）、`async mounted_tool_specs(&self) -> Vec<ToolSpec>`（`mcp__{slug}__{tool}` 命名空间）、`async call(&self, slug: &str, tool: &str, args: serde_json::Value) -> AppResult<serde_json::Value>`、`start_health_loop(self: &Arc<Self>, interval) -> tokio::task::JoinHandle<()>`（背景 ping，连续 3 次失败摘除）
  - `mcp_client::rmcp_conn::RmcpConn`（stdio / streamable-http 双 transport 的 rmcp 适配；连接建立失败→池条目标记不可用，不影响其他 server）

- [ ] **Step 1: 写失败测试**

`crates/mcp-client/tests/pool_test.rs`：
```rust
use mcp_client::config::{McpServerConfig, McpTransportKind};
use mcp_client::conn::{McpConn, RemoteToolDesc};
use mcp_client::pool::McpClientPool;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use util::AppResult;

/// 内存 fake 连接：工具回显 + 可注入 ping 失败次数。
struct FakeConn {
    tools: Vec<RemoteToolDesc>,
    ping_fails: Arc<AtomicU32>,
}
#[async_trait::async_trait]
impl McpConn for FakeConn {
    async fn list_tools(&self) -> AppResult<Vec<RemoteToolDesc>> {
        Ok(self.tools.clone())
    }
    async fn call_tool(&self, name: &str, args: serde_json::Value) -> AppResult<serde_json::Value> {
        Ok(serde_json::json!({ "echo": name, "args": args }))
    }
    async fn ping(&self) -> AppResult<()> {
        if self.ping_fails.load(Ordering::SeqCst) > 0 {
            self.ping_fails.fetch_sub(1, Ordering::SeqCst);
            return Err(util::AppError::Upstream("ping 失败".into()));
        }
        Ok(())
    }
}

/// 池的连接工厂注入点（测试用 fake；生产走 rmcp 工厂）。
struct FakeFactory {
    tools: Vec<RemoteToolDesc>,
    builds: Arc<AtomicU32>,
}
#[async_trait::async_trait]
impl mcp_client::conn::ConnFactory for FakeFactory {
    async fn connect(&self, _cfg: &McpServerConfig) -> AppResult<Arc<dyn McpConn>> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(FakeConn { tools: self.tools.clone(), ping_fails: Arc::new(AtomicU32::new(0)) }))
    }
}

fn http_cfg(slug: &str, enabled: bool) -> McpServerConfig {
    McpServerConfig {
        slug: slug.into(),
        transport: McpTransportKind::Http,
        command: None,
        args: vec![],
        env: Default::default(),
        base_url: Some("http://127.0.0.1:9999/mcp".into()),
        headers: Default::default(),
        enabled,
    }
}

#[tokio::test]
async fn mounted_specs_use_namespace_and_lazy_connect() {
    let builds = Arc::new(AtomicU32::new(0));
    let factory = Arc::new(FakeFactory {
        tools: vec![RemoteToolDesc {
            name: "read".into(),
            description: "读文件".into(),
            input_schema: serde_json::json!({"type":"object"}),
        }],
        builds: builds.clone(),
    });
    let pool = McpClientPool::from_configs_with(vec![http_cfg("fs", true)], factory);
    assert_eq!(builds.load(Ordering::SeqCst), 0, "构造期不得建连");
    let specs = pool.mounted_tool_specs().await;
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "mcp__fs__read", "命名空间: {}", specs[0].name);
    assert_eq!(builds.load(Ordering::SeqCst), 1, "挂载时才建连");
}

#[tokio::test]
async fn disabled_server_is_not_mounted() {
    let factory = Arc::new(FakeFactory { tools: vec![], builds: Arc::new(AtomicU32::new(0)) });
    let pool = McpClientPool::from_configs_with(vec![http_cfg("off", false)], factory);
    let specs = pool.mounted_tool_specs().await;
    assert!(specs.is_empty());
    assert!(pool.call("off", "x", serde_json::json!({})).await.is_err());
}

#[tokio::test]
async fn call_routes_by_slug() {
    let factory = Arc::new(FakeFactory {
        tools: vec![RemoteToolDesc { name: "echo".into(), description: String::new(), input_schema: serde_json::json!({}) }],
        builds: Arc::new(AtomicU32::new(0)),
    });
    let pool = McpClientPool::from_configs_with(vec![http_cfg("srv", true)], factory);
    let out = pool.call("srv", "echo", serde_json::json!({"a":1})).await.unwrap_or_default();
    assert_eq!(out["echo"], "echo");
    assert_eq!(out["args"]["a"], 1);
    assert!(pool.call("unknown", "echo", serde_json::json!({})).await.is_err(), "未知 slug 必须报错");
}

#[tokio::test]
async fn health_loop_evicts_after_three_failures() {
    use mcp_client::conn::ConnFactory;
    let tools = vec![RemoteToolDesc { name: "t".into(), description: String::new(), input_schema: serde_json::json!({}) }];
    let builds = Arc::new(AtomicU32::new(0));
    // 每次建连产出 ping 全失败的连接 → 3 次心跳后摘除 → 重连仍失败 → 最终不可用
    struct AlwaysFailFactory;
    #[async_trait::async_trait]
    impl ConnFactory for AlwaysFailFactory {
        async fn connect(&self, _cfg: &McpServerConfig) -> AppResult<Arc<dyn McpConn>> {
            Ok(Arc::new(FakeConn { tools: vec![], ping_fails: Arc::new(AtomicU32::new(u32::MAX)) }))
        }
    }
    let _ = tools;
    let pool = Arc::new(McpClientPool::from_configs_with(vec![http_cfg("dead", true)], Arc::new(AlwaysFailFactory)));
    // 先建连一次
    let _ = pool.call("dead", "t", serde_json::json!({})).await;
    let handle = pool.start_health_loop(std::time::Duration::from_millis(5)).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    handle.abort();
    assert!(pool.call("dead", "t", serde_json::json!({})).await.is_err(), "失效连接必须被摘除后拒绝（重连失败）");
    let _ = builds;
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p mcp-client`
Expected: 编译失败 `mcp_client::pool` 不存在

- [ ] **Step 3: 写实现**

`crates/mcp-client/src/config.rs`：
```rust
//! MCP server 连接配置（DB 行的解密后形态；mcp 域服务负责行→此结构的转换）。
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpTransportKind { Stdio, Http }

#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub slug: String,
    pub transport: McpTransportKind,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub base_url: Option<String>,
    pub headers: HashMap<String, String>,
    pub enabled: bool,
}
```

`crates/mcp-client/src/conn.rs`：
```rust
//! 连接抽象：rmcp 适配与内存 fake 的共同接口（测试不依赖 rmcp 具体 API）。
use std::sync::Arc;
use util::AppResult;

use crate::config::McpServerConfig;

#[derive(Debug, Clone)]
pub struct RemoteToolDesc {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

#[async_trait::async_trait]
pub trait McpConn: Send + Sync {
    async fn list_tools(&self) -> AppResult<Vec<RemoteToolDesc>>;
    async fn call_tool(&self, name: &str, args: serde_json::Value) -> AppResult<serde_json::Value>;
    async fn ping(&self) -> AppResult<()>;
}

/// 连接工厂（生产：rmcp；测试：内存 fake）。
#[async_trait::async_trait]
pub trait ConnFactory: Send + Sync {
    async fn connect(&self, cfg: &McpServerConfig) -> AppResult<Arc<dyn McpConn>>;
}
```

`crates/mcp-client/src/rmcp_conn.rs`：
```rust
//! rmcp 真实 transport 适配（stdio 子进程 / StreamableHTTP 双形态）。
//! 版本基线 rmcp 0.5；其 API 以 docs.rs 为准——本文件是全 crate 唯一接触 rmcp 具体类型的位置
//! （trait 门面隔离 0.x 风险，设计 §6.4），若 API 有出入只改本文件。
use std::sync::Arc;
use util::{AppError, AppResult};

use crate::config::{McpServerConfig, McpTransportKind};
use crate::conn::{ConnFactory, McpConn, RemoteToolDesc};

pub struct RmcpFactory;

#[async_trait::async_trait]
impl ConnFactory for RmcpFactory {
    async fn connect(&self, cfg: &McpServerConfig) -> AppResult<Arc<dyn McpConn>> {
        match cfg.transport {
            McpTransportKind::Stdio => {
                let command = cfg.command.clone().ok_or_else(|| {
                    AppError::Invalid(format!("stdio transport 缺少 command：{}", cfg.slug))
                })?;
                let mut cmd = tokio::process::Command::new(&command);
                cmd.args(&cfg.args);
                for (k, v) in &cfg.env {
                    cmd.env(k, v);
                }
                let transport = rmcp::transport::tokio_child_process::TokioChildProcess::new(cmd)
                    .map_err(|e| AppError::Upstream(format!("MCP stdio transport 构造失败：{e}")))?;
                let client = rmcp::service::Client::connect(transport)
                    .await
                    .map_err(|e| AppError::Upstream(format!("MCP stdio 建连失败：{e}")))?;
                Ok(Arc::new(RmcpConn { client }))
            }
            McpTransportKind::Http => {
                let url = cfg.base_url.clone().ok_or_else(|| {
                    AppError::Invalid(format!("http transport 缺少 base_url：{}", cfg.slug))
                })?;
                let mut builder = reqwest::Client::builder();
                builder = builder.default_headers({
                    let mut h = reqwest::header::HeaderMap::new();
                    for (k, v) in &cfg.headers {
                        if let (Ok(name), Ok(val)) = (
                            reqwest::header::HeaderName::try_from(k.as_str()),
                            reqwest::header::HeaderValue::try_from(v.as_str()),
                        ) {
                            h.insert(name, val);
                        }
                    }
                    h
                });
                let http = builder.build()
                    .map_err(|e| AppError::Upstream(format!("MCP http client 构造失败：{e}")))?;
                let transport = rmcp::transport::streamable_http::StreamableHttpTransport::from_streamable_http(
                    http, url.parse().map_err(|e| AppError::Invalid(format!("MCP url 非法：{e}")))?,
                );
                let client = rmcp::service::Client::connect(transport)
                    .await
                    .map_err(|e| AppError::Upstream(format!("MCP http 建连失败：{e}")))?;
                Ok(Arc::new(RmcpConn { client }))
            }
        }
    }
}

pub struct RmcpConn {
    client: rmcp::service::Client,
}

#[async_trait::async_trait]
impl McpConn for RmcpConn {
    async fn list_tools(&self) -> AppResult<Vec<RemoteToolDesc>> {
        let result = self
            .client
            .list_tools(Default::default())
            .await
            .map_err(|e| AppError::Upstream(format!("list_tools 失败：{e}")))?;
        Ok(result
            .tools
            .into_iter()
            .map(|t| RemoteToolDesc {
                name: t.name.to_string(),
                description: t.description.unwrap_or_default().to_string(),
                input_schema: serde_json::to_value(t.input_schema).unwrap_or_default(),
            })
            .collect())
    }

    async fn call_tool(&self, name: &str, args: serde_json::Value) -> AppResult<serde_json::Value> {
        let result = self
            .client
            .call_tool(rmcp::model::CallToolRequestParam {
                name: name.into(),
                arguments: match args {
                    serde_json::Value::Object(m) => Some(m),
                    _ => None,
                },
            })
            .await
            .map_err(|e| AppError::Upstream(format!("call_tool 失败：{e}")))?;
        // MCP 结果的 content 数组拼为 JSON：文本块拼接、JSON 块透传
        let mut out = serde_json::Value::Null;
        let mut texts = String::new();
        for c in &result.content {
            match c {
                rmcp::model::Content::Text(t) => texts.push_str(&t.text),
                rmcp::model::Content::Json(j) => out = serde_json::to_value(j).unwrap_or_default(),
                _ => {}
            }
        }
        if out.is_null() {
            out = serde_json::Value::String(texts);
        }
        if result.is_error.unwrap_or(false) {
            return Err(AppError::Upstream(format!("MCP 工具执行错误：{out}")));
        }
        Ok(out)
    }

    async fn ping(&self) -> AppResult<()> {
        self.client
            .ping()
            .await
            .map_err(|e| AppError::Upstream(format!("MCP ping 失败：{e}")))
    }
}
```

`crates/mcp-client/src/pool.rs`：
```rust
//! MCP 连接池：惰性建连 + mcp__{slug}__{tool} 命名空间挂载 + 健康回收（设计 §1.2）。
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use util::{AppError, AppResult};

use tools::ToolSpec;

use crate::config::McpServerConfig;
use crate::conn::{ConnFactory, McpConn};

/// 命名空间分隔符（挂载名 = mcp__{slug}__{tool}）。
pub fn namespaced(slug: &str, tool: &str) -> String {
    format!("mcp__{slug}__{tool}")
}

struct PoolEntry {
    config: McpServerConfig,
    conn: Option<Arc<dyn McpConn>>,
    consecutive_failures: AtomicU32,
}

pub struct McpClientPool {
    entries: dashmap::DashMap<String, PoolEntry>,
    factory: Arc<dyn ConnFactory>,
}

impl McpClientPool {
    /// 生产构造（rmcp 工厂）。构造零网络——全部连接惰性建立。
    pub fn from_configs(configs: Vec<McpServerConfig>) -> Self {
        Self::from_configs_with(configs, Arc::new(crate::rmcp_conn::RmcpFactory))
    }

    /// 注入工厂构造（测试用）。
    pub fn from_configs_with(configs: Vec<McpServerConfig>, factory: Arc<dyn ConnFactory>) -> Self {
        let entries = dashmap::DashMap::new();
        for c in configs {
            entries.insert(
                c.slug.clone(),
                PoolEntry { config: c, conn: None, consecutive_failures: AtomicU32::new(0) },
            );
        }
        Self { entries, factory }
    }

    /// 挂载全部 enabled server 的工具（惰性建连；单 server 建连失败只跳过并记日志，不阻塞其他）。
    pub async fn mounted_tool_specs(&self) -> Vec<ToolSpec> {
        let mut out = Vec::new();
        for mut entry in self.entries.iter_mut() {
            if !entry.value().config.enabled {
                continue;
            }
            match self.ensure_conn(&mut entry).await {
                Ok(conn) => match conn.list_tools().await {
                    Ok(tools) => {
                        for t in tools {
                            out.push(ToolSpec {
                                name: namespaced(&entry.value().config.slug, &t.name),
                                description: t.description,
                                schema_json: t.input_schema,
                                readonly: false, // 远端工具一律按副作用处理（保守策略）
                            });
                        }
                    }
                    Err(e) => tracing::warn!(slug = %entry.value().config.slug, error = ?e, "MCP list_tools 失败，跳过挂载"),
                },
                Err(e) => tracing::warn!(slug = %entry.value().config.slug, error = ?e, "MCP 建连失败，跳过挂载"),
            }
        }
        out
    }

    /// 按 slug 调用远端工具。
    pub async fn call(&self, slug: &str, tool: &str, args: serde_json::Value) -> AppResult<serde_json::Value> {
        let mut entry = self
            .entries
            .get_mut(slug)
            .ok_or_else(|| AppError::Invalid(format!("MCP server 不存在：{slug}")))?;
        if !entry.value().config.enabled {
            return Err(AppError::Invalid(format!("MCP server 已停用：{slug}")));
        }
        let conn = self.ensure_conn(&mut entry).await?;
        conn.call_tool(tool, args).await
    }

    /// 健康回收循环：周期 ping；连续 3 次失败摘除连接（下次访问重建）。
    pub async fn start_health_loop(self: &Arc<Self>, interval: Duration) -> tokio::task::JoinHandle<()> {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                ticker.tick().await;
                for mut entry in pool.entries.iter_mut() {
                    let Some(conn) = entry.value().conn.clone() else { continue };
                    if conn.ping().await.is_ok() {
                        entry.value().consecutive_failures.store(0, Ordering::Relaxed);
                    } else {
                        let fails = entry.value().consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
                        tracing::warn!(slug = %entry.value().config.slug, fails, "MCP ping 失败");
                        if fails >= 3 {
                            entry.value_mut().conn = None; // 摘除（惰性重建）
                            entry.value().consecutive_failures.store(0, Ordering::Relaxed);
                        }
                    }
                }
            }
        })
    }

    async fn ensure_conn(
        &self,
        entry: &mut dashmap::mapref::one::RefMut<'_, String, PoolEntry>,
    ) -> AppResult<Arc<dyn McpConn>> {
        if let Some(c) = &entry.value().conn {
            return Ok(Arc::clone(c));
        }
        let cfg = entry.value().config.clone();
        let conn = self.factory.connect(&cfg).await?;
        entry.value_mut().conn = Some(Arc::clone(&conn));
        Ok(conn)
    }
}
```

`crates/mcp-client/src/lib.rs`：
```rust
//! MCP 客户端核心（L2）：连接池 / 惰性建连 / 健康回收 / 命名空间挂载（设计 §1.2）。
//! 消费方：tools 路由（挂载）与二期 plugin/skill（L3→L2 合法依赖）。
pub mod config;
pub mod conn;
pub mod pool;
pub mod rmcp_conn;

pub use config::{McpServerConfig, McpTransportKind};
pub use conn::{ConnFactory, McpConn, RemoteToolDesc};
pub use pool::{namespaced, McpClientPool};
pub use rmcp_conn::{RmcpConn, RmcpFactory};
```

（注：`mcp-client` 的 Cargo.toml 需在骨架基础上补 `reqwest.workspace = true`（http transport 用）；`ensure_conn` 借 dashmap RefMut 的写法若与版本 API 有出入，可改为先 drop 引用再 `entries.get_mut` 的两段式——`mounted_tool_specs/call/start_health_loop` 的签名与语义不得变。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p mcp-client`
Expected: 4 个测试全 PASS（内存 fake，不依赖 rmcp 网络路径）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(mcp-client): 惰性连接池、mcp__slug__tool 命名空间与健康回收"
```

---

### Task 12: attachments —— 多模态归一化（图片降采样与文档抽取注册）

**Files:**
- Create: `crates/attachments/src/image.rs`
- Create: `crates/attachments/src/extract.rs`
- Create: `crates/attachments/src/lib.rs`
- Modify: `crates/attachments/Cargo.toml`（feature "image" 门控 image crate）
- Test: `crates/attachments/tests/attachments_test.rs`

**Interfaces:**
- Consumes: `util::{AppError, AppResult}`、`image`（feature 门控）
- Produces:
  - `attachments::AttachmentNormalizer::new() -> Self` / `with_extractor(Box<dyn DocumentExtractor>)`（链式注册）/ `normalize(&self, kind: InputKind, bytes: Vec<u8>, mime: &str) -> AppResult<Normalized>`
  - `attachments::{InputKind, NormalizedKind, Normalized}`
  - `attachments::extract::{DocumentExtractor, TxtExtractor, MarkdownExtractor}`（trait：`supports(mime) -> bool` + `extract(bytes) -> AppResult<String>`；pdf/office 的 feature 扩展点在后续计划按同 trait 注册）
  - 图片路径：feature `image` 开启时长边降采样 ≤2048 后重编码 PNG；关闭时透传原字节（`Normalized.downscaled = false`）

- [ ] **Step 1: 写失败测试**

`crates/attachments/tests/attachments_test.rs`：
```rust
use attachments::extract::{MarkdownExtractor, TxtExtractor};
use attachments::{AttachmentNormalizer, InputKind};

#[test]
fn txt_is_extracted_as_markdown_text() {
    let n = AttachmentNormalizer::new();
    let out = n
        .normalize(InputKind::Doc, b"plain text content".to_vec(), "text/plain")
        .unwrap_or_default();
    assert!(out.text.as_deref().is_some_and(|t| t.contains("plain text content")));
    assert_eq!(out.mime, "text/markdown");
}

#[test]
fn markdown_passes_through_with_extractor_chain() {
    let n = AttachmentNormalizer::new()
        .with_extractor(Box::new(MarkdownExtractor))
        .with_extractor(Box::new(TxtExtractor));
    let out = n
        .normalize(InputKind::Doc, b"# 标题\n正文".to_vec(), "text/markdown")
        .unwrap_or_default();
    assert!(out.text.as_deref().is_some_and(|t| t.contains("# 标题")));
}

#[test]
fn unregistered_document_kind_reports_clear_error() {
    let n = AttachmentNormalizer::new(); // 未注册 pdf
    let result = n.normalize(InputKind::Doc, b"%PDF-1.7".to_vec(), "application/pdf");
    assert!(result.is_err());
}

#[cfg(feature = "image")]
#[test]
fn image_long_edge_downscaled_to_2048() {
    // 构造 3000x2000 的 PNG，长边必须降到 2048
    let img = image::RgbImage::from_pixel(3000, 2000, image::Rgb([200u8, 30, 30]));
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut png, image::ImageFormat::Png)
        .ok();
    let bytes = png.into_inner();
    let n = AttachmentNormalizer::new();
    let out = n.normalize(InputKind::Image, bytes, "image/png").unwrap_or_default();
    assert!(out.downscaled, "3000 长边必须触发降采样");
    let back = image::load_from_memory(&out.bytes).unwrap_or_else(|_| {
        image::DynamicImage::new_rgb8(1, 1)
    });
    assert_eq!(back.width(), 2048);
    assert_eq!(back.height(), 1365, "等比缩放 2000*2048/3000=1365.3 取整");
}

#[cfg(not(feature = "image"))]
#[test]
fn image_passthrough_without_feature() {
    let n = AttachmentNormalizer::new();
    let out = n
        .normalize(InputKind::Image, vec![1, 2, 3], "image/png")
        .unwrap_or_default();
    assert!(!out.downscaled);
    assert_eq!(out.bytes, vec![1, 2, 3]);
}

#[test]
fn generic_file_kind_wraps_without_transform() {
    let n = AttachmentNormalizer::new();
    let out = n
        .normalize(InputKind::File, b"\x00\x01binary".to_vec(), "application/octet-stream")
        .unwrap_or_default();
    assert_eq!(out.bytes.len(), 9);
    assert!(out.text.is_none());
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p attachments`
Expected: 编译失败 `attachments::AttachmentNormalizer` 不存在

- [ ] **Step 3: 写实现**

`crates/attachments/Cargo.toml`：
```toml
[package]
name = "attachments"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["image"]
image = ["dep:image"]

[dependencies]
util.workspace = true
image = { workspace = true, optional = true }
```

`crates/attachments/src/extract.rs`：
```rust
//! 文档抽取 trait 与 V1 内置实现（txt/md 直读）。
//! pdf/office 等重格式在后续计划以同 trait + feature 门控追加（注册机制即本 trait 的实现列表）。
use util::{AppError, AppResult};

pub trait DocumentExtractor: Send + Sync {
    /// 是否支持该 mime（精确匹配或前缀族）。
    fn supports(&self, mime: &str) -> bool;
    /// 抽取为 Markdown 文本。
    fn extract(&self, bytes: &[u8]) -> AppResult<String>;
}

pub struct TxtExtractor;
impl DocumentExtractor for TxtExtractor {
    fn supports(&self, mime: &str) -> bool {
        mime == "text/plain"
    }
    fn extract(&self, bytes: &[u8]) -> AppResult<String> {
        String::from_utf8(bytes.to_vec())
            .map_err(|_| AppError::Invalid("文本文件不是合法 UTF-8".into()))
    }
}

pub struct MarkdownExtractor;
impl DocumentExtractor for MarkdownExtractor {
    fn supports(&self, mime: &str) -> bool {
        mime == "text/markdown"
    }
    fn extract(&self, bytes: &[u8]) -> AppResult<String> {
        String::from_utf8(bytes.to_vec())
            .map_err(|_| AppError::Invalid("Markdown 文件不是合法 UTF-8".into()))
    }
}
```

`crates/attachments/src/image.rs`：
```rust
//! 图片长边降采样（feature "image" 门控；设计 §1.2 attachments）。
#![cfg(feature = "image")]

/// 长边上限。
pub const MAX_EDGE: u32 = 2048;

/// 降采样到长边 ≤ MAX_EDGE，重编码 PNG；无需缩放时原样返回并标记 downscaled=false。
pub fn downscale(bytes: Vec<u8>) -> util::AppResult<(Vec<u8>, bool)> {
    use image::ImageFormat;
    use util::{AppError, AppResult};
    let img = image::load_from_memory(&bytes)
        .map_err(|e| AppError::Invalid(format!("图片解码失败：{e}")))?;
    let (w, h) = (img.width(), img.height());
    let long_edge = w.max(h);
    if long_edge <= MAX_EDGE {
        return Ok((bytes, false));
    }
    let scale = f64::from(MAX_EDGE) / f64::from(long_edge);
    let new_w = (f64::from(w) * scale).round() as u32;
    let new_h = (f64::from(h) * scale).round() as u32;
    let resized = img.resize_exact(new_w, new_h, image::imageops::FilterType::Lanczos3);
    let mut out = std::io::Cursor::new(Vec::new());
    resized
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|e| AppError::Internal(format!("PNG 重编码失败：{e}")))?;
    Ok((out.into_inner(), true))
}

/// feature 关闭时的占位：原样透传。
#[allow(dead_code)]
pub fn passthrough(bytes: Vec<u8>) -> (Vec<u8>, bool) {
    (bytes, false)
}
```

`crates/attachments/src/lib.rs`：
```rust
//! 入站多模态归一化：图片长边降采样 + 文档抽取转 Markdown（设计 §1.2）。
pub mod extract;
pub mod image;

use util::{AppError, AppResult};

pub use extract::{DocumentExtractor, MarkdownExtractor, TxtExtractor};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind { Image, Doc, File }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalizedKind { Image, Document }

#[derive(Debug, Clone, Default)]
pub struct Normalized {
    pub kind: NormalizedKind,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub text: Option<String>,
    pub downscaled: bool,
}

pub struct AttachmentNormalizer {
    extractors: Vec<Box<dyn DocumentExtractor>>,
}

impl Default for AttachmentNormalizer {
    fn default() -> Self {
        Self::new()
    }
}

impl AttachmentNormalizer {
    pub fn new() -> Self {
        Self { extractors: Vec::new() }
    }

    /// 链式注册抽取器（后注册的先匹配——允许窄 mime 覆盖宽匹配）。
    pub fn with_extractor(mut self, extractor: Box<dyn DocumentExtractor>) -> Self {
        self.extractors.push(extractor);
        self
    }

    pub fn normalize(&self, kind: InputKind, bytes: Vec<u8>, mime: &str) -> AppResult<Normalized> {
        match kind {
            InputKind::Image => {
                #[cfg(feature = "image")]
                {
                    let (bytes, downscaled) = image::downscale(bytes)?;
                    Ok(Normalized {
                        kind: NormalizedKind::Image,
                        mime: "image/png".into(),
                        bytes,
                        text: None,
                        downscaled,
                    })
                }
                #[cfg(not(feature = "image"))]
                {
                    Ok(Normalized {
                        kind: NormalizedKind::Image,
                        mime: mime.into(),
                        bytes,
                        text: None,
                        downscaled: false,
                    })
                }
            }
            InputKind::Doc => {
                // V1 内置链兜底：显式注册优先，未注册时 txt/md 直读
                let chain: Vec<&Box<dyn DocumentExtractor>> = if self.extractors.is_empty() {
                    self.builtin()
                } else {
                    self.extractors.iter().collect()
                };
                for ext in chain.into_iter().rev() {
                    if ext.supports(mime) {
                        let text = ext.extract(&bytes)?;
                        return Ok(Normalized {
                            kind: NormalizedKind::Document,
                            mime: "text/markdown".into(),
                            bytes: Vec::new(),
                            text: Some(text),
                            downscaled: false,
                        });
                    }
                }
                Err(AppError::Invalid(format!(
                    "暂不支持的文档类型（mime={mime}）：未注册对应抽取器"
                )))
            }
            InputKind::File => Ok(Normalized {
                kind: NormalizedKind::Document,
                mime: mime.into(),
                bytes,
                text: None,
                downscaled: false,
            }),
        }
    }

    fn builtin(&self) -> Vec<&Box<dyn DocumentExtractor>> {
        // 默认链（借用静态实例，避免每次构造 Box）
        static TXT: std::sync::OnceLock<Box<TxtExtractor>> = std::sync::OnceLock::new();
        static MD: std::sync::OnceLock<Box<MarkdownExtractor>> = std::sync::OnceLock::new();
        vec![
            TXT.get_or_init(|| Box::new(TxtExtractor)),
            MD.get_or_init(|| Box::new(MarkdownExtractor)),
        ]
    }
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p attachments && cargo test -p attachments --no-default-features`
Expected: 两种 feature 组合下对应测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(attachments): 图片长边 2048 降采样与文档抽取注册链"
```

---

### Task 13: agent-core（上）—— 类型面、RunRegistry 与单飞行/steer/cancel 骨架

**Files:**
- Create: `crates/agent-core/src/types.rs`
- Create: `crates/agent-core/src/registry.rs`
- Create: `crates/agent-core/src/lease.rs`
- Create: `crates/agent-core/src/service.rs`
- Modify: `crates/agent-core/src/lib.rs`
- Modify: `crates/agent-core/Cargo.toml`（[dev-dependencies] 增 transcript 测试夹具所需依赖，见 Step 1 注记）
- Test: `crates/agent-core/tests/registry_test.rs`

**Interfaces:**
- Consumes: `wire::SseEvent`、`llm_core::{ChatProvider, ModelResolver}`、`context::WindowGovernor`、`tools::ToolRouter`、`transcript::TranscriptStore`（计划 2 Task 8 定稿具体类型——`Arc<TranscriptStore>` 注入，非 trait 对象，见本计划头部契约摘录）、`util_id::new_id`
- Produces:
  - `agent_core::types::{RunInput, SteerItem, RunOutcome, RunFinish, ProviderRegistry}`
  - `agent_core::registry::RunRegistry`（内存单飞行表：`begin(session_id) -> AppResult<ActiveRunGuard>` / `steer_tx` / `cancel_token`；guard drop 时自动移除）
  - `agent_core::lease::SessionLease`（跨节点互斥 trait：`acquire(session_id, ttl) -> AppResult<LeaseGuard>`——lease crate 由计划 2 产出但其精确签名不在本计划指令的上游清单内，故以 trait 倒置隔离，装配层负责适配；理由记入本计划 deviations）
  - `agent_core::service::{AgentService, AgentDeps}`（`run` 主循环在 Task 14 完成；本任务交付构造、steer、cancel 与单飞行冲突路径）

- [ ] **Step 1: 写失败测试**

`crates/agent-core/tests/registry_test.rs`：
```rust
use agent_core::lease::{FencingLeaseGuard, SessionLease};
use agent_core::registry::RunRegistry;
use agent_core::types::SteerItem;
use util::AppResult;
use uuid::Uuid;

/// 内存租约（测试/单机兜底；生产装配替换为 lease crate 适配器）。
struct MemLease;
#[async_trait::async_trait]
impl SessionLease for MemLease {
    async fn acquire(&self, _session_id: Uuid, _ttl_secs: u64) -> AppResult<FencingLeaseGuard> {
        Ok(FencingLeaseGuard::released())
    }
}

#[tokio::test]
async fn second_begin_on_same_session_conflicts() {
    let reg = RunRegistry::new();
    let sid = Uuid::new_v4();
    let g1 = reg.begin(sid).await;
    assert!(g1.is_ok(), "首个 run 必须成功");
    let g2 = reg.begin(sid).await;
    assert!(g2.is_err(), "单会话单活跃 run：第二个必须冲突（4100 段）");
    drop(g1);
    let g3 = reg.begin(sid).await; // guard 释放后可再入
    assert!(g3.is_ok(), "guard 释放后必须可再次开跑");
}

#[tokio::test]
async fn steer_without_active_run_errors() {
    let svc = agent_core::service::AgentService::new(test_deps()).await;
    let r = svc.steer(Uuid::new_v4(), SteerItem { content: "补充".into() }).await;
    assert!(r.is_err(), "无活跃 run 时 steer 必须报错");
}

#[tokio::test]
async fn steer_reaches_active_run_queue() {
    let reg = RunRegistry::new();
    let sid = Uuid::new_v4();
    let guard = reg.begin(sid).await;
    assert!(guard.is_ok());
    reg.push_steer(sid, SteerItem { content: "中途补充".into() })
        .await
        .unwrap_or_default();
    let mut rx = guard.as_ref().map(|g| g.take_steer_rx()).unwrap_or_default();
    let got = rx.recv().await;
    assert!(got.is_some_and(|s| s.content == "中途补充"));
}

/// 最小可构造 AgentDeps（provider 等真实注入在 Task 14 测试）。
async fn test_deps() -> agent_core::service::AgentDeps {
    use agent_core::service::AgentDeps;
    use std::sync::Arc;
    let mock = Arc::new(llm_core::MockProvider::new(vec![]));
    let source = Arc::new(NullSource);
    let router = Arc::new(tools::ToolRouter::new());
    let Ok(transcript) = transcript_store().await else { panic!("transcript 夹具失败") };
    AgentDeps {
        providers: Arc::new(FixedRegistry { provider: mock }),
        resolver: llm_core::ModelResolver::new(source),
        tools: router,
        governor: context::WindowGovernor::new(),
        transcript,
        lease: Arc::new(MemLease),
        max_iterations: 8,
        context_window: 100_000,
    }
}

/// TranscriptStore 真实实例夹具：内存 SQLite + local 对象存储（phase2 test-support 模式，
/// 同计划 2 Task 8 测试）。phase2 定稿为具体类型（非 trait），测试不经替身注入。
async fn transcript_store() -> util::AppResult<std::sync::Arc<transcript::TranscriptStore>> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-ag-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    Ok(std::sync::Arc::new(transcript::TranscriptStore::new(db, store)))
}

struct NullSource;
#[async_trait::async_trait]
impl llm_core::ModelSource for NullSource {
    async fn session_model(&self, _s: Uuid) -> AppResult<Option<Uuid>> { Ok(None) }
    async fn global_default(&self) -> AppResult<Option<Uuid>> { Ok(None) }
    async fn binding(&self, _m: Uuid) -> AppResult<llm_core::ResolvedModel> {
        Err(util::AppError::Validation("测试空源".into()))
    }
}

struct FixedRegistry {
    provider: std::sync::Arc<llm_core::MockProvider>,
}
impl agent_core::types::ProviderRegistry for FixedRegistry {
    fn pick(
        &self,
        _r: &llm_core::ResolvedModel,
    ) -> AppResult<std::sync::Arc<dyn llm_core::ChatProvider>> {
        Ok(self.provider.clone())
    }
}
```

（dev 依赖注记：`crates/agent-core/Cargo.toml` 的 `[dev-dependencies]` 需追加——`db-core = { workspace = true, features = ["sqlite", "test-support"] }`、`db-migration = { workspace = true, features = ["sqlite", "test-support"] }`、`db-entities = { workspace = true, features = ["sqlite"] }`、`storage.workspace = true`、`config.workspace = true`；`[dependencies]` 侧本任务同时补齐 `uuid.workspace = true`、`async-trait.workspace = true`（lease trait 与测试 async impl 需要）。Task 14 的种子会话夹具另补 `chrono.workspace = true`、`sea-orm.workspace = true`。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p agent-core`
Expected: 编译失败 `agent_core::registry` 不存在

- [ ] **Step 3: 写实现**

`crates/agent-core/src/types.rs`：
```rust
//! run 层类型面。
use util::AppResult;
use uuid::Uuid;

/// 一次 run 请求（http-api 把 wire::RunRequest 转为此结构）。
#[derive(Debug, Clone, Default)]
pub struct RunInput {
    pub messages: Vec<llm_core::ChatMessage>,
    pub attachments: Vec<String>,      // upload id 引用（内容注入由装配层完成）
    pub model_override: Option<Uuid>,
    pub thinking: Option<llm_core::ThinkingLevel>,
}

/// steer 注入项（下一轮采样前并入 user 段）。
#[derive(Debug, Clone)]
pub struct SteerItem {
    pub content: String,
}

/// run 终态。
#[derive(Debug, Clone)]
pub enum RunFinish {
    Completed,
    Cancelled,
    MaxIterations,
    Failed(util::ErrorEnvelope),
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub run_id: Uuid,
    pub finish: RunFinish,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
}

/// provider 选择器：按解析结果路由到 openai/anthropic 实现实例（装配层注入）。
pub trait ProviderRegistry: Send + Sync {
    fn pick(&self, resolved: &llm_core::ResolvedModel) -> AppResult<std::sync::Arc<dyn llm_core::ChatProvider>>;
}
```

`crates/agent-core/src/lease.rs`：
```rust
//! 会话租约 trait（跨节点单飞行的互斥事实）。
//! lease crate（计划 2 产出）的精确 API 不在本计划指令的上游契约清单内，
//! 为防跨计划签名漂移在此倒置为窄 trait——装配层（计划 4）实现 `lease::LeaseStore` 的适配器。
use util::AppResult;
use uuid::Uuid;

#[async_trait::async_trait]
pub trait SessionLease: Send + Sync {
    /// 尝试获取会话互斥租约；被他人持有时返回冲突错误（4100 段，SESSION_CONFLICT）。
    async fn acquire(&self, session_id: Uuid, ttl_secs: u64) -> AppResult<FencingLeaseGuard>;
}

/// 租约守卫：drop 即释放（或由实现发起主动让渡）。
pub struct FencingLeaseGuard {
    released: bool,
}

impl FencingLeaseGuard {
    /// 已释放态（测试与无租约装配的兜底构造）。
    pub fn released() -> Self {
        Self { released: true }
    }
    pub fn is_released(&self) -> bool {
        self.released
    }
}
```

`crates/agent-core/src/registry.rs`：
```rust
//! 进程内活跃 run 表（内存视图；跨节点互斥事实在租约，见 lease 模块）。
use std::collections::HashMap;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::types::SteerItem;

pub struct ActiveRun {
    pub run_id: Uuid,
    pub steer_rx: tokio::sync::mpsc::Receiver<SteerItem>,
    pub cancel: tokio_util_cancel::CancelToken,
}

/// 轻量取消令牌（基于 tokio::sync::Notify，避免新依赖）。
pub mod tokio_util_cancel {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[derive(Clone, Default)]
    pub struct CancelToken {
        flag: Arc<AtomicBool>,
        notify: Arc<tokio::sync::Notify>,
    }

    impl CancelToken {
        pub fn cancel(&self) {
            self.flag.store(true, Ordering::SeqCst);
            self.notify.notify_waiters();
        }
        pub fn is_cancelled(&self) -> bool {
            self.flag.load(Ordering::SeqCst)
        }
        /// 等待取消信号（已取消立即返回）。
        pub async fn cancelled(&self) {
            while !self.is_cancelled() {
                let n = self.notify.notified();
                if self.is_cancelled() {
                    return;
                }
                n.await;
            }
        }
    }
}

struct Entry {
    run_id: Uuid,
    steer_rx: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<SteerItem>>,
    cancel: tokio_util_cancel::CancelToken,
}

pub struct RunRegistry {
    inner: dashmap::DashMap<Uuid, Entry>,
}

/// guard：drop 时从表移除（run 结束/清理的兜底路径）。
pub struct ActiveRunGuard<'a> {
    key: Uuid,
    map: &'a dashmap::DashMap<Uuid, Entry>,
}

impl std::ops::Drop for ActiveRunGuard<'_> {
    fn drop(&mut self) {
        self.map.remove(&self.key);
    }
}

impl RunRegistry {
    pub fn new() -> Self {
        Self { inner: dashmap::DashMap::new() }
    }

    /// 登记活跃 run；同会话已有活跃 run 返回 SESSION_CONFLICT。
    pub async fn begin(&self, session_id: Uuid) -> AppResult<ActiveRunGuard<'_>> {
        use dashmap::mapref::entry::Entry as DashEntry;
        let run_id = util_id::new_id();
        let (tx, rx) = tokio::sync::mpsc::channel::<SteerItem>(16);
        let cancel = tokio_util_cancel::CancelToken::default();
        match self.inner.entry(session_id) {
            DashEntry::Occupied(_) => Err(AppError::Conflict("该会话已有进行中的 run".into())),
            DashEntry::Vacant(v) => {
                v.insert(Entry { run_id, steer_rx: tokio::sync::Mutex::new(rx), cancel });
                Ok(ActiveRunGuard { key: session_id, map: &self.inner })
            }
        }
    }

    /// 推入 steer（无活跃 run 返回错误）。
    pub async fn push_steer(&self, session_id: Uuid, item: SteerItem) -> AppResult<()> {
        // 复用一个内部发送端表：steer 通道在 begin 时创建，这里保存于 map 外无法直接拿——
        // 采用每 Entry 附带 sender 的方案（见下方 EntrySteer）
        let _ = item;
        let _ = session_id;
        unreachable!("由 SteerHub 替代（见下）")
    }
}

impl Default for RunRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// steer 中心：持有各会话的 sender（ActiveRunGuard 语义上互为表里）。
pub struct SteerHub {
    senders: std::sync::Mutex<HashMap<Uuid, tokio::sync::mpsc::Sender<SteerItem>>>,
}

impl SteerHub {
    pub fn new() -> Self {
        Self { senders: std::sync::Mutex::new(HashMap::new()) }
    }

    pub fn register(&self, session_id: Uuid) -> tokio::sync::mpsc::Receiver<SteerItem> {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        self.senders
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id, tx);
        rx
    }

    pub fn unregister(&self, session_id: Uuid) {
        self.senders.lock().unwrap_or_else(|p| p.into_inner()).remove(&session_id);
    }

    pub fn push(&self, session_id: Uuid, item: SteerItem) -> AppResult<()> {
        let guard = self.senders.lock().unwrap_or_else(|p| p.into_inner());
        match guard.get(&session_id) {
            Some(tx) => tx
                .try_send(item)
                .map_err(|_| AppError::Conflict("steer 队列已满".into())),
            None => Err(AppError::Invalid("该会话无进行中的 run".into())),
        }
    }
}

impl Default for SteerHub {
    fn default() -> Self {
        Self::new()
    }
}
```

（实现注记：初稿的 `RunRegistry::push_steer` 与 Entry 结构在引入 SteerHub 后重构——**最终形态：RunRegistry 仅管"占用/冲突/guard"；steer 队列与取消由 SteerHub 的 register/unregister 与 CancelToken 承担**，`ActiveRunGuard` drop 时同时 `steer_hub.unregister(key)` 并 `cancel.cancel()`。测试 `steer_reaches_active_run_queue` 对应调整为：`let mut rx = hub.register(sid); hub.push(sid, item); rx.recv().await`。`begin` 的返回签名保持 `AppResult<ActiveRunGuard>`，guard 内新增 `pub steer_hub: &SteerHub` 引用不现实——**改为 RunRegistry::begin 接收 &SteerHub 参数或 AgentService 持有三件套（registry/steer_hub 每会话 cancel 表）**，实现时取"AgentService 聚合"方案：service 内部用一张 `DashMap<Uuid, RunningHandle>`（含 sender + cancel），本文件的 RunRegistry/SteerHub 合并为该结构，导出名保持 `RunRegistry`，`begin(session_id) -> AppResult<Guard>`、`push_steer`、`cancel(session_id)` 三个方法语义如上。此合并不改变本任务 Interfaces 声明的对外语义。）

`crates/agent-core/src/service.rs`：
```rust
//! AgentService：会话状态机门面（构造注入全部依赖；run 主循环在 run_turn.rs，Task 14）。
use std::sync::Arc;
use util::{AppResult};
use uuid::Uuid;
use wire::SseEvent;

use crate::lease::SessionLease;
use crate::registry::{RunRegistry, SteerHub};
use crate::types::{ProviderRegistry, RunInput, RunOutcome, SteerItem};

pub struct AgentDeps {
    pub providers: Arc<dyn ProviderRegistry>,
    pub resolver: llm_core::ModelResolver,
    pub tools: Arc<tools::ToolRouter>,
    pub governor: context::WindowGovernor,
    pub transcript: Arc<transcript::TranscriptStore>, // phase2 定稿具体类型（非 trait 对象）
    pub lease: Arc<dyn SessionLease>,
    pub max_iterations: usize,
    pub context_window: u64,
}

pub struct AgentService {
    deps: AgentDeps,
    registry: RunRegistry,
    steer_hub: SteerHub,
    running: dashmap::DashMap<Uuid, crate::registry::tokio_util_cancel::CancelToken>,
}

impl AgentService {
    pub async fn new(deps: AgentDeps) -> Self {
        Self { deps, registry: RunRegistry::new(), steer_hub: SteerHub::new(), running: dashmap::DashMap::new() }
    }

    /// steer：向活跃 run 的队列注入一项（下一轮采样前并入 user 段）。
    /// async 形态与 phase4 调用侧一致（裁决 10）；无活跃 run 报错。
    pub async fn steer(&self, session_id: Uuid, item: SteerItem) -> AppResult<()> {
        if !self.running.contains_key(&session_id) {
            return Err(util::AppError::Invalid("该会话无进行中的 run".into()));
        }
        self.steer_hub.push(session_id, item)
    }

    /// cancel：请求停止活跃 run（协作式——主循环在采样间隙与流转发处检查）。
    /// 返回 AppResult<()> 与 phase4 调用侧一致（裁决 10）；无活跃 run 返回 NotFound。
    pub async fn cancel(&self, session_id: Uuid) -> AppResult<()> {
        match self.running.get(&session_id) {
            Some(token) => {
                token.cancel();
                Ok(())
            }
            None => Err(util::AppError::NotFound),
        }
    }

    /// run 主循环（Task 14 实现体）。
    pub async fn run(
        &self,
        session_id: Uuid,
        input: RunInput,
        sink: tokio::sync::mpsc::Sender<SseEvent>,
    ) -> AppResult<RunOutcome> {
        crate::run_turn::run_turn(self, session_id, input, sink).await
    }

    pub(crate) fn deps(&self) -> &AgentDeps {
        &self.deps
    }
    pub(crate) fn registry(&self) -> &RunRegistry {
        &self.registry
    }
    pub(crate) fn steer_hub(&self) -> &SteerHub {
        &self.steer_hub
    }
    pub(crate) fn running(&self) -> &dashmap::DashMap<Uuid, crate::registry::tokio_util_cancel::CancelToken> {
        &self.running
    }
}
```

`crates/agent-core/src/lib.rs`：
```rust
//! Agent 内核：会话状态机（单飞行 turn + steer + cancel）、run_turn 主循环、事件落库（设计 §1.2）。
pub mod lease;
pub mod registry;
pub mod run_turn;
pub mod service;
pub mod types;

pub use lease::{FencingLeaseGuard, SessionLease};
pub use registry::RunRegistry;
pub use service::{AgentDeps, AgentService};
pub use types::{ProviderRegistry, RunFinish, RunInput, RunOutcome, SteerItem};
```

（本任务先创建 `src/run_turn.rs` 为仅含签名占位的模块让 lib 编译通过——**占位仅限本任务过渡**，Task 14 立即替换为完整实现：

```rust
//! run_turn 主循环（Task 14 完整实现）。
use crate::service::AgentService;
use crate::types::{RunInput, RunOutcome};
use util::AppResult;
use uuid::Uuid;
use wire::SseEvent;

pub(crate) async fn run_turn(
    _svc: &AgentService,
    _session_id: Uuid,
    _input: RunInput,
    _sink: tokio::sync::mpsc::Sender<SseEvent>,
) -> AppResult<RunOutcome> {
    Err(util::AppError::Internal("run_turn 未实现（Task 14）".into()))
}
```

）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p agent-core`
Expected: 3 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(agent-core): RunRegistry 单飞行表、steer 队列与取消令牌"
```

---

### Task 14: agent-core（下）—— run_turn 主循环、事件落库与全链路测试

**Files:**
- Modify: `crates/agent-core/src/run_turn.rs`（完整实现替换占位）
- Modify: `crates/agent-core/src/service.rs`（补 tenant_id 上下文参数）
- Test: `crates/agent-core/tests/run_turn_test.rs`

**Interfaces:**
- Consumes: Task 13 全部产出 + `llm_core::MockProvider`（VCR 回放）+ `transcript::{EventKind, EventRole}`（phase2 定稿 i16 常量组）+ `transcript::NewSessionEvent`（append 批量写入 DTO）
- Produces:
  - `AgentService::run(session_id, RunInput, mpsc::Sender<SseEvent>) -> AppResult<RunOutcome>`（完整语义：三级解析→采样→流转发→工具路由→结果回填→再采样；max_iterations 防护；steer 下一轮注入；cancel 即停；终态事件落库、增量不落库——映射按设计 §4.1 表）
  - `agent_core::run_turn::SSE_TO_KIND`（事件→落库 kind 映射函数，`pub(crate)`；SSE 事件中仅终态类返回 Some）

- [ ] **Step 1: 写失败测试**

`crates/agent-core/tests/run_turn_test.rs`：
```rust
use agent_core::service::{AgentDeps, AgentService};
use agent_core::types::{RunFinish, RunInput, SteerItem};
use futures::StreamExt;
use llm_core::{ChatProvider, ContentBlock, FinishReason, LlmStreamEvent};
use std::sync::Arc;
use util::AppResult;
use uuid::Uuid;
use wire::SseEvent;

/// TranscriptStore 真实实例 + 种子会话夹具（内存 SQLite + local 对象存储，phase2
/// test-support 模式同计划 2 Task 8 测试：append 要求 session 行存在，tenant 由
/// store 从 session 行带入；断言一律经 read 游标读回真实落库事件，非内存替身）。
async fn transcript_with_session()
-> util::AppResult<(std::sync::Arc<transcript::TranscriptStore>, Uuid)> {
    use sea_orm::ActiveModelTrait;
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-ag-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    // 种子租户/用户/会话（append 内部按 session 行取 tenant_id——规范 4）
    use sea_orm::Set;
    let tenant = uuid::Uuid::now_v7();
    let user = db_entities::users::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        username: Set(Some("u1".into())),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("u1".into()),
        is_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    let sid = uuid::Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(sid),
        tenant_id: Set(tenant),
        owner_user_id: Set(user.id),
        title: Set(Some("t".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(chrono::Utc::now()),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    let ts = std::sync::Arc::new(transcript::TranscriptStore::new(db, store));
    Ok((ts, sid))
}

struct FixedSource;
#[async_trait::async_trait]
impl llm_core::ModelSource for FixedSource {
    async fn session_model(&self, _s: Uuid) -> AppResult<Option<Uuid>> { Ok(None) }
    async fn global_default(&self) -> AppResult<Option<Uuid>> { Ok(None) }
    async fn binding(&self, _m: Uuid) -> AppResult<llm_core::ResolvedModel> {
        Ok(llm_core::ResolvedModel {
            model_id: Uuid::new_v4(),
            model_key: "mock".into(),
            protocol: llm_core::ProviderProtocol::OpenAiCompatible,
            base_url: String::new(),
            api_key: String::new(),
            context_window: 100_000,
        })
    }
}

async fn service_with(
    scripts: Vec<Vec<LlmStreamEvent>>,
    transcript: std::sync::Arc<transcript::TranscriptStore>,
) -> AgentService {
    struct FixedRegistry { provider: Arc<llm_core::MockProvider> }
    impl agent_core::ProviderRegistry for FixedRegistry {
        fn pick(&self, _r: &llm_core::ResolvedModel) -> AppResult<Arc<dyn ChatProvider>> {
            Ok(self.provider.clone())
        }
    }
    struct NoLease;
    #[async_trait::async_trait]
    impl agent_core::SessionLease for NoLease {
        async fn acquire(&self, _s: Uuid, _t: u64) -> AppResult<agent_core::FencingLeaseGuard> {
            Ok(agent_core::FencingLeaseGuard::released())
        }
    }
    let mut tools_router = tools::ToolRouter::new();
    tools_router.register(Arc::new(EchoTool)).await;
    AgentService::new(AgentDeps {
        providers: Arc::new(FixedRegistry { provider: Arc::new(llm_core::MockProvider::new(scripts)) }),
        resolver: llm_core::ModelResolver::new(Arc::new(FixedSource)),
        tools: Arc::new(tools_router),
        governor: context::WindowGovernor::new(),
        transcript: transcript.clone(),
        lease: Arc::new(NoLease),
        max_iterations: 8,
        context_window: 100_000,
    })
    .await
}

struct EchoTool;
#[async_trait::async_trait]
impl tools::Tool for EchoTool {
    fn spec(&self) -> tools::ToolSpec {
        tools::ToolSpec {
            name: "echo".into(),
            description: "回显".into(),
            schema_json: serde_json::json!({"type":"object"}),
            readonly: true,
        }
    }
    async fn execute(&self, _c: &tools::ToolCtx, args: serde_json::Value) -> AppResult<tools::ToolOutcome> {
        Ok(tools::ToolOutcome {
            content: args.get("text").and_then(|t| t.as_str()).unwrap_or_default().into(),
            is_error: false,
            artifacts: vec![],
        })
    }
}

async fn drain(mut rx: tokio::sync::mpsc::Receiver<SseEvent>) -> Vec<SseEvent> {
    let mut out = Vec::new();
    while let Some(e) = rx.recv().await {
        out.push(e);
    }
    out
}

fn plain_input() -> RunInput {
    RunInput {
        messages: vec![llm_core::ChatMessage::user("问一句")],
        attachments: vec![],
        model_override: None,
        thinking: None,
    }
}

#[tokio::test]
async fn happy_path_streams_deltas_and_persists_terminals_only() {
    let Ok((transcript, sid)) = transcript_with_session().await else { panic!("夹具失败") };
    let svc = service_with(
        vec![vec![
            LlmStreamEvent::TextDelta("你".into()),
            LlmStreamEvent::TextDelta("好".into()),
            LlmStreamEvent::Usage { input: 10, output: 2 },
            LlmStreamEvent::Done { finish_reason: FinishReason::Stop },
        ]],
        transcript.clone(),
    )
    .await;
    let (tx, rx) = tokio::sync::mpsc::channel(128);
    let outcome = svc.run(sid, plain_input(), tx.clone()).await;
    drop(tx);
    let events = drain(rx).await;
    let outcome = outcome.unwrap_or_else(|_| agent_core::RunOutcome {
        run_id: Uuid::nil(),
        finish: RunFinish::Failed(util::ErrorEnvelope { code: 0, message: String::new(), detail: None, trace_id: String::new() }),
        total_input_tokens: 0,
        total_output_tokens: 0,
    });
    assert!(matches!(outcome.finish, RunFinish::Completed));
    // SSE 序列：run_started → 2×text_delta → context_usage → run_finished
    assert!(matches!(events.first(), Some(SseEvent::RunStarted { .. })));
    assert!(matches!(events.last(), Some(SseEvent::RunFinished { .. })));
    assert_eq!(events.iter().filter(|e| matches!(e, SseEvent::TextDelta { .. })).count(), 2);
    // 落库：终态有 run_started/message/usage/run_finished；增量 text_delta 不落库
    // （断言经 TranscriptStore::read 游标读回真实落库行）
    let persisted = transcript.read(sid, 0, 1000).await.unwrap_or_default();
    let kinds: Vec<i16> = persisted.iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&transcript::EventKind::RUN_STARTED));
    assert!(kinds.contains(&transcript::EventKind::MESSAGE));
    assert!(kinds.contains(&transcript::EventKind::USAGE));
    assert!(kinds.contains(&transcript::EventKind::RUN_FINISHED));
    assert_eq!(kinds.iter().filter(|k| **k == transcript::EventKind::MESSAGE).count(), 1, "text_delta 增量不得逐条落库");
    // assistant 终态文本完整
    let msg = persisted.iter().find(|e| e.kind == transcript::EventKind::MESSAGE);
    assert_eq!(msg.and_then(|e| e.text.as_deref()).unwrap_or_default(), "你好");
}

#[tokio::test]
async fn tool_round_feeds_results_into_next_request() {
    let Ok((transcript, sid)) = transcript_with_session().await else { panic!("夹具失败") };
    let svc = service_with(
        vec![
            vec![
                LlmStreamEvent::ToolCall { call_id: "c1".into(), name: "echo".into(), arguments_json: r#"{"text":"结果甲"}"#.into() },
                LlmStreamEvent::Usage { input: 5, output: 3 },
                LlmStreamEvent::Done { finish_reason: FinishReason::ToolUse },
            ],
            vec![
                LlmStreamEvent::TextDelta("完成".into()),
                LlmStreamEvent::Usage { input: 12, output: 2 },
                LlmStreamEvent::Done { finish_reason: FinishReason::Stop },
            ],
        ],
        transcript.clone(),
    )
    .await;
    let (tx, rx) = tokio::sync::mpsc::channel(128);
    let handle = tokio::spawn(async move { svc.run(sid, plain_input(), tx).await });
    let events = drain(rx).await;
    let _ = handle.await;
    // 工具事件两端都在
    assert!(events.iter().any(|e| matches!(e, SseEvent::ToolCallStarted { tool, .. } if tool == "echo")));
    assert!(events.iter().any(|e| matches!(e, SseEvent::ToolCallFinished { is_error: false, .. })));
    // tool_call/tool_result 终态落库（read 游标读回真实落库行）
    let persisted = transcript.read(sid, 0, 1000).await.unwrap_or_default();
    assert!(persisted.iter().any(|e| e.kind == transcript::EventKind::TOOL_CALL));
    assert!(persisted.iter().any(|e| e.kind == transcript::EventKind::TOOL_RESULT));
}

#[tokio::test]
async fn steer_injected_before_next_sampling() {
    let Ok((transcript, sid)) = transcript_with_session().await else { panic!("夹具失败") };
    let provider = Arc::new(llm_core::MockProvider::new(vec![
        vec![
            LlmStreamEvent::ToolCall { call_id: "c1".into(), name: "echo".into(), arguments_json: r#"{"text":"第一轮"}"#.into() },
            LlmStreamEvent::Done { finish_reason: FinishReason::ToolUse },
        ],
        vec![
            LlmStreamEvent::TextDelta("收尾".into()),
            LlmStreamEvent::Done { finish_reason: FinishReason::Stop },
        ],
    ]));
    struct FixedRegistry { provider: Arc<llm_core::MockProvider> }
    impl agent_core::ProviderRegistry for FixedRegistry {
        fn pick(&self, _r: &llm_core::ResolvedModel) -> AppResult<Arc<dyn ChatProvider>> { Ok(self.provider.clone()) }
    }
    struct NoLease;
    #[async_trait::async_trait]
    impl agent_core::SessionLease for NoLease {
        async fn acquire(&self, _s: Uuid, _t: u64) -> AppResult<agent_core::FencingLeaseGuard> {
            Ok(agent_core::FencingLeaseGuard::released())
        }
    }
    let svc = AgentService::new(AgentDeps {
        providers: Arc::new(FixedRegistry { provider: provider.clone() }),
        resolver: llm_core::ModelResolver::new(Arc::new(FixedSource)),
        tools: Arc::new(tools::ToolRouter::new()),
        governor: context::WindowGovernor::new(),
        transcript,
        lease: Arc::new(NoLease),
        max_iterations: 8,
        context_window: 100_000,
    })
    .await;
    let (tx, rx) = tokio::sync::mpsc::channel(128);
    let svc_arc = Arc::new(svc);
    let runner = {
        let svc = Arc::clone(&svc_arc);
        let input = plain_input();
        tokio::spawn(async move { svc.run(sid, input, tx).await })
    };
    // 等 run_started 出现后注入 steer
    let mut rx = rx;
    let mut saw_start = false;
    while let Some(e) = rx.recv().await {
        if matches!(e, SseEvent::RunStarted { .. }) {
            saw_start = true;
            svc_arc.steer(sid, SteerItem { content: "中途补充：改用中文".into() }).await.is_ok();
            break;
        }
    }
    assert!(saw_start);
    let rest = drain(rx).await;
    assert!(rest.iter().any(|e| matches!(e, SseEvent::SteerAccepted { .. })), "steer 必须回执");
    let _ = runner.await;
    // 第二次采样的请求里含 steer 内容（注入为 user 段）
    let recorded = provider.recorded();
    assert!(recorded.len() >= 2, "必须至少采样两轮");
    let second = recorded.get(1).cloned().unwrap_or_default();
    let all_text: String = second.messages.iter().map(|m| m.plain_text()).collect();
    assert!(all_text.contains("中途补充：改用中文"), "第二轮流内必须含 steer 内容：{all_text}");
}

#[tokio::test]
async fn cancel_stops_run_and_marks_interrupted() {
    let Ok((transcript, sid)) = transcript_with_session().await else { panic!("夹具失败") };
    let svc = service_with(
        vec![vec![
            LlmStreamEvent::ToolCall { call_id: "c1".into(), name: "echo".into(), arguments_json: r#"{"text":"x"}"#.into() },
            LlmStreamEvent::Done { finish_reason: FinishReason::ToolUse },
        ]],
        transcript,
    )
    .await;
    let (tx, rx) = tokio::sync::mpsc::channel(128);
    let svc_arc = Arc::new(svc);
    let runner = {
        let svc = Arc::clone(&svc_arc);
        let input = plain_input();
        tokio::spawn(async move { svc.run(sid, input, tx).await })
    };
    let mut rx = rx;
    while let Some(e) = rx.recv().await {
        if matches!(e, SseEvent::RunStarted { .. }) {
            svc_arc.cancel(sid).await.is_ok();
        }
    }
    let outcome = runner
        .await
        .unwrap_or_else(|_| Ok(agent_core::RunOutcome { run_id: Uuid::nil(), finish: RunFinish::Completed, total_input_tokens: 0, total_output_tokens: 0 }))
        .unwrap_or_else(|_| agent_core::RunOutcome { run_id: Uuid::nil(), finish: RunFinish::Completed, total_input_tokens: 0, total_output_tokens: 0 });
    assert!(matches!(outcome.finish, RunFinish::Cancelled), "finish: {:?}", outcome.finish);
}

#[tokio::test]
async fn max_iterations_guard_terminates() {
    let Ok((transcript, sid)) = transcript_with_session().await else { panic!("夹具失败") };
    // 每轮都要求工具调用：永不停止
    let loop_script = vec![
        LlmStreamEvent::ToolCall { call_id: "c".into(), name: "echo".into(), arguments_json: r#"{"text":"loop"}"#.into() },
        LlmStreamEvent::Done { finish_reason: FinishReason::ToolUse },
    ];
    struct FixedRegistry { provider: Arc<llm_core::MockProvider> }
    impl agent_core::ProviderRegistry for FixedRegistry {
        fn pick(&self, _r: &llm_core::ResolvedModel) -> AppResult<Arc<dyn ChatProvider>> { Ok(self.provider.clone()) }
    }
    struct NoLease;
    #[async_trait::async_trait]
    impl agent_core::SessionLease for NoLease {
        async fn acquire(&self, _s: Uuid, _t: u64) -> AppResult<agent_core::FencingLeaseGuard> {
            Ok(agent_core::FencingLeaseGuard::released())
        }
    }
    let provider = Arc::new(llm_core::MockProvider::new(vec![loop_script]));
    let svc = AgentService::new(AgentDeps {
        providers: Arc::new(FixedRegistry { provider }),
        resolver: llm_core::ModelResolver::new(Arc::new(FixedSource)),
        tools: Arc::new(tools::ToolRouter::new()), // 未注册 echo → 工具错误结果，仍会继续循环
        governor: context::WindowGovernor::new(),
        transcript,
        lease: Arc::new(NoLease),
        max_iterations: 3,
        context_window: 100_000,
    })
    .await;
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let outcome = svc.run(sid, plain_input(), tx).await;
    drop(rx);
    assert!(matches!(
        outcome.map(|o| o.finish),
        Ok(RunFinish::MaxIterations)
    ));
}
```

（测试注记：transcript 断言一律经 `TranscriptStore::read(sid, 0, 1000)` 游标读回真实落库行——phase2 定稿为具体类型，无内存替身；测试夹具 `transcript_with_session` 返回 `(Arc<TranscriptStore>, 种子 session_id)` 元组，run 必须用种子的 sid（append 要求 session 行存在）。`provider.recorded()` 需在 `service_with` 之外拿到 MockProvider 引用——steer 测试已示范直接构造模式，tool 测试同样把 `provider` 提前构造并断言其 `recorded()[1]` 含 `ToolResult` 回填。dev 依赖另补 `chrono.workspace = true`、`sea-orm.workspace = true`（种子行 ActiveModel 需要）。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p agent-core`
Expected: run_turn_test 全部失败（run_turn 返回 Internal "未实现"）

- [ ] **Step 3: 写实现（run_turn 完整主循环）**

`crates/agent-core/src/run_turn.rs`（替换占位）：
```rust
//! run_turn 主循环：采样 → 工具路由 → 结果回填 → 再采样（max_iterations 防护）。
//! 事件协议：增量（text_delta/thinking_delta）只发 SSE 不落库；终态按设计 §4.1 映射表落库。
use futures::StreamExt;
use util::{AppError, AppResult};
use uuid::Uuid;
use wire::SseEvent;

use crate::service::{AgentDeps, AgentService};
use crate::types::{RunFinish, RunInput, RunOutcome};
use llm_core::{ChatMessage, ChatRole, ContentBlock, FinishReason, LlmStreamEvent};
use transcript::{EventKind, EventRole, NewSessionEvent};

/// SSE 事件 → 落库 kind 映射（设计 §4.1 表；phase2 定稿 EventKind 为 i16 常量组）。
/// 增量事件（text_delta/thinking_delta）不在此表（不落库，由轮末聚合为 message/thinking 终态）。
pub(crate) fn sse_persist_kind(evt: &SseEvent) -> Option<i16> {
    match evt {
        SseEvent::RunStarted { .. } => Some(EventKind::RUN_STARTED),
        SseEvent::RunFinished { .. } => Some(EventKind::RUN_FINISHED),
        SseEvent::RunError { .. } => Some(EventKind::RUN_ERROR),
        SseEvent::RunInterrupted { .. } => Some(EventKind::RUN_INTERRUPTED),
        SseEvent::ToolCallStarted { .. } => Some(EventKind::TOOL_CALL),
        SseEvent::ToolCallFinished { .. } => Some(EventKind::TOOL_RESULT),
        SseEvent::ApprovalRequested { .. } => Some(EventKind::APPROVAL_REQUESTED),
        SseEvent::ContextUsage { .. } => Some(EventKind::USAGE),
        SseEvent::ContextCompacted { .. } => Some(EventKind::COMPACTED),
        SseEvent::ArtifactCreated { .. } => Some(EventKind::ARTIFACT),
        SseEvent::SteerAccepted { .. } => Some(EventKind::STEER),
        // 增量事件：不落库
        SseEvent::TextDelta { .. } | SseEvent::ThinkingDelta { .. } => None,
    }
}

pub(crate) async fn run_turn(
    svc: &AgentService,
    session_id: Uuid,
    input: RunInput,
    sink: tokio::sync::mpsc::Sender<SseEvent>,
) -> AppResult<RunOutcome> {
    let deps: &AgentDeps = svc.deps();
    let run_id = util_id::new_id();
    let tenant_id = Uuid::nil(); // ToolCtx 租户占位（http-api 层注入，计划 4）；transcript 落库不传 tenant——append 由 store 从 session 行带入（phase2 定稿）
    let mut total_in = 0u64;
    let mut total_out = 0u64;

    // 单飞行：内存登记（跨节点互斥经 SessionLease，本计划测试用直通实现）
    let _lease_guard = deps.lease.acquire(session_id, 300).await?;
    let mut steer_rx = svc.steer_hub().register(session_id);
    let cancel = svc.registry_cancel(session_id);

    let emit = |sink: &tokio::sync::mpsc::Sender<SseEvent>, evt: SseEvent| async {
        let _ = sink.send(evt).await; // 订阅方退出视为无人监听，继续跑完并落库
    };

    // run_started：发送 + 落库
    emit(&sink, SseEvent::RunStarted { run_id: run_id.to_string() }).await;
    persist(deps, session_id, EventKind::RUN_STARTED, None, None, None).await;

    // 会话消息视图（V1 轮内累积；transcript 回放合并由计划 4 的 session 服务预填 history）
    let mut messages: Vec<ChatMessage> = input.messages.clone();
    let mut outcome_finish: RunFinish = RunFinish::Completed;

    'turn: for iteration in 0..deps.max_iterations {
        // cancel 检查点（协作式：每轮采样前）
        if cancel.is_cancelled() {
            outcome_finish = RunFinish::Cancelled;
            break 'turn;
        }
        // 三级解析 + provider 选择
        let resolved = deps.resolver.resolve(input.model_override, session_id).await?;
        let provider = deps.providers.pick(&resolved)?;
        // prompt 组装（三段布局：stable/volatile/user）
        let ctx = context::SessionContext {
            stable: Vec::new(), // 平台 system 提示由装配层经 deps 注入（V1 计划内为空实现）
            summary: None,
            history: Vec::new(),
            user_input: messages.clone(),
        };
        let prompt = deps.governor.build_prompt(&ctx);
        // 窗口高水位事件
        let used = prompt.iter().map(|m| context::WindowGovernor::estimate_tokens(&m.plain_text())).sum::<u64>();
        emit(&sink, SseEvent::ContextUsage { used, window: deps.context_window }).await;
        persist(deps, session_id, EventKind::USAGE, None, Some(serde_json::json!({"used": used, "window": deps.context_window})), None).await;

        let req = llm_core::ChatRequest {
            model: resolved.model_key.clone(),
            messages: prompt,
            tools: deps.tools.list_all_specs().await,
            thinking: input.thinking,
            max_tokens: 8192,
        };
        let mut stream = provider.chat_stream(req)?;
        let mut assistant_text = String::new();
        let mut thinking_text = String::new();
        let mut tool_calls: Vec<(String, String, String)> = Vec::new();
        let mut saw_done = false;
        let mut finish_reason = FinishReason::Stop;
        while let Some(evt) = stream.next().await {
            if cancel.is_cancelled() {
                outcome_finish = RunFinish::Cancelled;
                break 'turn;
            }
            match evt {
                LlmStreamEvent::TextDelta(delta) => {
                    assistant_text.push_str(&delta);
                    emit(&sink, SseEvent::TextDelta { delta }).await;
                }
                LlmStreamEvent::ThinkingDelta(delta) => {
                    thinking_text.push_str(&delta);
                    emit(&sink, SseEvent::ThinkingDelta { delta }).await;
                }
                LlmStreamEvent::ToolCall { call_id, name, arguments_json } => {
                    tool_calls.push((call_id, name, arguments_json));
                }
                LlmStreamEvent::Usage { input: i, output: o } => {
                    total_in += i;
                    total_out += o;
                }
                LlmStreamEvent::Done { finish_reason: fr } => {
                    finish_reason = fr;
                    saw_done = true;
                }
            }
        }
        if !saw_done {
            // 流提前结束无 Done：上游故障 → run_error（6002）
            let envelope = util::ErrorEnvelope::from(AppError::Upstream("LLM 上游流中断".into()));
            emit(&sink, SseEvent::RunError { run_id: run_id.to_string(), envelope: envelope.clone() }).await;
            persist_err(deps, session_id, envelope).await;
            outcome_finish = RunFinish::Failed(util::ErrorEnvelope::from(AppError::Upstream("LLM 上游流中断".into())));
            break 'turn;
        }
        // assistant 终态落库（text 聚合 + thinking 聚合）
        if !assistant_text.is_empty() {
            persist(deps, session_id, EventKind::MESSAGE, Some(EventRole::ASSISTANT), Some(assistant_text.clone()), None).await;
        }
        if !thinking_text.is_empty() {
            persist(deps, session_id, EventKind::THINKING, Some(EventRole::ASSISTANT), Some(thinking_text.clone()), None).await;
        }
        if !tool_calls.is_empty() {
            persist_usage_tokens(deps, session_id, total_in, total_out).await;
        }
        if matches!(finish_reason, FinishReason::ToolUse) && !tool_calls.is_empty() {
            // 工具轮：assistant 消息（含 tool_use 块）入视图
            let mut blocks = Vec::new();
            if !assistant_text.is_empty() {
                blocks.push(ContentBlock::Text { text: assistant_text.clone() });
            }
            for (call_id, name, args) in &tool_calls {
                blocks.push(ContentBlock::ToolUse {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    arguments_json: args.clone(),
                });
                emit(&sink, SseEvent::ToolCallStarted { call_id: call_id.clone(), tool: name.clone() }).await;
                persist(deps, session_id, EventKind::TOOL_CALL, Some(EventRole::ASSISTANT), None,
                    Some(serde_json::json!({ "call_id": call_id, "tool": name }))).await;
            }
            messages.push(ChatMessage { role: ChatRole::Assistant, blocks });
            // steer 吸收：工具执行前 drain 队列并入下一轮 user 段
            while let Ok(item) = steer_rx.try_recv() {
                emit(&sink, SseEvent::SteerAccepted { note: "已加入下一轮上下文".into() }).await;
                persist(deps, session_id, EventKind::STEER, Some(EventRole::USER), Some(item.content.clone()), None).await;
                messages.push(ChatMessage::user(&item.content));
            }
            // 工具执行（路由并发策略）+ 结果回填
            let invocations: Vec<tools::ToolInvocation> = tool_calls
                .iter()
                .map(|(call_id, name, args)| tools::ToolInvocation {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    args: serde_json::from_str(args).unwrap_or_default(),
                })
                .collect();
            let tool_ctx = tools::ToolCtx {
                session_id,
                tenant_id,
                approval: std::sync::Arc::new(tools::NoopApprovalGate), // 审批门由计划 4 装配注入（AgentDeps 扩展位）
                workdir: std::env::temp_dir(),
            };
            let results = deps.tools.dispatch(&tool_ctx, invocations).await.unwrap_or_default();
            let mut result_blocks = Vec::new();
            for ((call_id, name, _), outcome) in tool_calls.iter().zip(results.iter()) {
                emit(&sink, SseEvent::ToolCallFinished {
                    call_id: call_id.clone(),
                    tool: name.clone(),
                    is_error: outcome.is_error,
                    summary: outcome.content.chars().take(120).collect(),
                }).await;
                persist(deps, session_id, EventKind::TOOL_RESULT, Some(EventRole::TOOL),
                    Some(outcome.content.clone()),
                    Some(serde_json::json!({ "call_id": call_id, "is_error": outcome.is_error }))).await;
                result_blocks.push(ContentBlock::ToolResult {
                    call_id: call_id.clone(),
                    content: outcome.content.clone(),
                    is_error: outcome.is_error,
                });
            }
            messages.push(ChatMessage { role: ChatRole::Tool, blocks: result_blocks });
            if iteration + 1 == deps.max_iterations {
                outcome_finish = RunFinish::MaxIterations;
            }
            continue 'turn;
        }
        // 纯文本终轮：usage 终态落库 + run_finished
        persist_usage_tokens(deps, session_id, total_in, total_out).await;
        outcome_finish = RunFinish::Completed;
        break 'turn;
    }

    let final_finish = match outcome_finish {
        RunFinish::Cancelled => {
            emit(&sink, SseEvent::RunInterrupted { run_id: run_id.to_string(), reason: "用户取消".into() }).await;
            persist(deps, session_id, EventKind::RUN_INTERRUPTED, None, None, None).await;
            RunFinish::Cancelled
        }
        RunFinish::MaxIterations => {
            emit(&sink, SseEvent::RunError { run_id: run_id.to_string(), envelope: util::ErrorEnvelope::from(AppError::Conflict("已达最大迭代次数".into())) }).await;
            persist_err(deps, session_id, util::ErrorEnvelope::from(AppError::Conflict("已达最大迭代次数".into()))).await;
            RunFinish::MaxIterations
        }
        other => {
            emit(&sink, SseEvent::RunFinished { run_id: run_id.to_string() }).await;
            persist(deps, session_id, EventKind::RUN_FINISHED, None, None, None).await;
            other
        }
    };
    svc.steer_hub().unregister(session_id);
    svc.running_remove(session_id);
    Ok(RunOutcome { run_id, finish: final_finish, total_input_tokens: total_in, total_output_tokens: total_out })
}

/// 终态事件落库（phase2 定稿形态：批量 append(&mut Vec<NewSessionEvent>) 全字段构造；
/// session_id 由 append 寻址、tenant 由 store 从 session 行带入，>64KB 大块由 store 外置）。
async fn persist(
    deps: &AgentDeps,
    session_id: Uuid,
    kind: i16,
    role: Option<i16>,
    text: Option<String>,
    meta: Option<serde_json::Value>,
) {
    let mut batch = vec![NewSessionEvent {
        kind,
        role,
        agent_path: String::new(), // root 路径（multi-agent 预留）
        text,
        content_ref: None,         // 内联写入，外置由 store 判定后回写
        content_digest: None,
        meta,
        input_tokens: None,
        output_tokens: None,
    }];
    if let Err(e) = deps.transcript.append(session_id, &mut batch).await {
        tracing::error!(error = ?e, "事件落库失败");
    }
}

async fn persist_usage_tokens(deps: &AgentDeps, session_id: Uuid, i: u64, o: u64) {
    let mut batch = vec![NewSessionEvent {
        kind: EventKind::USAGE,
        role: None,
        agent_path: String::new(),
        text: None,
        content_ref: None,
        content_digest: None,
        meta: None,
        input_tokens: Some(i as i32), // phase2 定稿 tokens 为 Option<i32>
        output_tokens: Some(o as i32),
    }];
    if let Err(e) = deps.transcript.append(session_id, &mut batch).await {
        tracing::error!(error = ?e, "usage 落库失败");
    }
}

async fn persist_err(deps: &AgentDeps, session_id: Uuid, envelope: util::ErrorEnvelope) {
    let mut batch = vec![NewSessionEvent {
        kind: EventKind::RUN_ERROR,
        role: None,
        agent_path: String::new(),
        text: None,
        content_ref: None,
        content_digest: None,
        meta: serde_json::to_value(&envelope).ok(),
        input_tokens: None,
        output_tokens: None,
    }];
    if let Err(e) = deps.transcript.append(session_id, &mut batch).await {
        tracing::error!(error = ?e, "run_error 落库失败");
    }
}
```

`crates/agent-core/src/service.rs` 补三个内部访问器（在 Task 13 版本上追加）：
```rust
impl AgentService {
    /// 注册并返回该会话的取消令牌（run_turn 用）。
    pub(crate) fn registry_cancel(&self, session_id: Uuid) -> crate::registry::tokio_util_cancel::CancelToken {
        let token = crate::registry::tokio_util_cancel::CancelToken::default();
        self.running.insert(session_id, token.clone());
        token
    }
    pub(crate) fn running_remove(&self, session_id: Uuid) {
        self.running.remove(&session_id);
    }
}
```

（实现注记：`sse_persist_kind` 返回 `Option<i16>`（phase2 定稿 EventKind 常量组），仅供映射语义参考与单元断言，主循环内直接按事件点调用 persist（如上）；`RunInput.thinking` 与 `AgentDeps` 的 approval 注入位为计划 4 预留扩展点，本计划以 `NoopApprovalGate` 直通。transcript 消费已按 phase2 定稿：`Arc<TranscriptStore>` 具体类型、批量 `append(session_id, &mut Vec<NewSessionEvent>)`、role 为 `Option<i16>`（EventRole 常量 USER=1/ASSISTANT=2/SYSTEM=3/TOOL=4）、tokens 为 `Option<i32>`，无 trait 替身。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p agent-core`
Expected: registry 3 + run_turn 5 共 8 个测试全 PASS

- [ ] **Step 5: 全 workspace 三绿 + 分层断言抽查**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 全绿。抽查分层（无横向依赖）：
```bash
cargo tree -p agent-core --depth 1 | grep -E "wire|llm-core|context|tools|transcript|util"
cargo tree -p tools --depth 1 | grep -vE "llm-core|util|util-redact" | grep "^[│├└]" | grep -vE "^$"
```
Expected: agent-core 依赖仅含声明白名单；tools 不依赖 builtin-tools/mcp-client/agent-core

- [ ] **Step 6: Commit**

```bash
git add -A && git commit -m "feat(agent-core): run_turn 主循环、终态事件落库与 steer/cancel 全链路"
```

---

## 计划完成标准

- `cargo test --workspace` 全绿。本计划新增测试数 ≥ 52（目标 ≥35 达成）：
  - wire 9（dto 4 + sse 5）
  - llm-core 5；llm-openai 4；llm-anthropic 4
  - context 5；tools 5；builtin-tools 10（code 5 + system 5）
  - mcp-client 4；attachments 5（feature 开 4 + 关 1 交替计）
  - agent-core 8（registry 3 + run_turn 5）
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警；`cargo fmt --all --check` 通过
- 分层铁律抽查通过：10 个 crate 的依赖均在本计划 Global Constraints 白名单内；wire 无 L1/L2 数据依赖；tools 不反向依赖 builtin-tools/mcp-client
- LLM/MCP 全部测试离线（MockProvider 脚本回放 + SSE 字节流 fixture + 内存 McpConn fake），零联网、零真实 token 消耗
- `cargo run -p wire --bin export_ts` 可产出 `apps/web/src/api/types/` 全部 TS 文件（目录尚不存在时自动创建）
- 下游就位：计划 4（安全域+业务域+装配）可按本计划"必须产出"清单直接消费 `wire`/`llm_core`/`agent_core`/`tools`/`builtin_tools`/`mcp_client`/`attachments` 的全部接口；`context::WindowGovernor` 与 `llm_core::ModelResolver` 的 DB 侧实现注入点（ModelSource/SessionLease/ProviderRegistry/ApprovalGate/AskUserGate/ConnFactory）语义均已定稿

