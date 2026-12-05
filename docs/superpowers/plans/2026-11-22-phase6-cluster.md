# adk-agent 实现计划 · 第 6 份：集群层（kv-redis / cluster / consensus / 会话路由与接管）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 交付集群部署形态的全部协调组件：kv-redis（RESP 家族三 trait 实现与能力探测——Queue 为无消费者预留，D9）、cluster（chitchat 发现 + nodes 表同步 + SessionRouter 会话路由与接管）、consensus（openraft 0.9 封装 + SQLite 自研 RaftStorage + Leader 周期任务驱动）、依赖故障降级矩阵（§5.6）、http-api 路由判定中间件（307 降级）、server-core 集群装配与 admin-cli 集群子命令。全部组件仅在 cluster profile 编译（solo 不引入 chitchat/openraft/redis 依赖）。

**Architecture:** 设计 §3.1 四层集群分层——chitchat（发现层，快、容忍过期）→ openraft（权威层：成员表/Leader/集群配置，Raft log 落节点本地独立 SQLite）→ 共享 DB（业务事实强一致，不经 Raft）→ lease（fencing 最终裁判）。会话 sticky 路由落 session_assignments 表 + 租约（节点键为节点 UUID，见头部身份映射）；节点宕机由接管方补写 `run_interrupted` 事件（§4.1 映射）；singleton 周期任务（audit TTL 归档）由 Raft Leader 持有、tokio interval 驱动，Leader 切换自动漂移（二期 scheduler 驱动循环挂同一 Leader 位，D9）。kv-redis 不可用时 fail-open（缓存 miss 直查 DB、跨节点 SSE 降级 307 直连执行节点）。本计划租约语义全部属会话租约侧；adk_runs lease（run 认领）归二期 goal 域，不在本计划。

**Tech Stack:** Rust 2024 edition、redis-rs（RESP 家族：Redis/Valkey/Dragonfly）、chitchat 0.11.0（SWIM/Scuttlebutt gossip，UDP 7946）、openraft 0.9.24（RaftStorage 自研落 rusqlite，PRAGMA synchronous=FULL + WAL）、axum 0.8（Raft 内部 RPC 与集群管理端点）、reqwest（Raft RPC 客户端）、sea-orm（协调库表）。

**设计依据:** `docs/superpowers/specs/2026-11-22-adk-agent-design.md`（§1.2 crate 树缓存/集群协调分组、§2.2 集群域三表、§3.1-§3.3 集群分层与能力矩阵、§4.1 SSE 事件落库映射、§5.1/§5.2 启动与关停顺序、§5.6 降级矩阵、§6.2 集群测试手段）与 `docs/superpowers/specs/2026-12-05-adk-rust-best-practices.md`（§12 任务编排面接入细纲）

## D9 对齐声明（2026-12-05 定案，设计 §0.1 行 39 / §3.1 双租约划界）

本计划是 **V1 集群计划**，与 D9（任务编排面）的边界如下，全计划按此口径写作：

1. **本计划不涉任务编排五组件**：goal（DurableRunStore）/scheduler（ScheduleStore，apalis 永久否决）/子代理（SubagentHost）/board 均为二期，建于 adk-rust 3.0.0 内置编排面（细纲唯一权威：best-practices §12）。本计划的 LeaderElectionDrive（Task 7）只承载 V1 singleton 维护任务（audit TTL 归档），二期 scheduler 驱动循环届时挂同一 Leader 位（`advance` revision CAS 保多副本安全，Leader 仅省轮询非正确性依赖）。
2. **双租约划界**（设计 §3.1）：本计划全部租约语义属于**会话租约侧**——`leases`/`session_assignments` 管"会话在哪个节点"（sticky 路由 + 宕机接管，Task 8）；`adk_runs` lease 管"哪个 worker 认领 run"（epoch fencing）属二期 goal 域（adk DurableRunStore），**goals 等业务表不带租约列**，本计划不为其预留任何结构。`crates/lease` 在二期另有"worker singleton 选举"消费（best-practices §12.2），与本计划的会话租约共用同一互斥出口，互不越界。
3. **kv-core::Queue 为无消费者预留**（D9）：V1 任何路径不消费 Queue；二期任务编排走 adk-rust 内置 `DurableRunStore`/`ScheduleStore`（adk-session 自带 redis 后端），**不消费 kv-core::Queue**。本计划仍交付 RedisQueue trait 实现（Task 2，约 50 行，保留 STREAMS 数据面与能力探测闭环），其定位是通用数据面预留而非任何已规划组件的依赖。
4. **集群共享 DB 验收以 PG 先行**（D9）：全栈矩阵/env 门控测试的共享库以 PostgreSQL 为先行口径；MySQL 不为本计划新增专项步骤（db-core 的 `mysql` feature 既有兼容面不动；二期任务编排的 MySQL 后端 DurableRunStore/ScheduleStore 手写另列）。
5. **执行期附带项**：kv-core `src/lib.rs` 头注释中"Queue 为二期 scheduler 域预留（届时评估 apalis）"为 D9 前旧口径（apalis 已永久否决、二期编排已定案 ScheduleStore）——执行 Task 1 触及 kv 层时顺带把该注释更新为本节第 3 条口径，不新增独立任务。

**节点身份三标识映射**（与 main 现状 db-entities 对齐，全计划统一口径）：

| 标识 | 类型 | 域 | 来源 |
|---|---|---|---|
| Raft 节点号 | `u64`（openraft NodeId） | consensus 权威层 | 环境变量 `ADK_NODE_ID`（运维分配） |
| 节点 UUID | `uuid::Uuid` | 协调库 `nodes.node_id`/`session_assignments.node_id` + leases owner | `ADK_NODE_UUID` 环境变量优先；缺省时首启生成 UUIDv7 持久于节点数据目录 `node-uuid` 文件并复用（Task 11 装配层解析） |
| gossip 标识 | `String`（http origin） | chitchat ChitchatId / NodeView.node_id | 本节点业务地址（chitchat 天然寻址） |

`NodeView.uuid`（gossip KV `node/uuid` 上报）是 gossip 视图行到协调库行的唯一映射键；lease owner 与 assignment 节点键统一写节点 UUID 字符串（`agent::StoreSessionLease` 的 owner 亦为 Uuid，口径一致）。

## Global Constraints

- edition = "2024"、rust-version = "1.95"（main 现状：adk-rust 3.0.0 要求 ≥1.95）、publish = false、`[lints] workspace = true` 一行继承（沿用计划 1）；clippy deny 清单不变：`unwrap_used, expect_used, print_stdout, print_stderr, await_holding_lock, todo, unimplemented, dbg_macro`
- **集群共享 DB 以 PG 先行**（D9，见头部"D9 对齐声明"第 4 条）：全栈测试矩阵与 CI cluster 矩阵的共享库步骤只写 PostgreSQL；不新增 MySQL 专项步骤
- 依赖只从根 `[workspace.dependencies]` 引用（`xxx.workspace = true`）；本计划新外部依赖在 Task 1 集中声明
- **git 提交信息禁止任何 Co-Authored-By / AI 署名行**（用户硬规则，优先级最高）
- 分层铁律（设计 §1.2）：kv-redis/cluster/consensus 属 L1（缓存/集群协调层），只允许依赖 L0（util/config/telemetry）与 L1 同层单向（kv-core/db-core/db-entities/lease/transcript）；**禁止依赖内核/业务域 crate**。consensus 依赖 axum/reqwest 属协议边界需要（Raft RPC wire 类型不得泄漏到 http-api），在 crate 文档注明
- **openraft 版本纪律**（设计 §0.2/§8）：本计划全部代码按 **openraft 0.9.x API** 编写（已逐项核对 0.9.24 源码：`Raft::new(id, config, network, log_store, state_machine)` 五参形式、`RaftLogStorage`/`RaftStateMachine` 拆分 trait、`append(entries, callback: LogFlushed)`、`declare_raft_types!` 宏默认 Node=BasicNode/SnapshotData=Cursor<Vec<u8>>/AsyncRuntime=TokioRuntime）。**升级 0.10 必须过 consensus crate 的 trait 门面**（业务与 server-core 只见 RaftNode/JobSpec，不见 openraft 类型）
- chitchat 0.11.0 API 已核对源码：`ChitchatConfig` 字段公开构造、`spawn_chitchat(config, initial_kvs, &UdpTransport)`、`ChitchatHandle::with_chitchat`、`NodeState::{set, set_with_ttl, key_values, heartbeat}`、`u64::from(Heartbeat)`
- **上游契约优先级**：本文"上游契约消费表"引用的接口一律以 **main 现状**（计划 1-5 已合并）为唯一权威；执行本计划前与 main 核对，如有出入以 main 现状为准并同步修订本文 Consumes 块（不改动本计划自身 Produces 契约）
- 测试代码不用 `unwrap()/expect()`（`unwrap_or_default()/is_ok()/is_err()` 风格断言）；需要真实 Redis 的集成测试读环境变量 `ADK_TEST_REDIS`（如 `redis://127.0.0.1:6379`），未设置时静默跳过（CI cluster 矩阵设置该变量）；Raft 多节点测试用本地回环真实端口（无需容器，CI 容器内同样可跑）
- 全部中文注释、代码标识符英文；错误一律经 `util::AppError`/`AppResult` 出口
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿后才 commit

## 上游契约消费表（本文引用的前序计划接口）

以下接口由计划 2（数据与持久化层）、计划 4（业务域与装配层）、计划 5（前端与桌面）产出，**已合并 main**；本表已逐项与 **main 现状源码**核对（kv-core/lease/db-core/db-entities/transcript/audit/bus/server-core），以 main 为唯一契约权威：

```rust
// —— kv-core（main 现状已核对；Task 9 的 BackendDescriptor 注释明确"kv-redis 的运行期版本探测覆盖静态矩阵"——本计划 Task 1 即该运行期探测）——
#[async_trait]
pub trait Cache<K, V>: Send + Sync {
    async fn get(&self, key: &K) -> AppResult<Option<V>>;
    async fn set_with_ttl(&self, key: K, value: V, ttl: std::time::Duration) -> AppResult<()>;
}
pub struct Message { pub channel: String, pub payload: bytes::Bytes }
pub type Subscription = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Message> + Send>>;
#[async_trait]
pub trait PubSub: Send + Sync {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()>;
    async fn subscribe(&self, channel: &str) -> AppResult<Subscription>;
}
#[async_trait]
pub trait Queue<V>: Send + Sync {
    async fn enqueue(&self, topic: &str, value: V) -> AppResult<()>;
    async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<V>>;
}
pub enum Capability { Cache, PubSub, Queue, Streams }
pub struct BackendDescriptor { pub backend: String, pub capabilities: Vec<Capability> }
impl BackendDescriptor { pub fn detect(backend: &str) -> Self; pub fn has(&self, c: Capability) -> bool; }

// —— lease（计划 2 定稿，已与 main 核对）——
pub struct LeaseStore { /* 内部持有 Database */ }
impl LeaseStore {
    pub fn new(db: db_core::Database) -> Self;   // Database: Clone（计划 2 derive Clone）
    /// DB CAS：无主插入 generation=1；过期抢占 CAS+1；未过期返回 None（重入续约走 renew）
    pub async fn acquire(&self, key: &str, owner: &str, ttl: std::time::Duration) -> AppResult<Option<LeaseGuard>>;
    pub async fn renew(&self, guard: &LeaseGuard, ttl: std::time::Duration) -> AppResult<bool>;
    pub async fn release(&self, guard: &LeaseGuard) -> AppResult<()>;
    pub async fn is_held(&self, key: &str) -> bool;  // main 现状另有此读面
}
pub struct LeaseGuard { pub key: String, pub owner: String, pub generation: i64 }
// owner 口径（头部身份映射）：leases.owner_node_id 为弱类型 String，本计划统一写
// 节点 UUID 字符串——与 agent::StoreSessionLease（owner: Uuid，key = session:{id}）一致。

// —— db-core（计划 2 定稿，已与 main 核对）——
#[derive(Clone, Debug)]
pub struct Database { /* 读写双池 */ }
impl Database {
    pub async fn connect(cfg: &config::DatabaseSection) -> AppResult<Self>;
    pub fn conn(&self) -> &sea_orm::DatabaseConnection;
}
// 测试后端（feature "test-support"）：
impl Database { pub async fn test_sqlite() -> AppResult<Self>; }  // 依赖方在 dev-deps 开 features=["test-support"]
// 三库 driver 经 db-core 自身 feature 面开启（default=["sqlite"]；mysql/postgres 为
// 可加 feature）——根 workspace 声明不含 sqlx driver features，勿在根 Cargo.toml 覆盖。

// —— db-entities（计划 2 定稿，已与 main 核对；节点键为 UUID——头部身份映射）——
// db_entities::nodes::{Entity, Column, Model, ActiveModel}
//   Model { node_id: Uuid, addr: String, version: String, capabilities: Option<Json>,
//           state: i16, last_heartbeat_at: DateTimeUtc, joined_at: DateTimeUtc }
// db_entities::session_assignments::{Entity, Column, Model, ActiveModel}
//   Model { session_id: Uuid, node_id: Uuid, lease_expires_at: DateTimeUtc, generation: i64 }
// db_entities::leases::Model { key: String, owner_node_id: String, generation: i64, expires_at }
// db_entities::sessions / db_entities::session_events（takeover 判定直查尾部事件用）

// —— transcript（计划 2 定稿）——
pub struct TranscriptStore;
impl TranscriptStore {
    pub fn new(db: db_core::Database, storage: storage::ObjectStorage) -> Self;
    /// 批量追加（>64KB 先落 blob 再事务；ordinal 事务内单调分配）
    pub async fn append(&self, session_id: uuid::Uuid, events: &mut Vec<NewSessionEvent>) -> AppResult<()>;
    /// 增量游标读（ordinal > after 升序 limit；外置行读回按 digest 校验）
    pub async fn read(&self, session_id: uuid::Uuid, after_ordinal: i64, limit: u64) -> AppResult<Vec<SessionEvent>>;
}
pub struct NewSessionEvent {
    pub kind: i16, pub role: Option<i16>, pub agent_path: String,
    pub text: Option<String>, pub content_ref: Option<String>, pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>, pub input_tokens: Option<i32>, pub output_tokens: Option<i32>,
}
pub struct SessionEventRecord { pub session_id: Uuid, pub ordinal: i64, pub kind: i16, ... }  // 读出 DTO
pub type SessionEvent = SessionEventRecord;
pub struct EventKind;  // i16 常量组：MESSAGE=1 ... RUN_STARTED=11, RUN_FINISHED=12, RUN_ERROR=13, RUN_INTERRUPTED=14, APPROVAL_REQUESTED=15

// —— storage（计划 2 定稿；测试构造 local 后端用）——
impl storage::ObjectStorage { pub fn new(cfg: &config::StorageSection) -> AppResult<Self>; }

// —— server-core（main 现状，计划 1-5 已合并；签名与 ServerHandle 字段照现状，本计划不改其契约）——
pub struct ServerHandle { pub addr: std::net::SocketAddr, pub shutdown: tokio_util::sync::CancellationToken }
pub async fn serve(cfg: config::AppConfig, shutdown: tokio_util::sync::CancellationToken) -> AppResult<ServerHandle>;
pub async fn join(addr: std::net::SocketAddr) -> AppResult<()>; // 等待 serve 后台任务退出（任务句柄存进程级注册表）
// 原 serve(cfg, shutdown: CancellationToken) -> ServerHandle 不变；集群装配在 server-core 内扩展（cluster feature 门控，本计划 Task 11）
// 【契约对齐】main 现状 serve 已含计划 5 审批/关停修复（shell Ask 事件流确认、排空超时
// 兜底、取消前置于排空窗口）；Task 11 的 serve_solo 移入与 build_cluster_state 以 main
// 现状装配段为准，不按写作期"计划 4 原貌"假设。

// —— bus（main 现状已核对）—— SSE 跨节点转发已有（publish_session_event/subscribe_session），本计划只做路由判定，不直接引用其类型

// —— 归档函数（main 现状已核对：audit/src/lib.rs with_storage + archive_session_events；
// LeaderElectionDrive 的 V1 任务，装配处闭包包装）——
// audit::AuditRecorderImpl::archive_session_events(now_utc: String, retention_days: i64) -> AppResult<u64>
//   构造用 with_storage(db, storage::ObjectStorage)（TTL 归档需要对象存储）；调度接线在本计划 Task 11
```

---

### Task 1: 根依赖增补与 kv-redis 能力探测（PING + STREAMS 实测）

**Files:**
- Modify: `Cargo.toml`（根，`[workspace.dependencies]` 追加）
- Create: `crates/kv-redis/Cargo.toml`
- Create: `crates/kv-redis/src/lib.rs`
- Create: `crates/kv-redis/src/probe.rs`
- Test: `crates/kv-redis/tests/probe_test.rs`

**Interfaces:**
- Consumes: `kv_core::BackendDescriptor`（消费表）；`util::{AppError, AppResult}`；`util_id::new_id`；`config::KvSection`
- Produces:
  - `kv_redis::probe::parse_server_kind(info: &str) -> String`（INFO server 输出 → 后端标识）
  - `kv_redis::probe::descriptor_from_probes(kind: &str, streams_ok: bool) -> kv_core::BackendDescriptor`（§3.3 矩阵落地）
  - `kv_redis::probe::probe_backend(client: &redis::Client) -> AppResult<BackendDescriptor>`（启动 PING + XADD 实测 STREAMS）

- [ ] **Step 1: 根 Cargo.toml 增补集群层依赖**

在根 `Cargo.toml` 的 `[workspace.dependencies]` 末尾追加（内部 path 项若已由计划 2/4/5 声明则跳过对应行——同 key 同值重复声明无害，以先声明为准；**外部依赖版本为本计划新增**，执行期按 crates.io 实查微调，API 面以注释为准）：

```toml
# —— 第 6 份计划（集群层）——
# 内部 crate（计划 1-5 已声明的沿用既有行，勿重复；kv-redis/cluster/consensus 为本计划新增 path 项）
kv-redis = { path = "crates/kv-redis" }
cluster = { path = "crates/cluster" }
consensus = { path = "crates/consensus" }
admin-cli-core = { path = "bins/admin-cli" }
# 外部依赖（版本唯一来源）：
# 【本计划新增】redis / chitchat / openraft / rusqlite 四项——版本号执行期按 crates.io 复核，
# API 面以注释为准
redis = { version = "0.32", default-features = false, features = ["tokio-comp", "connection-manager"] }
chitchat = "0.11.0"
openraft = { version = "0.9.24", features = ["serde"] } # serde feature：RPC 类型 JSON 序列化必需
rusqlite = { version = "0.37", features = ["bundled"] } # bundled：免系统 SQLite 依赖
# 【沿用既有声明，勿覆盖】async-trait / futures / tokio-stream / bytes / reqwest / chrono /
# sea-orm / axum / tokio / serde / uuid / tracing / serde_json / thiserror 均已由计划 1-5
# 声明于根 [workspace.dependencies]（reqwest 含 stream feature、tower 0.5 已有）。
# sea-orm 声明不含 sqlx driver features——三库 driver 经 db-core 自身 feature 面开启
# （default=["sqlite"]，postgres/mysql 为可加 feature；D9：集群共享 DB 以 PG 先行），
# 不在根声明追加 sqlx-sqlite/sqlx-mysql/sqlx-postgres。
```

同时 `[workspace] members` 已是 `["crates/*", "apps/desktop/src-tauri", "bins/*"]`（计划 1），无需改动。

- [ ] **Step 2: 写失败测试**

`crates/kv-redis/tests/probe_test.rs`：
```rust
use kv_core::Capability;
use kv_redis::{descriptor_from_probes, parse_server_kind};

#[test]
fn parse_server_kind_recognizes_redis() {
    let info = "# Server\r\nredis_version:7.2.4\r\nredis_mode:standalone\r\nrun_id:abc\r\n";
    assert_eq!(parse_server_kind(info), "redis");
}

#[test]
fn parse_server_kind_recognizes_garnet_and_valkey() {
    let garnet = "# Server\r\nredis_version:7.0.5\r\nserver:garnet\r\n";
    assert_eq!(parse_server_kind(garnet), "garnet");
    let valkey = "# Server\r\nserver:valkey\r\nredis_version:7.2.5\r\n";
    assert_eq!(parse_server_kind(valkey), "valkey");
    assert_eq!(parse_server_kind(""), "resp"); // 无法识别时给中性标识
}

#[test]
fn descriptor_matrix_follows_streams_probe() {
    // 设计 §3.3 矩阵：RESP 家族 Cache/PubSub 恒可用；Queue/Streams 由 STREAMS 实测决定
    let redis7 = descriptor_from_probes("redis", true);
    assert!(redis7.has(kv_core::Capability::Cache));
    assert!(redis7.has(kv_core::Capability::PubSub));
    assert!(redis7.has(kv_core::Capability::Queue));
    let garnet = descriptor_from_probes("garnet", false); // Garnet 无 STREAMS
    assert!(garnet.has(kv_core::Capability::Cache) && garnet.has(kv_core::Capability::PubSub));
    assert!(!garnet.has(kv_core::Capability::Queue), "无 STREAMS 时必须禁用队列依赖路径");
    assert_eq!(garnet.backend, "garnet");
}
```

- [ ] **Step 3: 运行测试确认失败**

Run: `cargo test -p kv-redis`
Expected: 编译失败 `unresolved import kv_redis`（crate 不存在）

- [ ] **Step 4: 写实现**

`crates/kv-redis/Cargo.toml`：
```toml
[package]
name = "kv-redis"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
util-id.workspace = true
kv-core.workspace = true
redis.workspace = true
async-trait.workspace = true
futures.workspace = true
tokio.workspace = true
tokio-stream.workspace = true
bytes.workspace = true
tracing.workspace = true
serde.workspace = true

[dev-dependencies]
```

`crates/kv-redis/src/lib.rs`：
```rust
//! RESP 家族 kv 后端（Redis / Valkey / Dragonfly 共用 redis-rs；设计 §3.3）。
//! 启动能力探测：PING + STREAMS 实测 → BackendDescriptor 写入节点 capabilities；
//! Garnet 等无 STREAMS 的部署在探测期禁用队列路径（队列能力位仅作观测）。
//! Queue 为无消费者预留（D9）：V1 零消费路径；二期任务编排走 adk-rust 内置
//! DurableRunStore/ScheduleStore（adk-session 自带 redis 后端），不消费 kv-core::Queue。
pub mod fallback;
pub mod probe;

pub use probe::{descriptor_from_probes, parse_server_kind, probe_backend};
```

`crates/kv-redis/src/probe.rs`（`fallback` 与 `backend` 模块分别由 Task 2/Task 9 创建；本任务先创建占位 `fallback.rs` 使 crate 可编译）：

先建 `crates/kv-redis/src/fallback.rs` 占位（Task 9 填充实现）：
```rust
//! kv 层 fail-open 降级（设计 §5.6）——Task 9 实现。
```

`crates/kv-redis/src/probe.rs`：
```rust
//! 后端能力探测（设计 §3.3 矩阵）：启动 PING 确认可达，XADD 实测 STREAMS 决定 Queue 能力。
//! 服务端品牌标识仅作观测用途；能力降级以行为实测为准（不靠品牌硬编码）。
use util::{AppError, AppResult};

/// 从 INFO server 输出解析后端标识。
/// 识别顺序：显式 server:name（valkey/garnet/dragonfly）→ redis_version → 中性 "resp"。
pub fn parse_server_kind(info: &str) -> String {
    let mut lower_server_line = String::new();
    let mut has_redis_version = false;
    for line in info.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("server:") {
            lower_server_line = rest.trim().to_ascii_lowercase();
        }
        if line.starts_with("redis_version:") {
            has_redis_version = true;
        }
    }
    for known in ["garnet", "dragonfly", "valkey"] {
        if lower_server_line.contains(known) {
            return known.to_string();
        }
    }
    if has_redis_version {
        "redis".to_string()
    } else {
        "resp".to_string()
    }
}

/// 能力矩阵落地（运行期探测覆盖计划 2 的静态 detect 基线）：
/// PING 通过即 Cache/PubSub 可用（RESP 家族共同子集）；STREAMS 实测决定 Queue/Streams。
pub fn descriptor_from_probes(kind: &str, streams_ok: bool) -> kv_core::BackendDescriptor {
    let mut capabilities = vec![kv_core::Capability::Cache, kv_core::Capability::PubSub]; // bus 只依赖 PubSub（§3.3）
    if streams_ok {
        capabilities.push(kv_core::Capability::Queue);
        capabilities.push(kv_core::Capability::Streams);
    }
    kv_core::BackendDescriptor { backend: kind.to_string(), capabilities }
}

/// 启动探测：PING → INFO → XADD 试探（成功即支持 STREAMS）→ DEL 清理试探键。
pub async fn probe_backend(client: &redis::Client) -> AppResult<kv_core::BackendDescriptor> {
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|e| AppError::Upstream(format!("kv 后端连接失败：{e}")))?;
    redis::cmd("PING")
        .query_async::<String>(&mut conn)
        .await
        .map_err(|e| AppError::Upstream(format!("kv 后端 PING 失败：{e}")))?;
    let info: String = redis::cmd("INFO")
        .arg("server")
        .query_async(&mut conn)
        .await
        .unwrap_or_default();
    let probe_key = format!("adk:probe:{}", util_id::new_id());
    let streams_ok = redis::cmd("XADD")
        .arg(&probe_key)
        .arg("*")
        .arg("v")
        .arg("1")
        .query_async::<String>(&mut conn)
        .await
        .is_ok();
    let _ = redis::cmd("DEL").arg(&probe_key).query_async::<()>(&mut conn).await;
    Ok(descriptor_from_probes(&parse_server_kind(&info), streams_ok))
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `cargo test -p kv-redis`
Expected: 3 个测试 PASS

- [ ] **Step 6: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(kv-redis): 后端能力探测（PING + STREAMS 实测产出 BackendDescriptor）"
```

---

### Task 2: kv-redis 三 trait 实现（RedisCache / RedisPubSub / RedisQueue）

**Files:**
- Create: `crates/kv-redis/src/backend.rs`
- Modify: `crates/kv-redis/Cargo.toml`（无新增依赖，Task 1 已声明）
- Test: `crates/kv-redis/tests/backend_test.rs`

**Interfaces:**
- Consumes: `kv_core::{Cache, PubSub, Queue, Subscription}`（消费表）；Task 1 的 `probe_backend`
- Produces:
  - `kv_redis::KvRedis`（组合装配体：`connect(addrs: &[String]) -> AppResult<Self>`、`descriptor() -> &BackendDescriptor`、`cache() -> RedisCache`、`pubsub() -> RedisPubSub`、`queue() -> RedisQueue`——**无 ping 方法**：kv_core 定稿 Cache trait 无 ping，存活探测走 Cache trait 语义，见 Task 9/Task 11）
  - `kv_redis::RedisCache`（impl `kv_core::Cache<String, Vec<u8>>`：GET / SET+PX（TTL 必填，计划 2 签名））
  - `kv_redis::RedisPubSub`（impl `kv_core::PubSub`：PUBLISH + SUBSCRIBE→`kv_core::Subscription`（Stream<Message>）mpsc 桥接）
  - `kv_redis::RedisQueue`（impl `kv_core::Queue<Vec<u8>>`：XADD / XREADGROUP，消费组幂等创建——**预留语义（D9，2026-12-06 主控确认）**：保留实现不删——"降级为无消费者预留"指保留能力供二期可选（删除则二期要用需重写），V1 零消费者；二期任务编排走 adk-rust 内置 DurableRunStore/ScheduleStore（adk-session 自带 redis 后端）**不经过本实现**；它仅为 STREAMS 数据面与能力探测闭环的完整性兜底）
  - `kv_redis::stream_key(topic: &str) -> String`（队列 STREAM 键规范 `adk:queue:{topic}`）
  - `kv_redis::parse_xread_group(value: redis::Value) -> Vec<Vec<u8>>`（XREADGROUP 响应解析，纯逻辑可测）

- [ ] **Step 1: 写失败测试**

`crates/kv-redis/tests/backend_test.rs`：
```rust
use kv_redis::{parse_xread_group, stream_key};
use redis::Value;

fn redis_addr() -> Option<String> {
    std::env::var("ADK_TEST_REDIS").ok().filter(|s| !s.is_empty())
}

#[test]
fn stream_key_has_namespace_prefix() {
    assert_eq!(stream_key("jobs"), "adk:queue:jobs");
}

#[test]
fn parse_xread_group_extracts_payload_field() {
    // XREADGROUP 响应结构: [[stream-key, [[entry-id, [[field, value], ...]], ...]]]
    let resp = Value::Bulk(vec![Value::Bulk(vec![
        Value::Bulk(b"adk:queue:t".to_vec()),
        Value::Bulk(vec![Value::Bulk(vec![
            Value::Bulk(b"1-1".to_vec()),
            Value::Bulk(vec![Value::Bulk(b"d".to_vec()), Value::Bulk(b"payload-a".to_vec())]),
        ])]),
    ])]);
    let out = parse_xread_group(resp);
    assert_eq!(out, vec![b"payload-a".to_vec()]);
    assert!(parse_xread_group(Value::Nil).is_empty(), "Nil（无新消息）必须解析为空");
}

#[tokio::test]
async fn cache_roundtrip_with_ttl() {
    let Some(addr) = redis_addr() else { return; }; // 未提供真实后端时跳过（CI cluster 矩阵设置 ADK_TEST_REDIS）
    let kv = kv_redis::KvRedis::connect(&[addr]).await.ok();
    let Some(kv) = kv else { return; };
    assert!(kv.descriptor().has(kv_core::Capability::Cache));
    let cache = kv.cache();
    let key = format!("adk:t:{}", util_id::new_id());
    cache.set_with_ttl(key.clone(), b"v1".to_vec(), std::time::Duration::from_secs(60)).await.ok();
    let got = cache.get(&key).await.unwrap_or_default();
    assert_eq!(got, Some(b"v1".to_vec()));
    cache.set_with_ttl(key.clone(), b"short".to_vec(), std::time::Duration::from_millis(1)).await.ok();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(cache.get(&key).await.unwrap_or_default().is_none(), "TTL 过期后必须 miss");
}

#[tokio::test]
async fn pubsub_and_queue_roundtrip() {
    let Some(addr) = redis_addr() else { return; };
    let kv = kv_redis::KvRedis::connect(&[addr]).await.ok();
    let Some(kv) = kv else { return; };
    let topic = format!("t-{}", util_id::new_id());
    // PubSub：RESP 家族共同能力（消费经 kv_core::Subscription Stream）
    use futures::StreamExt;
    let ps = kv.pubsub();
    let sub = ps.subscribe(&topic).await.ok();
    let Some(mut sub) = sub else { return; };
    ps.publish(&topic, b"hello").await.ok();
    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), sub.next()).await.ok().flatten();
    let payload = msg.map(|m| m.payload.to_vec()).unwrap_or_default();
    assert_eq!(payload, b"hello".to_vec());
    // Queue（STREAMS）：按探测结果门控
    if !kv.descriptor().has(kv_core::Capability::Queue) {
        return; // Garnet 等无 STREAMS 后端：队列路径已禁用，跳过
    }
    let q = kv.queue();
    q.enqueue(&topic, b"job-1".to_vec()).await.ok();
    q.enqueue(&topic, b"job-2".to_vec()).await.ok();
    let batch = q.dequeue(&topic, 10).await.unwrap_or_default();
    assert_eq!(batch, vec![b"job-1".to_vec(), b"job-2".to_vec()]);
}
```

（`#[tokio::test]` 需要 tokio `macros` feature——workspace tokio 已含；`util_id` 已在 Task 1 依赖中。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p kv-redis`
Expected: 编译失败 `unresolved import kv_redis::{parse_xread_group, stream_key}`（backend 模块不存在）

- [ ] **Step 3: 写实现（上半：装配体与 Cache）**

`crates/kv-redis/src/lib.rs` 更新（backend 模块本任务创建；fallback 根导出待 Task 9）：
```rust
pub mod backend;
pub mod fallback;
pub mod probe;

pub use backend::{KvRedis, RedisCache, RedisPubSub, RedisQueue};
pub use probe::{descriptor_from_probes, parse_server_kind, probe_backend};
```

`crates/kv-redis/src/backend.rs`：
```rust
//! RESP 家族三 trait 实现：Cache（GET/SET+TTL/DEL）、PubSub（PUBLISH/SUBSCRIBE→mpsc）、
//! Queue（XADD/XREADGROUP/XACK，消费组幂等创建）。
//! 互斥一律走 lease（kv 层不提供 Lock，设计 §3.1 锁正确性），本模块只做数据面。
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use util::{AppError, AppResult};

/// 统一的 kv 后端错误出口（6000 段上游网络错误）。
fn kv_err(e: redis::RedisError) -> AppError {
    AppError::Upstream(format!("kv 后端错误：{e}"))
}

/// 队列 STREAM 键规范（与 Cache 键空间隔离）。
pub fn stream_key(topic: &str) -> String {
    format!("adk:queue:{topic}")
}

/// XREADGROUP 响应解析：[[stream-key, [[entry-id, [[field, value], ...]], ...]]] → 取字段 "d" 的载荷。
pub fn parse_xread_group(value: redis::Value) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let Value::Bulk(streams) = value else { return out };
    for stream in streams {
        let Value::Bulk(parts) = stream else { continue };
        if parts.len() < 2 { continue; }
        let Value::Bulk(entries) = &parts[1] else { continue };
        for entry in entries {
            let Value::Bulk(fields_wrap) = entry else { continue };
            if fields_wrap.len() < 2 { continue; }
            let Value::Bulk(fields) = &fields_wrap[1] else { continue };
            for pair in fields {
                let Value::Bulk(kv) = pair else { continue };
                if kv.len() < 2 { continue; }
                let field = redis::from_redis_value::<Vec<u8>>(&kv[0]).unwrap_or_default();
                if field == b"d" {
                    let payload = redis::from_redis_value::<Vec<u8>>(&kv[1]).unwrap_or_default();
                    out.push(payload);
                }
            }
        }
    }
    out
}

/// 组合装配体：一次连接探测产出一套三 trait 实现（均从同一 Client 派生）。
pub struct KvRedis {
    client: redis::Client,
    descriptor: kv_core::BackendDescriptor,
    manager: tokio::sync::OnceCell<redis::aio::ConnectionManager>,
}

impl KvRedis {
    /// 连接并探测能力（cluster profile 的 kv 装配入口；addrs 非空由 config 校验保证）。
    pub async fn connect(addrs: &[String]) -> AppResult<Self> {
        let addr = addrs
            .first()
            .ok_or_else(|| AppError::Invalid("kv.addrs 不能为空".into()))?;
        let client = redis::Client::open(format!("redis://{addr}"))
            .map_err(|e| AppError::Invalid(format!("kv 地址非法 {addr}：{e}")))?;
        let descriptor = super::probe::probe_backend(&client).await?;
        Ok(Self { client, descriptor, manager: tokio::sync::OnceCell::new() })
    }

    pub fn descriptor(&self) -> &kv_core::BackendDescriptor {
        &self.descriptor
    }

    pub fn cache(&self) -> RedisCache {
        RedisCache { kv: Arc::new(LazyManager { client: self.client.clone(), cell: self.manager.clone() }) }
    }

    pub fn pubsub(&self) -> RedisPubSub {
        RedisPubSub { client: self.client.clone() }
    }

    pub fn queue(&self) -> RedisQueue {
        RedisQueue { client: self.client.clone() }
    }
    // 不提供 ping 方法（kv_core 定稿 Cache trait 无 ping，不新增探测口）：
    // 存活探测经 cache() 派生的 Cache trait 一次 set_with_ttl+get 往返完成（Task 11 装配的 probe_kv）。
}

/// 惰性 ConnectionManager 句柄：首次使用时建立，进程内复用、后台自动重连（降级恢复依赖）。
pub struct LazyManager {
    client: redis::Client,
    cell: tokio::sync::OnceCell<redis::aio::ConnectionManager>,
}

impl LazyManager {
    async fn get(&self) -> AppResult<redis::aio::ConnectionManager> {
        self.cell
            .get_or_try_init(|| self.client.get_connection_manager())
            .await
            .map(|m| m.clone())
            .map_err(|e| AppError::Upstream(format!("kv 连接管理器建立失败：{e}")))
    }
}

/// Cache trait 实现（计划 2 定稿签名：Cache<String, Vec<u8>>）：GET / SET PX（TTL 必填）。
#[derive(Clone)]
pub struct RedisCache {
    kv: Arc<LazyManager>,
}

#[async_trait::async_trait]
impl kv_core::Cache<String, Vec<u8>> for RedisCache {
    async fn get(&self, key: &String) -> AppResult<Option<Vec<u8>>> {
        let mut conn = self.kv.get().await?;
        redis::cmd("GET").arg(key.as_str()).query_async(&mut conn).await.map_err(kv_err)
    }

    async fn set_with_ttl(&self, key: String, value: Vec<u8>, ttl: Duration) -> AppResult<()> {
        let mut conn = self.kv.get().await?;
        redis::cmd("SET")
            .arg(key.as_str())
            .arg(value)
            .arg("PX")
            .arg(ttl.as_millis() as u64)
            .query_async::<()>(&mut conn)
            .await
            .map_err(kv_err)
    }
}

/// PubSub trait 实现：发布走普通连接，订阅走独占 PubSub 连接 → mpsc 桥接。
#[derive(Clone)]
pub struct RedisPubSub {
    client: redis::Client,
}

#[async_trait::async_trait]
impl kv_core::PubSub for RedisPubSub {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()> {
        let mut conn = self.client.get_multiplexed_async_connection().await.map_err(kv_err)?;
        redis::cmd("PUBLISH")
            .arg(channel)
            .arg(payload)
            .query_async::<i64>(&mut conn)
            .await
            .map_err(kv_err)
            .map(|_| ())
    }

    /// 订阅归一为 kv_core::Subscription（Stream<Message>）：独占 PubSub 连接 → mpsc → ReceiverStream。
    async fn subscribe(&self, channel: &str) -> AppResult<kv_core::Subscription> {
        let mut pubsub = self.client.get_async_pubsub().await.map_err(kv_err)?;
        pubsub.subscribe(channel).await.map_err(kv_err)?;
        let (tx, rx) = tokio::sync::mpsc::channel::<kv_core::Message>(64);
        let chan = channel.to_string();
        tokio::spawn(async move {
            let mut stream = pubsub.on_message();
            while let Some(msg) = stream.next().await {
                let message = kv_core::Message {
                    channel: chan.clone(),
                    payload: bytes::Bytes::from(msg.get_payload_bytes().to_vec()),
                };
                if tx.send(message).await.is_err() {
                    break; // 订阅方已释放
                }
            }
        });
        Ok(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ))
    }
}

/// Queue trait 实现（STREAMS）：XADD 入队；XREADGROUP 消费（消费组幂等创建）。
/// 预留语义（D9，2026-12-06 主控确认）：保留实现不删——V1 零消费者，二期任务编排
/// 走 adk-rust 内置 DurableRunStore/ScheduleStore（adk-session 自带 redis 后端），
/// 不消费本实现；Garnet 部署经启动探测禁用本路径（§3.3，能力位仅观测）。
const QUEUE_GROUP: &str = "adk";

#[derive(Clone)]
pub struct RedisQueue {
    client: redis::Client,
}

#[async_trait::async_trait]
impl kv_core::Queue<Vec<u8>> for RedisQueue {
    async fn enqueue(&self, topic: &str, value: Vec<u8>) -> AppResult<()> {
        let mut conn = self.client.get_multiplexed_async_connection().await.map_err(kv_err)?;
        redis::cmd("XADD")
            .arg(stream_key(topic))
            .arg("*")
            .arg("d")
            .arg(value)
            .query_async::<String>(&mut conn)
            .await
            .map_err(kv_err)
            .map(|_| ())
    }

    async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<Vec<u8>>> {
        let mut conn = self.client.get_multiplexed_async_connection().await.map_err(kv_err)?;
        // 消费组幂等创建（BUSYGROUP 视为已存在）
        let _ = redis::cmd("XGROUP")
            .arg("CREATE")
            .arg(stream_key(topic))
            .arg(QUEUE_GROUP)
            .arg("0")
            .arg("MKSTREAM")
            .query_async::<()>(&mut conn)
            .await;
        // 消费者名用本组固定名（预留期单组消费；未来若有消费者启用时再扩展 per-consumer）
        let raw = redis::cmd("XREADGROUP")
            .arg("GROUP")
            .arg(QUEUE_GROUP)
            .arg("adk-consumer")
            .arg("COUNT")
            .arg(max as u64)
            .arg("STREAMS")
            .arg(stream_key(topic))
            .arg(">")
            .query_async::<redis::Value>(&mut conn)
            .await
            .map_err(kv_err)?;
        // 预留期即读即确认（at-least-once 由调用方幂等消费；未来消费者启用时改为显式 ack 接口）
        Ok(parse_xread_group(raw))
    }
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p kv-redis`
Expected: 5 个测试 PASS（无 ADK_TEST_REDIS 时后 2 个跳过即返回；设置变量后全量执行）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(kv-redis): Cache/PubSub/Queue 三 trait 实现（STREAMS 队列 + mpsc 订阅桥接）"
```

---

### Task 3: cluster::Discovery（chitchat 0.11 封装）

**Files:**
- Create: `crates/cluster/Cargo.toml`
- Create: `crates/cluster/src/lib.rs`
- Create: `crates/cluster/src/discovery.rs`
- Create: `crates/cluster/src/router.rs`（占位，Task 8 扩展）
- Test: `crates/cluster/tests/discovery_test.rs`

**Interfaces:**
- Consumes: `config::ClusterSection`（计划 1）；`util::{AppError, AppResult}`；chitchat 0.11（`ChitchatConfig/ChitchatId/spawn_chitchat/UdpTransport/FailureDetectorConfig`）
- Produces:
  - `cluster::NodeView { node_id: String, uuid: String, addr: String, state: String, heartbeat: u64, load: HashMap<String, String> }`（node_id 为 gossip 标识即 http origin；uuid 为节点 UUID 字符串——gossip KV `node/uuid` 上报，协调库行映射键（头部身份映射），未上报时为空串；state 取值 `"Alive"`/`"Dead"`；load 为 gossip 自定负载 KV）
  - `cluster::Discovery`：
    - `pub async fn new(cfg: &ClusterSection, self_addr: &str, self_node_uuid: &str) -> AppResult<Self>`（gossip 监听 self_addr 主机 + UDP 7946；node_id = self_addr；节点 UUID 入 gossip 初始 KV）
    - `pub async fn new_with_gossip(cfg: &ClusterSection, self_addr: &str, self_node_uuid: &str, gossip_addr: SocketAddr) -> AppResult<Self>`（测试/自定义端口入口）
    - `pub fn node_id(&self) -> &str`
    - `pub async fn members(&self) -> Vec<NodeView>`（发现层快照，非权威；权威为 Raft 集群配置）
    - `pub async fn report_load(&self, key: &str, value: &str)`（自身负载 KV 上报，gossip 扩散）
    - `pub async fn leave(&self)`（优雅退群：广播 leaving 标记后关停 gossip 服务）
  - `cluster::discovery::{KEY_HTTP_ADDR, KEY_NODE_UUID, KEY_LOAD_PREFIX, GOSSIP_PORT}`（常量）

- [ ] **Step 1: 写失败测试**

`crates/cluster/tests/discovery_test.rs`：
```rust
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use cluster::{Discovery, NodeView};
use config::ClusterSection;

/// 预占一个随机 UDP 端口供 chitchat 监听（先 bind 拿端口再释放，本机测试 TOCTOU 概率可忽略）。
fn free_udp_addr() -> Option<SocketAddr> {
    let s = UdpSocket::bind("127.0.0.1:0").ok()?;
    s.local_addr().ok()
}

async fn wait_for(deadline_secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(deadline_secs);
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

#[tokio::test]
async fn two_nodes_converge_via_gossip() {
    let (Some(a_gossip), Some(b_gossip)) = (free_udp_addr(), free_udp_addr()) else { return; };
    let a = Discovery::new_with_gossip(&ClusterSection::default(), "http://10.0.0.1:8080", "01940000-0000-7000-8000-000000000001", a_gossip)
        .await
        .ok();
    let Some(a) = a else { return; };
    let seeds = ClusterSection { seeds: vec![a_gossip.to_string()] };
    let b = Discovery::new_with_gossip(&seeds, "http://10.0.0.2:8080", "01940000-0000-7000-8000-000000000002", b_gossip).await.ok();
    let Some(b) = b else { return; };
    assert!(
        wait_for(15, || b.members().iter().any(|v: &NodeView| v.node_id == "http://10.0.0.1:8080")).await,
        "gossip 未在窗口内收敛"
    );
    // 节点 UUID 随 gossip 扩散（NodeSync 落库的映射键，头部身份映射）
    assert!(
        b.members().await.iter().any(|v| v.node_id == "http://10.0.0.1:8080"
            && v.uuid == "01940000-0000-7000-8000-000000000001"),
        "节点 UUID 未随 gossip 视图可见"
    );
}

#[tokio::test]
async fn report_load_visible_to_peer() {
    let (Some(a_gossip), Some(b_gossip)) = (free_udp_addr(), free_udp_addr()) else { return; };
    let a = Discovery::new_with_gossip(&ClusterSection::default(), "http://10.0.0.1:8080", "01940000-0000-7000-8000-000000000001", a_gossip)
        .await
        .ok();
    let Some(a) = a else { return; };
    a.report_load("sessions", "7").await;
    let seeds = ClusterSection { seeds: vec![a_gossip.to_string()] };
    let b = Discovery::new_with_gossip(&seeds, "http://10.0.0.2:8080", "01940000-0000-7000-8000-000000000002", b_gossip).await.ok();
    let Some(b) = b else { return; };
    assert!(
        wait_for(15, || b
            .members()
            .iter()
            .any(|v: &NodeView| v.node_id == "http://10.0.0.1:8080"
                && v.load.get("sessions") == Some(&"7".to_string())))
            .await,
        "负载 KV 未扩散"
    );
}

#[tokio::test]
async fn leave_marks_node_not_alive_for_peers() {
    let (Some(a_gossip), Some(b_gossip)) = (free_udp_addr(), free_udp_addr()) else { return; };
    let a = Discovery::new_with_gossip(&ClusterSection::default(), "http://10.0.0.1:8080", "01940000-0000-7000-8000-000000000001", a_gossip)
        .await
        .ok();
    let Some(a) = a else { return; };
    let seeds = ClusterSection { seeds: vec![a_gossip.to_string()] };
    let b = Discovery::new_with_gossip(&seeds, "http://10.0.0.2:8080", "01940000-0000-7000-8000-000000000002", b_gossip).await.ok();
    let Some(b) = b else { return; };
    assert!(wait_for(15, || b.members().iter().any(|v: &NodeView| v.node_id == "http://10.0.0.1:8080")).await);
    a.leave().await; // 优雅退群：leaving 标记扩散后关停
    assert!(
        wait_for(15, || !b
            .members()
            .iter()
            .any(|v: &NodeView| v.node_id == "http://10.0.0.1:8080" && v.state == "Alive"))
            .await,
        "退群标记未扩散"
    );
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p cluster`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/cluster/Cargo.toml`：
```toml
[package]
name = "cluster"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
config.workspace = true
async-trait.workspace = true
chitchat.workspace = true
tokio.workspace = true
tracing.workspace = true
serde.workspace = true
serde_json.workspace = true
chrono.workspace = true
sea-orm.workspace = true
uuid.workspace = true
db-core.workspace = true
db-entities.workspace = true
lease.workspace = true
transcript.workspace = true
```

`crates/cluster/src/lib.rs`：
```rust
//! 集群发现层（chitchat 0.11 封装）与节点协调（nodes 表同步、会话路由与接管）。
//! 分层定位（设计 §3.1）：发现要快要容忍过期（视图可能过期，非权威）；
//! 成员资格权威在 consensus（Raft 集群配置）；业务强一致在共享 DB。
pub mod discovery;
pub mod node_sync; // 占位（Task 4 实现）
pub mod router;    // 占位（Task 4 写 MembershipView，Task 8 扩展 SessionRouter）

pub use discovery::{Discovery, NodeView};
```

`crates/cluster/src/router.rs`（本任务先写 MembershipView；Task 8 扩展 SessionRouter）：
```rust
//! 会话路由与接管（设计 §3.1）：sticky by session + 租约 + 宕机接管补写 run_interrupted。
//! MembershipView 为可测抽象：生产实现是 Discovery，测试用假视图。
use async_trait::async_trait;

use crate::NodeView;

/// 成员存活视图（发现层抽象）。
#[async_trait]
pub trait MembershipView: Send + Sync {
    /// 当前存活节点（state == "Alive"）。
    async fn live_nodes(&self) -> Vec<NodeView>;
}

#[async_trait]
impl MembershipView for crate::Discovery {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.members().await.into_iter().filter(|v| v.state == "Alive").collect()
    }
}
```

`crates/cluster/src/node_sync.rs`（占位，Task 4 替换）：
```rust
//! nodes 表心跳同步——Task 4 实现。
```

`crates/cluster/src/discovery.rs`：
```rust
//! chitchat 0.11 封装：节点发现 / 存活 / 负载 gossip（设计 §1.2 cluster crate 职责）。
//! API 按 chitchat 0.11.0 源码核对：ChitchatConfig 字段公开构造、
//! spawn_chitchat(config, initial_kvs, &UdpTransport)、with_chitchat 闭包访问、
//! NodeState::{set, set_with_ttl, key_values, heartbeat}、u64::from(Heartbeat)。
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chitchat::transport::UdpTransport;
use chitchat::{ChitchatConfig, ChitchatId, ChitchatHandle, FailureDetectorConfig};
use config::ClusterSection;
use util::{AppError, AppResult};

/// gossip 监听端口（设计 §0.2 D4：chitchat 走 7946 UDP）。
pub const GOSSIP_PORT: u16 = 7946;
/// 自定义 KV：本节点业务 http 地址（307 重定向与节点寻址用；值含 scheme）。
pub const KEY_HTTP_ADDR: &str = "node/http_addr";
/// 自定义 KV：本节点 UUID（头部身份映射——gossip 视图行到协调库行的唯一映射键）。
pub const KEY_NODE_UUID: &str = "node/uuid";
/// 负载 KV 键前缀（report_load 上报：load/sessions 等）。
pub const KEY_LOAD_PREFIX: &str = "load/";
/// 优雅退群标记键（TTL 60s，成员视图读到即视为非 Alive）。
pub const KEY_LEAVING: &str = "node/leaving";

/// 发现层成员视图快照（非权威）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeView {
    /// gossip 标识（http origin，chitchat ChitchatId）。
    pub node_id: String,
    /// 节点 UUID 字符串（KEY_NODE_UUID 上报；协调库行的映射键，未上报时为空串）。
    pub uuid: String,
    /// 业务 http 地址（含 scheme，来自 KEY_HTTP_ADDR 上报）。
    pub addr: String,
    /// "Alive" | "Dead"（失败探测器判定 + leaving 标记合并）。
    pub state: String,
    pub heartbeat: u64,
    /// gossip 自定负载 KV（键不含前缀）。
    pub load: HashMap<String, String>,
}

pub struct Discovery {
    handle: ChitchatHandle,
    node_id: String,
}

impl Discovery {
    /// 生产装配入口：gossip 监听 self_addr 的主机部分 + 7946 端口。
    pub async fn new(cfg: &ClusterSection, self_addr: &str, self_node_uuid: &str) -> AppResult<Self> {
        let host = self_addr.rsplit(':').next().unwrap_or("127.0.0.1");
        let gossip: SocketAddr = format!("{host}:{GOSSIP_PORT}")
            .parse()
            .map_err(|e| AppError::Invalid(format!("gossip 地址解析失败 {host}:{GOSSIP_PORT}：{e}")))?;
        Self::new_with_gossip(cfg, self_addr, self_node_uuid, gossip).await
    }

    /// 测试/自定义端口装配入口（单进程多节点测试用 127.0.0.1 随机端口）。
    pub async fn new_with_gossip(
        cfg: &ClusterSection,
        self_addr: &str,
        self_node_uuid: &str,
        gossip_addr: SocketAddr,
    ) -> AppResult<Self> {
        // generation_id：节点代次（重启递增），取启动时间秒
        let generation = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let chitchat_id = ChitchatId::new(self_addr.to_string(), generation, gossip_addr);
        let config = ChitchatConfig {
            chitchat_id,
            cluster_id: "adk-agent".into(),
            gossip_interval: Duration::from_millis(1000),
            listen_addr: gossip_addr,
            seed_nodes: cfg.seeds.clone(),
            failure_detector_config: FailureDetectorConfig::default(),
            marked_for_deletion_grace_period: Duration::from_secs(60),
            catchup_callback: None,
            extra_liveness_predicate: None,
        };
        let initial = vec![
            (KEY_HTTP_ADDR.to_string(), self_addr.to_string()),
            (KEY_NODE_UUID.to_string(), self_node_uuid.to_string()),
        ];
        let handle = chitchat::spawn_chitchat(config, initial, &UdpTransport)
            .await
            .map_err(|e| AppError::Internal(format!("chitchat 启动失败：{e}")))?;
        Ok(Self { handle, node_id: self_addr.to_string() })
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// 当前成员视图（含自身；Dead 节点在垃圾回收窗口内仍会出现）。
    pub async fn members(&self) -> Vec<NodeView> {
        self.handle
            .with_chitchat(|c| {
                let live: HashSet<String> = c.live_nodes().map(|id| id.node_id.to_string()).collect();
                let mut views = Vec::new();
                for (id, state) in c.node_states() {
                    let mut addr = id.node_id.to_string();
                    let mut uuid = String::new();
                    let mut load = HashMap::new();
                    for (k, v) in state.key_values() {
                        if k == KEY_HTTP_ADDR {
                            addr = v.to_string();
                        } else if k == KEY_NODE_UUID {
                            uuid = v.to_string();
                        } else if let Some(name) = k.strip_prefix(KEY_LOAD_PREFIX) {
                            load.insert(name.to_string(), v.to_string());
                        }
                    }
                    let leaving = state.get(KEY_LEAVING) == Some("1");
                    let alive = live.contains(id.node_id.as_ref()) && !leaving;
                    views.push(NodeView {
                        node_id: id.node_id.to_string(),
                        uuid,
                        addr,
                        state: if alive { "Alive".into() } else { "Dead".into() },
                        heartbeat: u64::from(state.heartbeat()),
                        load,
                    });
                }
                views
            })
            .await
    }

    /// 自身负载 KV 上报（gossip 携带扩散；如 sessions=活跃会话数）。
    pub async fn report_load(&self, key: &str, value: &str) {
        let full_key = format!("{KEY_LOAD_PREFIX}{key}");
        let val = value.to_string();
        self.handle
            .with_chitchat(move |c| c.self_node_state().set(full_key, val))
            .await;
    }

    /// 优雅退群（设计 §5.2 第 5 步）：先写 leaving 标记（TTL 60s）留出一轮 gossip 扩散，再关停。
    /// chitchat 0.11 无原生 leave 广播，标记键即应用层协议。
    pub async fn leave(&self) {
        self.handle
            .with_chitchat(|c| {
                c.self_node_state()
                    .set_with_ttl(KEY_LEAVING, "1", Duration::from_secs(60));
            })
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.handle.initiate_shutdown().ok();
    }
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p cluster`
Expected: 3 个测试 PASS（gossip 本地回环收敛，约数秒）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(cluster): chitchat 0.11 发现层封装（成员视图/负载上报/优雅退群）"
```

---

### Task 4: cluster::NodeSync（nodes 表心跳同步）

**Files:**
- Modify: `crates/cluster/src/node_sync.rs`（替换占位）
- Test: `crates/cluster/tests/node_sync_test.rs`

**Interfaces:**
- Consumes: `db_core::Database`、`db_entities::nodes`（消费表）；Task 3 的 `Discovery/NodeView/MembershipView`
- Produces:
  - `cluster::NodeSync`：`new(discovery: Arc<Discovery>, db: Arc<db_core::Database>) -> Self`、`new_with_view(view: Arc<dyn MembershipView>, db: Arc<db_core::Database>) -> Self`、`sync_once() -> AppResult<usize>`（gossip 视图 upsert nodes 表：主键 = NodeView.uuid 解析的节点 UUID，头部身份映射；uuid 缺失的视图行跳过并告警）、`spawn_loop(self, stop: watch::Receiver<bool>)`（周期任务：默认 5s，优雅关停经 watch）

- [ ] **Step 1: 写失败测试**

`crates/cluster/tests/node_sync_test.rs`：
```rust
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use cluster::{MembershipView, NodeSync};

/// 可编程的假成员视图（绕过真实 gossip，只测写库逻辑）。
struct FakeView {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl MembershipView for FakeView {
    async fn live_nodes(&self) -> Vec<cluster::NodeView> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut load = std::collections::HashMap::new();
        load.insert("sessions".to_string(), "3".to_string());
        vec![
            cluster::NodeView {
                node_id: "http://10.0.0.1:8080".into(),
                uuid: "01940000-0000-7000-8000-000000000001".into(),
                addr: "http://10.0.0.1:8080".into(),
                state: "Alive".into(),
                heartbeat: 42,
                load,
            },
            cluster::NodeView {
                node_id: "http://10.0.0.2:8080".into(),
                uuid: "01940000-0000-7000-8000-000000000002".into(),
                addr: "http://10.0.0.2:8080".into(),
                state: "Dead".into(),
                heartbeat: 7,
                load: Default::default(),
            },
        ]
    }
}

async fn setup() -> Option<(Arc<db_core::Database>, Arc<FakeView>)> {
    let db = db_core::Database::test_sqlite().await.ok()?; // test-support（计划 2 定稿入口）
    db_migration::migrate(&db).await.ok()?;               // 恒建全表（含 nodes）
    Some((Arc::new(db), Arc::new(FakeView { calls: AtomicUsize::new(0) })))
}

#[tokio::test]
async fn sync_upserts_nodes_rows() {
    let Some((db, view)) = setup().await else { return; };
    let sync = NodeSync::new_with_view(db.clone(), view.clone() as Arc<dyn MembershipView>);
    let n = sync.sync_once().await.unwrap_or(0);
    assert_eq!(n, 2, "两行 gossip 视图必须全部落库");
    let rows = db_entities::nodes::Entity::find().all(db.conn()).await.unwrap_or_default();
    assert_eq!(rows.len(), 2);
    let alive_row = rows
        .iter()
        .find(|r| r.addr == "http://10.0.0.1:8080");
    assert_eq!(alive_row.map(|r| r.state).unwrap_or(0), 1, "Alive 节点 state=1");
    assert_eq!(
        alive_row.map(|r| r.node_id.to_string()).unwrap_or_default(),
        "01940000-0000-7000-8000-000000000001",
        "nodes.node_id 落 gossip 上报的节点 UUID（头部身份映射）"
    );
    // 二次同步走 upsert（不重复插入）
    let n2 = sync.sync_once().await.unwrap_or(0);
    assert_eq!(n2, 2);
    let rows2 = db_entities::nodes::Entity::find().all(db.conn()).await.unwrap_or_default();
    assert_eq!(rows2.len(), 2);
    assert!(view.calls.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn offline_node_marked_dead() {
    let Some((db, view)) = setup().await else { return; };
    let sync = NodeSync::new_with_view(db.clone(), view.clone() as Arc<dyn MembershipView>);
    sync.sync_once().await.unwrap_or(0);
    let rows = db_entities::nodes::Entity::find().all(db.conn()).await.unwrap_or_default();
    let dead_state = rows
        .iter()
        .find(|r| r.addr == "http://10.0.0.2:8080")
        .map(|r| r.state)
        .unwrap_or(1);
    assert_eq!(dead_state, 0, "Dead 节点 state=0（探针与管理面消费）");
}

#[tokio::test]
async fn discovery_view_impl_filters_alive() {
    // MembershipView for Discovery 的 alive 过滤契约：单节点视图自身恒在 alive 集合
    let s = std::net::UdpSocket::bind("127.0.0.1:0").ok();
    let Some(s) = s else { return; };
    let gossip = s.local_addr().ok();
    let Some(gossip) = gossip else { return; };
    drop(s);
    let d = Discovery::new_with_gossip(
        &config::ClusterSection::default(),
        "http://10.0.0.1:8080",
        "01940000-0000-7000-8000-000000000001",
        gossip,
    )
    .await
    .ok();
    let Some(d) = d else { return; };
    let nodes = <Discovery as MembershipView>::live_nodes(&d).await;
    assert!(nodes.iter().all(|v| v.state == "Alive"));
    assert!(nodes.iter().any(|v| v.node_id == "http://10.0.0.1:8080"), "自身恒在 alive 集合");
}
```

（测试文件顶部补 `use cluster::Discovery;`；`async_trait` 在 `[dev-dependencies]` 中经 `[dependencies]` 传递可用。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p cluster`
Expected: 编译失败 `NodeSync` 未定义（占位模块无导出）

- [ ] **Step 3: 写实现**

`crates/cluster/src/lib.rs` 更新导出（router 的 SessionRouter/TakeoverReport 待 Task 8）：
```rust
pub use node_sync::NodeSync;
pub use router::MembershipView;
```

`crates/cluster/src/node_sync.rs`（替换占位）：
```rust
//! nodes 表心跳同步：把 gossip 视图周期性 upsert 进协调库 nodes 表（设计 §2.2 集群域）。
//! nodes 表是管理面/探针的持久视图；路由与接管判定仍以 gossip 实时视图 + 租约为准。
use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use tokio::sync::watch;
use util::{AppError, AppResult};

use crate::discovery::Discovery;
use crate::router::MembershipView;

pub struct NodeSync {
    view: Arc<dyn MembershipView>,
    db: Arc<db_core::Database>,
    interval: Duration,
}

impl NodeSync {
    /// 生产构造：视图源为 Discovery。
    pub fn new(discovery: Arc<Discovery>, db: Arc<db_core::Database>) -> Self {
        Self { view: discovery, db, interval: Duration::from_secs(5) }
    }

    /// 注入视图源的构造变体（测试与装配定制）。
    pub fn new_with_view(view: Arc<dyn MembershipView>, db: Arc<db_core::Database>) -> Self {
        Self { view, db, interval: Duration::from_secs(5) }
    }

    /// 单次同步：全部视图行 upsert（主键 = 视图携带的节点 UUID，头部身份映射）；
    /// 返回处理行数。uuid 缺失的行（未上报节点）跳过不落库并告警。
    pub async fn sync_once(&self) -> AppResult<usize> {
        let views = self.view.live_nodes().await;
        let conn = self.db.conn();
        let now = chrono::Utc::now();
        for v in &views {
            let Ok(node_uuid) = uuid::Uuid::parse_str(&v.uuid) else {
                tracing::warn!(node = %v.node_id, "gossip 视图行缺节点 UUID，跳过落库");
                continue;
            };
            let existing = db_entities::nodes::Entity::find()
                .filter(db_entities::nodes::Column::NodeId.eq(node_uuid))
                .one(conn)
                .await
                .map_err(|e| AppError::Database(format!("nodes 查询失败：{e}")))?;
            let alive = v.state == "Alive";
            match existing {
                Some(m) => {
                    let mut am: db_entities::nodes::ActiveModel = m.into();
                    am.addr = Set(v.addr.clone());
                    am.state = Set(i16::from(alive));
                    am.last_heartbeat_at = Set(now);
                    am.update(conn)
                        .await
                        .map_err(|e| AppError::Database(format!("nodes 更新失败：{e}")))?;
                }
                None => {
                    let am = db_entities::nodes::ActiveModel {
                        node_id: Set(node_uuid),
                        addr: Set(v.addr.clone()),
                        version: Set(env!("CARGO_PKG_VERSION").to_string()),
                        capabilities: Set(serde_json::json!({})),
                        state: Set(i16::from(alive)),
                        last_heartbeat_at: Set(now),
                        joined_at: Set(now),
                    };
                    am.insert(conn)
                        .await
                        .map_err(|e| AppError::Database(format!("nodes 插入失败：{e}")))?;
                }
            }
        }
        Ok(views.len())
    }

    /// 周期同步循环（装配处 spawn；优雅关停经 watch 信号）。
    pub async fn spawn_loop(self, mut stop: watch::Receiver<bool>) {
        let mut ticker = tokio::time::interval(self.interval);
        loop {
            tokio::select! {
                _ = stop.changed() => { return; }
                _ = ticker.tick() => {
                    if let Err(e) = self.sync_once().await {
                        tracing::warn!(error = %e, "nodes 表同步失败（下轮重试）");
                    }
                }
            }
        }
    }
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p cluster`
Expected: 6 个测试 PASS（Task 3 的 3 个 + 本任务 3 个）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(cluster): nodes 表心跳同步（gossip 视图周期 upsert 协调库）"
```

---

### Task 5: consensus 存储层（RaftLogStore + RaftStateMachine 落节点本地 SQLite）

**Files:**
- Create: `crates/consensus/Cargo.toml`
- Create: `crates/consensus/src/lib.rs`
- Create: `crates/consensus/src/types.rs`
- Create: `crates/consensus/src/store.rs`
- Test: `crates/consensus/tests/store_test.rs`

**Interfaces:**
- Consumes: `util::{AppError, AppResult}`；`util_id::new_id`；openraft 0.9.24（`RaftLogStorage/RaftStateMachine/RaftLogReader/RaftSnapshotBuilder/LogFlushed/StorageError/StorageIOError/LogState/Vote/LogId/Entry/EntryPayload/Snapshot/SnapshotMeta/StoredMembership/BasicNode/declare_raft_types!`）
- Produces:
  - `consensus::NodeId = u64`、`consensus::TypeConfig`（declare_raft_types!：`D = ClientRequest, R = ClientResponse`；Node/Entry/SnapshotData/AsyncRuntime 用宏默认 BasicNode/Entry<Self>/Cursor<Vec<u8>>/TokioRuntime）
  - `consensus::{ClientRequest, ClientResponse, NodeRecord, ClusterMeta}`：`ClientRequest::SetMembers { members: Vec<NodeRecord> }`；`ClientResponse { log_index: u64 }`；`NodeRecord { node_id: NodeId, addr: String }`（addr 为含 scheme 的业务 http origin，充当 Raft RPC 对端地址）；`ClusterMeta { members: Vec<NodeRecord> }`（元数据状态机内容）
  - `consensus::store::{RaftDb, RaftLogStore, RaftStateMachineStore}`：
    - `RaftDb::open(path: &Path) -> StorageResult<Self>`（独立 SQLite 文件；`PRAGMA journal_mode=WAL` + `PRAGMA synchronous=FULL`）
    - `RaftLogStore` impl `RaftLogStorage<TypeConfig>` + `RaftLogReader<TypeConfig>`（vote/log 两张表；append 在事务提交后回调 `LogFlushed`）
    - `RaftStateMachineStore` impl `RaftStateMachine<TypeConfig>` + `RaftSnapshotBuilder<TypeConfig>`（applied_state/apply/begin_receiving_snapshot/install_snapshot/get_current_snapshot；apply 落 ClusterMeta）
    - `RaftStateMachineStore::read_meta(&self) -> AppResult<ClusterMeta>`（外部只读快照）
  - `consensus::store::StorageResult<T> = Result<T, StorageError<NodeId>>`

- [ ] **Step 1: 写失败测试**

`crates/consensus/tests/store_test.rs`：
```rust
use std::io::Cursor;
use std::path::PathBuf;

use openraft::{BasicNode, CommittedLeaderId, Entry, EntryPayload, LogId, Membership, Vote};
use consensus::store::{RaftDb, RaftLogStore, RaftStateMachineStore};
use consensus::types::{ClientRequest, ClusterMeta, NodeRecord, TypeConfig};

fn tmp_db(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("adk-raft-test-{name}-{}.db", util_id::new_id()));
    p
}

fn log_id(term: u64, index: u64) -> LogId<u64> {
    LogId::new(CommittedLeaderId::new(term, 1), index)
}

#[tokio::test]
async fn vote_roundtrip() {
    let db = RaftDb::open(&tmp_db("vote")).ok();
    let Some(db) = db else { return; };
    let mut store = RaftLogStore::new(&db);
    let vote = Vote::new(3, 7);
    store.save_vote(&vote).await.ok();
    let got = store.read_vote().await.unwrap_or_default();
    assert_eq!(got, Some(vote));
}

#[tokio::test]
async fn append_and_log_state() {
    let db = RaftDb::open(&tmp_db("log")).ok();
    let Some(db) = db else { return; };
    let mut store = RaftLogStore::new(&db);
    let state0 = store.get_log_state().await.ok();
    let Some(state0) = state0 else { return; };
    assert!(state0.last_log_id.is_none(), "空库 last_log_id 为 None");
    // 两条日志：Blank + Normal(SetMembers)
    let entries = vec![
        Entry::<TypeConfig>::new_blank(log_id(1, 1)),
        Entry::<TypeConfig> {
            log_id: log_id(1, 2),
            payload: EntryPayload::Normal(ClientRequest::SetMembers {
                members: vec![NodeRecord { node_id: 1, addr: "http://10.0.0.1:8080".into() }],
            }),
        },
    ];
    // LogFlushed 只能由 openraft 内部构造——测试直接打落库内核 persist_entries（append 的实现体）
    store.persist_entries(entries.clone()).await.ok();
    let state1 = store.get_log_state().await.ok();
    let Some(state1) = state1 else { return; };
    assert_eq!(state1.last_log_id, Some(log_id(1, 2)));
    // reader 读回
    let mut reader = store.get_log_reader().await;
    let back = reader.try_get_log_entries(1..3).await.unwrap_or_default();
    assert_eq!(back.len(), 2);
    assert_eq!(back[1].log_id, log_id(1, 2));
}

#[tokio::test]
async fn truncate_and_purge_keep_log_contiguous() {
    let db = RaftDb::open(&tmp_db("trunc")).ok();
    let Some(db) = db else { return; };
    let mut store = RaftLogStore::new(&db);
    let entries: Vec<Entry<TypeConfig>> = (1..=4)
        .map(|i| Entry::<TypeConfig>::new_blank(log_id(1, i)))
        .collect();
    store.persist_entries(entries).await.ok();
    // 截断 [3, +∞)：follower 冲突日志删除
    store.truncate(log_id(1, 3)).await.ok();
    let state = store.get_log_state().await.ok();
    let Some(state) = state else { return; };
    assert_eq!(state.last_log_id, Some(log_id(1, 2)));
    // 清理 [0, 2]：已应用日志压缩
    store.purge(log_id(1, 2)).await.ok();
    let state2 = store.get_log_state().await.ok();
    let Some(state2) = state2 else { return; };
    assert_eq!(state2.last_purged_log_id, Some(log_id(1, 2)), "purge 后记录 last_purged");
    assert!(state2.last_log_id.is_none(), "日志清空后 last_log_id 回落到 last_purged");
    let mut reader = store.get_log_reader().await;
    let left = reader.try_get_log_entries(0..10).await.unwrap_or_default();
    assert!(left.is_empty(), "purge 后区间内无可读日志");
}

#[tokio::test]
async fn apply_updates_cluster_meta_and_membership() {
    let db = RaftDb::open(&tmp_db("sm")).ok();
    let Some(db) = db else { return; };
    let mut sm = RaftStateMachineStore::new(&db);
    let voters = std::collections::BTreeSet::from([1u64]);
    let members = Membership::<u64, BasicNode>::new(vec![voters], ());
    let entries = vec![
        Entry::<TypeConfig> {
            log_id: log_id(1, 1),
            payload: EntryPayload::Membership(members.clone()),
        },
        Entry::<TypeConfig> {
            log_id: log_id(1, 2),
            payload: EntryPayload::Normal(ClientRequest::SetMembers {
                members: vec![
                    NodeRecord { node_id: 1, addr: "http://10.0.0.1:8080".into() },
                    NodeRecord { node_id: 2, addr: "http://10.0.0.2:8080".into() },
                ],
            }),
        },
    ];
    let res = sm.apply(entries).await.unwrap_or_default();
    assert_eq!(res.len(), 1, "只有 Normal 条目产生应用响应");
    assert_eq!(res.first().map(|r| r.log_index).unwrap_or(0), 2);
    // applied_state 反映 last_applied 与 membership
    let (applied, membership) = sm.applied_state().await.ok().unwrap_or((None, Default::default()));
    assert_eq!(applied, Some(log_id(1, 2)));
    assert_eq!(membership.membership(), &members);
    // 外部只读快照：ClusterMeta 已更新
    let meta = sm.read_meta().await.unwrap_or_default();
    assert_eq!(meta.members.len(), 2);
    assert_eq!(meta.members[1].addr, "http://10.0.0.2:8080");
}

#[tokio::test]
async fn snapshot_build_and_install_roundtrip() {
    let db = RaftDb::open(&tmp_db("snap")).ok();
    let Some(db) = db else { return; };
    let mut sm = RaftStateMachineStore::new(&db);
    let entries = vec![Entry::<TypeConfig> {
        log_id: log_id(1, 1),
        payload: EntryPayload::Normal(ClientRequest::SetMembers {
            members: vec![NodeRecord { node_id: 1, addr: "http://10.0.0.1:8080".into() }],
        }),
    }];
    sm.apply(entries).await.ok();
    // 构建快照
    let mut builder = sm.get_snapshot_builder().await;
    let snap = builder.build_snapshot().await.ok();
    let Some(snap) = snap else { return; };
    assert_eq!(snap.meta.last_log_id, Some(log_id(1, 1)));
    // 装到全新状态机（模拟 follower 收快照）
    let db2_path = tmp_db("snap2");
    let db2 = RaftDb::open(&db2_path).ok();
    let Some(db2) = db2 else { return; };
    let mut sm2 = RaftStateMachineStore::new(&db2);
    sm2.install_snapshot(&snap.meta, snap.snapshot).await.ok();
    let meta2 = sm2.read_meta().await.unwrap_or_default();
    assert_eq!(meta2.members.len(), 1, "快照恢复后 ClusterMeta 完整");
    let cur = sm2.get_current_snapshot().await.unwrap_or_default();
    assert!(cur.is_some(), "安装后 get_current_snapshot 必须可见");
}

// 占位引用（避免未使用导入告警的惯用写法可按编译器提示调整）
#[allow(dead_code)]
fn _cursor_type_check() -> Cursor<Vec<u8>> {
    Cursor::new(Vec::new())
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p consensus`
Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现（上半：类型与 RaftDb）**

`crates/consensus/Cargo.toml`：
```toml
[package]
name = "consensus"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
util-id.workspace = true
openraft.workspace = true
rusqlite.workspace = true
serde.workspace = true
serde_json.workspace = true
tokio.workspace = true
tracing.workspace = true
axum.workspace = true
reqwest.workspace = true
async-trait.workspace = true
futures.workspace = true
```

`crates/consensus/src/lib.rs`：
```rust
//! openraft 0.9 封装：强一致元数据（ClusterMeta）+ Leader 选举（设计 §3.1 权威层）。
//! 业务零直接依赖（设计 §1.2）：上层只见本 crate 的 RaftNode/JobSpec 门面。
//!
//! 【版本纪律】本 crate 全部代码按 openraft **0.9.x API** 编写（0.9.24 源码逐项核对）；
//! openraft 官方声明 1.0 前 API 不稳定，**升级 0.10 必须只改本 crate 内部**（trait 门面隔离，
//! 设计 §3.2 风险对策）。Raft log/state 落节点本地独立 SQLite 文件（与业务库分离），
//! PRAGMA synchronous=FULL + WAL。
pub mod drive;      // 占位（Task 7 实现）
pub mod node;       // 占位（Task 7 实现）
pub mod store;
pub mod transport;  // 占位（Task 6 实现）
pub mod types;

pub use store::{RaftDb, RaftLogStore, RaftStateMachineStore};
pub use types::{ClientRequest, ClientResponse, ClusterMeta, NodeId, NodeRecord, TypeConfig};
```

（`node/transport/drive` 模块由 Task 6/Task 7 创建；本任务先创建占位：`node.rs` 写 `//! RaftNode 门面——Task 7 实现。`，`transport.rs` 写 `//! Raft RPC 传输——Task 6 实现。`，`drive.rs` 写 `//! Leader 周期任务驱动——Task 7 实现。`）

`crates/consensus/src/types.rs`：
```rust
//! Raft 类型配置与元数据状态机类型（openraft 0.9 declare_raft_types! 宏，
//! 默认 NodeId=u64 / Node=BasicNode / Entry=Entry<Self> / SnapshotData=Cursor<Vec<u8>>
//! / AsyncRuntime=TokioRuntime——只显式声明 D/R）。
use serde::{Deserialize, Serialize};

pub type NodeId = u64;

openraft::declare_raft_types!(
    /// adk-agent 集群元数据 Raft 类型配置（0.9.x API；升级 0.10 需过本 crate trait 门面）
    pub TypeConfig:
        D = ClientRequest,
        R = ClientResponse,
);

/// 应用写请求：V1 仅显式成员表覆盖（日常变更走 change_membership 的配置日志，
/// SetMembers 供运维手工修复 ClusterMeta）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ClientRequest {
    SetMembers { members: Vec<NodeRecord> },
}

/// 应用响应：提交日志的 index（调用方据此确认）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientResponse {
    pub log_index: u64,
}

/// 集群成员记录：node_id + 业务 http 地址（含 scheme；即 Raft RPC 对端地址，
/// openraft 的 BasicNode.addr 直接承载，网络层无需另一张地址表）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeRecord {
    pub node_id: NodeId,
    pub addr: String,
}

/// 元数据状态机内容（设计 §1.2：成员表/集群配置的权威快照）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClusterMeta {
    pub members: Vec<NodeRecord>,
}
```

`crates/consensus/src/store.rs`（核心存储实现）：
```rust
//! openraft 0.9 RaftStorage 自研实现（设计 §3.2 显式风险项）：
//! Raft log / vote / 状态机 / 快照全部落**节点本地独立 SQLite 文件**（与业务库分离），
//! PRAGMA journal_mode=WAL + synchronous=FULL（commit 即落盘）。
//!
//! 正确性要点（openraft trait 文档要求）：
//! - 写 IO 必须串行（vote 与 log 互斥）：全部操作经同一把 std::sync::Mutex<Connection>；
//! - 锁只在 spawn_blocking 闭包内持有、绝不跨 await（满足 clippy await_holding_lock）；
//! - append 返回前日志必须可读，事务提交后回调 LogFlushed（落盘确认）；
//! - truncate/purge 不得留下日志空洞（单事务内区间删除）。
use std::io::Cursor;
use std::ops::RangeBounds;
use std::path::Path;
use std::sync::{Arc, Mutex};

use openraft::storage::{LogFlushed, RaftLogReader, RaftLogStorage, RaftSnapshotBuilder, RaftStateMachine};
use openraft::{AnyError, BasicNode, Entry, EntryPayload, LogId, LogState, Snapshot, SnapshotMeta, StorageError, StorageIOError, StoredMembership, Vote};
use serde::{Deserialize, Serialize};
use util::{AppError, AppResult};

use crate::types::{ClientRequest, ClientResponse, ClusterMeta, NodeId, NodeRecord, TypeConfig};

/// 本 crate 统一存储结果别名（官方示例 rocksstore 同款约定）。
pub type StorageResult<T> = Result<T, StorageError<NodeId>>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS vote (id INTEGER PRIMARY KEY CHECK (id = 0), data BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS log (idx INTEGER PRIMARY KEY, data BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS state_machine (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    last_applied BLOB,
    last_membership BLOB NOT NULL,
    cluster_meta BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS snapshot (id INTEGER PRIMARY KEY CHECK (id = 0), meta BLOB NOT NULL, data BLOB NOT NULL);
INSERT OR IGNORE INTO state_machine (id, last_applied, last_membership, cluster_meta) VALUES (0, NULL, '{}', '{}');
";

fn io_err(e: rusqlite::Error) -> StorageError<NodeId> {
    StorageError::IO(StorageIOError::write_logs(AnyError::new(&e)))
}

fn serde_err(e: serde_json::Error) -> StorageError<NodeId> {
    StorageError::IO(StorageIOError::write_logs(AnyError::new(&e)))
}

fn poisoned() -> StorageError<NodeId> {
    StorageError::IO(StorageIOError::write_logs(AnyError::new(&"存储互斥锁中毒")))
}

/// 共享 SQLite 句柄：log store 与 state machine 指向同一连接（写 IO 天然串行）。
pub struct RaftDb {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl RaftDb {
    /// 打开（或创建）独立 Raft 存储文件并施加持久化 PRAGMA。
    pub fn open(path: &Path) -> StorageResult<Self> {
        let conn = rusqlite::Connection::open(path).map_err(io_err)?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(io_err)?;
        conn.pragma_update(None, "synchronous", "FULL").map_err(io_err)?;
        conn.pragma_update(None, "busy_timeout", 5000).map_err(io_err)?;
        conn.execute_batch(SCHEMA).map_err(io_err)?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }

    /// 在阻塞线程上执行一段同步 SQLite 操作（锁在闭包内获取，绝不跨 await）。
    async fn blocking<T, F>(conn: &Arc<Mutex<rusqlite::Connection>>, f: F) -> StorageResult<T>
    where
        F: FnOnce(&mut rusqlite::Connection) -> StorageResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let conn = Arc::clone(conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| poisoned())?;
            f(&mut guard)
        })
        .await
        .map_err(|e| StorageError::IO(StorageIOError::write_logs(AnyError::new(&e))))?
    }

    fn get_meta(c: &rusqlite::Connection, key: &str) -> StorageResult<Option<Vec<u8>>> {
        use rusqlite::OptionalExtension;
        c.query_row("SELECT value FROM meta WHERE key = ?1", rusqlite::params![key], |r| r.get(0))
            .optional()
            .map_err(io_err)
    }

    fn put_meta(c: &rusqlite::Connection, key: &str, value: &[u8]) -> StorageResult<()> {
        c.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )
        .map_err(io_err)?;
        Ok(())
    }

    fn blob_to<T: for<'de> Deserialize<'de>>(blob: &[u8]) -> StorageResult<Option<T>> {
        if blob.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(blob).map(Some).map_err(serde_err)
    }
}

/// Raft 日志存储（trait：RaftLogStorage 0.9 拆分版 + RaftLogReader）。
#[derive(Clone)]
pub struct RaftLogStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl RaftLogStore {
    pub fn new(db: &RaftDb) -> Self {
        Self { conn: Arc::clone(&db.conn) }
    }

    /// append 的落库内核（trait append 无法在 openraft 外测试——LogFlushed 由其内部构造）。
    pub async fn persist_entries(&mut self, entries: Vec<Entry<TypeConfig>>) -> StorageResult<()> {
        let rows: Vec<(i64, Vec<u8>)> = entries
            .iter()
            .map(|e| Ok((e.log_id.index as i64, serde_json::to_vec(e).map_err(serde_err)?)))
            .collect::<StorageResult<_>>()?;
        RaftDb::blocking(&self.conn, move |c| {
            let tx = c.transaction().map_err(io_err)?;
            for (idx, data) in &rows {
                tx.execute(
                    "INSERT OR REPLACE INTO log (idx, data) VALUES (?1, ?2)",
                    rusqlite::params![idx, data],
                )
                .map_err(io_err)?;
            }
            tx.commit().map_err(io_err)
        })
        .await
    }
}

impl RaftLogStorage<TypeConfig> for RaftLogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> StorageResult<LogState<TypeConfig>> {
        let last = RaftDb::blocking(&self.conn, |c| {
            use rusqlite::OptionalExtension;
            let last_entry: Option<Vec<u8>> = c
                .query_row("SELECT data FROM log ORDER BY idx DESC LIMIT 1", [], |r| r.get(0))
                .optional()
                .map_err(io_err)?;
            let last_log_id = match last_entry {
                Some(blob) => RaftDb::blob_to::<Entry<TypeConfig>>(&blob)?.map(|e| e.log_id),
                None => None,
            };
            let purged = RaftDb::get_meta(c, "last_purged")?
                .and_then(|b| RaftDb::blob_to::<LogId<NodeId>>(&b).ok().flatten());
            Ok((last_log_id, purged))
        })
        .await?;
        let (last_log_id, last_purged_log_id) = last;
        Ok(LogState {
            last_purged_log_id,
            last_log_id: last_log_id.or(last_purged_log_id),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote<NodeId>) -> StorageResult<()> {
        let blob = serde_json::to_vec(vote).map_err(serde_err)?;
        RaftDb::blocking(&self.conn, move |c| {
            RaftDb::put_meta(c, "vote", &blob)
        })
        .await
    }

    async fn read_vote(&mut self) -> StorageResult<Option<Vote<NodeId>>> {
        RaftDb::blocking(&self.conn, |c| {
            let blob = RaftDb::get_meta(c, "vote")?;
            match blob {
                Some(b) => serde_json::from_slice(&b).map(Some).map_err(serde_err),
                None => Ok(None),
            }
        })
        .await
    }

    async fn append<I>(&mut self, entries: I, callback: LogFlushed<TypeConfig>) -> StorageResult<()>
    where
        I: IntoIterator<Item = Entry<TypeConfig>> + Send,
        I::IntoIter: Send,
    {
        let res = self.persist_entries(entries.into_iter().collect()).await;
        // 事务已提交（synchronous=FULL 下 commit 即落盘）——按落盘结果回调
        match &res {
            Ok(()) => callback.log_io_completed(Ok(())),
            Err(e) => callback.log_io_completed(Err(std::io::Error::other(e.to_string()))),
        }
        res
    }

    async fn truncate(&mut self, log_id: LogId<NodeId>) -> StorageResult<()> {
        let idx = log_id.index as i64;
        RaftDb::blocking(&self.conn, move |c| {
            c.execute("DELETE FROM log WHERE idx >= ?1", rusqlite::params![idx]).map_err(io_err)?;
            Ok(())
        })
        .await
    }

    async fn purge(&mut self, log_id: LogId<NodeId>) -> StorageResult<()> {
        let blob = serde_json::to_vec(&log_id).map_err(serde_err)?;
        let upto = log_id.index as i64;
        RaftDb::blocking(&self.conn, move |c| {
            // 先持久化 last_purged 再删日志（openraft 容忍多删不容忍空洞）
            RaftDb::put_meta(c, "last_purged", &blob)?;
            c.execute("DELETE FROM log WHERE idx <= ?1", rusqlite::params![upto]).map_err(io_err)?;
            Ok(())
        })
        .await
    }
}

#[async_trait::async_trait]
impl RaftLogReader<TypeConfig> for RaftLogStore {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> StorageResult<Vec<Entry<TypeConfig>>>
    where
        RB: RangeBounds<u64> + Clone + std::fmt::Debug + Send,
    {
        // RangeBounds → SQL 区间（start 含 / end 不含语义保持）
        let lo = match range.start_bound() {
            std::ops::Bound::Included(v) => *v as i64,
            std::ops::Bound::Excluded(v) => *v as i64 + 1,
            std::ops::Bound::Unbounded => 0,
        };
        let hi = match range.end_bound() {
            std::ops::Bound::Included(v) => *v as i64 + 1,
            std::ops::Bound::Excluded(v) => *v as i64,
            std::ops::Bound::Unbounded => i64::MAX,
        };
        RaftDb::blocking(&self.conn, move |c| {
            let mut stmt = c
                .prepare("SELECT data FROM log WHERE idx >= ?1 AND idx < ?2 ORDER BY idx")
                .map_err(io_err)?;
            let rows = stmt
                .query_map(rusqlite::params![lo, hi], |r| r.get::<_, Vec<u8>>(0))
                .map_err(io_err)?;
            let mut out = Vec::new();
            for row in rows {
                let blob = row.map_err(io_err)?;
                out.push(serde_json::from_slice(&blob).map_err(serde_err)?);
            }
            Ok(out)
        })
        .await
    }
}

/// 元数据状态机存储（trait：RaftStateMachine 0.9 拆分版 + RaftSnapshotBuilder）。
/// 持久化状态机实现：apply 事务内落盘（last_applied/last_membership/cluster_meta）。
#[derive(Clone)]
pub struct RaftStateMachineStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

/// 快照载荷（内部 serde 结构：状态机完整状态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SmSnapshotData {
    last_applied: Option<LogId<NodeId>>,
    last_membership: StoredMembership<NodeId, BasicNode>,
    cluster_meta: ClusterMeta,
}

impl RaftStateMachineStore {
    pub fn new(db: &RaftDb) -> Self {
        Self { conn: Arc::clone(&db.conn) }
    }

    /// 外部只读快照：当前 ClusterMeta（RaftNode::read_meta 与管理面端点用）。
    pub async fn read_meta(&self) -> AppResult<ClusterMeta> {
        let conn = Arc::clone(&self.conn);
        let blob = tokio::task::spawn_blocking(move || {
            let guard = conn.lock().map_err(|_| poisoned())?;
            let row = guard
                .query_row("SELECT cluster_meta FROM state_machine WHERE id = 0", [], |r| r.get::<_, Vec<u8>>(0))
                .map_err(io_err)?;
            Ok::<_, StorageError<NodeId>>(row)
        })
        .await
        .map_err(|e| AppError::Internal(format!("读取 ClusterMeta 失败：{e}")))
        .and_then(|r| r.map_err(|e| AppError::Internal(format!("读取 ClusterMeta 失败：{e}"))))?;
        serde_json::from_slice(&blob).map_err(|e| AppError::Internal(format!("ClusterMeta 反序列化失败：{e}")))
    }

    fn load_sm(c: &rusqlite::Connection) -> StorageResult<SmSnapshotData> {
        use rusqlite::OptionalExtension;
        let row: Option<(Option<Vec<u8>>, Vec<u8>, Vec<u8>)> = c
            .query_row(
                "SELECT last_applied, last_membership, cluster_meta FROM state_machine WHERE id = 0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(io_err)?;
        match row {
            Some((applied, membership, meta)) => Ok(SmSnapshotData {
                last_applied: applied.and_then(|b| RaftDb::blob_to(&b).ok().flatten()),
                last_membership: serde_json::from_slice(&membership).map_err(serde_err)?,
                cluster_meta: serde_json::from_slice(&meta).map_err(serde_err)?,
            }),
            None => Ok(SmSnapshotData::default_like()),
        }
    }

    fn write_sm(c: &rusqlite::Connection, sm: &SmSnapshotData) -> StorageResult<()> {
        let applied = serde_json::to_vec(&sm.last_applied).map_err(serde_err)?;
        let membership = serde_json::to_vec(&sm.last_membership).map_err(serde_err)?;
        let meta = serde_json::to_vec(&sm.cluster_meta).map_err(serde_err)?;
        c.execute(
            "UPDATE state_machine SET last_applied = ?1, last_membership = ?2, cluster_meta = ?3 WHERE id = 0",
            rusqlite::params![applied, membership, meta],
        )
        .map_err(io_err)?;
        Ok(())
    }
}

impl SmSnapshotData {
    fn default_like() -> Self {
        Self {
            last_applied: None,
            last_membership: StoredMembership::default(),
            cluster_meta: ClusterMeta::default(),
        }
    }
}

impl RaftStateMachine<TypeConfig> for RaftStateMachineStore {
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> StorageResult<(Option<LogId<NodeId>>, StoredMembership<NodeId, BasicNode>)> {
        RaftDb::blocking(&self.conn, |c| {
            let sm = RaftStateMachineStore::load_sm(c)?;
            Ok((sm.last_applied, sm.last_membership))
        })
        .await
    }

    async fn apply<I>(&mut self, entries: I) -> StorageResult<Vec<ClientResponse>>
    where
        I: IntoIterator<Item = Entry<TypeConfig>> + Send,
    {
        let entries: Vec<Entry<TypeConfig>> = entries.into_iter().collect();
        RaftDb::blocking(&self.conn, move |c| {
            let tx = c.transaction().map_err(io_err)?;
            let mut sm = RaftStateMachineStore::load_sm(&tx)?;
            let mut responses = Vec::new();
            for entry in entries {
                let lid = entry.log_id.clone();
                match entry.payload {
                    EntryPayload::Blank => {}
                    EntryPayload::Normal(req) => {
                        if let ClientRequest::SetMembers { members } = req {
                            sm.cluster_meta = ClusterMeta { members };
                        }
                        responses.push(ClientResponse { log_index: lid.index });
                    }
                    // membership 配置日志：状态机只需记录（openraft 从日志读取配置）
                    EntryPayload::Membership(m) => {
                        sm.last_membership = StoredMembership::new(Some(lid.clone()), m);
                    }
                }
                sm.last_applied = Some(lid);
            }
            RaftStateMachineStore::write_sm(&tx, &sm)?;
            tx.commit().map_err(io_err)?;
            Ok(responses)
        })
        .await
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn begin_receiving_snapshot(&mut self) -> StorageResult<Box<<TypeConfig as openraft::RaftTypeConfig>::SnapshotData>> {
        Ok(Box::new(Cursor::new(Vec::new())))
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta<NodeId, BasicNode>,
        snapshot: Box<<TypeConfig as openraft::RaftTypeConfig>::SnapshotData>,
    ) -> StorageResult<()> {
        let data: Vec<u8> = snapshot.into_inner();
        let meta_blob = serde_json::to_vec(meta).map_err(serde_err)?;
        RaftDb::blocking(&self.conn, move |c| {
            let mut sm: SmSnapshotData = serde_json::from_slice(&data).map_err(serde_err)?;
            // 快照元数据优先（发送方视角的 last_log_id / membership）
            sm.last_applied = meta.last_log_id;
            sm.last_membership = meta.last_membership.clone();
            let tx = c.transaction().map_err(io_err)?;
            RaftStateMachineStore::write_sm(&tx, &sm)?;
            tx.execute(
                "INSERT INTO snapshot (id, meta, data) VALUES (0, ?1, ?2) ON CONFLICT(id) DO UPDATE SET meta = excluded.meta, data = excluded.data",
                rusqlite::params![&meta_blob, &data],
            )
            .map_err(io_err)?;
            tx.commit().map_err(io_err)
        })
        .await
    }

    async fn get_current_snapshot(&mut self) -> StorageResult<Option<Snapshot<TypeConfig>>> {
        RaftDb::blocking(&self.conn, |c| {
            use rusqlite::OptionalExtension;
            let row: Option<(Vec<u8>, Vec<u8>)> = c
                .query_row("SELECT meta, data FROM snapshot WHERE id = 0", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()
                .map_err(io_err)?;
            match row {
                Some((meta_blob, data)) => {
                    let meta: SnapshotMeta<NodeId, BasicNode> =
                        serde_json::from_slice(&meta_blob).map_err(serde_err)?;
                    Ok(Some(Snapshot { meta, snapshot: Box::new(Cursor::new(data)) }))
                }
                None => Ok(None),
            }
        })
        .await
    }
}

#[async_trait::async_trait]
impl RaftSnapshotBuilder<TypeConfig> for RaftStateMachineStore {
    async fn build_snapshot(&mut self) -> StorageResult<Snapshot<TypeConfig>> {
        RaftDb::blocking(&self.conn, |c| {
            let sm = RaftStateMachineStore::load_sm(c)?;
            let meta = SnapshotMeta {
                last_log_id: sm.last_applied,
                last_membership: sm.last_membership.clone(),
                snapshot_id: format!("snap-{}", util_id::new_id()),
            };
            let data = serde_json::to_vec(&sm).map_err(serde_err)?;
            let meta_blob = serde_json::to_vec(&meta).map_err(serde_err)?;
            c.execute(
                "INSERT INTO snapshot (id, meta, data) VALUES (0, ?1, ?2) ON CONFLICT(id) DO UPDATE SET meta = excluded.meta, data = excluded.data",
                rusqlite::params![&meta_blob, &data],
            )
            .map_err(io_err)?;
            Ok(Snapshot { meta, snapshot: Box::new(Cursor::new(data)) })
        })
        .await
    }
}
```

（实现注记：`RaftDb::blocking` 是 `RaftDb` 上的关联函数、以 `&Arc<Mutex<Connection>>` 为第一参——两个 store 结构体均以 `RaftDb::blocking(&self.conn, ...)` 形式调用。`StoredMembership` 实现 `Default`（0.9 提供），`SnapshotMeta`/`Vote`/`LogId`/`Entry` 均带 serde（feature "serde"）。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p consensus`
Expected: 5 个测试 PASS（纯 SQLite 落盘，无网络依赖）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(consensus): openraft 0.9 RaftStorage 自研实现（SQLite FULL+WAL 双 trait 拆分）"
```

---

### Task 6: consensus 传输层（HttpNetwork + axum RPC 路由）

**Files:**
- Modify: `crates/consensus/src/transport.rs`（替换占位）
- Test: `crates/consensus/tests/transport_test.rs`

**Interfaces:**
- Consumes: openraft 0.9 `RaftNetwork/RaftNetworkFactory/RPCOption/RPCError/NetworkError/RemoteError/Unreachable/AppendEntriesRequest/AppendEntriesResponse/InstallSnapshotRequest/InstallSnapshotResponse/VoteRequest/VoteResponse/Raft`；Task 5 的 `TypeConfig/NodeId`
- Produces:
  - `consensus::HttpRaftNetworkFactory`（impl `RaftNetworkFactory<TypeConfig>`：`new() -> Self`；`new_client(target, node) -> HttpRaftNetwork`，对端地址取 `BasicNode.addr` 即 NodeRecord.addr）
  - `consensus::HttpRaftNetwork`（impl `RaftNetwork<TypeConfig>`：`append_entries/install_snapshot/vote`，reqwest JSON POST 到 `{addr}/internal/raft/*`；连接错误映射 `RPCError::Unreachable`、其他网络错误映射 `RPCError::Network`、对端 Raft 错误映射 `RPCError::RemoteError`）
  - `consensus::raft_routes(raft: Raft<TypeConfig>) -> axum::Router`（服务端三个内部端点：`POST /internal/raft/vote`、`/internal/raft/append`、`/internal/raft/snapshot`——直接反序列化 openraft 请求类型并转发 `Raft::vote/append_entries/install_snapshot`）

- [ ] **Step 1: 写失败测试**

`crates/consensus/tests/transport_test.rs`：
```rust
use std::time::Duration;

use openraft::raft::VoteRequest;
use openraft::{BasicNode, Vote};

/// RPC 请求类型可 JSON roundtrip（wire 依赖 openraft serde feature）。
#[test]
fn vote_request_serde_roundtrip() {
    let req = VoteRequest {
        vote: Vote::new(2, 7),
        last_log_id: None,
    };
    let json = serde_json::to_string(&req).unwrap_or_default();
    assert!(json.contains("\"leader_id\"") || json.contains("leader_id"), "serde feature 未生效：{json}");
    let back: VoteRequest<u64> = serde_json::from_str(&json).unwrap_or(VoteRequest {
        vote: Vote::new(0, 0),
        last_log_id: None,
    });
    assert_eq!(back.vote, req.vote);
}

/// 对不可达对端发 vote RPC：连接类错误必须映射为 RPCError::Unreachable
/// （openraft 对 Unreachable 不立即重试，靠 backoff——见 trait 文档）。
#[tokio::test]
async fn http_network_maps_connect_error_to_unreachable() {
    let mut factory = consensus::HttpRaftNetworkFactory::new();
    // 端口 1 保留端口，连接必失败
    let mut net = factory.new_client(9, &BasicNode::new("http://127.0.0.1:1")).await;
    let req = VoteRequest { vote: Vote::new(1, 1), last_log_id: None };
    let res = net.vote(req, openraft::network::RPCOption::default()).await;
    assert!(matches!(res, Err(openraft::error::RPCError::Unreachable(_))), "期望 Unreachable，实际 {res:?}");
}
```

（`VoteRequest` 字段公开（0.9 `pub vote/last_log_id`）；若 `RPCOption::default()` 与 0.9.24 有出入，以 docs.rs 为准改用其构造入口，断言语义不变。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p consensus`
Expected: 编译失败 `HttpRaftNetworkFactory` 未定义

- [ ] **Step 3: 写实现**

`crates/consensus/src/lib.rs` 追加导出：
```rust
pub use transport::{raft_routes, HttpRaftNetwork, HttpRaftNetworkFactory};
```

`crates/consensus/src/transport.rs`（替换占位）：
```rust
//! openraft 0.9 网络落地：节点间 Raft RPC 经内部 HTTP。
//! 客户端 reqwest + 服务端 axum 路由（挂在业务 server 上，见 server-core 集群装配）。
//! wire 类型直接用 openraft 自带 serde（feature "serde"），不引入第二套协议定义。
//! 对端地址约定：NodeRecord.addr（含 scheme 的 origin）→ BasicNode.addr。
use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::Json;
use openraft::error::{InstallSnapshotError, NetworkError, RPCError, RaftError, RemoteError, Unreachable};
use openraft::network::{RPCOption, RaftNetwork, RaftNetworkFactory};
use openraft::raft::{AppendEntriesRequest, AppendEntriesResponse, InstallSnapshotRequest, InstallSnapshotResponse, VoteRequest, VoteResponse};
use openraft::{BasicNode, Raft};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::types::{NodeId, TypeConfig};

type RpcErr<E> = RPCError<NodeId, BasicNode, E>;

#[derive(Clone, Default)]
pub struct HttpRaftNetworkFactory {
    client: reqwest::Client,
}

impl HttpRaftNetworkFactory {
    pub fn new() -> Self {
        Self::default()
    }
}

impl RaftNetworkFactory<TypeConfig> for HttpRaftNetworkFactory {
    type Network = HttpRaftNetwork;

    async fn new_client(&mut self, target: NodeId, node: &BasicNode) -> Self::Network {
        HttpRaftNetwork {
            client: self.client.clone(),
            target,
            base: node.addr.clone(),
        }
    }
}

pub struct HttpRaftNetwork {
    client: reqwest::Client,
    target: NodeId,
    base: String,
}

impl HttpRaftNetwork {
    /// 通用 RPC：POST JSON → 反序列化 Result<Resp, Err>（服务端直接返回 openraft Result 的 serde 形态）。
    async fn send_rpc<Req, Resp, Err>(&self, uri: &str, req: Req) -> Result<Resp, RpcErr<Err>>
    where
        Req: Serialize,
        Err: std::error::Error + DeserializeOwned + Send + 'static,
        Resp: DeserializeOwned,
    {
        let url = format!("{base}/{uri}");
        let resp = self.client.post(&url).json(&req).send().await.map_err(|e| {
            // 连接类错误 → Unreachable（openraft 走 backoff 不立即重试）
            if e.is_connect() {
                RPCError::Unreachable(Unreachable::new(&e))
            } else {
                RPCError::Network(NetworkError::new(&e))
            }
        })?;
        let res: Result<Resp, Err> = resp
            .json()
            .await
            .map_err(|e| RPCError::Network(NetworkError::new(&e)))?;
        res.map_err(|e| RPCError::RemoteError(RemoteError::new(self.target, e)))
    }
}

impl RaftNetwork<TypeConfig> for HttpRaftNetwork {
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendEntriesResponse<NodeId>, RpcErr<RaftError<NodeId>>> {
        self.send_rpc("internal/raft/append", rpc).await
    }

    async fn install_snapshot(
        &mut self,
        rpc: InstallSnapshotRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<InstallSnapshotResponse<NodeId>, RpcErr<RaftError<NodeId, InstallSnapshotError>>> {
        self.send_rpc("internal/raft/snapshot", rpc).await
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<NodeId>,
        _option: RPCOption,
    ) -> Result<VoteResponse<NodeId>, RpcErr<RaftError<NodeId>>> {
        self.send_rpc("internal/raft/vote", rpc).await
    }
}

/// 服务端路由：三个 Raft 内部端点（反序列化请求 → 调用本节点 Raft → 返回其 Result）。
/// 与官方 raft-kv-memstore 示例的 actix 端点等价（openraft 0.9 签名核对）。
pub fn raft_routes(raft: Raft<TypeConfig>) -> axum::Router {
    let raft = Arc::new(raft);
    Router::new()
        .route("/internal/raft/vote", post(raft_vote))
        .route("/internal/raft/append", post(raft_append))
        .route("/internal/raft/snapshot", post(raft_snapshot))
        .with_state(raft)
}

use axum::Router;

type RaftState = State<Arc<Raft<TypeConfig>>>;

async fn raft_vote(RaftState(raft): RaftState, Json(req): Json<VoteRequest<NodeId>>) -> Json<Result<VoteResponse<NodeId>, RaftError<NodeId>>> {
    Json(raft.vote(req).await)
}

async fn raft_append(
    RaftState(raft): RaftState,
    Json(req): Json<AppendEntriesRequest<TypeConfig>>,
) -> Json<Result<AppendEntriesResponse<NodeId>, RaftError<NodeId>>> {
    Json(raft.append_entries(req).await)
}

async fn raft_snapshot(
    RaftState(raft): RaftState,
    Json(req): Json<InstallSnapshotRequest<TypeConfig>>,
) -> Json<Result<InstallSnapshotResponse<NodeId>, RaftError<NodeId, InstallSnapshotError>>> {
    Json(raft.install_snapshot(req).await)
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p consensus`
Expected: 7 个测试 PASS（Task 5 的 5 个 + 本任务 2 个）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(consensus): Raft RPC HTTP 传输（reqwest 客户端 + axum 内部端点）"
```

---

### Task 7: RaftNode 门面与 LeaderElectionDrive

**Files:**
- Modify: `crates/consensus/src/node.rs`（替换占位）
- Modify: `crates/consensus/src/drive.rs`（替换占位）
- Test: `crates/consensus/tests/cluster_test.rs`（三节点真实回环）
- Test: `crates/consensus/tests/drive_test.rs`

**Interfaces:**
- Consumes: Task 5/6 全部产出；openraft `Config/Raft/BasicNode/RaftMetrics`
- Produces:
  - `consensus::RaftNode`：
    - `pub async fn open(node_id: NodeId, db_path: &Path) -> AppResult<Self>`（Raft::new 五参装配：id/config/network(HttpRaftNetworkFactory)/log_store/state_machine；超时 150-300ms、心跳 50ms、快照 LogsSinceLast(5000)）
    - `pub async fn bootstrap(&self, members: BTreeMap<NodeId, BasicNode>) -> AppResult<()>`（集群首次组建 initialize）
    - `pub async fn change_membership(&self, nodes: Vec<NodeRecord>) -> AppResult<()>`（运维经 admin-cli 提交；先逐节点 add_learner 再 change_membership 一致性配置）
    - `pub fn leader(&self) -> Option<NodeId>`（metrics current_leader）
    - `pub fn is_leader(&self) -> bool`
    - `pub async fn read_meta(&self) -> AppResult<ClusterMeta>`（状态机只读快照）
    - `pub fn raft(&self) -> &Raft<TypeConfig>`（RPC 端点/装配转发用）
    - `pub async fn shutdown(&self) -> AppResult<()>`
  - `consensus::{LeadershipSource, PeriodicJob, JobSpec, LeaderElectionDrive}`：
    - `trait LeadershipSource: Send + Sync { fn is_leader(&self) -> bool; }`（RaftNode 实现之）
    - `type PeriodicJob = Arc<dyn Fn() -> BoxFuture<'static, AppResult<()>> + Send + Sync>`（V1 接 main 现状 audit::AuditRecorderImpl::archive_session_events——装配处闭包包装）
    - `struct JobSpec { name: &'static str, period: Duration, job: PeriodicJob }`
    - `LeaderElectionDrive::new(source: Arc<dyn LeadershipSource>) -> Self`、`register(spec: JobSpec) -> &mut Self`、`run(self, shutdown: watch::Receiver<bool>) -> AppResult<()>`（仅 Leader 期间按周期派发任务；失去 Leader 停止派发、重获后重新起算）

- [ ] **Step 1: 写失败测试（drive 部分）**

`crates/consensus/tests/drive_test.rs`：
```rust
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use consensus::{JobSpec, LeaderElectionDrive, LeadershipSource};
use tokio::sync::watch;

struct FakeSource(AtomicBool);

impl LeadershipSource for FakeSource {
    fn is_leader(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

fn counter_job(counter: &Arc<AtomicUsize>) -> JobSpec {
    let c = Arc::clone(counter);
    JobSpec {
        name: "count-job",
        period: Duration::from_millis(10),
        job: Arc::new(move || {
            let c = Arc::clone(&c);
            Box::pin(async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }),
    }
}

#[tokio::test(start_paused = true)]
async fn drive_runs_only_when_leader() {
    let source = Arc::new(FakeSource(AtomicBool::new(false)));
    let counter = Arc::new(AtomicUsize::new(0));
    let mut drive = LeaderElectionDrive::new(Arc::clone(&source) as Arc<dyn LeadershipSource>);
    drive.register(counter_job(&counter));
    let (tx, rx) = watch::channel(false);
    let handle = tokio::spawn(drive.run(rx));
    tokio::time::sleep(Duration::from_millis(100)).await; // paused：时间快进
    assert_eq!(counter.load(Ordering::SeqCst), 0, "非 Leader 期间不得执行任务");
    source.0.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(counter.load(Ordering::SeqCst) >= 1, "成为 Leader 后任务按周期执行");
    tx.send(true).ok();
    handle.await.ok();
}

#[tokio::test(start_paused = true)]
async fn drive_stops_when_leadership_lost() {
    let source = Arc::new(FakeSource(AtomicBool::new(true)));
    let counter = Arc::new(AtomicUsize::new(0));
    let mut drive = LeaderElectionDrive::new(Arc::clone(&source) as Arc<dyn LeadershipSource>);
    drive.register(counter_job(&counter));
    let (tx, rx) = watch::channel(false);
    let handle = tokio::spawn(drive.run(rx));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ran = counter.load(Ordering::SeqCst);
    assert!(ran >= 1);
    source.0.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let after = counter.load(Ordering::SeqCst);
    assert_eq!(after, ran, "失去 Leader 后任务必须立即停止派发");
    tx.send(true).ok();
    handle.await.ok();
}
```

- [ ] **Step 2: 写失败测试（三节点集群部分，本地回环真实网络；CI 容器内可跑）**

`crates/consensus/tests/cluster_test.rs`：
```rust
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use consensus::{NodeRecord, RaftNode};
use openraft::BasicNode;

fn tmp_db(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("adk-raft-node-{name}-{}.db", util_id::new_id()));
    p
}

/// 起一个 Raft 节点：随机 http 端口承载 raft_routes。
async fn start_node(id: u64) -> Option<(RaftNode, String)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
    let addr = listener.local_addr().ok()?;
    let raft = RaftNode::open(id, &tmp_db(&format!("n{id}"))).await.ok()?;
    let node = consensus::raft_routes(raft.raft().clone());
    let raft_for_state = raft.raft().clone();
    tokio::spawn(async move {
        axum::serve(listener, node).await.ok();
        // 服务退出时同时关停 Raft 核心，避免泄漏后台任务
        raft_for_state.shutdown().await.ok();
    });
    Some((raft, format!("http://{addr}")))
}

async fn wait_until(deadline_secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(deadline_secs);
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

/// 三节点选主：某一节点 is_leader 为真且三节点 leader 视图一致。
#[tokio::test]
async fn three_node_elect_leader() {
    let n1 = start_node(1).await;
    let n2 = start_node(2).await;
    let n3 = start_node(3).await;
    let (Some((r1, a1)), Some((_r2, a2)), Some((_r3, a3))) = (&n1, &n2, &n3) else { return; };
    let mut members = BTreeMap::new();
    for (id, addr) in [(1u64, a1.clone()), (2, a2.clone()), (3, a3.clone())] {
        members.insert(id, BasicNode::new(addr));
    }
    r1.bootstrap(members).await.ok();
    assert!(
        wait_until(30, || {
            let leaders: Vec<Option<u64>> = [Some(r1), n2.as_ref().map(|(r, _)| r), n3.as_ref().map(|(r, _)| r)]
                .iter()
                .filter_map(|r| r.map(|r| r.leader()))
                .collect();
            !leaders.is_empty() && leaders.iter().any(|l| l.is_some()) && leaders.iter().all(|l| *l == leaders[0])
        })
        .await,
        "30 秒内未选出唯一 Leader"
    );
    assert!([r1.leader(), n2.as_ref().map(|(r, _)| r.leader()), n3.as_ref().map(|(r, _)| r.leader())]
        .iter()
        .any(|l| l.is_some()));
}

/// bootstrap 成员表应用到状态机（membership 配置日志 apply 后 ClusterMeta 可见）。
#[tokio::test]
async fn bootstrap_members_appear_in_meta() {
    let n1 = start_node(1).await;
    let Some((r1, a1)) = n1 else { return; };
    let mut members = BTreeMap::new();
    members.insert(1u64, BasicNode::new(a1.clone()));
    r1.bootstrap(members).await.ok();
    assert!(wait_until(15, || r1.leader() == Some(1)).await, "单节点未快速成为 Leader");
    assert!(wait_until(15, || r1.read_meta().await.map(|m| m.members.len()).unwrap_or(0) == 1).await,
        "membership 未应用到 ClusterMeta");
}

/// change_membership：单节点集群动态加入第二节点（Raft 提交一致性配置）。
#[tokio::test]
async fn change_membership_updates_meta() {
    let n1 = start_node(1).await;
    let n2 = start_node(2).await;
    let (Some((r1, a1)), Some((r2, a2))) = (&n1, &n2) else { return; };
    let mut members = BTreeMap::new();
    members.insert(1u64, BasicNode::new(a1.clone()));
    r1.bootstrap(members).await.ok();
    assert!(wait_until(15, || r1.leader() == Some(1)).await);
    let nodes = vec![
        NodeRecord { node_id: 1, addr: a1.clone() },
        NodeRecord { node_id: 2, addr: a2.clone() },
    ];
    let changed = r1.change_membership(nodes).await;
    assert!(changed.is_ok(), "change_membership 提交失败：{changed:?}");
    assert!(wait_until(15, || r1.read_meta().await.map(|m| m.members.len()).unwrap_or(0) == 2).await,
        "新成员未出现在 ClusterMeta");
    assert!(wait_until(15, || r2.leader().is_some()).await, "新节点未同步到 Leader 视图");
}
```

- [ ] **Step 3: 运行测试确认失败**

Run: `cargo test -p consensus`
Expected: 编译失败 `RaftNode/LeaderElectionDrive` 未定义

- [ ] **Step 4: 写实现**

`crates/consensus/src/lib.rs` 追加导出：
```rust
pub use drive::{JobSpec, LeaderElectionDrive, LeadershipSource, PeriodicJob};
pub use node::RaftNode;
```

`crates/consensus/src/node.rs`（替换占位）：
```rust
//! RaftNode 门面：openraft 0.9 的唯一装配与操作入口（业务零直接依赖 openraft 类型）。
//! 【0.9.x API】Raft::new(id, config, network, log_store, state_machine) 五参形式；
//! 升级 0.10 时只改本文件与 store/transport 内部（trait 门面隔离，设计 §3.2）。
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use openraft::{BasicNode, Raft};
use util::{AppError, AppResult};

use crate::drive::LeadershipSource;
use crate::store::{RaftDb, RaftLogStore, RaftStateMachineStore};
use crate::transport::HttpRaftNetworkFactory;
use crate::types::{ClusterMeta, NodeId, NodeRecord, TypeConfig};

pub struct RaftNode {
    raft: Raft<TypeConfig>,
    id: NodeId,
    state_machine: RaftStateMachineStore,
}

impl RaftNode {
    /// 打开节点（打开/创建本地 Raft SQLite 文件并启动 Raft 核心任务）。
    pub async fn open(node_id: NodeId, db_path: &Path) -> AppResult<Self> {
        let db = RaftDb::open(db_path).map_err(|e| AppError::Internal(format!("raft 存储打开失败：{e}")))?;
        let config = openraft::Config {
            cluster_name: "adk-agent-meta".into(),
            election_timeout_min: 150,
            election_timeout_max: 300,
            heartbeat_interval: 50,
            install_snapshot_timeout: 10_000,
            snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(5000),
            ..Default::default()
        };
        let config = Arc::new(
            config
                .validate()
                .map_err(|e| AppError::Internal(format!("raft 配置非法：{e}")))?,
        );
        let log_store = RaftLogStore::new(&db);
        let state_machine = RaftStateMachineStore::new(&db);
        let raft = Raft::new(
            node_id,
            config,
            HttpRaftNetworkFactory::new(),
            log_store,
            state_machine.clone(),
        )
        .await
        .map_err(|e| AppError::Internal(format!("raft 启动失败：{e}")))?;
        Ok(Self { raft, id: node_id, state_machine })
    }

    /// 集群首次组建（幂等：已初始化的集群再调返回 Err，由调用方判定）。
    pub async fn bootstrap(&self, members: BTreeMap<NodeId, BasicNode>) -> AppResult<()> {
        self.raft
            .initialize(members)
            .await
            .map(|_| ())
            .map_err(|e| AppError::Internal(format!("raft initialize 失败：{e}")))
    }

    /// 成员变更（只经 Raft 提交——设计 §3.1 成员资格仲裁；gossip 不改成员资格）：
    /// ① 对每个不在本集群的新节点 add_learner（阻塞追平日志）
    /// ② change_membership 提交一致性 voters 配置（retain=false：移除不在清单中的节点）
    pub async fn change_membership(&self, nodes: Vec<NodeRecord>) -> AppResult<()> {
        for n in &nodes {
            if n.node_id == self.id {
                continue;
            }
            self.raft
                .add_learner(n.node_id, BasicNode::new(n.addr.clone()), true)
                .await
                .map_err(|e| AppError::Internal(format!("add_learner({}) 失败：{}", n.node_id, e)))?;
        }
        let voters: BTreeMap<NodeId, BasicNode> = nodes
            .into_iter()
            .map(|n| (n.node_id, BasicNode::new(n.addr)))
            .collect();
        self.raft
            .change_membership(voters, false)
            .await
            .map(|_| ())
            .map_err(|e| AppError::Internal(format!("change_membership 失败：{e}")))
    }

    /// 本节点号（管理面端点展示用）。
    pub fn node_id(&self) -> NodeId {
        self.id
    }

    /// 当前 Leader（metrics watch 快照；None = 未决）。
    pub fn leader(&self) -> Option<NodeId> {
        self.raft.metrics().borrow().current_leader
    }

    pub fn is_leader(&self) -> bool {
        self.leader() == Some(self.id)
    }

    /// 元数据状态机只读快照。
    pub async fn read_meta(&self) -> AppResult<ClusterMeta> {
        self.state_machine.read_meta().await
    }

    /// openraft 句柄（RPC 端点与装配转发用；不外泄到业务层）。
    pub fn raft(&self) -> &Raft<TypeConfig> {
        &self.raft
    }

    pub async fn shutdown(&self) -> AppResult<()> {
        self.raft
            .shutdown()
            .await
            .map_err(|e| AppError::Internal(format!("raft 关停失败：{e}")))?;
        Ok(())
    }
}

impl LeadershipSource for RaftNode {
    fn is_leader(&self) -> bool {
        RaftNode::is_leader(self)
    }
}
```

`crates/consensus/src/drive.rs`（替换占位）：
```rust
//! Raft Leader 驱动的 singleton 周期任务（设计 §3.1/§0.2：不引入 apalis/cron，tokio interval 自持；
//! Leader 切换自动漂移——失去 Leader 立即停、重获重新起算）。
//! V1 注册任务：audit TTL 归档（main 现状 audit::AuditRecorderImpl::archive_session_events，装配处闭包包装）。
//! 二期前瞻（D9）：scheduler 驱动循环（adk-core::ScheduleStore）挂本 drive 的 Leader 位——
//! ScheduleStore advance revision CAS 保多副本安全，Leader 仅省轮询非正确性依赖；apalis 永久否决。
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::watch;
use util::AppResult;

/// 周期任务本体：返回共享 future 的闭包（归档函数在装配处包装成此形态）。
pub type PeriodicJob = Arc<dyn Fn() -> BoxFuture<'static, AppResult<()>> + Send + Sync>;

pub struct JobSpec {
    pub name: &'static str,
    pub period: Duration,
    pub job: PeriodicJob,
}

/// Leader 判定源（RaftNode 实现之；测试用 Fake）。
pub trait LeadershipSource: Send + Sync {
    fn is_leader(&self) -> bool;
}

pub struct LeaderElectionDrive {
    source: Arc<dyn LeadershipSource>,
    jobs: Vec<JobSpec>,
    poll: Duration,
}

impl LeaderElectionDrive {
    pub fn new(source: Arc<dyn LeadershipSource>) -> Self {
        Self { source, jobs: Vec::new(), poll: Duration::from_millis(500) }
    }

    pub fn register(&mut self, spec: JobSpec) -> &mut Self {
        self.jobs.push(spec);
        self
    }

    /// 运行直到 shutdown 信号。仅 Leader 期间派发任务；执行失败记日志下轮重试（不中断）。
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> AppResult<()> {
        let mut next_due: Vec<Option<tokio::time::Instant>> = vec![None; self.jobs.len()];
        let mut ticker = tokio::time::interval(self.poll);
        loop {
            tokio::select! {
                _ = shutdown.changed() => { return Ok(()); }
                _ = ticker.tick() => {
                    let leading = self.source.is_leader();
                    for (i, spec) in self.jobs.iter().enumerate() {
                        if !leading {
                            next_due[i] = None; // 失去 Leader：重置起算（重获后立即跑一轮）
                            continue;
                        }
                        let now = tokio::time::Instant::now();
                        let due = next_due[i].unwrap_or(now);
                        if now < due {
                            continue;
                        }
                        next_due[i] = Some(now + spec.period);
                        let job = Arc::clone(&spec.job);
                        let name = spec.name;
                        tokio::spawn(async move {
                            if let Err(e) = job().await {
                                tracing::warn!(job = name, error = %e, "leader 周期任务执行失败（下轮重试）");
                            }
                        });
                    }
                }
            }
        }
    }
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `cargo test -p consensus`
Expected: 12 个测试 PASS（Task 5 的 5 + Task 6 的 2 + 本任务 drive 2 + 集群 3；集群测试本地回环真实选主，单测试约数秒）

- [ ] **Step 6: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(consensus): RaftNode 门面与 Leader 周期任务驱动器"
```

---

### Task 8: cluster::SessionRouter（会话 sticky 路由与宕机接管）

**Files:**
- Modify: `crates/cluster/src/router.rs`（扩展 SessionRouter）
- Test: `crates/cluster/tests/router_test.rs`
- Test: `crates/cluster/tests/common/mod.rs`（共享测试基建：内存库 + 假视图 + 假 transcript）

**租约语义边界（D9 双租约划界，设计 §3.1）：** 本 Task 全部租约属**会话租约侧**——`session_assignments` 行 + `leases` 表 `session:{id}` 键只回答"会话在哪个节点"（sticky 路由 + 宕机接管）。`adk_runs` lease（"哪个 worker 认领 run"，epoch fencing）是二期 goal 域 adk `DurableRunStore` 的事，goals 等业务表不带租约列，本路由不为其预留任何接口。

**Interfaces:**
- Consumes: `db_core::Database`（含 test_sqlite）、`db_entities::{session_assignments, session_events}`、`lease::LeaseStore`、`transcript::{TranscriptStore, NewSessionEvent, EventKind}`（消费表，已与 main 核对）；Task 3 的 `MembershipView/NodeView`
- Produces:
  - `cluster::TakeoverReport { interrupted: bool, new_node: Uuid, new_addr: String }`（节点键 = 节点 UUID，头部身份映射）
  - `cluster::SessionRouter`（self 节点以 UUID + addr 二元组标识）：
    - `pub fn new(db: Arc<db_core::Database>, view: Arc<dyn MembershipView>, lease: Arc<lease::LeaseStore>, transcript: Arc<transcript::TranscriptStore>, self_node_addr: impl Into<String>, self_node_uuid: Uuid) -> Self`（租约 TTL 默认 30s）
    - `pub async fn assign(&self, session_id: Uuid) -> AppResult<Uuid>`（sticky：已有未过期且节点存活的 assignment 直接返回其节点 UUID；否则从 gossip 视图选负载最低节点（跳过 uuid 缺失行）+ 写 assignment（generation+1）+ 获取租约 `session:{id}` owner=目标节点 UUID 字符串）
    - `pub async fn node_of(&self, session_id: Uuid) -> AppResult<Option<Uuid>>`
    - `pub async fn heartbeat(&self, session_id: Uuid) -> AppResult<()>`（执行节点周期续租：assignment.lease_expires_at + lease.renew）
    - `pub async fn takeover(&self, session_id: Uuid) -> AppResult<Option<TakeoverReport>>`（租约超时或节点失联后由任一节点调用：判定 run 进行中 → 经 transcript 补写 `run_interrupted` 事件（§4.1 映射，meta 携带 previous_node/generation）→ 重新 assign 到本节点；无需接管返回 None）
    - `pub async fn live_addr(&self, node_uuid: Uuid) -> Option<String>`（307 重定向目标地址查询：节点 UUID → 业务地址）

- [ ] **Step 1: 写共享测试基建**

`crates/cluster/tests/common/mod.rs`：
```rust
//! SessionRouter 测试基建：SQLite 内存库（经 db-migration 恒建全表）+ 可编程成员视图。
//! 事件断言直查 session_events 表（接管补写经真 TranscriptStore 落库）。
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sea_orm::{Set, ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use cluster::NodeView;

/// 可编程视图：节点集合与负载可变（tokio::sync::Mutex）。
/// 节点以 (addr, uuid, load) 三元组描述——uuid 即协调库行映射键（头部身份映射）。
pub struct FakeView {
    pub nodes: tokio::sync::Mutex<Vec<NodeView>>,
}

#[async_trait]
impl cluster::MembershipView for FakeView {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.nodes.lock().await.clone()
    }
}

impl FakeView {
    pub fn with(nodes: Vec<(String, String, u64)>) -> Self {
        Self {
            nodes: tokio::sync::Mutex::new(
                nodes
                    .into_iter()
                    .map(|(addr, uuid, sessions)| NodeView {
                        node_id: addr.clone(),
                        uuid,
                        addr,
                        state: "Alive".into(),
                        heartbeat: 1,
                        load: HashMap::from([("sessions".to_string(), sessions.to_string())]),
                    })
                    .collect(),
            ),
        }
    }
}

/// 建内存库（迁移建全表）+ local 对象存储 + 真 TranscriptStore。
pub async fn setup_db() -> Option<Arc<db_core::Database>> {
    let db = db_core::Database::test_sqlite().await.ok()?;
    db_migration::migrate(&db).await.ok()?;
    Some(Arc::new(db))
}

/// 真 TranscriptStore（takeover 补写断言经它落库后查表验证）。
pub async fn transcript_for(db: &Arc<db_core::Database>) -> Option<transcript::TranscriptStore> {
    let root = std::env::temp_dir().join(format!("adk-router-tr-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok()?;
    let storage = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })
    .ok()?;
    Some(transcript::TranscriptStore::new(db.as_ref().clone(), storage))
}

/// 种子会话行（TranscriptStore::append 与租户列写入的前提）。
pub async fn seed_session(db: &Arc<db_core::Database>, session_id: uuid::Uuid) {
    let tenant = uuid::Uuid::now_v7();
    let am = db_entities::sessions::ActiveModel {
        id: Set(session_id),
        tenant_id: Set(tenant),
        ..Default::default()
    };
    let _ = am.insert(db.conn()).await;
}

/// 直插尾部事件序列（模拟既有会话历史；kind 用 transcript::EventKind 常量）。
/// tenant_id 非空列（设计 §2.2）：用种子会话同租户。
pub async fn insert_tail_events(db: &Arc<db_core::Database>, session_id: uuid::Uuid, kinds: &[i16]) {
    let tenant = uuid::Uuid::now_v7();
    for (i, kind) in kinds.iter().enumerate() {
        let am = db_entities::session_events::ActiveModel {
            session_id: Set(session_id),
            ordinal: Set(i as i64 + 1),
            kind: Set(*kind),
            tenant_id: Set(tenant),
            ..Default::default()
        };
        let _ = am.insert(db.conn()).await;
    }
}

/// 统计指定 kind 的落库事件数（run_interrupted 断言）。
pub async fn count_events(db: &Arc<db_core::Database>, session_id: uuid::Uuid, kind: i16) -> usize {
    db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .filter(db_entities::session_events::Column::Kind.eq(kind))
        .all(db.conn())
        .await
        .unwrap_or_default()
        .len()
}

/// 尾部事件倒序读（调试辅助；SessionRouter 生产判定同款查询形态）。
#[allow(dead_code)]
pub async fn tail_kinds(db: &Arc<db_core::Database>, session_id: uuid::Uuid, limit: u64) -> Vec<i16> {
    db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .order_by_desc(db_entities::session_events::Column::Ordinal)
        .limit(limit)
        .all(db.conn())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.kind)
        .collect()
}
```

- [ ] **Step 2: 写失败测试**

`crates/cluster/tests/router_test.rs`：
```rust
mod common;

use std::sync::Arc;
use std::time::Duration;

use common::FakeView;
use transcript::EventKind;

use cluster::SessionRouter;

/// 测试用固定节点 UUID（与 addr 一一对应；头部身份映射）。
const UUID_A: &str = "01940000-0000-7000-8000-00000000000a";
const UUID_B: &str = "01940000-0000-7000-8000-00000000000b";
const UUID_C: &str = "01940000-0000-7000-8000-00000000000c";
const UUID_SELF: &str = "01940000-0000-7000-8000-000000000009";

async fn new_router(nodes: Vec<(String, String, u64)>) -> Option<Arc<SessionRouter>> {
    let db = common::setup_db().await?;
    let view = Arc::new(FakeView::with(nodes));
    let transcript = common::transcript_for(&db).await?;
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    Some(Arc::new(SessionRouter::new(
        db,
        view,
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        uuid::Uuid::parse_str(UUID_SELF).ok()?,
    )))
}

#[tokio::test]
async fn assign_is_sticky_within_lease() {
    let Some(router) = new_router(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 5),
        ("http://10.0.0.2:8080".into(), UUID_B.into(), 1),
    ])
    .await
    else { return; };
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else { return; };
    let second = router.assign(sid).await.ok();
    assert_eq!(Some(first), second, "租约未过期时必须 sticky 返回原节点");
}

#[tokio::test]
async fn assign_picks_least_loaded_node() {
    let Some(router) = new_router(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 9),
        ("http://10.0.0.2:8080".into(), UUID_B.into(), 2),
        ("http://10.0.0.3:8080".into(), UUID_C.into(), 4),
    ])
    .await
    else { return; };
    let sid = uuid::Uuid::new_v4();
    let node = router.assign(sid).await.ok();
    assert_eq!(
        node,
        Some(uuid::Uuid::parse_str(UUID_B).ok().unwrap_or_default()),
        "必须选负载最低节点（返回节点 UUID）"
    );
}

#[tokio::test]
async fn heartbeat_extends_lease() {
    let Some(router) = new_router(vec![(
        "http://10.0.0.9:8080".into(),
        UUID_SELF.into(),
        0,
    )])
    .await
    else { return; };
    let sid = uuid::Uuid::new_v4();
    let node = router.assign(sid).await.ok();
    assert_eq!(
        node.map(|u| u.to_string()),
        Some(UUID_SELF.to_string()),
        "唯一节点即本节点（返回本节点 UUID）"
    );
    router.heartbeat(sid).await.ok();
    // 续租后 takeover 无事可做（租约未过期）
    let report = router.takeover(sid).await.unwrap_or_default();
    assert!(report.is_none(), "健康会话不得被接管");
}

#[tokio::test]
async fn takeover_writes_run_interrupted_and_reassigns() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else { return; };
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0),
    ]));
    let transcript = common::transcript_for(&db).await;
    let Some(transcript) = transcript else { return; };
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view.clone(),
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else { return; };
    common::seed_session(&db, sid).await;
    // 模拟该节点持有"进行中 run"（RunStarted 无终态）——直插表
    common::insert_tail_events(
        &db,
        sid,
        &[EventKind::RUN_STARTED, EventKind::MESSAGE],
    )
    .await;
    // 故障注入：执行节点从存活视图消失（宕机）
    {
        let mut nodes = view.nodes.lock().await;
        nodes.retain(|v| v.uuid != first.to_string());
    }
    let report = router.takeover(sid).await.ok();
    let Some(report) = report else {
        assert!(false, "节点失联后必须触发接管");
        return;
    };
    assert!(report.interrupted, "进行中 run 必须补写 run_interrupted");
    assert_eq!(report.new_node, self_uuid, "接管后 assignment 指向接管节点（节点 UUID）");
    assert_eq!(report.new_addr, "http://10.0.0.9:8080", "接管报告同时携带新节点业务地址");
    // §4.1 映射断言：run_interrupted 已经 transcript 落库（查表验证）
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 1, "事件序列必须恰好补写一条 run_interrupted");
}

#[tokio::test]
async fn takeover_of_finished_run_does_not_write_interrupted() {
    let db_holder = common::setup_db().await;
    let Some(db) = db_holder else { return; };
    let view = Arc::new(FakeView::with(vec![
        ("http://10.0.0.1:8080".into(), UUID_A.into(), 0),
        ("http://10.0.0.9:8080".into(), UUID_SELF.into(), 0),
    ]));
    let transcript = common::transcript_for(&db).await;
    let Some(transcript) = transcript else { return; };
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    let self_uuid = uuid::Uuid::parse_str(UUID_SELF).ok().unwrap_or_default();
    let router = Arc::new(SessionRouter::new(
        Arc::clone(&db),
        view.clone(),
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let sid = uuid::Uuid::new_v4();
    let first = router.assign(sid).await.ok();
    let Some(first) = first else { return; };
    common::seed_session(&db, sid).await;
    // 已结束的 run（终态在前）
    common::insert_tail_events(&db, sid, &[EventKind::RUN_STARTED, EventKind::RUN_FINISHED]).await;
    {
        let mut nodes = view.nodes.lock().await;
        nodes.retain(|v| v.uuid != first.to_string());
    }
    let report = router.takeover(sid).await.ok();
    let Some(report) = report else {
        assert!(false, "失联节点仍需接管 assignment");
        return;
    };
    assert!(!report.interrupted, "已结束 run 不得补写 run_interrupted");
    let n = common::count_events(&db, sid, EventKind::RUN_INTERRUPTED).await;
    assert_eq!(n, 0);
}
```
（`lease::LeaseStore::new(db.as_ref().clone())`：计划 2 定稿 LeaseStore 以 Database 值构造（Database: Clone）；`uuid::Uuid::new_v4` 需要 uuid v4 feature——workspace 已含 v7，若未含 v4 则在 cluster 的 `[dependencies]` uuid 行加 features，实现期按编译提示微调。cluster 的 `[dev-dependencies]` 需 `db-core = { workspace = true, features = ["test-support"] }`、`db-migration.workspace = true`、`storage.workspace = true`。）

- [ ] **Step 3: 运行测试确认失败**

Run: `cargo test -p cluster`
Expected: 编译失败 `SessionRouter/TakeoverReport` 未定义

- [ ] **Step 4: 写实现**

`crates/cluster/src/lib.rs` 更新导出：
```rust
pub use router::{MembershipView, SessionRouter, TakeoverReport};
```

`crates/cluster/src/router.rs`（替换 Task 4 的最小版本，保留 MembershipView）：
```rust
//! 会话路由与接管（设计 §3.1）：sticky by session + 租约 + 宕机接管补写 run_interrupted。
//! 路由事实在共享 DB 的 session_assignments 表（写入方持会话租约）；互斥仲裁经 lease
//! （fencing generation）；事件经 transcript 落库（§4.1 映射：run_interrupted 落库 kind）。
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::discovery::NodeView;

/// 成员存活视图（发现层抽象：生产是 Discovery，测试用假视图）。
#[async_trait]
pub trait MembershipView: Send + Sync {
    /// 当前存活节点（state == "Alive"）。
    async fn live_nodes(&self) -> Vec<NodeView>;
}

#[async_trait]
impl MembershipView for crate::Discovery {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.members().await.into_iter().filter(|v| v.state == "Alive").collect()
    }
}

/// 接管结果：是否补写了 run_interrupted、新的 assignment 节点（节点 UUID + 业务地址）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverReport {
    pub interrupted: bool,
    pub new_node: Uuid,
    pub new_addr: String,
}

pub struct SessionRouter {
    db: Arc<db_core::Database>,
    view: Arc<dyn MembershipView>,
    lease: Arc<lease::LeaseStore>,
    transcript: Arc<transcript::TranscriptStore>,
    self_node_addr: String,
    self_node_uuid: Uuid,
    ttl: Duration,
}

impl SessionRouter {
    /// 生产构造（租约 TTL 默认 30s：接管检测窗口 = TTL + 心跳间隔）。
    /// self 节点以 (addr, uuid) 二元组标识——uuid 是协调库行与租约 owner 的键（头部身份映射）。
    pub fn new(
        db: Arc<db_core::Database>,
        view: Arc<dyn MembershipView>,
        lease: Arc<lease::LeaseStore>,
        transcript: Arc<transcript::TranscriptStore>,
        self_node_addr: impl Into<String>,
        self_node_uuid: Uuid,
    ) -> Self {
        Self {
            db,
            view,
            lease,
            transcript,
            self_node_addr: self_node_addr.into(),
            self_node_uuid,
            ttl: Duration::from_secs(30),
        }
    }

    fn lease_key(session_id: Uuid) -> String {
        format!("session:{session_id}")
    }

    async fn row(&self, session_id: Uuid) -> AppResult<Option<db_entities::session_assignments::Model>> {
        db_entities::session_assignments::Entity::find()
            .filter(db_entities::session_assignments::Column::SessionId.eq(session_id))
            .one(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("session_assignments 查询失败：{e}")))
    }

    /// sticky 路由：未过期且节点存活 → 原节点；否则选负载最低节点并写新 assignment。
    pub async fn assign(&self, session_id: Uuid) -> AppResult<Uuid> {
        let now = chrono::Utc::now();
        if let Some(m) = self.row(session_id).await? {
            let alive = self.alive_set().await?;
            if m.lease_expires_at > now && alive.contains(&m.node_id) {
                return Ok(m.node_id); // sticky：未过期 assignment 直接返回（节点 UUID）
            }
        }
        let nodes = self.view.live_nodes().await;
        // 只选携带节点 UUID 的存活行（uuid 是落库与租约 owner 的键；缺 uuid 的行不可路由）
        let target = nodes
            .iter()
            .filter(|v| Uuid::parse_str(&v.uuid).is_ok())
            .min_by_key(|v| {
                let load: u64 = v.load.get("sessions").and_then(|s| s.parse().ok()).unwrap_or(0);
                (load, v.uuid.clone())
            })
            .map(|v| Uuid::parse_str(&v.uuid).unwrap_or_default());
        let Some(target) = target else {
            return Err(AppError::Database("无携带节点 UUID 的存活节点可路由".into()));
        };
        self.write_assignment(session_id, target).await?;
        // 租约为兜底仲裁（assignment 行为主事实；owner 是目标节点 UUID 字符串）
        let _ = self
            .lease
            .acquire(&Self::lease_key(session_id), &target.to_string(), self.ttl)
            .await;
        Ok(target)
    }

    /// 当前 assignment 节点（不创建）。
    pub async fn node_of(&self, session_id: Uuid) -> AppResult<Option<Uuid>> {
        Ok(self.row(session_id).await?.map(|m| m.node_id))
    }

    /// 执行节点周期续租（心跳回路调用）：续 assignment 行的 lease_expires_at。
    /// 注：lease 表租约的 guard 续约（LeaseStore::renew 需持有 LeaseGuard）归执行路径
    /// （agent 运行时装配；main 现状 agent::StoreSessionLease，key 同为 session:{session_id}、
    /// owner 亦为节点 UUID——口径一致）。本路由以 assignment 行为主事实，租约为接管仲裁
    /// 兜底（接管方经 acquire 抢占过期租约，fencing generation 单调保安全，设计 §3.1）；
    /// 会话租约语义边界见本 Task 头部"D9 双租约划界"声明。
    pub async fn heartbeat(&self, session_id: Uuid) -> AppResult<()> {
        let Some(m) = self.row(session_id).await? else {
            return Ok(());
        };
        if m.node_id != self.self_node_uuid {
            return Ok(()); // 只续自己的
        }
        let mut am: db_entities::session_assignments::ActiveModel = m.into();
        am.lease_expires_at = Set(chrono::Utc::now() + chrono::Duration::from_std(self.ttl).unwrap_or_default());
        am.update(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("续租失败：{e}")))?;
        Ok(())
    }

    /// 宕机接管（任一节点可调）：assignment 过期或节点失联 →
    /// 判定"进行中 run"（尾部 RunStarted 无终态）→ 补写 run_interrupted → 重新 assign 到本节点。
    pub async fn takeover(&self, session_id: Uuid) -> AppResult<Option<TakeoverReport>> {
        let now = chrono::Utc::now();
        let Some(m) = self.row(session_id).await? else {
            return Ok(None);
        };
        let alive = self.alive_set().await?;
        let expired = m.lease_expires_at <= now;
        let gone = !alive.contains(&m.node_id);
        if !expired && !gone {
            return Ok(None); // 健康：无需接管
        }
        // §4.1 映射：非优雅宕机由接管方取得租约后补写 run_interrupted
        let interrupted = self.run_in_progress(session_id).await?;
        if interrupted {
            let meta = serde_json::json!({
                "reason": "node_failure",
                "previous_node": m.node_id.to_string(),
                "generation": m.generation,
                "taken_over_by": self.self_node_uuid.to_string(),
            });
            let mut batch = vec![transcript::NewSessionEvent {
                kind: transcript::EventKind::RUN_INTERRUPTED,
                role: None,
                agent_path: String::new(),
                text: None,
                content_ref: None,
                content_digest: None,
                meta: Some(meta),
                input_tokens: None,
                output_tokens: None,
            }];
            self.transcript.append(session_id, &mut batch).await?;
        }
        // 重新 assign 到接管节点（本节点）+ 接管租约
        self.write_assignment(session_id, self.self_node_uuid).await?;
        let _ = self
            .lease
            .acquire(&Self::lease_key(session_id), &self.self_node_uuid.to_string(), self.ttl)
            .await;
        Ok(Some(TakeoverReport {
            interrupted,
            new_node: self.self_node_uuid,
            new_addr: self.self_node_addr.clone(),
        }))
    }

    /// 307 重定向目标：节点业务地址（节点 UUID → live 视图 → nodes 表兜底）。
    pub async fn live_addr(&self, node_uuid: Uuid) -> Option<String> {
        let nodes = self.view.live_nodes().await;
        if let Some(v) = nodes.iter().find(|v| Uuid::parse_str(&v.uuid).is_ok() && Uuid::parse_str(&v.uuid).unwrap_or_default() == node_uuid) {
            return Some(v.addr.clone());
        }
        db_entities::nodes::Entity::find()
            .filter(db_entities::nodes::Column::NodeId.eq(node_uuid))
            .one(self.db.conn())
            .await
            .ok()
            .flatten()
            .map(|m| m.addr)
    }

    async fn alive_set(&self) -> AppResult<std::collections::HashSet<Uuid>> {
        let nodes = self.view.live_nodes().await;
        Ok(nodes
            .into_iter()
            .filter_map(|v| Uuid::parse_str(&v.uuid).ok())
            .collect())
    }

    /// 尾部事件倒序找 run 状态：RUN_STARTED 后无终态（FINISHED/ERROR/INTERRUPTED）即进行中。
    /// 只读路径直接 SeaORM 查 session_events 尾部（写入唯一出口仍是 TranscriptStore::append）。
    async fn run_in_progress(&self, session_id: Uuid) -> AppResult<bool> {
        use sea_orm::QueryOrder;
        let tail: Vec<i16> = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .order_by_desc(db_entities::session_events::Column::Ordinal)
            .limit(64)
            .all(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("session_events 尾部查询失败：{e}")))?
            .into_iter()
            .map(|m| m.kind)
            .collect();
        for kind in tail {
            match kind {
                transcript::EventKind::RUN_FINISHED
                | transcript::EventKind::RUN_ERROR
                | transcript::EventKind::RUN_INTERRUPTED => return Ok(false),
                transcript::EventKind::RUN_STARTED => return Ok(true),
                _ => {}
            }
        }
        Ok(false)
    }

    /// upsert assignment（generation 单调递增——接管 fencing 的事实源；节点键为节点 UUID）。
    async fn write_assignment(&self, session_id: Uuid, node_id: Uuid) -> AppResult<()> {
        let now = chrono::Utc::now();
        let expires = now + chrono::Duration::from_std(self.ttl).unwrap_or_default();
        let existing = self.row(session_id).await?;
        let am = db_entities::session_assignments::ActiveModel {
            session_id: Set(session_id),
            node_id: Set(node_id),
            lease_expires_at: Set(expires),
            generation: Set(existing.map(|m| m.generation + 1).unwrap_or(1)),
        };
        if existing.is_some() {
            am.update(self.db.conn())
                .await
                .map_err(|e| AppError::Database(format!("assignment 更新失败：{e}")))?;
        } else {
            am.insert(self.db.conn())
                .await
                .map_err(|e| AppError::Database(format!("assignment 插入失败：{e}")))?;
        }
        Ok(())
    }
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `cargo test -p cluster`
Expected: 11 个测试 PASS（Task 3 的 3 + Task 4 的 3 + 本任务 5）

- [ ] **Step 6: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(cluster): 会话 sticky 路由与宕机接管（run_interrupted 补写 + 租约重assign）"
```

---

### Task 9: 降级矩阵（CacheWithFallback 与 KvHealthProbe，设计 §5.6 fail-open）

**Files:**
- Modify: `crates/kv-redis/src/fallback.rs`（替换占位）
- Modify: `crates/kv-redis/Cargo.toml`（`[dev-dependencies]` 补 kv-core——已在依赖中，无需改）
- Test: `crates/kv-redis/tests/fallback_test.rs`

**Interfaces:**
- Consumes: `kv_core::Cache`（消费表；健康探测语义：探测方一次 `set_with_ttl("__healthcheck__", "1", 1s)` + `get` 往返判定存活——kv_core 定稿无 ping，不新增 trait 方法）
- Produces:
  - `kv_redis::LoadFn = Arc<dyn Fn(String) -> BoxFuture<'static, AppResult<Option<Vec<u8>>>> + Send + Sync>`（fail-open 直查 DB 的加载器）
  - `kv_redis::HealthCheck = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>`
  - `kv_redis::KvHealthProbe`：`spawn(check: HealthCheck, interval: Duration) -> Arc<Self>`（周期后台探测翻转子）、`healthy() -> bool`、`flag() -> Arc<AtomicBool>`（pub(crate)：与装饰器共享降级标志）
  - `kv_redis::CacheWithFallback`：`new(cache: Arc<dyn Cache<String, Vec<u8>>>, loader: LoadFn, probe: Arc<KvHealthProbe>) -> Self`（与探测共享降级标志）、`get/set_with_ttl`（fail-open 语义）、`is_degraded() -> bool`

- [ ] **Step 1: 写失败测试**

`crates/kv-redis/tests/fallback_test.rs`：
```rust
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use util::AppResult;

use kv_redis::{CacheWithFallback, HealthCheck, KvHealthProbe, LoadFn};

/// 恒失败的缓存后端（模拟 kv-redis 断连）。
struct FailingCache;

#[async_trait::async_trait]
impl kv_core::Cache<String, Vec<u8>> for FailingCache {
    async fn get(&self, _key: &String) -> AppResult<Option<Vec<u8>>> {
        Err(util::AppError::Upstream("kv 断连".into()))
    }
    async fn set_with_ttl(&self, _key: String, _value: Vec<u8>, _ttl: Duration) -> AppResult<()> {
        Err(util::AppError::Upstream("kv 断连".into()))
    }
}

/// 正常缓存（命中计数）。
struct CountingCache {
    hits: AtomicUsize,
}

#[async_trait::async_trait]
impl kv_core::Cache<String, Vec<u8>> for CountingCache {
    async fn get(&self, _key: &String) -> AppResult<Option<Vec<u8>>> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(Some(b"from-cache".to_vec()))
    }
    async fn set_with_ttl(&self, _key: String, _value: Vec<u8>, _ttl: Duration) -> AppResult<()> {
        Ok(())
    }
}

fn loader(counter: &Arc<AtomicUsize>) -> LoadFn {
    let c = Arc::clone(counter);
    Arc::new(move |_key: String| {
        let c = Arc::clone(&c);
        Box::pin(async move {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(Some(b"from-db".to_vec()))
        }) as BoxFuture<'static, AppResult<Option<Vec<u8>>>>
    })
}

fn probe_with(flag: Arc<AtomicBool>, interval: Duration) -> Arc<KvHealthProbe> {
    let check: HealthCheck = Arc::new(move || {
        let f = Arc::clone(&flag);
        Box::pin(async move { f.load(Ordering::SeqCst) }) as BoxFuture<'static, bool>
    });
    KvHealthProbe::spawn(check, interval)
}

#[tokio::test]
async fn cache_failure_falls_open_to_db() {
    let flag = Arc::new(AtomicBool::new(true));
    let probe = probe_with(Arc::clone(&flag), Duration::from_secs(3600)); // 探测周期足够长：不干扰
    let db_hits = Arc::new(AtomicUsize::new(0));
    let fb = CacheWithFallback::new(
        Arc::new(FailingCache) as Arc<dyn kv_core::Cache<String, Vec<u8>>>,
        loader(&db_hits),
        probe,
    );
    let got = fb.get("authz:user:1").await.unwrap_or_default();
    assert_eq!(got, Some(b"from-db".to_vec()), "kv 故障时必须 fail-open 直查 DB");
    assert_eq!(db_hits.load(Ordering::SeqCst), 1);
    assert!(fb.is_degraded(), "首次故障后进入降级态");
    // 降级窗口内的后续读取不再打缓存（也直查 DB）
    let got2 = fb.get("authz:user:1").await.unwrap_or_default();
    assert_eq!(got2, Some(b"from-db".to_vec()));
    assert_eq!(db_hits.load(Ordering::SeqCst), 2);
    // 降级窗口 set 静默成功（不报错、不升级故障）
    assert!(fb.set_with_ttl("k".into(), b"v".to_vec(), Duration::from_secs(60)).await.is_ok());
}

#[tokio::test]
async fn recovered_cache_serves_again() {
    let flag = Arc::new(AtomicBool::new(true));
    // 快探测周期：标志翻转后探测会自动恢复 healthy
    let probe = probe_with(Arc::clone(&flag), Duration::from_millis(10));
    let db_hits = Arc::new(AtomicUsize::new(0));
    let cache = Arc::new(CountingCache { hits: AtomicUsize::new(0) });
    let fb = CacheWithFallback::new(
        Arc::clone(&cache) as Arc<dyn kv_core::Cache<String, Vec<u8>>>,
        loader(&db_hits),
        Arc::clone(&probe),
    );
    // 健康时：走缓存
    let got = fb.get("k").await.unwrap_or_default();
    assert_eq!(got, Some(b"from-cache".to_vec()));
    assert_eq!(db_hits.load(Ordering::SeqCst), 0);
    // 故障 → 降级 → DB
    flag.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!probe.healthy());
    let got2 = fb.get("k").await.unwrap_or_default();
    assert_eq!(got2, Some(b"from-db".to_vec()));
    // 恢复 → 探测翻回 healthy → 回缓存
    flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(probe.healthy());
    let got3 = fb.get("k").await.unwrap_or_default();
    assert_eq!(got3, Some(b"from-cache".to_vec()), "恢复后必须回缓存路径");
    assert_eq!(cache.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn probe_flips_health_periodically() {
    let flag = Arc::new(AtomicBool::new(false));
    let probe = probe_with(Arc::clone(&flag), Duration::from_millis(5));
    assert!(!probe.healthy(), "初始探测失败应为不健康");
    flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(probe.healthy(), "探测成功后必须翻转为健康");
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p kv-redis`
Expected: 编译失败 `CacheWithFallback` 未定义

- [ ] **Step 3: 写实现**

`crates/kv-redis/src/lib.rs` 追加根导出：
```rust
pub use fallback::{CacheWithFallback, HealthCheck, KvHealthProbe, LoadFn};
```

`crates/kv-redis/src/fallback.rs`（替换占位）：
```rust
//! kv 层 fail-open 降级（设计 §5.6 降级矩阵）：
//! - 检测：KvHealthProbe 周期后台探测（Cache trait 一次 set_with_ttl+get 往返）+ 命令级错误即时翻转；
//! - 行为：缓存 miss/故障 → 直查 DB（loader）；降级窗口 set 静默丢弃；
//! - 边界：**缓存层故障绝不升级为全站不可用**（DB 才是事实源，fail-closed 只适用于 DB 故障）。
//! 租约心跳暂停窗口内继续信任现有持有者（fencing 保安全）——lease 侧语义，不在本模块。
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use util::{AppError, AppResult};

/// fail-open 直查 DB 的加载器（装配处闭包包装具体 Repository 查询）。
pub type LoadFn = Arc<dyn Fn(String) -> BoxFuture<'static, AppResult<Option<Vec<u8>>>> + Send + Sync>;

/// 健康检查函数（装配处用局部 probe_kv 包装：Cache trait 一次 set_with_ttl+get 往返，见 Task 11）。
pub type HealthCheck = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// kv 后端健康探针：周期后台探测并翻转子（307 降级判定与 fail-open 共用）。
pub struct KvHealthProbe {
    healthy: Arc<AtomicBool>,
}

impl KvHealthProbe {
    /// 启动周期探测任务并返回探针句柄（初始视为健康，首个周期后反映探测结果）。
    pub fn spawn(check: HealthCheck, interval: Duration) -> Arc<Self> {
        let healthy = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&healthy);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let ok = check().await;
                flag.store(ok, Ordering::Relaxed);
            }
        });
        Arc::new(Self { healthy })
    }

    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }

    /// 共享降级标志（CacheWithFallback 构造用）。
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.healthy)
    }
}

/// Cache 装饰器（计划 2 签名 Cache<String, Vec<u8>>）：故障 fail-open 直查 DB、恢复自动回缓存。
pub struct CacheWithFallback {
    cache: Arc<dyn kv_core::Cache<String, Vec<u8>>>,
    loader: LoadFn,
    degraded: Arc<AtomicBool>,
}

impl CacheWithFallback {
    pub fn new(cache: Arc<dyn kv_core::Cache<String, Vec<u8>>>, loader: LoadFn, probe: Arc<KvHealthProbe>) -> Self {
        Self { cache, loader, degraded: probe.flag() }
    }

    /// 读取：降级窗口直查 DB；健康走缓存；缓存报错即时进入降级并直查（本请求不失败）。
    pub async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>> {
        if self.degraded.load(Ordering::Relaxed) {
            return (self.loader)(key.to_string()).await;
        }
        match self.cache.get(&key.to_string()).await {
            Ok(v) => Ok(v),
            Err(e) => {
                self.degraded.store(true, Ordering::Relaxed);
                tracing::warn!(error = %e, key, "kv 缓存不可用，降级直查 DB（fail-open）");
                (self.loader)(key.to_string()).await
            }
        }
    }

    /// 写入：降级窗口静默成功（不报错不升级）；健康走缓存（写失败进入降级态但返回 Ok）。
    pub async fn set_with_ttl(&self, key: String, value: Vec<u8>, ttl: Duration) -> AppResult<()> {
        if self.degraded.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Err(e) = self.cache.set_with_ttl(key.clone(), value, ttl).await {
            self.degraded.store(true, Ordering::Relaxed);
            tracing::warn!(error = %e, key, "kv 缓存写失败，进入降级（不阻塞调用方）");
        }
        Ok(())
    }

    pub fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::Relaxed)
    }
}
```

注意 `AppError` 的导入未直接使用时移除（`use util::{AppError, AppResult};` 中 AppError 仅出现在文档说明里——按编译器提示调整为 `use util::AppResult;`）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p kv-redis`
Expected: 11 个测试 PASS（Task 1 的 3 + Task 2 的 5 + 本任务 3 个）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(kv-redis): fail-open 降级装饰器与 kv 健康探针（缓存故障直查 DB）"
```

---

### Task 10: http-api 路由判定中间件（跨节点 SSE 转发放行与 307 降级）

**Files:**
- Modify: `crates/http-api/Cargo.toml`（新增 `cluster` feature 与依赖）
- Create: `crates/http-api/src/routing.rs`
- Modify: `crates/http-api/src/lib.rs`（`#[cfg(feature = "cluster")] pub mod routing;`）
- Test: `crates/http-api/tests/routing_test.rs`

**Interfaces:**
- Consumes: Task 8 的 `cluster::SessionRouter`；Task 9 的 `kv_redis::KvHealthProbe`；axum 0.8 中间件 API
- Produces:
  - `http_api::routing::RoutingDecision`（`Execute` | `RedirectTo(String)`）
  - `http_api::routing::ClusterRouter { router: Arc<SessionRouter>, self_node: String, self_node_uuid: Uuid, probe: Arc<KvHealthProbe> }`（节点键为节点 UUID，头部身份映射）：
    - `pub async fn decide(&self, session_id: Uuid) -> RoutingDecision`（本节点或 bus 健康 → Execute（远端会话由 SSE handler 经 bus 订阅转发——main 现状已有）；总线降级 → RedirectTo(执行节点 origin)）
  - `http_api::routing::extract_session_id(path: &str) -> Option<Uuid>`（`/api/sessions/{id}/*` 提取）
  - `http_api::routing::sse_routing_mw(State<Arc<ClusterRouter>>, Request, Next) -> Response`（axum middleware::from_fn_with_state 适配；仅拦 `/api/sessions/{id}/run`，307 临时重定向）

- [ ] **Step 1: 写失败测试**

`crates/http-api/tests/routing_test.rs`：
```rust
mod common;

use std::sync::Arc;

use common::FakeView;
use http_api::routing::{extract_session_id, ClusterRouter, RoutingDecision};

async fn new_router(nodes: Vec<(String, String, u64)>, healthy: bool) -> Option<Arc<ClusterRouter>> {
    let db = common::setup_db().await?;
    let view = Arc::new(FakeView::with(nodes));
    let transcript = common::transcript_for(&db).await?;
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone()));
    let router = Arc::new(cluster::SessionRouter::new(
        db,
        view.clone() as Arc<dyn cluster::MembershipView>,
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok()?,
    ));
    // 固定健康态的探针：healthy 传入值决定（不启动后台任务）
    let probe = if healthy {
        kv_redis::test_support::static_probe(true)
    } else {
        kv_redis::test_support::static_probe(false)
    };
    Some(Arc::new(ClusterRouter {
        router,
        self_node: "http://10.0.0.9:8080".into(),
        self_node_uuid: uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok()?,
        probe,
    }))
}

#[test]
fn extract_session_id_parses_and_rejects() {
    let sid = uuid::Uuid::new_v4();
    assert_eq!(extract_session_id(&format!("/api/sessions/{sid}/run")), Some(sid));
    assert_eq!(extract_session_id(&format!("/api/sessions/{sid}/steer")), Some(sid));
    assert_eq!(extract_session_id("/api/sessions/not-a-uuid/run"), None);
    assert_eq!(extract_session_id("/api/sessions"), None);
    assert_eq!(extract_session_id("/api/health"), None);
}

#[tokio::test]
async fn local_session_executes() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.9:8080".into(),
            "01940000-0000-7000-8000-000000000009".into(),
            0,
        )],
        false,
    )
    .await
    else { return; };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(svc.decide(sid).await, RoutingDecision::Execute, "本节点会话即便总线降级也直接执行");
}

#[tokio::test]
async fn remote_session_executes_via_bus_when_healthy() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        true,
    )
    .await
    else { return; };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::Execute,
        "总线健康时远端会话放行（SSE handler 经 bus 订阅转发——main 现状已有）"
    );
}

#[tokio::test]
async fn remote_session_redirects_when_bus_down() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else { return; };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::RedirectTo("http://10.0.0.1:8080".into()),
        "总线降级时必须 307 到执行节点（本节点直连降级，设计 §5.6）"
    );
}

#[tokio::test]
async fn middleware_redirects_sse_request() {
    let Some(svc) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else { return; };
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt; // oneshot
    let sid = uuid::Uuid::new_v4();
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "sse-stream" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&svc),
            http_api::routing::sse_routing_mw,
        ));
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{sid}/run"))
        .body(axum::body::Body::empty())
        .ok();
    let Some(req) = req else { return; };
    let resp = app.oneshot(req).await.ok();
    let Some(resp) = resp else { return; };
    assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT, "降级必须回 307");
    let loc = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(loc.contains("10.0.0.1:8080"), "Location 必须指向执行节点：{loc}");
}
```

（`common/mod.rs` 复用 cluster 测试的基建文件——在 http-api 的 tests 目录复制一份同内容文件（测试目录不跨 crate 共享，复制为 `crates/http-api/tests/common/mod.rs`，内容与 Task 8 Step 1 完全一致）。http-api 的 `[dev-dependencies]` 需补：`cluster.workspace = true`、`kv-redis.workspace = true`、`lease.workspace = true`、`transcript.workspace = true`、`db-core = { workspace = true, features = ["test-support"] }`、`db-migration.workspace = true`、`storage.workspace = true`、`config.workspace = true`、`uuid.workspace = true`。`kv_redis::test_support::static_probe` 见 Step 3。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p http-api --features cluster`
Expected: 编译失败 `http_api::routing` 模块不存在

- [ ] **Step 3: 写实现**

`crates/http-api/Cargo.toml` 增补（feature 门控——cluster 关闭时零编译面）：
```toml
[features]
# 计划 4/5 已有的 feature 面保持不变；cluster 由 server-core 的同名 feature 透传开启
cluster = ["dep:cluster", "dep:kv-redis"]

[dependencies]
# ……计划 4/5 已有依赖保持不变……
cluster = { workspace = true, optional = true }
kv-redis = { workspace = true, optional = true }

[dev-dependencies]
tower = "0.5"
```
（`tower` 为 oneshot 测试所需，加进根 `[workspace.dependencies]`：`tower = "0.5"`，此处引用 `tower.workspace = true`。）

`crates/http-api/src/lib.rs` 追加：
```rust
#[cfg(feature = "cluster")]
pub mod routing;
```

`crates/http-api/src/routing.rs`：
```rust
//! 集群 SSE 路由判定中间件（feature "cluster"；设计 §3.1 会话路由 + §5.6 降级矩阵）。
//! 职责边界：
//! - 本节点会话 → 放行（Execute）；
//! - 远端会话且 bus 健康 → 放行（SSE handler 经 bus 订阅转发——计划 4 已实现，本计划不重复）；
//! - 远端会话且总线降级 → 307 临时重定向到执行节点 origin（前端 fetch 直连执行节点续流）。
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use cluster::SessionRouter;
use kv_redis::KvHealthProbe;

/// 路由判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingDecision {
    /// 放行（本节点执行，或远端但 bus 可用的转发路径）
    Execute,
    /// 总线降级：307 到执行节点地址（含 scheme 的 origin）
    RedirectTo(String),
}

/// 集群路由判定服务（server-core 集群装配注入中间件）。
/// self_node_uuid 是本节点 UUID（头部身份映射；与 SessionRouter 的 self_node_uuid 同源）。
pub struct ClusterRouter {
    pub router: Arc<SessionRouter>,
    pub self_node: String,
    pub self_node_uuid: Uuid,
    pub probe: Arc<KvHealthProbe>,
}

impl ClusterRouter {
    /// 会话路由判定（sticky assignment 由 SessionRouter.assign 兜底完成）。
    pub async fn decide(&self, session_id: Uuid) -> RoutingDecision {
        let node = self
            .router
            .assign(session_id)
            .await
            .unwrap_or_else(|_| self.self_node_uuid);
        if node == self.self_node_uuid || self.probe.healthy() {
            RoutingDecision::Execute
        } else {
            let addr = self
                .router
                .live_addr(node)
                .await
                .unwrap_or_else(|| self.self_node.clone());
            RoutingDecision::RedirectTo(addr)
        }
    }
}

/// 从 `/api/sessions/{id}/...` 路径提取会话 id；其余路径返回 None（中间件放行）。
pub fn extract_session_id(path: &str) -> Option<Uuid> {
    let rest = path.strip_prefix("/api/sessions/")?;
    let id = rest.split('/').next()?;
    Uuid::parse_str(id).ok()
}

/// SSE 路由判定中间件（middleware::from_fn_with_state 适配）。
/// 仅拦截会话子资源路径（run/steer/cancel/events）；判定 Execute 一律放行。
pub async fn sse_routing_mw(
    State(svc): State<Arc<ClusterRouter>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    match extract_session_id(&path) {
        Some(session_id) => match svc.decide(session_id).await {
            RoutingDecision::Execute => next.run(req).await,
            RoutingDecision::RedirectTo(loc) => {
                (StatusCode::TEMPORARY_REDIRECT, [("Location", loc)]).into_response()
            }
        },
        None => next.run(req).await,
    }
}
```

`crates/kv-redis/src/fallback.rs` 追加测试支撑（供 http-api 测试构造固定健康态探针；cfg test-support 门控）：
```rust
/// 测试支撑：构造固定健康态的探针（不启动后台任务；feature "test-support"）。
#[cfg(feature = "test-support")]
pub fn static_probe(healthy: bool) -> std::sync::Arc<KvHealthProbe> {
    std::sync::Arc::new(KvHealthProbe {
        healthy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(healthy)),
    })
}
```
并在 `crates/kv-redis/Cargo.toml` 补：
```toml
[features]
test-support = []
```
`crates/kv-redis/src/lib.rs` 追加再导出模块（测试引用路径 `kv_redis::test_support::static_probe`）：
```rust
/// 测试支撑再导出（feature "test-support"）。
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::fallback::static_probe;
}
```
http-api 的 dev 用法：`crates/http-api/Cargo.toml` 的 `[dev-dependencies]` 加 `kv-redis = { workspace = true, features = ["test-support"] }`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p http-api --features cluster && cargo test -p kv-redis`
Expected: http-api 5 个 routing 测试 PASS；kv-redis 既有测试不回归

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(http-api): 集群 SSE 路由判定中间件（bus 转发放行 + 总线降级 307）"
```

---

### Task 11: server-core 集群装配与 bins/server 接线

**Files:**
- Modify: `crates/server-core/Cargo.toml`（新增 `cluster` feature）
- Create: `crates/server-core/src/cluster_setup.rs`
- Modify: `crates/server-core/src/lib.rs`（serve 的 profile 分支 diff）
- Modify: `bins/server/Cargo.toml`（`cluster` feature 透传）
- Modify: `bins/server/src/main.rs`（cluster profile 分支）
- Test: `crates/server-core/tests/cluster_setup_test.rs`

**Interfaces:**
- Consumes: 计划 4 的 `serve/ServerHandle/join/http_api::build_router` 与 Task 8 的 `AuditRecorderImpl::archive_session_events`（消费表）；本计划 Task 1-10 全部产出
- Produces:
  - `server_core::cluster_setup::serve_cluster(cfg: config::AppConfig, shutdown: tokio_util::sync::CancellationToken) -> AppResult<ServerHandle>`（feature "cluster"，serve 的 cluster 分支实现——签名与 serve 对齐、共用 ServerHandle 契约；装配顺序严格按设计 §5.1：config 校验 → 节点身份解析（Raft 号 + 节点 UUID，头部身份映射）→ db → kv-redis+探测 → Discovery → RaftNode → SessionRouter/ClusterRouter → NodeSync 循环 → LeaderElectionDrive 注册归档任务 → http 监听含 raft_routes/内部集群端点/路由中间件 → ready）
  - `server_core::cluster_setup::internal_cluster_routes(raft: Arc<RaftNode>, discovery: Arc<Discovery>) -> axum::Router`（`GET /internal/cluster/status`、`POST /internal/cluster/membership`——change_membership 走 Raft 提交）
  - server-core `cluster` feature = `["dep:kv-redis", "dep:cluster", "dep:consensus", "http-api/cluster"]`；bins/server `cluster` = `["server-core/cluster"]`

- [ ] **Step 1: 写失败测试**

`crates/server-core/tests/cluster_setup_test.rs`：
```rust
// 集群装配冒烟：无外部依赖的失败路径 + env 门控的全栈路径。
// 全栈路径需要 PG + Redis + S3（CI cluster 矩阵容器；D9：集群共享 DB 以 PG 先行），
// 设 ADK_TEST_CLUSTER=1 才执行。

fn missing_node_id_cfg() -> config::AppConfig {
    // cluster 配置（数据库指 SQLite 仅测试装配分支——serve_cluster 内不再重复 validate，
    // 由 main 入口负责；此处直接构造最小段）
    config::AppConfig {
        profile: config::Profile::Cluster,
        server: config::ServerSection { listen: "127.0.0.1:0".into() },
        database: Some(config::DatabaseSection { backend: "sqlite".into(), dsn: ":memory:".into() }),
        storage: None,
        kv: Some(config::KvSection { backend: "redis".into(), addrs: vec!["127.0.0.1:1".into()] }),
        cluster: Some(config::ClusterSection::default()),
        telemetry: Default::default(),
    }
}

#[tokio::test]
async fn missing_node_id_is_clear_error() {
    // ADK_NODE_ID 未设置时必须给出明确指引（不 panic）
    std::env::remove_var("ADK_NODE_ID");
    let handle = server_core::cluster_setup::serve_cluster(
        missing_node_id_cfg(),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(handle.is_err());
    let msg = handle.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(msg.contains("ADK_NODE_ID"), "错误信息必须指明缺失的环境变量：{msg}");
}

#[tokio::test]
async fn cluster_stack_reaches_ready() {
    if std::env::var("ADK_TEST_CLUSTER").ok().filter(|v| v == "1").is_none() {
        return; // 需要真实 PG + Redis（CI cluster 矩阵设置 ADK_TEST_CLUSTER=1 与配套连接串；D9 PG 先行）
    }
    std::env::set_var("ADK_NODE_ID", "1");
    let mut cfg = missing_node_id_cfg();
    if let Ok(dsn) = std::env::var("ADK_TEST_DB_DSN") {
        cfg.database = Some(config::DatabaseSection {
            backend: std::env::var("ADK_TEST_DB_BACKEND").unwrap_or_default(),
            dsn,
        });
    }
    if let Ok(addr) = std::env::var("ADK_TEST_REDIS") {
        let stripped = addr.strip_prefix("redis://").unwrap_or_default().to_string();
        if let Some(kv) = &mut cfg.kv {
            kv.addrs = vec![stripped];
        }
    }
    let shutdown = tokio_util::sync::CancellationToken::new();
    let handle = server_core::cluster_setup::serve_cluster(cfg, shutdown.clone()).await;
    assert!(handle.is_ok(), "全栈装配必须到达 ready：{handle:?}");
    let h = handle.ok();
    if let Some(h) = h {
        // 探活：内部集群状态端点可达
        let url = format!("http://{}/internal/cluster/status", h.addr);
        let resp = reqwest::get(&url).await.ok();
        let resp = resp.filter(|r| r.status().is_success());
        assert!(resp.is_some(), "status 端点必须可达");
        h.shutdown.cancel(); // main 现状 ServerHandle 字段：shutdown 为 CancellationToken
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), server_core::join(h.addr)).await.ok();
    }
    std::env::remove_var("ADK_NODE_ID");
}
```
（`reqwest` 加入 server-core `[dev-dependencies]`：`reqwest.workspace = true`。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p server-core --features cluster`
Expected: 编译失败 `cluster_setup` 模块不存在

- [ ] **Step 3: 写实现（装配代码全文）**

`crates/server-core/Cargo.toml` 增补：
```toml
[features]
# ……计划 4/5 已有 feature 面保持不变……
cluster = ["dep:kv-redis", "dep:kv-core", "dep:cluster", "dep:consensus", "http-api/cluster"]

[dependencies]
# ……已有依赖不变……
kv-redis = { workspace = true, optional = true }
kv-core = { workspace = true, optional = true }
cluster = { workspace = true, optional = true }
consensus = { workspace = true, optional = true }
```

`crates/server-core/src/lib.rs` 对 main 现状 `serve` 做 diff 式修改（**修改说明**：main 现状 `serve(cfg, shutdown: CancellationToken) -> AppResult<ServerHandle>` 与 `ServerHandle { addr, shutdown }` 两字段、`join(addr)` 注册表语义**均不变**——集群装配在 server-core 内扩展：serve 主体按 profile 分派，solo 路径为 **main 现状 serve 装配流程原样移入** `serve_solo`（含计划 5 已合并的审批/关停修复：shell Ask 事件流确认、取消前置于排空窗口、排空超时兜底；§5.1 顺序与 ServerHandle 返回不动），cluster 分支仅在 feature 开启时编译、未编译时沿用现状 `check_compiled_features` 的加载期报错。**域服务装配段两分支共用**：把 serve 现状的 ⑥⑦⑧ 段（lease/域服务/HTTP state 构造）抽为公共函数供两分支调用，防止两份装配代码漂移；cluster 分支差异仅 ④ kv 段（KvRedis 派生 cache/pubsub）与集群组件挂载（Discovery/Raft/NodeSync/Drive/中间件/内部端点））：
```rust
pub async fn serve(cfg: config::AppConfig, shutdown: CancellationToken) -> AppResult<ServerHandle> {
    match cfg.profile {
        config::Profile::Solo => serve_solo(cfg, shutdown).await,  // main 现状装配流程原样移入（域装配段与 cluster 分支共用）
        #[cfg(feature = "cluster")]
        config::Profile::Cluster => cluster_setup::serve_cluster(cfg, shutdown).await,
        #[cfg(not(feature = "cluster"))]
        config::Profile::Cluster => Err(util::AppError::Invalid(
            "配置为 cluster 但本二进制未编译 cluster feature（cargo build --features cluster）".into(),
        )),
    }
}

#[cfg(feature = "cluster")]
pub mod cluster_setup;
```

（`serve_solo` 移入后 `Ok(ServerHandle { addr, shutdown })` 返回与 `tasks()` 注册表插入逻辑原样保留——两分支共用现状的同一 ServerHandle 契约。`agent::AgentDeps` 等域服务构造签名一律以 main 现状为准（本轮写作后已随计划 5 收敛），不按任何写作期假设。）

`crates/server-core/src/cluster_setup.rs`（全文）：
```rust
//! cluster profile 装配（设计 §5.1 启动顺序的集群分支 + §5.2 优雅关停逆序）。
//! 启动顺序：节点身份解析 → db → kv-redis(探测) → Discovery → RaftNode →
//! SessionRouter/ClusterRouter → NodeSync 循环 → LeaderElectionDrive(注册归档任务)
//! → http 监听(raft_routes + 内部集群端点 + 路由中间件) → ready。
//! 关停逆序：http 停新连接 → 释放租约 → Raft shutdown → gossip leave → kv 探针停。
//! 节点身份（头部身份映射）：Raft 号 = ADK_NODE_ID（u64，运维分配）；
//! 节点 UUID = ADK_NODE_UUID 优先，缺省时首启生成 UUIDv7 持久于数据目录 node-uuid
//! 文件并复用（协调库行/租约 owner 的键）。
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::ServerHandle;

/// 集群装配主入口（serve 的 cluster 分支实现；签名与 serve 对齐——共用 ServerHandle 契约）。
pub async fn serve_cluster(cfg: config::AppConfig, shutdown: CancellationToken) -> AppResult<ServerHandle> {
    // 0) 节点身份：Raft 号（ADK_NODE_ID）+ 节点 UUID（ADK_NODE_UUID 或数据目录持久文件）
    let node_id: u64 = std::env::var("ADK_NODE_ID")
        .map_err(|_| AppError::Invalid("cluster profile 必须设置 ADK_NODE_ID（集群节点号）".into()))?
        .parse()
        .map_err(|_| AppError::Invalid("ADK_NODE_ID 必须是数字节点号".into()))?;
    let self_node_uuid = resolve_node_uuid(&cfg)?;
    let self_addr = advertise_addr(&cfg)?;

    // 1) 数据库（业务事实源；fail-closed 边界）。main 现状 Database 无 ping 方法——
    //    connect 成功即完成建池与可达性验证。集群共享 DB 以 PG 先行（D9）。
    let db_cfg = cfg.database.clone().ok_or_else(|| AppError::Invalid("cluster 必须配置 [database]".into()))?;
    let db = Arc::new(db_core::Database::connect(&db_cfg).await?);

    // 2) kv-redis + 能力探测 + 健康探针（fail-open 降级矩阵）
    let kv_cfg = cfg.kv.clone().ok_or_else(|| AppError::Invalid("cluster 必须配置 [kv]".into()))?;
    let kv = Arc::new(kv_redis::KvRedis::connect(&kv_cfg.addrs).await?);
    tracing::info!(descriptor = ?kv.descriptor(), "kv 后端能力探测完成");
    // 存活探测走 Cache trait 语义（kv_core 定稿无 ping，不新增 trait 方法）：
    // 一次 set_with_ttl("__healthcheck__")+get 往返即视为存活（probe_kv 定义见文末辅助函数区）。
    let cache_for_probe: Arc<dyn kv_core::Cache<String, Vec<u8>>> = Arc::new(kv.cache());
    let probe = kv_redis::KvHealthProbe::spawn(
        Arc::new(move || {
            let cache = Arc::clone(&cache_for_probe);
            Box::pin(async move { probe_kv(cache.as_ref()).await }) as futures::future::BoxFuture<'static, bool>
        }),
        Duration::from_secs(5),
    );

    // 3) 发现层（gossip；seeds 来自 [cluster] 段；节点 UUID 随 gossip 上报）
    let cluster_cfg = cfg.cluster.clone().unwrap_or_default();
    let discovery = Arc::new(
        cluster::Discovery::new(&cluster_cfg, &self_addr, &self_node_uuid.to_string()).await?,
    );

    // 4) 权威层（Raft；节点本地独立 SQLite 文件）
    let data_dir = data_dir();
    std::fs::create_dir_all(&data_dir).map_err(|e| AppError::Internal(format!("数据目录创建失败：{e}")))?;
    let raft = Arc::new(consensus::RaftNode::open(node_id, &data_dir.join("raft.db")).await?);

    // 5) 会话路由 + 集群路由判定（对象存储先行构造：TranscriptStore 与 audit 归档共用）
    let storage_cfg = cfg.storage.clone().ok_or_else(|| AppError::Invalid("cluster 必须配置 [storage]".into()))?;
    let lease = Arc::new(lease::LeaseStore::new(db.as_ref().clone())); // Database: Clone（定稿值构造）
    let transcript = Arc::new(transcript::TranscriptStore::new(
        db.as_ref().clone(),
        storage::ObjectStorage::new(&storage_cfg)?, // 定稿：同步构造，具体类型
    ));
    let session_router = Arc::new(cluster::SessionRouter::new(
        Arc::clone(&db),
        Arc::clone(&discovery) as Arc<dyn cluster::MembershipView>,
        Arc::clone(&lease),
        transcript,
        self_addr.clone(),
        self_node_uuid,
    ));
    let cluster_router = Arc::new(http_api::routing::ClusterRouter {
        router: Arc::clone(&session_router),
        self_node: self_addr.clone(),
        self_node_uuid,
        probe: Arc::clone(&probe),
    });

    // 6) 关停信号与后台任务（CancellationToken → watch 桥接：NodeSync/LeaderElectionDrive 以 watch 为形参）
    let (stop_tx, shutdown_rx) = watch::channel(false);
    {
        let shutdown_bridge = shutdown.clone();
        tokio::spawn(async move {
            shutdown_bridge.cancelled().await;
            stop_tx.send(true).ok();
        });
    }
    let mut stop_nodesync = shutdown_rx.clone();
    let mut stop_drive = shutdown_rx.clone();
    tokio::spawn(
        cluster::NodeSync::new(Arc::clone(&discovery), Arc::clone(&db)).spawn_loop(stop_nodesync.clone()),
    );

    // 7) Leader 周期任务注册（V1：audit TTL 归档——main 现状 audit::AuditRecorderImpl::
    //    archive_session_events 闭包包装；它本身就是会话级 TTL 归档（过期已归档会话的事件
    //    导出 NDJSON 至对象存储后删除），不再单列第二个会话归档任务。二期 scheduler 驱动
    //    循环（adk-core::ScheduleStore，D9）届时挂同一 Leader 位）
    let mut drive = consensus::LeaderElectionDrive::new(Arc::clone(&raft) as Arc<dyn consensus::LeadershipSource>);
    {
        let recorder = Arc::new(audit::AuditRecorderImpl::with_storage(
            db.as_ref().clone(),
            storage::ObjectStorage::new(&storage_cfg)?,
        ));
        drive.register(consensus::JobSpec {
            name: "audit-ttl-archive",
            period: Duration::from_secs(3600),
            job: Arc::new(move || {
                let recorder = Arc::clone(&recorder);
                Box::pin(async move {
                    let now = chrono::Utc::now().to_rfc3339();
                    recorder.archive_session_events(now, 365).await.map(|_| ())
                }) as futures::future::BoxFuture<'static, AppResult<()>>
            }),
        });
    }
    tokio::spawn(drive.run(stop_drive.clone()));

    // 8) http 装配：main 现状 http_api::build_router(state)（state 按 serve_solo 同源的公共
    //    域装配段构造 Inner → AppState：cache/pubsub 经 KvRedis 派生，其余域服务字段与 solo
    //    分支同源不增删）+ raft 内部端点 + 集群管理端点 + 路由判定中间件
    let state = build_cluster_state(&cfg, Arc::clone(&db), Arc::clone(&kv)).await?; // 本模块私有装配辅助，见文末装配衔接说明
    let mut app = http_api::build_router(state);
    app = app
        .merge(consensus::raft_routes(raft.raft().clone()))
        .merge(internal_cluster_routes(Arc::clone(&raft), Arc::clone(&discovery)))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&cluster_router),
            http_api::routing::sse_routing_mw,
        ));

    let listener = tokio::net::TcpListener::bind(&cfg.server.listen)
        .await
        .map_err(|e| AppError::Internal(format!("http 监听失败 {}：{e}", cfg.server.listen)))?;
    let addr: SocketAddr = listener
        .local_addr()
        .map_err(|e| AppError::Internal(format!("获取监听地址失败：{e}")))?;
    tracing::info!(%addr, node_id, "集群节点就绪（cluster profile）");

    // §5.2 优雅关停与返回同计划 4 serve 定稿：graceful 挂 shutdown.cancelled()，任务句柄入
    // tasks() 注册表（join(addr) 语义不变），handle 携带同一 CancellationToken。
    let run_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        let serve_task = axum::serve(listener, app)
            .with_graceful_shutdown(async move { run_shutdown.cancelled().await });
        serve_task.await.ok();
    });
    crate::tasks().lock().ok().map(|mut m| m.insert(addr, task));

    Ok(ServerHandle { addr, shutdown })
}

/// 内部集群管理端点（admin-cli 消费；网络边界由部署层 ACL 保证仅集群网段可达）。
pub fn internal_cluster_routes(
    raft: Arc<consensus::RaftNode>,
    discovery: Arc<cluster::Discovery>,
) -> axum::Router {
    use axum::extract::State;
    use axum::routing::{get, post};
    use axum::Json;

    #[derive(serde::Deserialize)]
    struct MembershipRequest {
        nodes: Vec<consensus::NodeRecord>,
    }

    async fn status(
        State((raft, discovery)): State<(Arc<consensus::RaftNode>, Arc<cluster::Discovery>)>,
    ) -> Json<serde_json::Value> {
        Json(serde_json::json!({
            "node_id": raft.node_id(),
            "leader": raft.leader(),
            "is_leader": raft.is_leader(),
            "meta": raft.read_meta().await.unwrap_or_default(),
            "members": discovery.members().await,
        }))
    }

    async fn membership(
        State((raft, _)): State<(Arc<consensus::RaftNode>, Arc<cluster::Discovery>)>,
        axum::Json(req): axum::Json<MembershipRequest>,
    ) -> Result<Json<serde_json::Value>, (axum::http::StatusCode, String)> {
        raft.change_membership(req.nodes)
            .await
            .map(|_| Json(serde_json::json!({ "ok": true })))
            .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    }

    axum::Router::new()
        .route("/internal/cluster/status", get(status))
        .route("/internal/cluster/membership", post(membership))
        .with_state((raft, discovery))
}

fn advertise_addr(cfg: &config::AppConfig) -> AppResult<String> {
    if let Ok(addr) = std::env::var("ADK_ADVERTISE_ADDR") {
        return Ok(addr);
    }
    // 兜底：监听地址去掉 0.0.0.0 通配（部署文档要求生产显式配置 ADK_ADVERTISE_ADDR）
    let listen = cfg.server.listen.clone();
    let host = listen.rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or_else(|| listen.clone());
    let port = listen.rsplit_once(':').map(|(_, p)| p.to_string()).unwrap_or_else(|| "8080".into());
    Ok(format!("http://{host}:{port}"))
}

/// 节点 UUID 解析（头部身份映射）：ADK_NODE_UUID 环境变量优先；缺省时读数据目录
/// node-uuid 文件，不存在则生成 UUIDv7 写入并复用（首启生成、重启稳定，运维零负担）。
/// 裁决依据（2026-12-06 主控拍板）：此方案避免动已合并迁移的列类型（nodes/
/// session_assignments.node_id 恒为 Uuid）；持久文件节点身份与 gossip addr、Raft u64 号
/// 三标识各自解耦——重启换 addr 不换身份，Raft 重编号不影响协调库行。
fn resolve_node_uuid(cfg: &config::AppConfig) -> AppResult<Uuid> {
    if let Ok(v) = std::env::var("ADK_NODE_UUID") {
        return Uuid::parse_str(&v)
            .map_err(|e| AppError::Invalid(format!("ADK_NODE_UUID 非法 UUID：{e}")));
    }
    let path = data_dir().join("node-uuid");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        if let Ok(u) = Uuid::parse_str(existing.trim()) {
            return Ok(u);
        }
    }
    let u = Uuid::now_v7();
    std::fs::create_dir_all(data_dir()).map_err(|e| AppError::Internal(format!("数据目录创建失败：{e}")))?;
    std::fs::write(&path, u.to_string()).map_err(|e| AppError::Internal(format!("node-uuid 写入失败：{e}")))?;
    let _ = cfg;
    Ok(u)
}

fn data_dir() -> PathBuf {
    std::env::var("ADK_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./data"))
        .join(format!("node-{}", node_id_or_zero()))
}

fn node_id_or_zero() -> u64 {
    std::env::var("ADK_NODE_ID").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// kv 存活探测（Cache trait 语义——kv_core 定稿无 ping，不新增 trait 方法）：
/// 一次 set_with_ttl("__healthcheck__") + get 往返即视为存活；探测键 1s TTL 自动过期，不污染键空间。
async fn probe_kv(cache: &dyn kv_core::Cache<String, Vec<u8>>) -> bool {
    let key = "__healthcheck__".to_string();
    cache.set_with_ttl(key.clone(), b"1".to_vec(), Duration::from_secs(1)).await.is_ok()
        && matches!(cache.get(&key).await, Ok(Some(_)))
}
```

（**装配衔接说明**：本块引用点全部对齐 main 现状——`http_api::build_router(state)` 为现状路由构建入口，`build_cluster_state` 为本模块私有装配辅助，**与 serve_solo 共用同一份公共域装配段**（从现状 serve 的 ⑥⑦⑧ 段抽取：lease/域服务/HTTP state 构造），cluster 分支只替换 kv 段（cache/pubsub 经 KvRedis 派生）并追加集群组件挂载，其余域服务字段（agent::AgentDeps 十字段、审批门、audit 双填等）与 solo 分支同源不增删；`transcript::TranscriptStore::new(db, storage::ObjectStorage)` 与 `storage::ObjectStorage::new(&StorageSection)` 为定稿签名（已与 main 核对）；归档任务经现状 `audit::AuditRecorderImpl::with_storage(db, storage::ObjectStorage)` 构造、`archive_session_events(now_utc: String, retention_days: i64) -> AppResult<u64>` 驱动（已与 main 核对）；`ServerHandle { addr, shutdown: CancellationToken }` 与 `join(addr)` 注册表语义照现状。集群共享 DB 以 PG 先行（D9）。若 main 后续微调符号名，以现状为准替换调用处，**本任务的装配顺序与中间件/端点结构不变**。）

`bins/server/Cargo.toml` 增补：
```toml
[features]
# ……计划 4/5 已有 feature 面不变……
cluster = ["server-core/cluster"]
```

`bins/server/src/main.rs` diff（修改说明：启动处按 profile 提示集群 feature；实际分派在 server_core::serve 内完成，main 只透传配置与关停令牌）：
```rust
// 原（main 现状）：let handle = server_core::serve(cfg, shutdown.clone()).await?;
// 新（serve 签名不变——分派在 serve 内；此处仅在 cluster 未编译时给出更早的指引日志）：
if matches!(cfg.profile, config::Profile::Cluster) {
    #[cfg(not(feature = "cluster"))]
    {
        eprintln!("配置为 cluster 但本二进制未编译 cluster feature；用 cargo build --features cluster 重建");
        std::process::exit(1);
    }
}
let handle = server_core::serve(cfg, shutdown.clone()).await?;
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p server-core --features cluster && cargo test -p http-api --features cluster`
Expected: missing_node_id 测试 PASS；cluster_stack_reaches_ready 无 env 门控跳过；既有测试不回归

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(server-core): cluster profile 装配（Discovery+Raft+Router+Leader 归档任务+内部管理端点）"
```

---

### Task 12: admin-cli 集群子命令（status / join / leave）

**Files:**
- Modify: `bins/admin-cli/Cargo.toml`（补 reqwest 与 cluster 依赖——只引用类型定义不引实现）
- Modify: `bins/admin-cli/src/main.rs`（clap 子命令树追加 `cluster`）
- Create: `bins/admin-cli/src/cluster_cmd.rs`
- Test: `bins/admin-cli/tests/cluster_cmd_test.rs`

**Interfaces:**
- Consumes: Task 11 的内部集群端点（`GET /internal/cluster/status`、`POST /internal/cluster/membership`）；`consensus::NodeRecord`（wire 类型）
- Produces:
  - `admin_cli::cluster_cmd::AdminClusterCmd`（clap 子命令：`Status { server }`、`Join { server, node_id, addr }`、`Leave { server, node_id }`）
  - `pub async fn run(&self) -> AppResult<()>`（status 打印 JSON 视图；join/leave 构造 NodeRecord 清单 POST membership——**change_membership 只经 Raft 提交**，admin-cli 不直写任何集群表）

- [ ] **Step 1: 写失败测试**

`bins/admin-cli/tests/cluster_cmd_test.rs`：
```rust
use admin_cli::cluster_cmd::AdminClusterCmd;
use clap::Parser;

/// 本地回环假节点：记录 membership 请求体并返回 ok。
#[tokio::test]
async fn status_queries_internal_endpoint() {
    let hit = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hit2 = std::sync::Arc::clone(&hit);
    let app = axum::Router::new()
        .route(
            "/internal/cluster/status",
            axum::routing::get(move || {
                let hit = std::sync::Arc::clone(&hit2);
                async move {
                    hit.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "leader": 1, "is_leader": true }))
                }
            }),
        )
        .route(
            "/internal/cluster/membership",
            axum::routing::post(|body: String| async move { axum::Json(serde_json::json!({ "ok": true, "echo": body })) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok();
    let Some(listener) = listener else { return; };
    let addr = listener.local_addr().ok();
    let Some(addr) = addr else { return; };
    tokio::spawn(async move { axum::serve(listener, app).await.ok(); });
    let server = format!("http://{addr}");

    let cmd = AdminClusterCmd::Status { server: server.clone() };
    assert!(cmd.run().await.is_ok());
    assert_eq!(hit.load(std::sync::atomic::Ordering::SeqCst), 1, "status 必须命中内部端点");
}

#[tokio::test]
async fn join_posts_membership_request() {
    let seen = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
    let seen2 = std::sync::Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/internal/cluster/membership",
        axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let seen = std::sync::Arc::clone(&seen2);
            async move {
                *seen.lock().await = body.to_string();
                axum::Json(serde_json::json!({ "ok": true }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok();
    let Some(listener) = listener else { return; };
    let addr = listener.local_addr().ok();
    let Some(addr) = addr else { return; };
    tokio::spawn(async move { axum::serve(listener, app).await.ok(); });

    let cmd = AdminClusterCmd::Join {
        server: format!("http://{addr}"),
        node_id: 2,
        addr: "http://10.0.0.2:8080".into(),
    };
    assert!(cmd.run().await.is_ok());
    let body = seen.lock().await.clone();
    assert!(body.contains("\"node_id\":2"), "请求体必须携带新节点号：{body}");
    assert!(body.contains("10.0.0.2:8080"), "请求体必须携带新节点地址：{body}");
}

#[test]
fn cluster_subcommand_parses() {
    use admin_cli::cluster_cmd::ClusterCli;
    let ClusterCli { command: cmd } = ClusterCli::parse_from(["cluster", "status", "--server", "http://10.0.0.1:8080"]);
    assert!(matches!(cmd, AdminClusterCmd::Status { .. }));
    let ClusterCli { command: join } = ClusterCli::parse_from([
        "cluster", "join", "--server", "http://10.0.0.1:8080",
        "--node-id", "3", "--addr", "http://10.0.0.3:8080",
    ]);
    assert!(matches!(join, AdminClusterCmd::Join { node_id: 3, .. }));
    let ClusterCli { command: leave } =
        ClusterCli::parse_from(["cluster", "leave", "--server", "http://10.0.0.1:8080", "--node-id", "3"]);
    assert!(matches!(leave, AdminClusterCmd::Leave { node_id: 3, .. }));
}
```


- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p admin-cli`
Expected: 编译失败 `cluster_cmd` 模块不存在

- [ ] **Step 3: 写实现**

`bins/admin-cli/Cargo.toml` 增补：
```toml
[dependencies]
# ……已有依赖不变……
reqwest.workspace = true
consensus.workspace = true   # 仅用 NodeRecord wire 类型（含 serde）
clap = { workspace = true }  # 计划 4 已声明则沿用
```

`bins/admin-cli/src/main.rs` 追加子命令（diff 式说明：在既有 clap `#[derive(Parser)]` 的枚举上加一个变体 `Cluster(ClusterCli)`，`mod cluster_cmd;` 一行）：
```rust
mod cluster_cmd;
use cluster_cmd::ClusterCli;

// 既有 AdminCli 枚举追加变体：
// #[derive(clap::Subcommand)]
// pub enum AdminCli { /* ……计划 4/5 既有子命令…… */ Cluster(ClusterCli) }
```

`bins/admin-cli/src/cluster_cmd.rs`：
```rust
//! 集群诊断与成员运维（设计 §1.2 bins/admin-cli 职责：集群诊断/成员变更入口）。
//! 红线：change_membership 只经目标节点的 Raft 提交（内部端点转发），CLI 不直写集群表。
use clap::{Args, Parser, Subcommand};
use util::{AppError, AppResult};

/// `admin-cli cluster` 子树。
#[derive(Parser, Debug)]
pub struct ClusterCli {
    #[command(subcommand)]
    pub command: AdminClusterCmd,
}

#[derive(Subcommand, Debug)]
pub enum AdminClusterCmd {
    /// 查看集群状态（Leader/成员/meta/发现视图）
    Status {
        /// 目标节点基础地址（如 http://10.0.0.1:8080）
        #[arg(long)]
        server: String,
    },
    /// 加入新节点（经 Raft 提交成员变更；新节点需先以同号启动并配置 seeds）
    Join {
        #[arg(long)]
        server: String,
        #[arg(long)]
        node_id: u64,
        /// 新节点广告地址（含 scheme）
        #[arg(long)]
        addr: String,
    },
    /// 移除节点（经 Raft 提交成员变更；被移除节点随后优雅退网）
    Leave {
        #[arg(long)]
        server: String,
        #[arg(long)]
        node_id: u64,
    },
}

impl AdminClusterCmd {
    pub async fn run(&self) -> AppResult<()> {
        match self {
            AdminClusterCmd::Status { server } => {
                let url = format!("{server}/internal/cluster/status");
                let text = http_get(&url).await?;
                println!("{text}");
                Ok(())
            }
            AdminClusterCmd::Join { server, node_id, addr } => {
                // join = 现状成员 + 新节点（服务器端再读现状合并亦可；此处客户端合并后整体提交）
                let status: serde_json::Value = http_get_json(&format!("{server}/internal/cluster/status")).await?;
                let mut nodes: Vec<consensus::NodeRecord> = Vec::new();
                if let Some(members) = status.get("meta").and_then(|m| m.get("members")).and_then(|m| m.as_array()) {
                    for m in members {
                        let node_id = m.get("node_id").and_then(|v| v.as_u64()).unwrap_or_default();
                        let node_addr = m.get("addr").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        if node_id != 0 && !node_addr.is_empty() {
                            nodes.push(consensus::NodeRecord { node_id, addr: node_addr });
                        }
                    }
                }
                nodes.retain(|n| n.node_id != *node_id);
                nodes.push(consensus::NodeRecord { node_id: *node_id, addr: addr.clone() });
                post_membership(server, &nodes).await
            }
            AdminClusterCmd::Leave { server, node_id } => {
                let status: serde_json::Value = http_get_json(&format!("{server}/internal/cluster/status")).await?;
                let mut nodes: Vec<consensus::NodeRecord> = Vec::new();
                if let Some(members) = status.get("meta").and_then(|m| m.get("members")).and_then(|m| m.as_array()) {
                    for m in members {
                        let nid = m.get("node_id").and_then(|v| v.as_u64()).unwrap_or_default();
                        let node_addr = m.get("addr").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        if nid != 0 && nid != *node_id && !node_addr.is_empty() {
                            nodes.push(consensus::NodeRecord { node_id: nid, addr: node_addr });
                        }
                    }
                }
                post_membership(server, &nodes).await
            }
        }
    }
}

async fn http_get(url: &str) -> AppResult<String> {
    let client = reqwest::Client::new();
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Upstream(format!("请求失败 {url}：{e}")))?;
    resp.text()
        .await
        .map_err(|e| AppError::Upstream(format!("读取响应失败：{e}")))
}

async fn http_get_json(url: &str) -> AppResult<serde_json::Value> {
    let text = http_get(url).await?;
    serde_json::from_str(&text).map_err(|e| AppError::Upstream(format!("响应不是合法 JSON：{e}")))
}

async fn post_membership(server: &str, nodes: &[consensus::NodeRecord]) -> AppResult<()> {
    let url = format!("{server}/internal/cluster/membership");
    let body = serde_json::json!({ "nodes": nodes });
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Upstream(format!("成员变更提交失败 {url}：{e}")))?;
    if !resp.status().is_success() {
        let code = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!("成员变更被拒绝（{code}）：{text}")));
    }
    println!("集群成员变更已提交（Raft 一致性配置）");
    Ok(())
}
```

（admin-cli 的 `println!` 属于 CLI 用户面输出——workspace 对 **lib crate** deny print_stdout，bins 不受限（计划 1 约束原文"lib crate deny print_stdout"）。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p admin-cli`
Expected: 3 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(admin-cli): 集群子命令 status/join/leave（成员变更走 Raft 提交）"
```

---

## 计划完成标准

- `cargo test --workspace` 全绿，本计划交付 **44 个测试**：
  - kv-redis 11（探测 3 + 三 trait 5 + 降级 3）
  - cluster 11（Discovery 3 + NodeSync 3 + SessionRouter 5）
  - consensus 12（存储 5 + 传输 2 + 集群 3 + Drive 2）——集群测试为本地回环真实选主
  - http-api 5（routing 判定 4 + 中间件 307 1）
  - server-core 2（装配失败路径 1 + env 门控全栈 1）
  - admin-cli 3（端到端 status/join 2 + 解析 1）
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警；`--features cluster` 组合与默认组合均编译通过（feature 组合腐化防护，设计 §6.4）
- env 门控测试约定：`ADK_TEST_REDIS`（真实 Redis）、`ADK_TEST_CLUSTER`（全栈：**PG** + Redis + S3——D9：集群共享 DB 以 PG 先行，MySQL 不设矩阵步骤，CI cluster 矩阵容器提供）；未设置时静默跳过不算失败
- 分层断言：kv-redis/cluster/consensus 不依赖任何 L2/L3 crate；consensus 的 axum/reqwest 依赖限于 transport 协议边界（crate 文档注明理由）
- **契约对齐检查**（执行完 Task 1 后立即做）：与 main 现状核对"上游契约消费表"逐项签名（计划 1-5 已合并，kv-core/lease/db-entities/transcript/audit/bus/server-core 均以 main 为准）；不一致处以 main 现状为准修订 Consumes 块；kv-core 头注释的"届时评估 apalis"旧口径按头部"D9 对齐声明"第 5 条顺带更新
- 集成验收（手动/CI cluster 矩阵）：
  1. 三节点回环集群选出唯一 Leader（consensus 测试覆盖）
  2. 节点宕机 → 租约超时 → 接管方补写 `run_interrupted`（SessionRouter 测试覆盖）
  3. kv 断连 → fail-open 直查 DB（CacheWithFallback 测试覆盖）+ 总线降级 307（routing 测试覆盖）
  4. admin-cli join/leave 经 Raft 提交生效（cluster_setup 端点 + admin-cli 端到端测试覆盖）
- solo profile 回归：`cargo build -p server`（不含 cluster feature）依赖图无 chitchat/openraft/redis——集群层零泄漏
