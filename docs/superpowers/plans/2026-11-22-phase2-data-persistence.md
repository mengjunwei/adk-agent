# adk-agent 实现计划 · 第 2 份：数据与持久化层

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在计划 1 的 workspace 骨架上建成 L1 数据与持久化层 8 个 crate（db-core / db-entities / db-migration / storage / transcript / kv-core / kv-memory / lease），全部带可运行测试（SQLite 全量贯通 + MySQL/PG 矩阵 CI 门控），并固化下游计划（3/4/6）引用的接口契约：连接工厂与 TenantScope 网关、22 张表的实体与编号迁移、对象存储与两阶段 GC、transcript 事件原语、kv 三 trait 与能力矩阵、DB CAS 租约。

**Architecture:** 本层位于基础设施层（L0）之上、Agent 内核层（L2）之下。db-core 是 SeaORM 2.0 连接工厂（SQLite 写池=1 + WAL + busy_timeout、读写双池、`sqlite|mysql|postgres` feature 门控）与自研 TenantScope 查询网关（SeaORM 2.0 无全局 query filter，规范 4 的网关为唯一访问入口）。db-entities 承载设计 §2.2 全部 22 张表的实体；db-migration 以 sea-orm-migration 编号迁移按后端分支建表（cluster 后端给 session_events/audit_logs 建分区）。storage 封装 object_store（local `with_fsync(true)` / s3 feature 门控）并实现 §3.4 的两阶段 GC 水位线。transcript 实现 append-only + ordinal 寻址 + 内容寻址外置写入 + fork 前缀读取。kv-core 定义 Cache/PubSub/Queue 三 trait 与 BackendCapability 能力矩阵；kv-memory 用 moka + tokio broadcast 提供内存后端；lease 用 leases 表 CAS + 单调 generation 实现全系统唯一互斥出口。

**Tech Stack:** Rust 2024 edition（MSRV 1.85）、SeaORM 2.0.4（sqlx 0.9 底座）、sea-orm-migration 2.0.4、object_store 0.14、moka 0.12、tokio（broadcast/mpsc）、sha2、chrono、uuid v7、bytes、async-trait、tokio-stream。

**设计依据:** `docs/superpowers/specs/2026-11-22-adk-agent-design.md`（§1.2 crate 树数据分组与分层铁律、§1.3 编译裁剪、§2 数据模型全部、§3.3 能力矩阵、§3.4 大块写入崩溃一致性）

## Global Constraints

- 沿用计划 1 全部工程约束：edition 2024 / rust-version 1.85 / publish=false 一行继承；`[lints] workspace = true`；clippy deny 清单（unwrap_used / expect_used / print_stdout / print_stderr / await_holding_lock / todo / unimplemented / dbg_macro）不增不改
- 依赖只从根 `[workspace.dependencies]` 引用（`xxx.workspace = true`）；新外部依赖统一在 Task 1 的"根 Cargo.toml 增补"步骤集中声明，子 crate 禁止自带版本号
- **git 提交信息禁止任何 Co-Authored-By / AI 署名行**（用户硬规则，优先级最高）
- 分层铁律（设计 §1.2）：本层 8 crate 只依赖 L0（util/config）与同层单向依赖（db-entities→db-core、db-migration→db-core+db-entities、transcript→db-core+db-entities+storage、lease→db-core+db-entities）；禁止依赖内核层/业务域层，禁止横向依赖（db-entities 不依赖 storage，storage 不依赖 db-core）
- **测试代码同样遵守 clippy**：不使用 `unwrap()/expect()`，用 `let Ok(x) = ... else { panic!("...") }`、`is_ok()/is_err()`、`unwrap_or_default()` 风格断言
- 各 crate 带 `test-support` feature，其内提供 SQLite 测试夹具（db-core::Database::test_sqlite）；依赖它的 crate 在 `[dev-dependencies]` 中启用该 feature（`db-core = { workspace = true, features = ["test-support"] }` 形式在子 crate dev-deps 里展开为可选依赖）
- SeaORM 2.0 语法：无全局查询过滤器，租户过滤一律经 TenantScope；DDL 可移植子集（SMALLINT+CHECK、无部分索引 WHERE、无 PG 专属语法）；DDL 先在 MySQL 实测（Task 12 CI 矩阵保证）
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿后才 commit
- 代码注释与用户可见文案一律中文，代码标识符英文

---

### Task 1: 根 Cargo.toml 增补——L1 内部 crate 与新外部依赖集中声明

**Files:**
- Modify: `Cargo.toml`（根，仅 `[workspace.dependencies]` 段）
- Create: 8 个 crate 的目录骨架文件（本步骤只建目录与最小 Cargo.toml/lib.rs，逐 crate 实现见后续任务）

**Interfaces:**
- Consumes: 计划 1 的 workspace 骨架（`[workspace.lints]`、figment/uuid/tokio 等既有依赖表）
- Produces: 根依赖表新增 8 个内部 path 依赖与 9 个外部依赖（版本唯一来源）；后续任务按 `sea-orm.workspace = true` 形式引用

- [ ] **Step 1: 根 Cargo.toml 的 `[workspace.dependencies]` 整段替换为下方内容（保留计划 1 全部既有条目，新增"内部 crate L1"与"外部 L1 新增"两组）**

```toml
[workspace.dependencies]
# 内部 crate（L0，计划 1 已有）
util = { path = "crates/util" }
util-id = { path = "crates/util-id" }
util-crypto = { path = "crates/util-crypto" }
util-redact = { path = "crates/util-redact" }
config = { path = "crates/config" }
telemetry = { path = "crates/telemetry" }
# 内部 crate（L1，本计划新增）
db-core = { path = "crates/db-core" }
db-entities = { path = "crates/db-entities" }
db-migration = { path = "crates/db-migration" }
storage = { path = "crates/storage" }
transcript = { path = "crates/transcript" }
kv-core = { path = "crates/kv-core" }
kv-memory = { path = "crates/kv-memory" }
lease = { path = "crates/lease" }
# 外部依赖（版本唯一来源；计划 1 已有）
serde = { version = "1", features = ["derive"] }
serde_json = "1"
schemars = "0.8"
thiserror = "2"
uuid = { version = "1.29", features = ["v7", "serde"] }
aes-gcm = "0.10"
argon2 = "0.5"
jsonwebtoken = "9"
base64 = "0.22"
figment = { version = "0.10", features = ["toml", "env"] }
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "fmt", "json"] }
tokio = { version = "1", features = ["rt-multi-thread", "macros", "sync", "time"] }
hex = "0.4"
regex = "1"
# 外部依赖（L1 新增）
sea-orm = { version = "2.0.4", features = ["runtime-tokio", "macros", "with-uuid", "with-json", "with-chrono"] }
sea-orm-migration = { version = "2.0.4", features = ["runtime-tokio"] }
object_store = { version = "0.14.2", default-features = false, features = ["fs"] }
bytes = "1"
moka = { version = "0.12", features = ["future"] }
async-trait = "0.1"
tokio-stream = { version = "0.1", features = ["sync"] }
sha2 = "0.10"
chrono = { version = "0.4", features = ["serde"] }
time = "0.3"
```

注意：sea-orm 的 sqlx 后端 feature（`sqlx-sqlite/sqlx-mysql/sqlx-postgres`）**不在根声明**，由 db-core/db-migration 的 crate 级 feature 按需开启（编译裁剪，见 Task 2/Task 6）。`object_store` 的 `aws` feature 同理由 storage 的 `s3` feature 开启。若 crates.io 实查 feature 名与上述有出入（如 runtime-tokio 在个别小版本更名），按 crates.io 文档修正根声明，**子 crate 引用名不变**。

- [ ] **Step 2: 建 8 个 crate 的最小骨架（目录 + Cargo.toml + 空 lib.rs，能通过编译即可，后续任务填充）**

以 db-core 为例（其余 7 个同构，仅 name 不同；每个 Cargo.toml 的 `[features]` 先写空 `default = []`，具体 feature 在各自任务定稿）：

`crates/db-core/Cargo.toml`：
```toml
[package]
name = "db-core"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["sqlite"]
sqlite = ["sea-orm/sqlx-sqlite"]
mysql = ["sea-orm/sqlx-mysql"]
postgres = ["sea-orm/sqlx-postgres"]
test-support = []

[dependencies]
util.workspace = true
config.workspace = true
sea-orm.workspace = true
uuid.workspace = true
tracing.workspace = true

[dev-dependencies]
tokio.workspace = true
```

`crates/db-core/src/lib.rs`：
```rust
//! SeaORM 连接工厂 / 读写双池 / TenantScope 查询网关（设计 §1.2、§2.1 规范 4）。
```

其余 7 个骨架的完整 `[features]` 与 `[dependencies]` 直接抄各自任务的实现步骤（Task 3-11 均给出完整 Cargo.toml），本步骤可只建目录 + 上述同构文件占位。

- [ ] **Step 3: 验证编译**

Run: `cargo check --workspace`
Expected: 通过（8 个空 crate 全部入 workspace，无告警）

- [ ] **Step 4: Commit**

```bash
git add -A && git commit -m "chore(workspace): L1 数据层 8 crate 挂载与 SeaORM/object_store/moka 依赖集中声明"
```

---

### Task 2: db-core —— Database 连接工厂（双池 / PRAGMA / feature 门控）

**Files:**
- Modify: `crates/db-core/src/lib.rs`
- Test: `crates/db-core/tests/database_test.rs`

**Interfaces:**
- Consumes: `config::DatabaseSection { backend, dsn }`（计划 1 契约）、`util::{AppError, AppResult}`
- Produces:
  - `db_core::Database`：`pub async fn connect(cfg: &config::DatabaseSection) -> AppResult<Database>`（SQLite 写连接池=1 + busy_timeout + WAL + 读写双池；feature: `sqlite|mysql|postgres` 门控，未编译后端报 Invalid）
  - `pub fn conn(&self) -> &sea_orm::DatabaseConnection`（写连接，事务/写入默认走此池）
  - `pub fn read_conn(&self) -> &sea_orm::DatabaseConnection`（读池；L2 读写分离上线后由副本 DSN 替换，接口不变）
  - `pub fn backend(&self) -> sea_orm::DatabaseBackend`
  - `#[cfg(feature = "test-support")] pub async fn test_sqlite() -> AppResult<Database>`（临时文件 SQLite 夹具，供本层各 crate 与下游计划集成测试共用）

- [ ] **Step 1: 写失败测试**

`crates/db-core/tests/database_test.rs`：
```rust
//! db-core 连接工厂测试（SQLite 后端本地全量；MySQL/PG 矩阵在 db-migration 的 CI 门控测试覆盖）。
use db_core::Database;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

#[tokio::test]
async fn sqlite_connect_reports_sqlite_backend() {
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    assert!(matches!(db.backend(), DatabaseBackend::Sqlite));
}

#[tokio::test]
async fn sqlite_wal_journal_mode_is_enabled() {
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    let row: Option<String> = db
        .conn()
        .query_one(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA journal_mode;",
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<String>(0).ok());
    assert_eq!(row.as_deref(), Some("wal"), "SQLite 必须启用 WAL（设计 §1.3 solo 行）");
}

#[tokio::test]
async fn sqlite_foreign_keys_pragma_is_on() {
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    let row: Option<i64> = db
        .conn()
        .query_one(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_keys;",
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<i64>(0).ok());
    assert_eq!(row, Some(1), "SQLite 外键约束必须开启（规范 2 全 FK）");
}

#[tokio::test]
async fn sqlite_write_pool_serializes_concurrent_writes() {
    // 写池=1 + busy_timeout：8 个并发建表/写操作全部成功，不允许出现 database is locked
    let Ok(db) = Database::test_sqlite().await else {
        panic!("测试 SQLite 夹具连接失败");
    };
    let ddl = Statement::from_string(
        DatabaseBackend::Sqlite,
        "CREATE TABLE IF NOT EXISTS pool_probe (id INTEGER PRIMARY KEY, v TEXT);",
    );
    db.conn().execute(ddl).await.ok();
    let conn = db.conn().clone();
    let mut handles = Vec::new();
    for i in 0..8 {
        let c = conn.clone();
        handles.push(tokio::spawn(async move {
            let sql = Statement::from_string(
                DatabaseBackend::Sqlite,
                format!("INSERT INTO pool_probe (v) VALUES ('v{i}');"),
            );
            c.execute(sql).await.is_ok()
        }));
    }
    let ok_count = futures_join(handles).into_iter().filter(|r| *r).count();
    assert_eq!(ok_count, 8, "并发写必须全部成功（写池=1 串行化 + busy_timeout 兜底）");
}

/// 极简 join：避免为测试引入 futures 依赖。
fn futures_join(handles: Vec<tokio::task::JoinHandle<bool>>) -> Vec<bool> {
    let mut out = Vec::new();
    for h in handles {
        match h.blocking_wait() {
            Ok(v) => out.push(v),
            Err(_) => out.push(false),
        }
    }
    out
}

#[tokio::test]
async fn uncompiled_backend_is_rejected() {
    // backend 名非法（拼错/未编译）必须在 connect 阶段报 Invalid，不落到底层 DSN 解析
    let cfg = config::DatabaseSection { backend: "oracle".into(), dsn: String::new() };
    assert!(Database::connect(&cfg).await.is_err());
}
```

注意：`blocking_wait` 在 `#[tokio::test]`（current_thread runtime）的异步块内调用会 panic，需把 `futures_join` 放在 `.await` 全部完成之后调用（如上：先 collect handles，再在异步函数体内 `futures_join` 前无未完成 await 竞争即可；若实测 current_thread 下 panic，改用 `for h in handles { assert!(h.await.is_ok()); }` 逐个 await 收割，断言语义不变）。

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p db-core`
Expected: 编译失败 `unresolved import db_core::Database` 等若干符号（lib.rs 仅有文档注释）

- [ ] **Step 3: 写实现**

`crates/db-core/src/lib.rs`（完整替换）：
```rust
//! SeaORM 连接工厂 / 读写双池 / TenantScope 查询网关（设计 §1.2、§2.1 规范 4）。
//! 分层：本 crate 只依赖 L0（util/config）与 SeaORM，禁止依赖 db-entities 及任何上层。
pub mod tenant;

use sea_orm::{ConnectOptions, Database as SeaDatabase, DatabaseBackend, DatabaseConnection, Statement};
use util::{AppError, AppResult};

pub use tenant::{TenantScope, TenantScoped};

/// 数据库门面：读写双池（SQLite 写池=1，见 `PoolRole`）。
///
/// - `conn()` 返回写连接：事务与全部写入走此池；
/// - `read_conn()` 返回读连接：列表/回放等只读路径；
///   L2 读写分离上线后由副本 DSN 装配（接口不变，设计 §2.4）。
#[derive(Clone, Debug)]
pub struct Database {
    write: DatabaseConnection,
    read: DatabaseConnection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PoolRole {
    Write,
    Read,
}

impl Database {
    /// 连接工厂：按 `cfg.backend` 选择后端（编译期 feature 门控）。
    ///
    /// SQLite：写池 max=1（WAL 单写者，设计风险表）、busy_timeout、journal_mode=WAL、
    /// foreign_keys=ON；读池独立连接（WAL 下多读者并发合法）。
    pub async fn connect(cfg: &config::DatabaseSection) -> AppResult<Self> {
        let backend = parse_backend(&cfg.backend)?;
        let dsn = normalize_dsn(backend, &cfg.dsn)?;
        let write = connect_pool(backend, &dsn, PoolRole::Write).await?;
        let read = connect_pool(backend, &dsn, PoolRole::Read).await?;
        if backend == DatabaseBackend::Sqlite {
            apply_sqlite_pragmas(&write).await?;
        }
        Ok(Self { write, read })
    }

    /// 写连接（事务与写入路径）。
    pub fn conn(&self) -> &DatabaseConnection {
        &self.write
    }

    /// 读连接（只读路径；读写分离预留）。
    pub fn read_conn(&self) -> &DatabaseConnection {
        &self.read
    }

    /// 后端方言探测。
    pub fn backend(&self) -> DatabaseBackend {
        self.write.get_database_backend()
    }

    /// TenantScope 查询网关入口（设计 §2.1 规范 4：域 crate 禁止直接 Entity::find()）。
    pub fn tenant_scope(&self, tenant_id: uuid::Uuid) -> TenantScope<'_> {
        TenantScope::new(self, tenant_id)
    }
}

/// test-support 夹具：临时文件 SQLite（读写双池共享同一文件，WAL 开启）。
/// 文件名用 UUIDv7 防并行测试互踩；测试进程退出后残留文件由 CI 临时目录清理。
#[cfg(feature = "test-support")]
impl Database {
    pub async fn test_sqlite() -> AppResult<Self> {
        let file = std::env::temp_dir()
            .join(format!("adk-test-{}.db", uuid::Uuid::now_v7().simple()));
        let cfg = config::DatabaseSection {
            backend: "sqlite".into(),
            dsn: format!("sqlite://{}?mode=rwc", file.display()),
        };
        Self::connect(&cfg).await
    }
}

/// 编译期 feature 门控的后端解析：未编译进二进制的后端一律 Invalid。
fn parse_backend(s: &str) -> AppResult<DatabaseBackend> {
    match s {
        "sqlite" if cfg!(feature = "sqlite") => Ok(DatabaseBackend::Sqlite),
        "mysql" if cfg!(feature = "mysql") => Ok(DatabaseBackend::MySql),
        "postgres" if cfg!(feature = "postgres") => Ok(DatabaseBackend::Postgres),
        other => Err(AppError::Invalid(format!(
            "数据库后端 {other} 不可用（feature 未编译入本二进制）"
        ))),
    }
}

/// DSN 规范化：SQLite 空dsn 取默认文件名（solo 零配置）；MySQL/PG 必须显式 DSN。
fn normalize_dsn(backend: DatabaseBackend, dsn: &str) -> AppResult<String> {
    match backend {
        DatabaseBackend::Sqlite => {
            if dsn.is_empty() {
                Ok("sqlite://adk-agent.db?mode=rwc".into()) // 桌面内嵌由装配层传数据目录完整 DSN
            } else {
                Ok(dsn.to_string())
            }
        }
        _ => {
            if dsn.is_empty() {
                Err(AppError::Invalid("mysql/postgres 后端必须配置非空 dsn".into()))
            } else {
                Ok(dsn.to_string())
            }
        }
    }
}

/// 按角色建池。SQLite 写池=1；其余后端写池 8 / 读池 8（可按部署调参，写此为 V1 基线）。
async fn connect_pool(
    backend: DatabaseBackend,
    dsn: &str,
    role: PoolRole,
) -> AppResult<DatabaseConnection> {
    let max = match (backend, role) {
        (DatabaseBackend::Sqlite, PoolRole::Write) => 1, // WAL 单写者：写池=1（设计风险表）
        (DatabaseBackend::Sqlite, PoolRole::Read) => 4,
        _ => 8,
    };
    let mut opts = ConnectOptions::new(dsn.to_string());
    opts.max_connections(max)
        .min_connections(1)
        .sqlx_logging(false);
    SeaDatabase::connect(opts)
        .await
        .map_err(|e| AppError::Database(format!("数据库连接失败（{backend}）：{e}")))
}

/// 显式落实 SQLite 关键 PRAGMA（sqlx 默认已较保守，此处双保险并文档化）：
/// WAL 持久化进文件头（一次设置全库生效）；busy_timeout/foreign_keys 为连接级，
/// sqlx 连接选项默认同样开启，兜底再执行一遍防配置漂移。
async fn apply_sqlite_pragmas(write: &DatabaseConnection) -> AppResult<()> {
    for sql in [
        "PRAGMA journal_mode=WAL;",
        "PRAGMA synchronous=NORMAL;",
        "PRAGMA busy_timeout=5000;",
        "PRAGMA foreign_keys=ON;",
    ] {
        write
            .execute(Statement::from_string(DatabaseBackend::Sqlite, sql))
            .await
            .map_err(|e| AppError::Database(format!("PRAGMA 执行失败（{sql}）：{e}")))?;
    }
    Ok(())
}
```

（`pub mod tenant;` 本任务先建占位文件 `crates/db-core/src/tenant.rs`：内容一行 `//! TenantScope 网关（Task 3 实现）。`，保证编译通过。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p db-core`
Expected: 5 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(db-core): SeaORM 连接工厂（SQLite 写池=1/WAL/busy_timeout + 读写双池 + feature 门控）"
```

---

### Task 3: db-core —— TenantScope 查询网关（自研 Repository 模式）

**Files:**
- Modify: `crates/db-core/src/tenant.rs`
- Create: `crates/db-core/tests/tenant_test.rs`
- Create: `crates/db-core/tests/common/mod.rs`（测试公共夹具：demo 实体 + 建表）

**Interfaces:**
- Consumes: Task 2 的 `Database`
- Produces:
  - `db_core::TenantScoped`（trait：`fn tenant_column() -> Self::Column; fn soft_delete_column() -> Option<Self::Column>;`——实体租户元数据声明，db-entities 全部业务实体实现）
  - `db_core::TenantScope`（由 `Database::tenant_scope(tenant_id: uuid::Uuid) -> TenantScope<'_>` 构造）：
    - `pub fn find<E: TenantScoped>(&self) -> sea_orm::Select<E>`（注入 tenant_id 等值 + 软删列 is_null）
    - `pub fn find_including_deleted<E: TenantScoped>(&self) -> sea_orm::Select<E>`（仅 tenant 注入，回收站视图）
    - `pub async fn find_by_id<E: TenantScoped>(&self, id: uuid::Uuid) -> AppResult<Option<E::Model>>`（tenant + id + 软删，走读池）
    - `pub async fn insert<A: sea_orm::ActiveModelTrait>(&self, model: A) -> AppResult<A::Model>`（走写池）
    - `pub async fn delete_by_id<E: TenantScoped>(&self, id: uuid::Uuid) -> AppResult<bool>`（先经 tenant 网关校验归属再删）

- [ ] **Step 1: 写失败测试**

`crates/db-core/tests/common/mod.rs`（测试公共夹具，被两个测试文件 `mod common;` 引用）：
```rust
//! 测试公共夹具：demo 实体演示 TenantScoped 元数据（db-core 不依赖 db-entities，
//! 用本地实体覆盖网关行为；db-entities 侧的实现契约在 Task 4/5 落实）。
#![allow(dead_code)]
use db_core::{Database, TenantScoped};
use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, Schema};
use util::AppResult;

pub mod demo {
    use super::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "demo_rows")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        pub tenant_id: Uuid,
        pub name: String,
        pub deleted_at: Option<DateTimeUtc>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}

    impl TenantScoped for Entity {
        fn tenant_column() -> Column {
            Column::TenantId
        }
        fn soft_delete_column() -> Option<Column> {
            Some(Column::DeletedAt) // 软删规范 12：时间戳列不进唯一键，过滤走 is_null
        }
    }
}

/// 建库 + 建 demo 表，返回 Database。
pub async fn setup() -> AppResult<Database> {
    let db = Database::test_sqlite().await?;
    let schema = Schema::new(db.backend());
    let stmt = schema.create_table_from_entity(demo::Entity);
    db.conn()
        .execute(db.backend().build(&stmt))
        .await
        .map_err(|e| util::AppError::Database(format!("demo 表创建失败：{e}")))?;
    Ok(db)
}
```

`crates/db-core/tests/tenant_test.rs`：
```rust
//! TenantScope 网关行为测试（设计 §2.1 规范 4）。
mod common;

use common::demo;
use db_core::TenantScope;
use sea_orm::ActiveModelTrait;
use sea_orm::EntityTrait;
use uuid::Uuid;

fn row(tenant: Uuid, name: &str, deleted: bool) -> demo::ActiveModel {
    demo::ActiveModel {
        id: sea_orm::ActiveValue::Set(Uuid::now_v7()),
        tenant_id: sea_orm::ActiveValue::Set(tenant),
        name: sea_orm::ActiveValue::Set(name.into()),
        deleted_at: sea_orm::ActiveValue::Set(deleted.then(|| chrono::Utc::now())),
    }
}

#[tokio::test]
async fn find_filters_tenant_and_soft_deleted() {
    let Ok(db) = common::setup().await else { panic!("夹具失败") };
    let t1 = Uuid::now_v7();
    let t2 = Uuid::now_v7();
    let scope1 = db.tenant_scope(t1);
    row(t1, "a", false).insert(db.conn()).await.ok();
    row(t1, "b", true).insert(db.conn()).await.ok();  // 已软删
    row(t2, "c", false).insert(db.conn()).await.ok();  // 他租户
    let names: Vec<String> = scope1
        .find::<demo::Entity>()
        .all(db.read_conn())
        .await
        .ok()
        .map(|rows| rows.into_iter().map(|m| m.name).collect())
        .unwrap_or_default();
    assert_eq!(names, vec!["a".to_string()], "tenant 注入 + 软删过滤必须同时生效");
    let scope2 = db.tenant_scope(t2);
    let cnt = scope2.find::<demo::Entity>().all(db.read_conn()).await.map(|r| r.len()).unwrap_or(0);
    assert_eq!(cnt, 1, "租户隔离：只见本租户数据");
}

#[tokio::test]
async fn find_including_deleted_returns_soft_deleted_rows() {
    let Ok(db) = common::setup().await else { panic!("夹具失败") };
    let t = Uuid::now_v7();
    let scope = db.tenant_scope(t);
    row(t, "a", false).insert(db.conn()).await.ok();
    row(t, "b", true).insert(db.conn()).await.ok();
    let cnt = scope
        .find_including_deleted::<demo::Entity>()
        .all(db.read_conn())
        .await
        .map(|r| r.len())
        .unwrap_or(0);
    assert_eq!(cnt, 2, "回收站视图不过滤软删，但 tenant 注入仍在");
}

#[tokio::test]
async fn find_by_id_enforces_tenant_boundary() {
    let Ok(db) = common::setup().await else { panic!("夹具失败") };
    let t1 = Uuid::now_v7();
    let t2 = Uuid::now_v7();
    let m = row(t1, "a", false).insert(db.conn()).await.ok();
    let Some(m) = m else { panic!("插入失败") };
    // 正确租户可见
    let hit = db.tenant_scope(t1).find_by_id::<demo::Entity>(m.id).await.ok().flatten();
    assert!(hit.is_some());
    // 他租户查同 id：防探测合并为不存在（None）
    let miss = db.tenant_scope(t2).find_by_id::<demo::Entity>(m.id).await.ok().flatten();
    assert!(miss.is_none(), "跨租户主键点查必须返回 None");
}

#[tokio::test]
async fn delete_by_id_rejects_cross_tenant() {
    let Ok(db) = common::setup().await else { panic!("夹具失败") };
    let t1 = Uuid::now_v7();
    let t2 = Uuid::now_v7();
    let m = row(t1, "a", false).insert(db.conn()).await.ok();
    let Some(m) = m else { panic!("插入失败") };
    // 他租户删：未命中（false）且数据仍在
    let del = db.tenant_scope(t2).delete_by_id::<demo::Entity>(m.id).await.unwrap_or(false);
    assert!(!del);
    let total = demo::Entity::find().all(db.conn()).await.map(|r| r.len()).unwrap_or(0);
    assert_eq!(total, 1);
    // 本租户删：命中
    let del = db.tenant_scope(t1).delete_by_id::<demo::Entity>(m.id).await.unwrap_or(false);
    assert!(del);
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p db-core`
Expected: 编译失败 `TenantScoped` / `TenantScope` 未定义

- [ ] **Step 3: 写实现**

`crates/db-core/src/tenant.rs`（完整替换占位）：
```rust
//! TenantScope 查询网关（设计 §2.1 规范 4）。
//! SeaORM 2.0 无全局查询过滤器（QueryFilter 仅逐查询条件），本模块是自研
//! Repository 网关：域 crate 只经本网关访问实体，禁止直接 `Entity::find()`
//! （CI 配合 clippy/脚本断言，见第 6 份计划的分层断言任务）。
use sea_orm::entity::prelude::*;
use sea_orm::{ActiveModelTrait, QueryFilter};
use uuid::Uuid;
use util::{AppError, AppResult};

use crate::Database;

/// 实体声明的租户作用域元数据（db-entities 每个业务实体实现一次；
/// 无 tenant_id 的纯关联表经上级表 join 过滤，不实现本 trait）。
pub trait TenantScoped: EntityTrait {
    /// tenant_id 列（规范 4：显式列，兼作 L3 分片键）
    fn tenant_column() -> Self::Column;
    /// 软删过滤列（None = 表无软删语义）
    fn soft_delete_column() -> Option<Self::Column>;
}

/// 租户作用域网关：所有实体访问的统一入口。
pub struct TenantScope<'a> {
    db: &'a Database,
    tenant_id: Uuid,
}

impl Database {
    /// 网关入口（契约签名见任务 Interfaces）。
    pub fn tenant_scope(&self, tenant_id: Uuid) -> TenantScope<'_> {
        TenantScope { db: self, tenant_id }
    }
}

fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

impl TenantScope<'_> {
    pub(crate) fn new(db: &Database, tenant_id: Uuid) -> TenantScope<'_> {
        TenantScope { db, tenant_id }
    }

    /// 查询入口：注入 tenant_id 等值 + 软删 is_null；返回 Select 供域层
    /// 链式 order_by/paginate/filter（附加过滤仍是普通条件，不破坏注入）。
    pub fn find<E: TenantScoped>(&self) -> Select<E> {
        let mut q = E::find().filter(E::tenant_column().eq(self.tenant_id));
        if let Some(col) = E::soft_delete_column() {
            q = q.filter(col.is_null());
        }
        q
    }

    /// 回收站视图：仅 tenant 注入，不过滤软删行。
    pub fn find_including_deleted<E: TenantScoped>(&self) -> Select<E> {
        E::find().filter(E::tenant_column().eq(self.tenant_id))
    }

    /// 主键点查（tenant + id + 软删），走读池；跨租户命中返回 None（防探测合并）。
    pub async fn find_by_id<E>(&self, id: Uuid) -> AppResult<Option<E::Model>>
    where
        E: TenantScoped,
    {
        let mut q = E::find_by_id(id).filter(E::tenant_column().eq(self.tenant_id));
        if let Some(col) = E::soft_delete_column() {
            q = q.filter(col.is_null());
        }
        q.one(self.db.read_conn()).await.map_err(db_err)
    }

    /// 插入（走写池）。tenant_id 的一致性由实体 ActiveModel 构造方保证
    /// （写入时随上级实体带入，规范 4 注释）。
    pub async fn insert<A>(&self, model: A) -> AppResult<A::Model>
    where
        A: ActiveModelTrait,
        <A::Entity as EntityTrait>::Model: Sync,
    {
        model.insert(self.db.conn()).await.map_err(db_err)
    }

    /// 按主键删除（先经本网关归属校验，防跨租户误删；走写池）。
    pub async fn delete_by_id<E>(&self, id: Uuid) -> AppResult<bool>
    where
        E: TenantScoped,
    {
        if self.find_by_id::<E>(id).await?.is_none() {
            return Ok(false); // 不存在或不属于本租户：按未命中处理
        }
        let res = E::delete_by_id(id)
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(res.rows_affected > 0)
    }
}
```

注意：Task 2 的 `lib.rs` 已有 `pub fn tenant_scope` 方法定义——本任务实现时把 `lib.rs` 里的方法体改为委托 `tenant::TenantScope::new(self, tenant_id)`（上面 tenant.rs 已含 `impl Database` 块，Cargo 允许同一类型多 impl 块；将 `lib.rs` 中的同名方法删除避免重复定义）。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p db-core`
Expected: 5（Task 2）+ 4（本任务）= 9 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(db-core): TenantScope 租户网关（tenant 注入+软删过滤+归属校验删除）"
```

---

### Task 4: db-entities —— 会话域与身份权限域实体（13 表）

**Files:**
- Modify: `crates/db-entities/Cargo.toml`
- Create: `crates/db-entities/src/lib.rs`
- Create: `crates/db-entities/src/sessions.rs`
- Create: `crates/db-entities/src/session_events.rs`
- Create: `crates/db-entities/src/tenants.rs`
- Create: `crates/db-entities/src/users.rs`
- Create: `crates/db-entities/src/user_identities.rs`
- Create: `crates/db-entities/src/api_tokens.rs`
- Create: `crates/db-entities/src/org_units.rs`
- Create: `crates/db-entities/src/org_unit_members.rs`
- Create: `crates/db-entities/src/roles.rs`
- Create: `crates/db-entities/src/role_permissions.rs`
- Create: `crates/db-entities/src/user_roles.rs`
- Create: `crates/db-entities/src/perm_items.rs`
- Create: `crates/db-entities/src/grants.rs`
- Test: `crates/db-entities/tests/entities_session_identity_test.rs`

**Interfaces:**
- Consumes: Task 3 的 `db_core::TenantScoped`
- Produces: 13 个实体模块（`db_entities::sessions` 等，`Model`/`ActiveModel`/`Column`/`Entity` SeaORM 标准五件套 + `TenantScoped` 实现）。列集合与设计 §2.2 逐列一致：sessions（id/tenant_id/owner_user_id/title/model_id/settings/source/fork_session_id/fork_ordinal/last_active_at/created_at/updated_at/archived_at）、session_events（session_id/tenant_id/ordinal/kind/role/agent_path/text/content_ref/content_digest/meta/input_tokens/output_tokens/created_at，复合主键 (session_id, ordinal)，分区表 FK 豁免②注释）、tenants、users（软删双列规范 12）、user_identities、api_tokens、org_units、org_unit_members（复合主键，无 tenant_id——经上级表 join）、roles、role_permissions（perm_items FK 豁免①注释）、user_roles、perm_items（协调库白名单表）、grants

- [ ] **Step 1: 写失败测试**

`crates/db-entities/tests/entities_session_identity_test.rs`：
```rust
//! 实体元数据防漂移测试：表名与租户元数据契约锚定（结构约束由 Task 6 迁移测试与
//! SQLite roundtrip 兜底）。
use db_core::TenantScoped;
use db_entities::{grants, org_unit_members, perm_items, session_events, sessions, users};
use sea_orm::EntityName;

#[test]
fn session_identity_table_names_are_stable() {
    // 表名是迁移/实体/域层三方契约，禁止悄悄改名
    assert_eq!(<sessions::Entity as EntityName>::table_name(), "sessions");
    assert_eq!(<session_events::Entity as EntityName>::table_name(), "session_events");
    assert_eq!(<users::Entity as EntityName>::table_name(), "users");
    assert_eq!(<perm_items::Entity as EntityName>::table_name(), "perm_items");
    assert_eq!(<grants::Entity as EntityName>::table_name(), "grants");
    assert_eq!(<org_unit_members::Entity as EntityName>::table_name(), "org_unit_members");
}

#[test]
fn tenant_scoped_metadata_covers_key_entities() {
    // users：软删列 deleted_at（规范 12：username 软删置 NULL、原值迁 deleted_username）
    assert!(<users::Entity as TenantScoped>::soft_delete_column().is_some());
    // sessions：软删语义是 archived_at
    assert!(<sessions::Entity as TenantScoped>::soft_delete_column().is_some());
    // session_events：append-only 事实表无软删
    assert!(<session_events::Entity as TenantScoped>::soft_delete_column().is_none());
    // 纯关联表不实现 TenantScoped——编译期即不可用，这里用类型层面无法表达，
    // 以 org_unit_members 不出现在实现清单为准（人工评审 + CI 脚本任务在计划 6 落实）
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p db-entities`
Expected: 编译失败（crate 尚无实体模块）

- [ ] **Step 3: 写实现**

`crates/db-entities/Cargo.toml`（完整）：
```toml
[package]
name = "db-entities"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["sqlite"]
sqlite = ["sea-orm/sqlx-sqlite"]
mysql = ["sea-orm/sqlx-mysql"]
postgres = ["sea-orm/sqlx-postgres"]
test-support = []

[dependencies]
db-core.workspace = true
sea-orm.workspace = true
uuid.workspace = true
chrono.workspace = true
serde_json.workspace = true

[dev-dependencies]
tokio.workspace = true
```

`crates/db-entities/src/lib.rs`：
```rust
//! 全部表的 SeaORM 实体（设计 §2.2；13 条全库规范逐条落注释）。
//! 规范速查：1 主键 UUIDv7 应用层生成（复合主键例外）｜2 全 FK + 豁免两类｜
//! 3 *_id 一律 16 字节二进制｜4 显式 tenant_id + TenantScope 网关｜5 枚举 SMALLINT+CHECK｜
//! 6 时间 UTC 应用层生成｜7 JSON 仅无结构字段、唯一索引用 digest｜8 大块外置 64KB｜
//! 9 回放增量游标｜10 分区（session_events 按 session_id、audit_logs 按月）｜
//! 11 迁移三库矩阵｜12 nullable-unique 三库通吃｜13 租户内唯一以 tenant_id 前导。
pub mod api_tokens;
pub mod grants;
pub mod org_unit_members;
pub mod org_units;
pub mod perm_items;
pub mod role_permissions;
pub mod roles;
pub mod session_events;
pub mod sessions;
pub mod tenants;
pub mod user_identities;
pub mod user_roles;
pub mod users;

pub mod prelude {
    pub use super::{
        api_tokens::*, grants::*, org_unit_members::*, org_units::*, perm_items::*,
        role_permissions::*, roles::*, session_events::*, sessions::*, tenants::*,
        user_identities::*, user_roles::*, users::*,
    };
}
```

`crates/db-entities/src/sessions.rs`：
```rust
//! 会话表（设计 §2.2 会话域；索引 (tenant_id, owner_user_id, last_active_at DESC) 在迁移建）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "sessions")]
pub struct Model {
    /// UUIDv7（规范 1：应用层生成）
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_user_id: Uuid, // FK→users，迁移建 ON DELETE CASCADE
    /// 列表标题物化列（截断在域层做）
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub title: Option<String>,
    pub model_id: Option<Uuid>, // FK→llm_models（Task 5 定义，迁移建）
    /// 仅会话级覆盖项（思考级别/审批策略/沙箱档；规范 7：结构化项禁塞 JSON）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub settings: Option<Json>,
    /// 1 web / 2 desktop / 3 api（规范 5：SMALLINT + CHECK 在迁移建）
    pub source: i16,
    /// fork 源会话（前缀共享零复制，见 transcript::fork）
    pub fork_session_id: Option<Uuid>,
    /// fork 点（fork_ordinal，src 会话的 ordinal 上界）
    pub fork_ordinal: Option<i64>,
    /// 物化活跃时间（列表排序不碰 events，设计 §2.3 读路径预算）
    pub last_active_at: DateTimeUtc,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    pub archived_at: Option<DateTimeUtc>, // 软删语义（规范 12：不进任何唯一键）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::OwnerUserId",
        to = "super::users::Column::Id"
    )]
    Owner,
}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        Some(Column::ArchivedAt)
    }
}
```

`crates/db-entities/src/session_events.rs`：
```rust
//! 会话事件表：transcript 事实源，append-only；复合主键 (session_id, ordinal)（规范 1 例外条款）。
//! 分区表：MySQL KEY(session_id) / PG HASH(session_id)（规范 10）——分区表不建 FK（规范 2 豁免②），
//! session 域删除与 TTL 归档任务负责级联清理；tenant_id 冗余列使 L3 分片路由自包含（§2.4）。
//! 回放：WHERE session_id=? AND ordinal>:cursor ORDER BY ordinal（规范 9 增量游标，禁全量拉取）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "session_events")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub session_id: Uuid,
    pub tenant_id: Uuid, // 冗余列：写入随会话带入（transcript::append 负责）
    /// 会话内单调；写入方持会话租约（lease）保证无并发分配
    #[sea_orm(primary_key, auto_increment = false)]
    pub ordinal: i64,
    /// 15 种（message/tool_call/tool_result/thinking/usage/checkpoint/model_switched/
    /// compacted/artifact/steer/run_started/run_finished/run_error/run_interrupted/
    /// approval_requested；13 种与 SSE 事件一一对应，checkpoint/model_switched 不下发）
    pub kind: i16,
    /// 1 user / 2 assistant / 3 system / 4 tool
    pub role: Option<i16>,
    /// 子代理路径（二期 multi-agent 预留，root=''）
    #[sea_orm(default_value = "", column_type = "String(StringLen::N(128))")]
    pub agent_path: String,
    /// ≤64KB 内联（规范 8 大块外置）
    #[sea_orm(column_type = "Text", nullable)]
    pub text: Option<String>,
    /// >64KB 外置对象存储 key（内容寻址，见 transcript::append）
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub content_ref: Option<String>,
    /// sha256(32 字节)：读路径校验兜底 Windows 掉电残余（设计 §3.4）
    #[sea_orm(column_type = "Binary(32)", nullable)]
    pub content_digest: Option<Vec<u8>>,
    /// 工具名/耗时/模型 id 等（可索引字段抽列，规范 7）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub meta: Option<Json>,
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {} // 分区表 FK 豁免②：运行时 join 由域层显式过滤

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // append-only 事实表：无软删
    }
}
```

`crates/db-entities/src/tenants.rs`：
```rust
//! 租户表（设计 §2.2 身份与权限域）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "tenants")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    /// 品牌资源对象存储引用（禁 data URL 入库，设计 §2.2）
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub brand_ref: Option<String>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::Id // 租户表自身主键即作用域键
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
```

`crates/db-entities/src/users.rs`：
```rust
//! 用户表。软删写法（规范 12 三库通吃）：软删时 username 原值迁 deleted_username、
//! username 置 NULL；UNIQUE(tenant_id, username) 的 NULL 免检三库行为一致。
//! 禁止把时间戳 NULL 塞进唯一键（多行 NULL 会令约束失效）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub username: Option<String>, // 软删置 NULL（规范 12）
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub deleted_username: Option<String>, // 软删迁入原值
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub password_hash: String,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub display_name: String,
    pub is_admin: bool,
    pub created_at: DateTimeUtc,
    pub deleted_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        Some(Column::DeletedAt)
    }
}
```

`crates/db-entities/src/user_identities.rs`：
```rust
//! 外部身份表：全局小白名单表（认证入口，不随租户分片，§2.4；cluster 下进独立
//! 协调库——solo 下同 SQLite 文件的逻辑表组）。UNIQUE(provider, external_id) 在迁移建。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "user_identities")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    /// "oidc" 等提供商标识
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub provider: String,
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub external_id: String,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub raw: Option<Json>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
// 白名单表：无 tenant_id、无软删——不实现 TenantScoped（经 user_id join 上级表过滤）
```

`crates/db-entities/src/api_tokens.rs`：
```rust
//! API Token 表：全局小白名单表（认证入口，§2.4）；token_hash binary(32) UNIQUE 在迁移建。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "api_tokens")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    #[sea_orm(column_type = "Binary(32)")]
    pub token_hash: Vec<u8>,
    pub last_used_at: Option<DateTimeUtc>,
    pub expires_at: Option<DateTimeUtc>,
    pub revoked_at: Option<DateTimeUtc>, // 撤销即软删语义（网关外按域逻辑过滤）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
// 白名单表：不实现 TenantScoped
```

`crates/db-entities/src/org_units.rs`：
```rust
//! 组织单元表（自引用树）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "org_units")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub parent_id: Option<Uuid>, // FK→org_units（迁移建）
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    pub is_leaf: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
```

`crates/db-entities/src/org_unit_members.rs`：
```rust
//! 组织成员纯关联表：复合主键 (unit_id, user_id)；无 tenant_id——经上级表 join 实现
//! 租户过滤（规范 4 注释路径，由 authz 域封装）。故不实现 TenantScoped。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "org_unit_members")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub unit_id: Uuid, // FK→org_units CASCADE（迁移建）
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
```

`crates/db-entities/src/roles.rs`：
```rust
//! 角色表；UNIQUE(tenant_id, code) 租户内唯一（规范 13）在迁移建。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "roles")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub code: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
```

`crates/db-entities/src/role_permissions.rs`：
```rust
//! 角色-权限码纯关联表。perm_items 在协调库白名单（§2.4）：
//! FK 豁免条款①（规范 2）——不建 FK，引用完整性由应用层校验（迁移注释同步）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "role_permissions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub role_id: Uuid, // FK→roles CASCADE（迁移建）
    /// 权限码（域:动作 二段式，见设计 §4.1 命名规范）
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub perm_code: String, // FK 豁免①：perm_items 在协调库，应用层校验
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
```

`crates/db-entities/src/user_roles.rs`：
```rust
//! 用户-角色纯关联表：复合主键 (user_id, role_id)；无 tenant_id，经 users join 过滤。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "user_roles")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    #[sea_orm(primary_key, auto_increment = false)]
    pub role_id: Uuid, // FK→roles CASCADE（迁移建）
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
```

`crates/db-entities/src/perm_items.rs`：
```rust
//! 权限码种子表：协调库白名单（§2.4；cluster 下进独立协调库）。
//! 种子与迁移分离：清单由 bootstrap/admin-cli 维护（设计 §5.3），本表只承载注册结构。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "perm_items")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub code: String, // UNIQUE（迁移建）
    pub parent_id: Option<Uuid>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
```

`crates/db-entities/src/grants.rs`：
```rust
//! 授权簿（设计 §2.2）：祖孙闭包继承的判定底表；六列 UNIQUE 在迁移建
/// （规范 13：以 tenant_id 前导）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "grants")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// 1 user / 2 role / 3 org_unit（SMALLINT+CHECK 迁移建）
    pub subject_type: i16,
    pub subject_id: Uuid,
    /// 资源类型（命名资源也发号，统一 uuid）
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub resource_type: String,
    pub resource_id: Uuid,
    /// 关系（view/edit/manage 等授权动词）
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub relation: String,
    pub created_by: Uuid, // FK→users（迁移建）
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
```

（grants.rs 顶部第一行注释请放回 `//!` 形式——上文展示时被拆开，落盘为标准 `//! 授权簿（设计 §2.2）：…` 单行。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p db-entities`
Expected: 2 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(db-entities): 会话域与身份权限域 13 表实体（TenantScoped 元数据 + 规范注释）"
```

---

### Task 5: db-entities —— 模型域/工具安全域/文件域/审计域/集群域实体（10 表）

**Files:**
- Modify: `crates/db-entities/src/lib.rs`（追加模块声明）
- Create: `crates/db-entities/src/llm_providers.rs`
- Create: `crates/db-entities/src/llm_models.rs`
- Create: `crates/db-entities/src/mcp_servers.rs`
- Create: `crates/db-entities/src/approval_rules.rs`
- Create: `crates/db-entities/src/shell_rules.rs`
- Create: `crates/db-entities/src/attachments.rs`
- Create: `crates/db-entities/src/audit_logs.rs`
- Create: `crates/db-entities/src/nodes.rs`
- Create: `crates/db-entities/src/session_assignments.rs`
- Create: `crates/db-entities/src/leases.rs`
- Test: `crates/db-entities/tests/entities_model_tool_test.rs`

**Interfaces:**
- Consumes: Task 3 的 `db_core::TenantScoped`
- Produces: 10 个实体模块。关键契约点：llm_models.default_chat_model_id 自引用 nullable-unique（= 本行 id 或 NULL，规范 12）；mcp_servers 租户内 UNIQUE(tenant_id, slug)（规范 13）；approval_rules 哨兵 session_id（非 NULL，规范 12）+ prefix_digest 进唯一索引（规范 7）；audit_logs 复合主键 (created_at, id) 按月 RANGE 分区（规范 10，分区表 FK 豁免②）；leases/session_assignments/nodes 为集群协调表组（FK 豁免①）

- [ ] **Step 1: 写失败测试**

`crates/db-entities/tests/entities_model_tool_test.rs`：
```rust
//! 模型/工具安全/审计/集群域实体元数据锚定。
use db_core::TenantScoped;
use db_entities::{audit_logs, leases, llm_models, mcp_servers, session_assignments};
use sea_orm::EntityName;

#[test]
fn model_tool_cluster_table_names_are_stable() {
    assert_eq!(<llm_models::Entity as EntityName>::table_name(), "llm_models");
    assert_eq!(<mcp_servers::Entity as EntityName>::table_name(), "mcp_servers");
    assert_eq!(<audit_logs::Entity as EntityName>::table_name(), "audit_logs");
    assert_eq!(<leases::Entity as EntityName>::table_name(), "leases");
    assert_eq!(<session_assignments::Entity as EntityName>::table_name(), "session_assignments");
}

#[test]
fn cluster_coordinator_tables_skip_tenant_scope() {
    // 集群协调表组（leases/nodes/session_assignments）是全局视角数据，无 tenant_id、
    // 不实现 TenantScoped——软删元数据断言不可达（编译期保证），此处锚定审计表元数据。
    assert!(<audit_logs::Entity as TenantScoped>::soft_delete_column().is_none());
    // mcp_servers 有软删语义吗：无（enabled 布尔管理启用态），锚定 None
    assert!(<mcp_servers::Entity as TenantScoped>::soft_delete_column().is_none());
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p db-entities`
Expected: 编译失败（模块不存在）

- [ ] **Step 3: 写实现**

`crates/db-entities/src/llm_providers.rs`：
```rust
//! 模型供应商表（设计 §2.2 模型域）。api_key_enc 为 AES-GCM 密文（util-crypto envelope，
//! AAD=表名），key_suffix 供 UI 显示尾 8 位；UNIQUE 约束见迁移。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "llm_providers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub name: String,
    /// 1 openai-compatible / 2 anthropic（SMALLINT+CHECK 迁移建）
    pub protocol: i16,
    #[sea_orm(column_type = "String(StringLen::N(512))")]
    pub base_url: String,
    #[sea_orm(column_type = "Binary", nullable)]
    pub api_key_enc: Option<Vec<u8>>, // AES-256-GCM 密文 blob
    #[sea_orm(column_type = "String(StringLen::N(8))", nullable)]
    pub key_suffix: Option<String>,
    pub enabled: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
```

`crates/db-entities/src/llm_models.rs`：
```rust
//! 模型表。default_chat_model_id 自引用 FK + nullable-unique（规范 12 三库通吃）：
//! 值 = 本行 id 或 NULL（注意存的是 id，非 model_key 字符串，设计 §2.2 注释）；
//! UNIQUE(tenant_id, provider_id, model_key) 与 UNIQUE(tenant_id, default_chat_model_id)
/// 均在迁移建（规范 13：tenant_id 前导）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "llm_models")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub provider_id: Uuid, // FK→llm_providers（迁移建）
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub model_key: String,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub display_name: String,
    /// 上下文窗口/思考/视觉等能力（规范 7：真正的无结构字段）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub capabilities: Option<Json>,
    /// 自引用：= 本行 id 或 NULL（nullable unique + FK，迁移建）
    pub default_chat_model_id: Option<Uuid>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
```

`crates/db-entities/src/mcp_servers.rs`：
```rust
//! MCP server 配置表。UNIQUE(tenant_id, slug) 租户内唯一（规范 13——L3 分片后
//! 跨租户撞名无法路由）。env_enc/headers_enc 为 AES-GCM 密文，mask 列存脱敏后的
//! 展示元数据（util-redact 产物）；初始配置经 admin-cli import 直写（设计 §4.1）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "mcp_servers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub slug: String,
    /// 1 stdio / 2 http（SMALLINT+CHECK 迁移建）
    pub transport: i16,
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub command: Option<String>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub args: Option<Json>,
    #[sea_orm(column_type = "Binary", nullable)]
    pub env_enc: Option<Vec<u8>>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub env_mask: Option<Json>,
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub base_url: Option<String>,
    #[sea_orm(column_type = "Binary", nullable)]
    pub headers_enc: Option<Vec<u8>>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub headers_mask: Option<Json>,
    pub enabled: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // 启用态由 enabled 布尔管理，无软删
    }
}
```

`crates/db-entities/src/approval_rules.rs`：
```rust
//! 常驻审批规则表。两处规范落点：
//! ① session_id 用哨兵 00000000-…-00000000 而非 NULL（NULL 免检会令唯一约束对
//!   scope=0 整体失效，规范 12）；scope=1 时为真实会话 id，应用层校验归属；
//! ② prefix_digest（sha256）进唯一索引，唯一索引禁含原串（规范 7）。
//! UNIQUE(user_id, scope, session_id, tool, prefix_digest) 在迁移建。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "approval_rules")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub user_id: Uuid, // FK→users CASCADE（迁移建）
    /// 0 user（常驻）/ 1 session（会话内）（SMALLINT+CHECK 迁移建）
    pub scope: i16,
    /// 哨兵零值 UUID（非 NULL，规范 12）
    #[sea_orm(default_value = "00000000-0000-0000-0000-000000000000")]
    pub session_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub tool: Option<String>,
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub prefix: Option<String>,
    /// prefix 的 sha256 摘要（唯一索引用，规范 7）
    #[sea_orm(column_type = "Binary(32)", nullable)]
    pub prefix_digest: Option<Vec<u8>>,
    /// 工具声明指纹（变更即失效，设计 §2.2）
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub fingerprint: Option<String>,
    pub enabled: bool,
    pub expires_at: Option<DateTimeUtc>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // enabled + expires_at 管理生效性
    }
}
```

`crates/db-entities/src/shell_rules.rs`：
```rust
//! shell 命令规则表（三层命令安全第一层，设计 §2.2 工具与安全域）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "shell_rules")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// 数值越小优先级越高（域层约定：priority 升序首个命中生效）
    pub priority: i32,
    #[sea_orm(column_type = "String(StringLen::N(512))")]
    pub pattern: String,
    /// 0 deny / 1 ask / 2 allow（SMALLINT+CHECK 迁移建）
    pub action: i16,
    pub enabled: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None
    }
}
```

`crates/db-entities/src/attachments.rs`：
```rust
//! 入站附件表（设计 §2.2 文件域）。object_key 指向对象存储；digest 供代理读校验。
//! 索引 (tenant_id, owner_user_id, created_at) 在迁移建。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "attachments")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_user_id: Uuid, // FK→users CASCADE（迁移建）
    /// FK SET NULL：会话删除后附件仍归用户（设计 §2.2）
    pub session_id: Option<Uuid>,
    /// 1 image / 2 doc / 3 file（SMALLINT+CHECK 迁移建）
    pub kind: i16,
    #[sea_orm(column_type = "String(StringLen::N(128))")]
    pub mime: String,
    pub size: i64,
    #[sea_orm(column_type = "String(StringLen::N(512))")]
    pub object_key: String,
    #[sea_orm(column_type = "Binary(32)")]
    pub digest: Vec<u8>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // 生命周期回收走 artifact 域任务
    }
}
```

`crates/db-entities/src/audit_logs.rs`：
```rust
//! 审计日志表：按月 RANGE 分区、主键 (created_at, id)（规范 10：分区键天然含于主键；
//! 跨分区 id 唯一性由 UUIDv7 应用层保证）。分区表不建 FK（规范 2 豁免②）——user 归属
//! 应用层校验。三组覆盖索引（tenant/tenant+user/tenant+operation）在迁移建，随分区
//! 自动携带分区键。TTL 默认 12 个月，租户可配（0=永久）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "audit_logs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub created_at: DateTimeUtc, // 分区键在主键前导
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid, // UUIDv7，应用层全局唯一
    pub tenant_id: Uuid,
    pub user_id: Option<Uuid>, // FK 豁免②：分区表无 FK，归属应用层校验
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub operation: String,
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub resource_type: String,
    pub resource_id: Option<Uuid>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub detail: Option<Json>,
    #[sea_orm(column_type = "String(StringLen::N(45))", nullable)]
    pub ip: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // append-only：TTL 走分区维护任务
    }
}
```

`crates/db-entities/src/nodes.rs`：
```rust
//! 集群节点表（发现层视图持久化，权威在 Raft；设计 §2.2 集群域）。
//! 协调库表组（FK 豁免①）：cluster 下进独立协调库，solo 下同文件逻辑表组。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "nodes")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub node_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub addr: String,
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub version: String,
    /// 能力清单（health capabilities 同源，设计 §4.1）
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub capabilities: Option<Json>,
    /// 节点状态（SMALLINT+CHECK 迁移建：1 joining/2 active/3 leaving/4 gone）
    pub state: i16,
    pub last_heartbeat_at: DateTimeUtc,
    pub joined_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
// 协调表：全局视角，不实现 TenantScoped
```

`crates/db-entities/src/session_assignments.rs`：
```rust
//! 会话粘性指派表（sticky by session，设计 §3.1）。
//! 协调库表组：session_assignments.session_id → sessions 的引用走 FK 豁免①（跨库）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "session_assignments")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub session_id: Uuid, // FK 豁免①：与业务库 sessions 的引用由应用层校验
    pub node_id: Uuid,
    /// 指派租约到期（与 leases 表配合的执行权心跳）
    pub lease_expires_at: DateTimeUtc,
    pub generation: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
```

`crates/db-entities/src/leases.rs`：
```rust
//! 分布式租约表：全系统互斥的唯一出口（设计 §3.1 fencing 层）。
//! key 主键 + owner + generation 单调（fencing token）+ expires_at；
//! CAS 语义由 lease crate 的条件 UPDATE 实现（本表只承载状态）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "leases")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub key: String,
    pub owner_node_id: String,
    /// 单调递增 fencing token：旧持有者易主后的写入被消费方按 generation 挡住
    pub generation: i64,
    pub expires_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
```

`crates/db-entities/src/lib.rs` 追加模块声明（prelude 同步追加）：
```rust
pub mod approval_rules;
pub mod attachments;
pub mod audit_logs;
pub mod leases;
pub mod llm_models;
pub mod llm_providers;
pub mod mcp_servers;
pub mod nodes;
pub mod session_assignments;
pub mod shell_rules;
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p db-entities`
Expected: 2 + 2 = 4 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(db-entities): 模型/工具安全/文件/审计/集群域 10 表实体（nullable-unique 与哨兵/分区/FK 豁免注释）"
```

---

### Task 6: db-migration —— 编号迁移（全部表 + 三库分区分支 + 协调表组导出）

**Files:**
- Modify: `crates/db-migration/Cargo.toml`
- Create: `crates/db-migration/src/lib.rs`
- Create: `crates/db-migration/src/m20250101_000001_init.rs`
- Test: `crates/db-migration/tests/migration_test.rs`
- Test: `crates/db-migration/tests/matrix_test.rs`（三库矩阵，env 门控）

**Interfaces:**
- Consumes: Task 2 的 `db_core::Database`、Task 4/5 的 22 张表定义（迁移 DSL 与实体列一一对应）
- Produces:
  - `db_migration::migrate(db: &db_core::Database) -> AppResult<()>`（sea-orm-migration 编号迁移，up 全量；编译期嵌入，feature `sqlite|mysql|postgres` 与 db-core 同步）
  - `pub struct Migrator;`（实现 `MigratorTrait`，供 admin-cli / 测试直接调用 status/up/down）
  - `pub const COORDINATOR_TABLES: &[&str]`（协调库白名单表组清单，cluster 拆库预留）
  - 迁移内容：设计 §2.2 全部 22 张表 + 全部索引/FK/CHECK/唯一约束；cluster 后端（MySQL/PG）给 session_events 按 session_id 分区（MySQL `PARTITION BY KEY` / PG `PARTITION BY HASH` + 16 分区）、audit_logs 按月 RANGE 分区且主键 (created_at, id)（PG DEFAULT 分区兜底 + MySQL p_init/p_max）；SQLite 全表普通形态

- [ ] **Step 1: 写失败测试**

`crates/db-migration/tests/migration_test.rs`（SQLite 本地全量）：
```rust
//! 迁移 SQLite 全量测试（三库矩阵的本地段；MySQL/PG 见 matrix_test）。
use db_migration::{migrate, Migrator};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};
use sea_orm_migration::MigratorTrait;
use util::AppResult;

async fn table_count(db: &DatabaseConnection, name: &str) -> i64 {
    let sql = format!(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{name}';"
    );
    db.query_one(Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        sql,
    ))
    .await
    .ok()
    .flatten()
    .and_then(|r| r.try_get_by_index::<i64>(0).ok())
    .unwrap_or(0)
}

#[tokio::test]
async fn up_creates_all_tables_on_sqlite() {
    let Ok(db) = db_core::Database::test_sqlite().await else { panic!("夹具失败") };
    let Ok(()) = migrate(&db) else { panic!("迁移失败") };
    for t in [
        "sessions", "session_events", "tenants", "users", "user_identities",
        "api_tokens", "org_units", "org_unit_members", "roles", "role_permissions",
        "user_roles", "perm_items", "grants", "llm_providers", "llm_models",
        "mcp_servers", "approval_rules", "shell_rules", "attachments",
        "audit_logs", "nodes", "session_assignments", "leases",
    ] {
        assert_eq!(table_count(db.conn(), t), 1, "表 {t} 必须存在（恒建全表，设计 §1.3 连带行为矩阵）");
    }
}

#[tokio::test]
async fn migrate_is_idempotent() {
    let Ok(db) = db_core::Database::test_sqlite().await else { panic!("夹具失败") };
    assert!(migrate(&db).await.is_ok());
    assert!(migrate(&db).await.is_ok(), "重复迁移必须幂等（sea-orm-migration 版本表跳过）");
}

#[tokio::test]
async fn applied_migration_version_recorded() {
    let Ok(db) = db_core::Database::test_sqlite().await else { panic!("夹具失败") };
    let Ok(()) = migrate(&db) else { panic!("迁移失败") };
    let applied = Migrator::get_applied_migrations(db.conn())
        .await
        .map_err(|e| util::AppError::Database(e.to_string()))
        .map(|v| v.len())
        .unwrap_or(0);
    assert_eq!(applied, 1, "恰好一个已应用版本（m20250101_000001_init）");
}

#[tokio::test]
async fn down_drops_core_tables() {
    let Ok(db) = db_core::Database::test_sqlite().await else { panic!("夹具失败") };
    let Ok(()) = migrate(&db) else { panic!("迁移失败") };
    let ok = Migrator::down(db.conn(), None)
        .await
        .map(|_| ())
        .is_ok();
    assert!(ok, "down 必须可执行（回滚脚本与 up 同步维护）");
    assert_eq!(table_count(db.conn(), "sessions"), 0);
    assert_eq!(table_count(db.conn(), "session_events"), 0);
}
```

（`util::AppResult` 未用的 import 会告警，落盘时删除多余 import；上文 `AppResult` 仅在 helper 里不需要——保留实际用到的。）

`crates/db-migration/tests/matrix_test.rs`（三库矩阵，env 门控：本地无 DSN 自动跳过，CI 注入 DSN 后生效）：
```rust
//! MySQL/PG 迁移矩阵（设计 §2.1 规范 11：CI 三库矩阵；DDL 先 MySQL 实测）。
//! 本地：ADK_TEST_MYSQL_DSN / ADK_TEST_PG_DSN 未设置时跳过。
//! CI：Task 12 的 services 容器注入 DSN（含唯一后缀防并行污染——测试库由 CI job 一次性创建）。
use db_migration::{migrate, Migrator};
use sea_orm_migration::MigratorTrait;

fn dsn(env: &str) -> Option<String> {
    std::env::var(env).ok().filter(|s| !s.is_empty())
}

async fn roundtrip(cfg: config::DatabaseSection) {
    let Ok(db) = db_core::Database::connect(&cfg).await else {
        panic!("矩阵库连接失败");
    };
    let Ok(()) = migrate(&db) else { panic!("矩阵库迁移失败") };
    // 抽查分区表存在（MySQL：information_schema.partitions；PG：pg_partitioned_table）
    let ok = db_migration::verify_partitioned_tables(&db).await.is_ok();
    assert!(ok, "session_events/audit_logs 在 cluster 后端必须是分区表（规范 10）");
    let down = Migrator::down(db.conn(), None).await.map(|_| ()).is_ok();
    assert!(down, "矩阵库 down 可执行");
}

#[tokio::test]
async fn mysql_migration_roundtrip() {
    if let Some(dsn) = dsn("ADK_TEST_MYSQL_DSN") {
        roundtrip(config::DatabaseSection { backend: "mysql".into(), dsn }).await;
    }
}

#[tokio::test]
async fn postgres_migration_roundtrip() {
    if let Some(dsn) = dsn("ADK_TEST_PG_DSN") {
        roundtrip(config::DatabaseSection { backend: "postgres".into(), dsn }).await;
    }
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p db-migration`
Expected: 编译失败（crate 未实现）

- [ ] **Step 3: 写实现**

`crates/db-migration/Cargo.toml`（完整）：
```toml
[package]
name = "db-migration"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["sqlite"]
sqlite = ["sea-orm-migration/sqlx-sqlite", "db-core/sqlite"]
mysql = ["sea-orm-migration/sqlx-mysql", "db-core/mysql"]
postgres = ["sea-orm-migration/sqlx-postgres", "db-core/postgres"]
test-support = []

[dependencies]
util.workspace = true
db-core.workspace = true
sea-orm.workspace = true
sea-orm-migration.workspace = true
async-trait.workspace = true

[dev-dependencies]
tokio.workspace = true
config.workspace = true
db-core = { workspace = true, features = ["test-support"] }
```

`crates/db-migration/src/lib.rs`：
```rust
//! sea-orm-migration 编号迁移：编译期嵌入、按后端分支（设计 §1.2、§2.1 规范 11）。
//! feature 与 db-core 同步门控后端。恒建全表（设计 §1.3 连带行为矩阵：
//! feature 只裁服务实现不裁 schema，任意组合库结构一致，后续开启即用）。
pub mod m20250101_000001_init;

use sea_orm_migration::MigratorTrait;
use util::{AppError, AppResult};

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn sea_orm_migration::MigrationTrait>> {
        vec![Box::new(m20250101_000001_init::Migration)]
    }
}

/// 迁移入口（server-core 启动第 3 步：db(迁移校验)，设计 §5.1）。
pub async fn migrate(db: &db_core::Database) -> AppResult<()> {
    Migrator::up(db.conn(), None)
        .await
        .map_err(|e| AppError::Database(format!("迁移失败：{e}")))?;
    Ok(())
}

/// 协调库白名单表组（设计 §2.4：cluster 拆独立协调库预留；V1 同库逻辑分组，
/// 拆库决策归第 5 份装配计划）。
pub const COORDINATOR_TABLES: &[&str] = &[
    "perm_items",
    "user_identities",
    "api_tokens",
    "nodes",
    "leases",
    "session_assignments",
];

/// 矩阵测试辅助：校验 cluster 后端两张分区表确实分区（SQLite 返回 Ok——不适用）。
pub async fn verify_partitioned_tables(db: &db_core::Database) -> AppResult<()> {
    use sea_orm::{ConnectionTrait, Statement};
    let backend = db.backend();
    let sql = match backend {
        sea_orm::DatabaseBackend::MySql => {
            "SELECT COUNT(*) FROM information_schema.partitions \
             WHERE table_name IN ('session_events','audit_logs') AND partition_name IS NOT NULL;"
        }
        sea_orm::DatabaseBackend::Postgres => {
            "SELECT COUNT(*) FROM pg_partitioned_table pt \
             JOIN pg_class c ON c.oid = pt.partrelid \
             WHERE c.relname IN ('session_events','audit_logs');"
        }
        sea_orm::DatabaseBackend::Sqlite => return Ok(()),
    };
    let n: i64 = db
        .conn()
        .query_one(Statement::from_string(backend, sql))
        .await
        .map_err(|e| AppError::Database(e.to_string()))?
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0);
    if n >= 2 {
        Ok(())
    } else {
        Err(AppError::Database("分区表校验失败：期望 2 张分区表".into()))
    }
}
```

`crates/db-migration/src/m20250101_000001_init.rs`（完整迁移；sea_query DSL 的 `.uuid()` 列类型三库自动归一：PG `uuid` / MySQL `binary(16)` / SQLite `blob`——规范 1"ORM 归一"由 sea_query 承担）：
```rust
//! 初始迁移：设计 §2.2 全部 22 张表 + 索引 + FK + CHECK + 分区（规范 1-13 逐条落）。
//! 分区（规范 10，仅 cluster 后端）：
//! - MySQL：普通表建好后 ALTER ... PARTITION BY（session_events KEY(session_id) ×16；
//!   audit_logs RANGE COLUMNS(created_at) p_init/p_max，月度滚动由 singleton 维护任务
//!   REORGANIZE PARTITION 扩展）
//! - PG：分区表无法 ALTER 生成——session_events/audit_logs 用原生 DDL 建
//!   PARTITION BY HASH(session_id) ×16 与 PARTITION BY RANGE(created_at) + DEFAULT 分区
//! - SQLite：普通表（单机无分区诉求）
use sea_orm_migration::prelude::*;
use sea_orm_migration::schema_manager::SchemaManager;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 建表顺序按 FK 依赖：tenants → users → 其余身份域 → 模型域 → 工具安全域 → 文件域 → 集群域
        manager.exec_stmt(create_tenants()).await?;
        manager.exec_stmt(create_users()).await?;
        manager.exec_stmt(create_user_identities()).await?;
        manager.exec_stmt(create_api_tokens()).await?;
        manager.exec_stmt(create_org_units()).await?;
        manager.exec_stmt(create_org_unit_members()).await?;
        manager.exec_stmt(create_roles()).await?;
        manager.exec_stmt(create_role_permissions()).await?;
        manager.exec_stmt(create_user_roles()).await?;
        manager.exec_stmt(create_perm_items()).await?;
        manager.exec_stmt(create_grants()).await?;
        manager.exec_stmt(create_llm_providers()).await?;
        manager.exec_stmt(create_llm_models()).await?;
        manager.exec_stmt(create_mcp_servers()).await?;
        manager.exec_stmt(create_approval_rules()).await?;
        manager.exec_stmt(create_shell_rules()).await?;
        manager.exec_stmt(create_attachments()).await?;
        manager.exec_stmt(create_nodes()).await?;
        manager.exec_stmt(create_session_assignments()).await?;
        manager.exec_stmt(create_leases()).await?;
        manager.exec_stmt(create_sessions()).await?;
        // 分区表：按后端分支
        match manager.get_backend() {
            DatabaseBackend::Postgres => {
                create_session_events_postgres(manager).await?;
                create_audit_logs_postgres(manager).await?;
            }
            backend => {
                manager.exec_stmt(create_session_events()).await?;
                manager.exec_stmt(create_audit_logs()).await?;
                if backend == DatabaseBackend::MySql {
                    partition_session_events_mysql(manager).await?;
                    partition_audit_logs_mysql(manager).await?;
                }
            }
        }
        // 索引
        for idx in build_indexes() {
            manager.exec_stmt(idx).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 逆序删表（分区随主表自动清除）
        for tbl in [
            AuditLogs, SessionEvents, Sessions, Leases, SessionAssignments, Nodes,
            Attachments, ShellRules, ApprovalRules, McpServers, LlmModels,
            LlmProviders, Grants, PermItems, UserRoles, RolePermissions, Roles,
            OrgUnitMembers, OrgUnits, ApiTokens, UserIdentities, Users, Tenants,
        ] {
            manager.exec_stmt(Table::drop().table(tbl).if_exists().cascade().to_owned()).await?;
        }
        Ok(())
    }
}

// ---------- Iden 定义（sea-orm-migration DeriveIden；枚举名 = 表名 camel、变体 = 列名） ----------

#[derive(DeriveIden)]
enum Tenants { Table, Id, Name, BrandRef, CreatedAt }

#[derive(DeriveIden)]
enum Users { Table, Id, TenantId, Username, DeletedUsername, PasswordHash, DisplayName, IsAdmin, CreatedAt, DeletedAt }

#[derive(DeriveIden)]
enum UserIdentities { Table, Id, UserId, Provider, ExternalId, Raw }

#[derive(DeriveIden)]
enum ApiTokens { Table, Id, UserId, Name, TokenHash, LastUsedAt, ExpiresAt, RevokedAt }

#[derive(DeriveIden)]
enum OrgUnits { Table, Id, TenantId, ParentId, Name, IsLeaf }

#[derive(DeriveIden)]
enum OrgUnitMembers { Table, UnitId, UserId }

#[derive(DeriveIden)]
enum Roles { Table, Id, TenantId, Code }

#[derive(DeriveIden)]
enum RolePermissions { Table, RoleId, PermCode }

#[derive(DeriveIden)]
enum UserRoles { Table, UserId, RoleId }

#[derive(DeriveIden)]
enum PermItems { Table, Id, Code, ParentId }

#[derive(DeriveIden)]
enum Grants { Table, Id, TenantId, SubjectType, SubjectId, ResourceType, ResourceId, Relation, CreatedBy, CreatedAt }

#[derive(DeriveIden)]
enum LlmProviders { Table, Id, TenantId, Name, Protocol, BaseUrl, ApiKeyEnc, KeySuffix, Enabled }

#[derive(DeriveIden)]
enum LlmModels { Table, Id, TenantId, ProviderId, ModelKey, DisplayName, Capabilities, DefaultChatModelId }

#[derive(DeriveIden)]
enum McpServers { Table, Id, TenantId, Slug, Transport, Command, Args, EnvEnc, EnvMask, BaseUrl, HeadersEnc, HeadersMask, Enabled }

#[derive(DeriveIden)]
enum ApprovalRules { Table, Id, TenantId, UserId, Scope, SessionId, Tool, Prefix, PrefixDigest, Fingerprint, Enabled, ExpiresAt, CreatedAt }

#[derive(DeriveIden)]
enum ShellRules { Table, Id, TenantId, Priority, Pattern, Action, Enabled }

#[derive(DeriveIden)]
enum Attachments { Table, Id, TenantId, OwnerUserId, SessionId, Kind, Mime, Size, ObjectKey, Digest, CreatedAt }

#[derive(DeriveIden)]
enum AuditLogs { Table, CreatedAt, Id, TenantId, UserId, Operation, ResourceType, ResourceId, Detail, Ip }

#[derive(DeriveIden)]
enum Nodes { Table, NodeId, Addr, Version, Capabilities, State, LastHeartbeatAt, JoinedAt }

#[derive(DeriveIden)]
enum SessionAssignments { Table, SessionId, NodeId, LeaseExpiresAt, Generation }

#[derive(DeriveIden)]
enum Leases { Table, Key, OwnerNodeId, Generation, ExpiresAt }

#[derive(DeriveIden)]
enum Sessions { Table, Id, TenantId, OwnerUserId, Title, ModelId, Settings, Source, ForkSessionId, ForkOrdinal, LastActiveAt, CreatedAt, UpdatedAt, ArchivedAt }

#[derive(DeriveIden)]
enum SessionEvents { Table, SessionId, TenantId, Ordinal, Kind, Role, AgentPath, Text, ContentRef, ContentDigest, Meta, InputTokens, OutputTokens, CreatedAt }

// ---------- 建表语句 ----------

fn create_tenants() -> TableCreateStatement {
    Table::create()
        .table(Tenants::Table)
        .if_not_exists()
        .col(ColumnDef::new(Tenants::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Tenants::Name).string_len(128).not_null())
        .col(ColumnDef::new(Tenants::BrandRef).string_len(512)) // 对象存储引用，禁 data URL 入库
        .col(ColumnDef::new(Tenants::CreatedAt).timestamp_with_time_zone().not_null())
        .to_owned()
}

fn create_users() -> TableCreateStatement {
    Table::create()
        .table(Users::Table)
        .if_not_exists()
        .col(ColumnDef::new(Users::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Users::TenantId).uuid().not_null())
        .col(ColumnDef::new(Users::Username).string_len(64)) // 软删置 NULL（规范 12）
        .col(ColumnDef::new(Users::DeletedUsername).string_len(64))
        .col(ColumnDef::new(Users::PasswordHash).string_len(256).not_null())
        .col(ColumnDef::new(Users::DisplayName).string_len(128).not_null())
        .col(ColumnDef::new(Users::IsAdmin).boolean().not_null().default(false))
        .col(ColumnDef::new(Users::CreatedAt).timestamp_with_time_zone().not_null())
        .col(ColumnDef::new(Users::DeletedAt).timestamp_with_time_zone())
        // 规范 12/13：nullable-unique + tenant_id 前导，无 WHERE 子句（三库公共子集）
        .index(Index::create().name("uq_users_tenant_username").table(Users::Table).col(Users::TenantId).col(Users::Username).unique())
        .to_owned()
}

fn create_user_identities() -> TableCreateStatement {
    Table::create()
        .table(UserIdentities::Table)
        .if_not_exists()
        .col(ColumnDef::new(UserIdentities::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(UserIdentities::UserId).uuid().not_null())
        .col(ColumnDef::new(UserIdentities::Provider).string_len(64).not_null())
        .col(ColumnDef::new(UserIdentities::ExternalId).string_len(256).not_null())
        .col(ColumnDef::new(UserIdentities::Raw).json_binary())
        .foreign_key(ForeignKey::create().name("fk_user_identities_user").from(UserIdentities::Table, UserIdentities::UserId).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Cascade))
        .index(Index::create().name("uq_user_identities_provider_ext").table(UserIdentities::Table).col(UserIdentities::Provider).col(UserIdentities::ExternalId).unique())
        .to_owned()
}

fn create_api_tokens() -> TableCreateStatement {
    Table::create()
        .table(ApiTokens::Table)
        .if_not_exists()
        .col(ColumnDef::new(ApiTokens::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(ApiTokens::UserId).uuid().not_null())
        .col(ColumnDef::new(ApiTokens::Name).string_len(128).not_null())
        .col(ColumnDef::new(ApiTokens::TokenHash).binary_len(32).not_null())
        .col(ColumnDef::new(ApiTokens::LastUsedAt).timestamp_with_time_zone())
        .col(ColumnDef::new(ApiTokens::ExpiresAt).timestamp_with_time_zone())
        .col(ColumnDef::new(ApiTokens::RevokedAt).timestamp_with_time_zone())
        .foreign_key(ForeignKey::create().name("fk_api_tokens_user").from(ApiTokens::Table, ApiTokens::UserId).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Cascade))
        .index(Index::create().name("uq_api_tokens_hash").table(ApiTokens::Table).col(ApiTokens::TokenHash).unique())
        .to_owned()
}

fn create_org_units() -> TableCreateStatement {
    Table::create()
        .table(OrgUnits::Table)
        .if_not_exists()
        .col(ColumnDef::new(OrgUnits::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(OrgUnits::TenantId).uuid().not_null())
        .col(ColumnDef::new(OrgUnits::ParentId).uuid())
        .col(ColumnDef::new(OrgUnits::Name).string_len(128).not_null())
        .col(ColumnDef::new(OrgUnits::IsLeaf).boolean().not_null().default(false))
        .foreign_key(ForeignKey::create().name("fk_org_units_parent").from(OrgUnits::Table, OrgUnits::ParentId).to(OrgUnits::Table, OrgUnits::Id).on_delete(ForeignKeyAction::Restrict))
        .to_owned()
}

fn create_org_unit_members() -> TableCreateStatement {
    Table::create()
        .table(OrgUnitMembers::Table)
        .if_not_exists()
        .col(ColumnDef::new(OrgUnitMembers::UnitId).uuid().not_null())
        .col(ColumnDef::new(OrgUnitMembers::UserId).uuid().not_null())
        .primary_key(Index::create().col(OrgUnitMembers::UnitId).col(OrgUnitMembers::UserId))
        .foreign_key(ForeignKey::create().name("fk_org_unit_members_unit").from(OrgUnitMembers::Table, OrgUnitMembers::UnitId).to(OrgUnits::Table, OrgUnits::Id).on_delete(ForeignKeyAction::Cascade))
        .foreign_key(ForeignKey::create().name("fk_org_unit_members_user").from(OrgUnitMembers::Table, OrgUnitMembers::UserId).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Cascade))
        .to_owned()
}

fn create_roles() -> TableCreateStatement {
    Table::create()
        .table(Roles::Table)
        .if_not_exists()
        .col(ColumnDef::new(Roles::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Roles::TenantId).uuid().not_null())
        .col(ColumnDef::new(Roles::Code).string_len(64).not_null())
        .index(Index::create().name("uq_roles_tenant_code").table(Roles::Table).col(Roles::TenantId).col(Roles::Code).unique()) // 规范 13
        .to_owned()
}

fn create_role_permissions() -> TableCreateStatement {
    Table::create()
        .table(RolePermissions::Table)
        .if_not_exists()
        .col(ColumnDef::new(RolePermissions::RoleId).uuid().not_null())
        .col(ColumnDef::new(RolePermissions::PermCode).string_len(64).not_null()) // FK 豁免①：perm_items 在协调库，应用层校验
        .primary_key(Index::create().col(RolePermissions::RoleId).col(RolePermissions::PermCode))
        .foreign_key(ForeignKey::create().name("fk_role_permissions_role").from(RolePermissions::Table, RolePermissions::RoleId).to(Roles::Table, Roles::Id).on_delete(ForeignKeyAction::Cascade))
        .to_owned()
}

fn create_user_roles() -> TableCreateStatement {
    Table::create()
        .table(UserRoles::Table)
        .if_not_exists()
        .col(ColumnDef::new(UserRoles::UserId).uuid().not_null())
        .col(ColumnDef::new(UserRoles::RoleId).uuid().not_null())
        .primary_key(Index::create().col(UserRoles::UserId).col(UserRoles::RoleId))
        .foreign_key(ForeignKey::create().name("fk_user_roles_user").from(UserRoles::Table, UserRoles::UserId).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Cascade))
        .foreign_key(ForeignKey::create().name("fk_user_roles_role").from(UserRoles::Table, UserRoles::RoleId).to(Roles::Table, Roles::Id).on_delete(ForeignKeyAction::Cascade))
        .to_owned()
}

fn create_perm_items() -> TableCreateStatement {
    Table::create()
        .table(PermItems::Table)
        .if_not_exists()
        .col(ColumnDef::new(PermItems::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(PermItems::Code).string_len(64).not_null())
        .col(ColumnDef::new(PermItems::ParentId).uuid())
        .index(Index::create().name("uq_perm_items_code").table(PermItems::Table).col(PermItems::Code).unique())
        .to_owned()
}

fn create_grants() -> TableCreateStatement {
    Table::create()
        .table(Grants::Table)
        .if_not_exists()
        .col(ColumnDef::new(Grants::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Grants::TenantId).uuid().not_null())
        .col(ColumnDef::new(Grants::SubjectType).smallint().not_null().check(Expr::col((Grants::Table, Grants::SubjectType)).between(1, 3))) // 规范 5
        .col(ColumnDef::new(Grants::SubjectId).uuid().not_null())
        .col(ColumnDef::new(Grants::ResourceType).string_len(32).not_null())
        .col(ColumnDef::new(Grants::ResourceId).uuid().not_null())
        .col(ColumnDef::new(Grants::Relation).string_len(32).not_null())
        .col(ColumnDef::new(Grants::CreatedBy).uuid().not_null())
        .col(ColumnDef::new(Grants::CreatedAt).timestamp_with_time_zone().not_null())
        .foreign_key(ForeignKey::create().name("fk_grants_creator").from(Grants::Table, Grants::CreatedBy).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Restrict))
        .index(Index::create().name("uq_grants_full").table(Grants::Table).col(Grants::TenantId).col(Grants::SubjectType).col(Grants::SubjectId).col(Grants::ResourceType).col(Grants::ResourceId).col(Grants::Relation).unique()) // 规范 13
        .to_owned()
}

fn create_llm_providers() -> TableCreateStatement {
    Table::create()
        .table(LlmProviders::Table)
        .if_not_exists()
        .col(ColumnDef::new(LlmProviders::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(LlmProviders::TenantId).uuid().not_null())
        .col(ColumnDef::new(LlmProviders::Name).string_len(128).not_null())
        .col(ColumnDef::new(LlmProviders::Protocol).smallint().not_null().check(Expr::col((LlmProviders::Table, LlmProviders::Protocol)).between(1, 2)))
        .col(ColumnDef::new(LlmProviders::BaseUrl).string_len(512).not_null())
        .col(ColumnDef::new(LlmProviders::ApiKeyEnc).blob())
        .col(ColumnDef::new(LlmProviders::KeySuffix).string_len(8))
        .col(ColumnDef::new(LlmProviders::Enabled).boolean().not_null().default(true))
        .to_owned()
}

fn create_llm_models() -> TableCreateStatement {
    Table::create()
        .table(LlmModels::Table)
        .if_not_exists()
        .col(ColumnDef::new(LlmModels::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(LlmModels::TenantId).uuid().not_null())
        .col(ColumnDef::new(LlmModels::ProviderId).uuid().not_null())
        .col(ColumnDef::new(LlmModels::ModelKey).string_len(128).not_null())
        .col(ColumnDef::new(LlmModels::DisplayName).string_len(128).not_null())
        .col(ColumnDef::new(LlmModels::Capabilities).json_binary())
        // 规范 12：nullable-unique 自引用（= 本行 id 或 NULL，存 id 非 model_key）
        .col(ColumnDef::new(LlmModels::DefaultChatModelId).uuid())
        .foreign_key(ForeignKey::create().name("fk_llm_models_provider").from(LlmModels::Table, LlmModels::ProviderId).to(LlmProviders::Table, LlmProviders::Id).on_delete(ForeignKeyAction::Cascade))
        .foreign_key(ForeignKey::create().name("fk_llm_models_default_self").from(LlmModels::Table, LlmModels::DefaultChatModelId).to(LlmModels::Table, LlmModels::Id).on_delete(ForeignKeyAction::SetNull))
        .index(Index::create().name("uq_llm_models_tenant_provider_key").table(LlmModels::Table).col(LlmModels::TenantId).col(LlmModels::ProviderId).col(LlmModels::ModelKey).unique())
        .index(Index::create().name("uq_llm_models_tenant_default").table(LlmModels::Table).col(LlmModels::TenantId).col(LlmModels::DefaultChatModelId).unique())
        .to_owned()
}

fn create_mcp_servers() -> TableCreateStatement {
    Table::create()
        .table(McpServers::Table)
        .if_not_exists()
        .col(ColumnDef::new(McpServers::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(McpServers::TenantId).uuid().not_null())
        .col(ColumnDef::new(McpServers::Slug).string_len(64).not_null())
        .col(ColumnDef::new(McpServers::Transport).smallint().not_null().check(Expr::col((McpServers::Table, McpServers::Transport)).between(1, 2)))
        .col(ColumnDef::new(McpServers::Command).string_len(512))
        .col(ColumnDef::new(McpServers::Args).json_binary())
        .col(ColumnDef::new(McpServers::EnvEnc).blob())
        .col(ColumnDef::new(McpServers::EnvMask).json_binary())
        .col(ColumnDef::new(McpServers::BaseUrl).string_len(512))
        .col(ColumnDef::new(McpServers::HeadersEnc).blob())
        .col(ColumnDef::new(McpServers::HeadersMask).json_binary())
        .col(ColumnDef::new(McpServers::Enabled).boolean().not_null().default(true))
        .index(Index::create().name("uq_mcp_servers_tenant_slug").table(McpServers::Table).col(McpServers::TenantId).col(McpServers::Slug).unique()) // 规范 13
        .to_owned()
}

fn create_approval_rules() -> TableCreateStatement {
    Table::create()
        .table(ApprovalRules::Table)
        .if_not_exists()
        .col(ColumnDef::new(ApprovalRules::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(ApprovalRules::TenantId).uuid().not_null())
        .col(ColumnDef::new(ApprovalRules::UserId).uuid().not_null())
        .col(ColumnDef::new(ApprovalRules::Scope).smallint().not_null().check(Expr::col((ApprovalRules::Table, ApprovalRules::Scope)).between(0, 1)))
        // 规范 12：哨兵值而非 NULL（NULL 免检会令唯一约束对 scope=0 整体失效）
        .col(ColumnDef::new(ApprovalRules::SessionId).uuid().not_null().default("00000000-0000-0000-0000-000000000000"))
        .col(ColumnDef::new(ApprovalRules::Tool).string_len(64))
        .col(ColumnDef::new(ApprovalRules::Prefix).string_len(512))
        .col(ColumnDef::new(ApprovalRules::PrefixDigest).binary_len(32)) // 规范 7：摘要进唯一索引，禁原串
        .col(ColumnDef::new(ApprovalRules::Fingerprint).string_len(64))
        .col(ColumnDef::new(ApprovalRules::Enabled).boolean().not_null().default(true))
        .col(ColumnDef::new(ApprovalRules::ExpiresAt).timestamp_with_time_zone())
        .col(ColumnDef::new(ApprovalRules::CreatedAt).timestamp_with_time_zone().not_null())
        .foreign_key(ForeignKey::create().name("fk_approval_rules_user").from(ApprovalRules::Table, ApprovalRules::UserId).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Cascade))
        .index(Index::create().name("uq_approval_rules_full").table(ApprovalRules::Table).col(ApprovalRules::UserId).col(ApprovalRules::Scope).col(ApprovalRules::SessionId).col(ApprovalRules::Tool).col(ApprovalRules::PrefixDigest).unique())
        .to_owned()
}

fn create_shell_rules() -> TableCreateStatement {
    Table::create()
        .table(ShellRules::Table)
        .if_not_exists()
        .col(ColumnDef::new(ShellRules::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(ShellRules::TenantId).uuid().not_null())
        .col(ColumnDef::new(ShellRules::Priority).integer().not_null().default(100))
        .col(ColumnDef::new(ShellRules::Pattern).string_len(512).not_null())
        .col(ColumnDef::new(ShellRules::Action).smallint().not_null().check(Expr::col((ShellRules::Table, ShellRules::Action)).between(0, 2)))
        .col(ColumnDef::new(ShellRules::Enabled).boolean().not_null().default(true))
        .to_owned()
}

fn create_attachments() -> TableCreateStatement {
    Table::create()
        .table(Attachments::Table)
        .if_not_exists()
        .col(ColumnDef::new(Attachments::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Attachments::TenantId).uuid().not_null())
        .col(ColumnDef::new(Attachments::OwnerUserId).uuid().not_null())
        .col(ColumnDef::new(Attachments::SessionId).uuid())
        .col(ColumnDef::new(Attachments::Kind).smallint().not_null().check(Expr::col((Attachments::Table, Attachments::Kind)).between(1, 3)))
        .col(ColumnDef::new(Attachments::Mime).string_len(128).not_null())
        .col(ColumnDef::new(Attachments::Size).big_integer().not_null())
        .col(ColumnDef::new(Attachments::ObjectKey).string_len(512).not_null())
        .col(ColumnDef::new(Attachments::Digest).binary_len(32).not_null())
        .col(ColumnDef::new(Attachments::CreatedAt).timestamp_with_time_zone().not_null())
        .foreign_key(ForeignKey::create().name("fk_attachments_owner").from(Attachments::Table, Attachments::OwnerUserId).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Cascade))
        .foreign_key(ForeignKey::create().name("fk_attachments_session").from(Attachments::Table, Attachments::SessionId).to(Sessions::Table, Sessions::Id).on_delete(ForeignKeyAction::SetNull))
        .to_owned()
}

fn create_nodes() -> TableCreateStatement {
    Table::create()
        .table(Nodes::Table)
        .if_not_exists()
        .col(ColumnDef::new(Nodes::NodeId).uuid().not_null().primary_key())
        .col(ColumnDef::new(Nodes::Addr).string_len(64).not_null())
        .col(ColumnDef::new(Nodes::Version).string_len(32).not_null())
        .col(ColumnDef::new(Nodes::Capabilities).json_binary())
        .col(ColumnDef::new(Nodes::State).smallint().not_null().check(Expr::col((Nodes::Table, Nodes::State)).between(1, 4)))
        .col(ColumnDef::new(Nodes::LastHeartbeatAt).timestamp_with_time_zone().not_null())
        .col(ColumnDef::new(Nodes::JoinedAt).timestamp_with_time_zone().not_null())
        .to_owned()
}

fn create_session_assignments() -> TableCreateStatement {
    Table::create()
        .table(SessionAssignments::Table)
        .if_not_exists()
        .col(ColumnDef::new(SessionAssignments::SessionId).uuid().not_null().primary_key()) // FK 豁免①：跨库引用应用层校验
        .col(ColumnDef::new(SessionAssignments::NodeId).uuid().not_null())
        .col(ColumnDef::new(SessionAssignments::LeaseExpiresAt).timestamp_with_time_zone().not_null())
        .col(ColumnDef::new(SessionAssignments::Generation).big_integer().not_null().default(0))
        .to_owned()
}

fn create_leases() -> TableCreateStatement {
    Table::create()
        .table(Leases::Table)
        .if_not_exists()
        .col(ColumnDef::new(Leases::Key).string_len(256).not_null().primary_key())
        .col(ColumnDef::new(Leases::OwnerNodeId).string_len(128).not_null())
        .col(ColumnDef::new(Leases::Generation).big_integer().not_null().default(1)) // fencing token 单调
        .col(ColumnDef::new(Leases::ExpiresAt).timestamp_with_time_zone().not_null())
        .to_owned()
}

fn create_sessions() -> TableCreateStatement {
    Table::create()
        .table(Sessions::Table)
        .if_not_exists()
        .col(ColumnDef::new(Sessions::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Sessions::TenantId).uuid().not_null())
        .col(ColumnDef::new(Sessions::OwnerUserId).uuid().not_null())
        .col(ColumnDef::new(Sessions::Title).string_len(256))
        .col(ColumnDef::new(Sessions::ModelId).uuid())
        .col(ColumnDef::new(Sessions::Settings).json_binary())
        .col(ColumnDef::new(Sessions::Source).smallint().not_null().check(Expr::col((Sessions::Table, Sessions::Source)).between(1, 3)))
        .col(ColumnDef::new(Sessions::ForkSessionId).uuid())
        .col(ColumnDef::new(Sessions::ForkOrdinal).big_integer())
        .col(ColumnDef::new(Sessions::LastActiveAt).timestamp_with_time_zone().not_null())
        .col(ColumnDef::new(Sessions::CreatedAt).timestamp_with_time_zone().not_null())
        .col(ColumnDef::new(Sessions::UpdatedAt).timestamp_with_time_zone().not_null())
        .col(ColumnDef::new(Sessions::ArchivedAt).timestamp_with_time_zone())
        .foreign_key(ForeignKey::create().name("fk_sessions_owner").from(Sessions::Table, Sessions::OwnerUserId).to(Users::Table, Users::Id).on_delete(ForeignKeyAction::Cascade))
        .foreign_key(ForeignKey::create().name("fk_sessions_model").from(Sessions::Table, Sessions::ModelId).to(LlmModels::Table, LlmModels::Id).on_delete(ForeignKeyAction::SetNull))
        .foreign_key(ForeignKey::create().name("fk_sessions_fork_src").from(Sessions::Table, Sessions::ForkSessionId).to(Sessions::Table, Sessions::Id).on_delete(ForeignKeyAction::Restrict)) // fork 源不得先删
        .to_owned()
}

fn create_session_events() -> TableCreateStatement {
    // SQLite/MySQL 共用形态（MySQL 建后再 ALTER 分区）；PG 走原生 DDL 分支
    Table::create()
        .table(SessionEvents::Table)
        .if_not_exists()
        .col(ColumnDef::new(SessionEvents::SessionId).uuid().not_null()) // FK 豁免②：分区表不建 FK
        .col(ColumnDef::new(SessionEvents::TenantId).uuid().not_null()) // 冗余列：L3 分片路由自包含
        .col(ColumnDef::new(SessionEvents::Ordinal).big_integer().not_null())
        .col(ColumnDef::new(SessionEvents::Kind).smallint().not_null().check(Expr::col((SessionEvents::Table, SessionEvents::Kind)).between(1, 15)))
        .col(ColumnDef::new(SessionEvents::Role).smallint().check(Expr::col((SessionEvents::Table, SessionEvents::Role)).between(1, 4)))
        .col(ColumnDef::new(SessionEvents::AgentPath).string_len(128).not_null().default(""))
        .col(ColumnDef::new(SessionEvents::Text).text())
        .col(ColumnDef::new(SessionEvents::ContentRef).string_len(512))
        .col(ColumnDef::new(SessionEvents::ContentDigest).binary_len(32))
        .col(ColumnDef::new(SessionEvents::Meta).json_binary())
        .col(ColumnDef::new(SessionEvents::InputTokens).integer())
        .col(ColumnDef::new(SessionEvents::OutputTokens).integer())
        .col(ColumnDef::new(SessionEvents::CreatedAt).timestamp_with_time_zone().not_null())
        .primary_key(Index::create().col(SessionEvents::SessionId).col(SessionEvents::Ordinal))
        .to_owned()
}

fn create_audit_logs() -> TableCreateStatement {
    // SQLite/MySQL 共用形态；PG 走原生 DDL 分支。主键 (created_at, id)——规范 10
    Table::create()
        .table(AuditLogs::Table)
        .if_not_exists()
        .col(ColumnDef::new(AuditLogs::CreatedAt).timestamp_with_time_zone().not_null())
        .col(ColumnDef::new(AuditLogs::Id).uuid().not_null()) // UUIDv7 应用层保证跨分区唯一
        .col(ColumnDef::new(AuditLogs::TenantId).uuid().not_null())
        .col(ColumnDef::new(AuditLogs::UserId).uuid()) // FK 豁免②：分区表不建 FK
        .col(ColumnDef::new(AuditLogs::Operation).string_len(64).not_null())
        .col(ColumnDef::new(AuditLogs::ResourceType).string_len(32).not_null())
        .col(ColumnDef::new(AuditLogs::ResourceId).uuid())
        .col(ColumnDef::new(AuditLogs::Detail).json_binary())
        .col(ColumnDef::new(AuditLogs::Ip).string_len(45))
        .primary_key(Index::create().col(AuditLogs::CreatedAt).col(AuditLogs::Id))
        .to_owned()
}

// ---------- 分区分支（规范 10） ----------

async fn partition_session_events_mysql(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // MySQL：PARTITION BY KEY 自动按内建 hash 分 16 区，分区键须含于主键 ✓
    manager
        .get_connection()
        .execute_unprepared(
            "ALTER TABLE session_events PARTITION BY KEY(session_id) PARTITIONS 16;",
        )
        .await
}

async fn partition_audit_logs_mysql(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // MySQL RANGE COLUMNS：p_init 吞历史、p_max 兜底未来；月度滚动由 singleton 维护任务
    // REORGANIZE PARTITION p_max INTO (p2026_12, pmax) 扩展（设计 §2.1 规范 10）
    manager
        .get_connection()
        .execute_unprepared(
            "ALTER TABLE audit_logs PARTITION BY RANGE COLUMNS(created_at) (\
             PARTITION p_init VALUES LESS THAN ('2026-12-01'),\
             PARTITION p_max VALUES LESS THAN (MAXVALUE));",
        )
        .await
}

async fn create_session_events_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // PG：HASH 分区 + 16 槽（MODULUS 16）；分区表索引建在主表自动传播全部分区
    manager
        .get_connection()
        .execute_unprepared(
            "CREATE TABLE IF NOT EXISTS session_events (\
               session_id uuid NOT NULL,\
               tenant_id uuid NOT NULL,\
               ordinal bigint NOT NULL,\
               kind smallint NOT NULL CHECK (kind BETWEEN 1 AND 15),\
               role smallint CHECK (role BETWEEN 1 AND 4),\
               agent_path varchar(128) NOT NULL DEFAULT '',\
               text text,\
               content_ref varchar(512),\
               content_digest bytea,\
               meta jsonb,\
               input_tokens integer,\
               output_tokens integer,\
               created_at timestamptz NOT NULL,\
               PRIMARY KEY (session_id, ordinal)\
             ) PARTITION BY HASH (session_id);\
             CREATE INDEX IF NOT EXISTS idx_session_events_tenant\
               ON session_events (tenant_id, session_id, ordinal);",
        )
        .await?;
    for i in 0..16 {
        manager
            .get_connection()
            .execute_unprepared(&format!(
                "CREATE TABLE IF NOT EXISTS session_events_p{i}\
                 PARTITION OF session_events FOR VALUES WITH (MODULUS 16, REMAINDER {i});"
            ))
            .await?;
    }
    Ok(())
}

async fn create_audit_logs_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // PG：按月 RANGE + DEFAULT 分区兜底；月度滚动由 singleton 维护任务建新分区
    manager
        .get_connection()
        .execute_unprepared(
            "CREATE TABLE IF NOT EXISTS audit_logs (\
               created_at timestamptz NOT NULL,\
               id uuid NOT NULL,\
               tenant_id uuid NOT NULL,\
               user_id uuid,\
               operation varchar(64) NOT NULL,\
               resource_type varchar(32) NOT NULL,\
               resource_id uuid,\
               detail jsonb,\
               ip varchar(45),\
               PRIMARY KEY (created_at, id)\
             ) PARTITION BY RANGE (created_at);\
             CREATE TABLE IF NOT EXISTS audit_logs_p2026_12\
               PARTITION OF audit_logs FOR VALUES FROM ('2026-12-01') TO ('2027-01-01');\
             CREATE TABLE IF NOT EXISTS audit_logs_pmax\
               PARTITION OF audit_logs DEFAULT;\
             CREATE INDEX IF NOT EXISTS idx_audit_logs_tenant\
               ON audit_logs (tenant_id, created_at);\
             CREATE INDEX IF NOT EXISTS idx_audit_logs_tenant_user\
               ON audit_logs (tenant_id, user_id, created_at);\
             CREATE INDEX IF NOT EXISTS idx_audit_logs_tenant_op\
               ON audit_logs (tenant_id, operation, created_at);",
        )
        .await
}

// ---------- 索引（回放/列表/审计三组覆盖索引，设计 §2.3 读路径预算） ----------

fn build_indexes() -> Vec<IndexCreateStatement> {
    vec![
        // sessions 列表（规范 9：覆盖索引，零 events 扫描）
        Index::create().name("idx_sessions_tenant_owner_active")
            .table(Sessions::Table).col(Sessions::TenantId).col(Sessions::OwnerUserId)
            .col((Sessions::LastActiveAt, IndexSort::Desc)).to_owned(),
        // session_events 回放（复合主键已覆盖，租户路由索引补 tenant 视角）
        Index::create().name("idx_session_events_tenant")
            .table(SessionEvents::Table).col(SessionEvents::TenantId)
            .col(SessionEvents::SessionId).col(SessionEvents::Ordinal).to_owned(),
        // attachments 列表
        Index::create().name("idx_attachments_tenant_owner_created")
            .table(Attachments::Table).col(Attachments::TenantId)
            .col(Attachments::OwnerUserId).col(Attachments::CreatedAt).to_owned(),
        // audit_logs 三组覆盖索引（MySQL 形态；PG 已在原生 DDL 内建，SQLite 分支跳过 audit 索引重复建——if_not_exists 语义由语句幂等保证）
        Index::create().name("idx_audit_logs_tenant")
            .table(AuditLogs::Table).col(AuditLogs::TenantId).col(AuditLogs::CreatedAt).to_owned(),
        Index::create().name("idx_audit_logs_tenant_user")
            .table(AuditLogs::Table).col(AuditLogs::TenantId).col(AuditLogs::UserId).col(AuditLogs::CreatedAt).to_owned(),
        Index::create().name("idx_audit_logs_tenant_op")
            .table(AuditLogs::Table).col(AuditLogs::TenantId).col(AuditLogs::Operation).col(AuditLogs::CreatedAt).to_owned(),
        // grants 判定点查（authz 短 TTL 缓存 miss 直查路径）
        Index::create().name("idx_grants_tenant_subject")
            .table(Grants::Table).col(Grants::TenantId).col(Grants::SubjectType).col(Grants::SubjectId).to_owned(),
    ]
}
```
（`up` 里的循环改为 `for idx in build_indexes() { manager.exec_stmt(idx).await?; }`——`exec_stmt` 接受 `Statement`/`IndexCreateStatement` 均可（sea-orm-migration 对 SchemaStatement 的泛型 exec）；若 `IndexCreateStatement` 需经 `.to_statement(...)` 转换，按 sea-orm-migration 2.0 文档微调，索引清单与名字不变。PG 分支下 audit 索引重复创建由 `IF NOT EXISTS` 幂等吸收。）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p db-migration`
Expected: 4（SQLite 全量）+ 2（矩阵，本地无 DSN 跳过计 PASS）= 6 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(db-migration): 22 表编号迁移 + session_events/audit_logs 三库分区分支 + 协调表组导出"
```

---

### Task 7: storage —— ObjectStorage（local/s3 装配 / key 规范 / 两阶段 GC）

**Files:**
- Modify: `crates/storage/Cargo.toml`
- Create: `crates/storage/src/lib.rs`
- Test: `crates/storage/tests/storage_test.rs`

**Interfaces:**
- Consumes: `config::StorageSection { backend, endpoint, bucket }`（计划 1 契约）、`util::{AppError, AppResult}`
- Produces:
  - `storage::ObjectStorage`：`pub fn new(cfg: &config::StorageSection) -> AppResult<Self>`（local 用 `object_store::local::LocalFileSystem::with_fsync(true)`（设计 §3.4 持久性缺口硬要求），endpoint 为根目录、缺省取临时目录；`s3` 后端经 feature 门控 `object_store/aws`，endpoint+bucket 组装）
  - `pub async fn put(&self, key: &str, data: &[u8]) -> AppResult<()>` / `pub async fn get(&self, key: &str) -> AppResult<bytes::Bytes>` / `pub async fn delete(&self, key: &str) -> AppResult<()>` / `pub async fn exists(&self, key: &str) -> AppResult<bool>`
  - `pub fn normalize_key(key: &str) -> AppResult<String>`（key 规范：非空、≤512、小写正斜杠、禁 `..`/`\`/绝对路径）
  - `pub fn event_key(session_id: uuid::Uuid, digest_hex: &str) -> String`（内容寻址：`events/{session_id}/{digest_hex}.bin`）、`pub fn attachment_key(tenant_id: uuid::Uuid, attachment_id: uuid::Uuid, ext: &str) -> String`
  - `pub async fn scan_orphans(&self, safe_window: std::time::Duration) -> AppResult<Vec<String>>`（GC 阶段一：列 last_modified 早于水位线的对象 key；DB 引用过滤由调用方执行——设计 §3.4）
  - `pub async fn purge(&self, keys: &[String]) -> AppResult<usize>`（GC 阶段二：物理删除，返回成功删除数；删除前调用方须二次复查无引用）

- [ ] **Step 1: 写失败测试**

`crates/storage/tests/storage_test.rs`：
```rust
//! ObjectStorage 行为测试（local 后端 + 临时根目录；s3 后端在三库矩阵 CI 之外由
//! 第 5 份装配计划的 RustFS 集成测试覆盖）。
use std::time::Duration;
use storage::ObjectStorage;

fn local_cfg(root: &std::path::Path) -> config::StorageSection {
    config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    }
}

fn temp_root(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("adk-store-test-{}-{tag}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&p).ok();
    p
}

#[test]
fn normalize_key_rejects_traversal_and_absolute() {
    assert!(storage::normalize_key("events/abc/def.bin").is_ok());
    assert!(storage::normalize_key("../etc/passwd").is_err(), "禁路径穿越");
    assert!(storage::normalize_key("/abs/path").is_err(), "禁绝对路径");
    assert!(storage::normalize_key("a\\b").is_err(), "禁反斜杠");
    assert!(storage::normalize_key("").is_err(), "禁空 key");
    let long = "x".repeat(513);
    assert!(storage::normalize_key(&long).is_err(), "禁超长 key");
}

#[test]
fn event_key_is_content_addressed() {
    let sid = uuid::Uuid::now_v7();
    let k = storage::event_key(sid, "deadbeef");
    assert_eq!(k, format!("events/{sid}/deadbeef.bin"));
    assert!(storage::normalize_key(&k).is_ok());
}

#[tokio::test]
async fn put_get_roundtrip_and_exists_delete() {
    let root = temp_root("roundtrip");
    let Ok(store) = ObjectStorage::new(&local_cfg(&root)) else { panic!("local 后端构造失败") };
    let put = store.put("events/s1/aa.bin", b"hello").await;
    assert!(put.is_ok());
    assert!(store.exists("events/s1/aa.bin").await.unwrap_or(false));
    let got = store.get("events/s1/aa.bin").await.unwrap_or_default();
    assert_eq!(&got[..], b"hello");
    assert!(store.delete("events/s1/aa.bin").await.is_ok());
    assert!(!store.exists("events/s1/aa.bin").await.unwrap_or(true));
    // 不存在的对象 get 报错（9102 语义）
    assert!(store.get("events/s1/aa.bin").await.is_err());
}

#[tokio::test]
async fn unknown_backend_is_rejected() {
    let cfg = config::StorageSection { backend: "ftp".into(), endpoint: String::new(), bucket: String::new() };
    assert!(ObjectStorage::new(&cfg).is_err());
}

#[tokio::test]
async fn scan_orphans_respects_safe_window() {
    let root = temp_root("gc");
    let Ok(store) = ObjectStorage::new(&local_cfg(&root)) else { panic!("local 后端构造失败") };
    store.put("events/s1/old.bin", b"old").await.ok();
    store.put("events/s1/new.bin", b"new").await.ok();
    // 安全窗 0：两个对象都超窗（水位线全部命中）；安全窗极大：全部保留
    let all = store.scan_orphans(Duration::from_secs(0)).await.unwrap_or_default();
    assert_eq!(all.len(), 2, "零安全窗应命中全部对象");
    let none = store.scan_orphans(Duration::from_secs(60 * 60 * 24 * 365)).await.unwrap_or_default();
    assert!(none.is_empty(), "一年安全窗内不应有孤儿候选");
}

#[tokio::test]
async fn purge_removes_only_listed_keys() {
    let root = temp_root("purge");
    let Ok(store) = ObjectStorage::new(&local_cfg(&root)) else { panic!("local 后端构造失败") };
    store.put("events/s1/a.bin", b"a").await.ok();
    store.put("events/s1/b.bin", b"b").await.ok();
    let n = store.purge(&["events/s1/a.bin".to_string()]).await.unwrap_or(0);
    assert_eq!(n, 1);
    assert!(!store.exists("events/s1/a.bin").await.unwrap_or(true));
    assert!(store.exists("events/s1/b.bin").await.unwrap_or(false), "未列入 purge 清单的对象不受影响");
}
```

（`storage` 测试需要 uuid dev 依赖：`[dev-dependencies] uuid.workspace = true`。）

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p storage`
Expected: 编译失败（crate 未实现）

- [ ] **Step 3: 写实现**

`crates/storage/Cargo.toml`（完整）：
```toml
[package]
name = "storage"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["local"]
local = []
s3 = ["object_store/aws"]
test-support = []

[dependencies]
util.workspace = true
config.workspace = true
object_store.workspace = true
bytes.workspace = true
tokio-stream.workspace = true
uuid.workspace = true
tracing.workspace = true

[dev-dependencies]
tokio.workspace = true
uuid.workspace = true
```

`crates/storage/src/lib.rs`：
```rust
//! object_store 封装：local / s3 按 feature 装配、key 规范、两阶段 GC 水位线
//! （设计 §1.2 storage 条目、§3.4 大块写入崩溃一致性）。
//! local 后端必须 with_fsync(true)——object_store 默认关 fsync，Windows 目录项
//! fsync 为 no-op 存在掉电残余风险，读路径 digest 校验兜底（transcript 负责）。
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use bytes::Bytes;
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::ObjectStore;
use util::{AppError, AppResult};

pub struct ObjectStorage {
    inner: Arc<dyn ObjectStore>,
}

impl ObjectStorage {
    /// 按 cfg.backend 装配后端。local：endpoint 为根目录（空则临时目录）；
    /// s3：endpoint+bucket（feature 门控，未编译报错——profile × 编译期校验的
    /// storage 段已在 config::validate 保守放行，此处兜底）。
    pub fn new(cfg: &config::StorageSection) -> AppResult<Self> {
        let inner: Arc<dyn ObjectStore> = match cfg.backend.as_str() {
            "local" => {
                let root = if cfg.endpoint.is_empty() {
                    std::env::temp_dir().join("adk-objects")
                } else {
                    PathBuf::from(&cfg.endpoint)
                };
                std::fs::create_dir_all(&root)
                    .map_err(|e| AppError::ObjectStore(format!("存储根目录创建失败：{e}")))?;
                Arc::new(LocalFileSystem::with_fsync(true).with_root(root))
            }
            #[cfg(feature = "s3")]
            "s3" => {
                let store = object_store::aws::AmazonS3Builder::new()
                    .with_endpoint(&cfg.endpoint)
                    .with_bucket_name(&cfg.bucket)
                    .with_allow_http(true) // RustFS/MinIO 内网 POC 常见 http；生产走 https
                    .build()
                    .map_err(|e| AppError::ObjectStore(format!("S3 后端构造失败：{e}")))?;
                Arc::new(store)
            }
            #[cfg(not(feature = "s3"))]
            "s3" => {
                return Err(AppError::Invalid("存储后端 s3 未编译入本二进制".into()));
            }
            other => {
                return Err(AppError::Invalid(format!("未知存储后端：{other}")));
            }
        };
        Ok(Self { inner })
    }

    /// 写入对象（临时文件 + rename 原子写由 object_store 保证；fsync 由构造开启）。
    pub async fn put(&self, key: &str, data: &[u8]) -> AppResult<()> {
        let key = normalize_key(key)?;
        self.inner
            .put(&Path::from(key.as_str()), Bytes::copy_from_slice(data))
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象写入失败 {key}：{e}")))?;
        Ok(())
    }

    /// 读取对象全量字节（事件/附件读路径；大对象流式消费由 artifact 域直接用
    /// inner 之前需评估——V1 附件 ≤20MB 全量读可接受）。
    pub async fn get(&self, key: &str) -> AppResult<Bytes> {
        let key = normalize_key(key)?;
        let result = self
            .inner
            .get(&Path::from(key.as_str()))
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象读取失败 {key}：{e}")))?;
        result
            .bytes()
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象字节拉取失败 {key}：{e}")))
    }

    /// 删除对象。
    pub async fn delete(&self, key: &str) -> AppResult<()> {
        let key = normalize_key(key)?;
        self.inner
            .delete(&Path::from(key.as_str()))
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象删除失败 {key}：{e}")))?;
        Ok(())
    }

    /// 对象存在性探测（HEAD）。
    pub async fn exists(&self, key: &str) -> AppResult<bool> {
        let key = normalize_key(key)?;
        Ok(self.inner.head(&Path::from(key.as_str())).await.is_ok())
    }

    /// GC 阶段一（设计 §3.4 两阶段水位线）：列出 last_modified 早于安全窗的
    /// 全部对象 key。**引用过滤不在本层**（DB 引用归调用方）：调用方对照
    /// session_events.content_ref / attachments.object_key 过滤出真孤儿，
    /// 二次扫描确认后交 purge 物理删。默认安全窗 24h 由调用方传入。
    pub async fn scan_orphans(&self, safe_window: StdDuration) -> AppResult<Vec<String>> {
        let cutoff = time::OffsetDateTime::now_utc()
            - time::Duration::try_from(safe_window).unwrap_or(time::Duration::seconds(0));
        let mut out = Vec::new();
        let mut stream = self.inner.list(None);
        while let Some(item) = tokio_stream::StreamExt::next(&mut stream).await {
            match item {
                Ok(meta) => {
                    if meta.last_modified < cutoff {
                        out.push(meta.location.to_string());
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "GC 扫描列举失败，跳过本条");
                }
            }
        }
        Ok(out)
    }

    /// GC 阶段二：物理删除清单内对象，返回成功删除数。
    /// 调用方契约：keys 必须已经过"无 DB 引用 + 二次复查"确认。
    pub async fn purge(&self, keys: &[String]) -> AppResult<usize> {
        let mut deleted = 0usize;
        for k in keys {
            if self.inner.delete(&Path::from(k.as_str())).await.is_ok() {
                deleted += 1;
            } else {
                tracing::warn!(key = %k, "GC 物理删除失败（对象可能已不存在），跳过");
            }
        }
        Ok(deleted)
    }
}

/// key 规范（设计 §1.2 "key 规范"条目）：非空、≤512 字节、小写、正斜杠分层、
/// 禁路径穿越（..）、禁反斜杠与绝对路径。返回归一化 key。
pub fn normalize_key(key: &str) -> AppResult<String> {
    if key.is_empty() || key.len() > 512 {
        return Err(AppError::Invalid("对象 key 长度非法（空或超 512）".into()));
    }
    if key.starts_with('/') || key.contains("..") || key.contains('\\') {
        return Err(AppError::Invalid("对象 key 含非法路径片段".into()));
    }
    Ok(key.to_ascii_lowercase())
}

/// 会话事件大块的内容寻址 key（digest hex 寻址——同内容天然去重，且不依赖
/// DB 序号分配顺序，先落 blob 后开事务的崩溃窗口不产生悬空引用，设计 §3.4）。
pub fn event_key(session_id: uuid::Uuid, digest_hex: &str) -> String {
    format!("events/{session_id}/{digest_hex}.bin")
}

/// 入站附件 key。
pub fn attachment_key(tenant_id: uuid::Uuid, attachment_id: uuid::Uuid, ext: &str) -> String {
    format!("attachments/{tenant_id}/{attachment_id}.{ext}")
}
```

注意：`time` crate 经 object_store 传递使用，workspace 已声明（Task 1）；`while let Some(item) = ...next(&mut stream)` 若 clippy 报 `&mut` in StreamExt 调用形态，改为 `use tokio_stream::StreamExt as _;` 后 `stream.next().await`（自有所有权循环 `while let Some(item) = stream.next().await`），语义相同。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p storage`
Expected: 6 个测试 PASS（2 同步 + 4 异步）

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(storage): object_store 封装（local fsync/s3 feature）+ key 规范 + 两阶段 GC 水位线"
```

---

### Task 8: transcript —— TranscriptStore（append-only / ordinal 寻址 / 大块外置 / fork 前缀）

**Files:**
- Modify: `crates/transcript/Cargo.toml`
- Create: `crates/transcript/src/lib.rs`
- Test: `crates/transcript/tests/transcript_test.rs`

**Interfaces:**
- Consumes: Task 2 的 `db_core::Database`、Task 4 的 `db_entities::{sessions, session_events}`、Task 7 的 `storage::ObjectStorage`
- Produces:
  - `transcript::TranscriptStore`：`pub fn new(db: db_core::Database, storage: storage::ObjectStorage) -> Self`
  - `pub async fn append(&self, session_id: uuid::Uuid, events: &mut Vec<NewSessionEvent>) -> AppResult<()>`（>64KB 先落 blob 再事务；ordinal 事务内 MAX+1 单调分配；大块事件处理后回写 `content_ref`/`content_digest` 并清空 `text`——`&mut` 的用途）
  - `pub async fn read(&self, session_id: uuid::Uuid, after_ordinal: i64, limit: u64) -> AppResult<Vec<SessionEvent>>`（增量游标 `ordinal > after` 升序 limit；外置行读回 blob 并按 digest 校验，不一致报 9102 语义错误）
  - `pub async fn fork(&self, src_session: uuid::Uuid, at_ordinal: i64) -> AppResult<Vec<SessionEvent>>`（前缀寻址原语：读 `ordinal <= at_ordinal` 的前缀事件，零复制——新 session 行由调用方（session 域）先建好 fork_session_id/fork_ordinal 再来读前缀）
  - `pub async fn truncate_after(&self, session_id: uuid::Uuid, after_ordinal: i64) -> AppResult<u64>`（截断原语：删除 `ordinal > after_ordinal` 的事件、回收其外置 blob，返回删除行数——会话 rewind 的存储侧支撑，由第 3 份计划 session-store 消费；契约扩点 2026-12-05 补注）
  - `transcript::{SessionEventRecord, NewSessionEvent, SessionEvent}`（`pub type SessionEvent = SessionEventRecord;`）：字段 `kind: i16 / role: Option<i16> / agent_path: String / text: Option<String> / content_ref: Option<String> / content_digest: Option<[u8; 32]> / meta: Option<serde_json::Value> / input_tokens: Option<i32> / output_tokens: Option<i32>`（Record 另含 `session_id: Uuid / ordinal: i64 / created_at: DateTimeUtc`）
  - `transcript::{EventKind, EventRole}`（i16 常量组，15 种 kind 与 4 种 role，与设计 §2.2/§4.1 映射表一致）
  - `pub const INLINE_LIMIT: usize = 64 * 1024;`

- [ ] **Step 1: 写失败测试**

`crates/transcript/tests/transcript_test.rs`：
```rust
//! TranscriptStore 行为测试（SQLite 全量 + local 对象存储；崩溃窗口语义靠
//! 内容寻址 key 保证——①② 阶段顺序见设计 §3.4）。
use db_entities::{session_events, sessions, users};
use sea_orm::ActiveModelTrait;
use transcript::{EventKind, EventRole, NewSessionEvent, TranscriptStore};

async fn setup() -> util::AppResult<(db_core::Database, storage::ObjectStorage)> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-tr-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    Ok((db, store))
}

async fn seed_session(db: &db_core::Database) -> util::AppResult<uuid::Uuid> {
    use sea_orm::Set;
    let tenant = uuid::Uuid::now_v7();
    let user = users::ActiveModel {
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
    sessions::ActiveModel {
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
    Ok(sid)
}

fn ev(kind: i16, text: &str) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role: Some(EventRole::USER),
        agent_path: String::new(),
        text: Some(text.into()),
        content_ref: None,
        content_digest: None,
        meta: None,
        input_tokens: Some(10),
        output_tokens: None,
    }
}

#[tokio::test]
async fn append_inline_and_read_back() {
    let Ok((db, store)) = setup().await else { panic!("夹具失败") };
    let Ok(sid) = seed_session(&db).await else { panic!("种子会话失败") };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut batch = vec![ev(EventKind::MESSAGE, "你好"), ev(EventKind::THINKING, "思考中")];
    assert!(ts.append(sid, &mut batch).await.is_ok());
    let all = ts.read(sid, 0, 100).await.unwrap_or_default();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].ordinal, 1, "ordinal 从 1 单调分配");
    assert_eq!(all[1].ordinal, 2);
    assert_eq!(all[0].text.as_deref(), Some("你好"));
}

#[tokio::test]
async fn read_cursor_is_incremental() {
    let Ok((db, store)) = setup().await else { panic!("夹具失败") };
    let Ok(sid) = seed_session(&db).await else { panic!("种子会话失败") };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut batch = (0..5).map(|i| ev(EventKind::MESSAGE, &format!("m{i}"))).collect();
    ts.append(sid, &mut batch).await.ok();
    // 游标 = 最后已见 ordinal（规范 9：ordinal > :cursor）
    let page = ts.read(sid, 2, 2).await.unwrap_or_default();
    assert_eq!(page.len(), 2, "limit 生效");
    assert_eq!(page[0].ordinal, 3);
    assert_eq!(page[1].ordinal, 4);
    let tail = ts.read(sid, 4, 10).await.unwrap_or_default();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].ordinal, 5);
}

#[tokio::test]
async fn append_large_payload_externalizes_with_digest() {
    let Ok((db, store)) = setup().await else { panic!("夹具失败") };
    let Ok(sid) = seed_session(&db).await else { panic!("种子会话失败") };
    let ts = TranscriptStore::new(db.clone(), store);
    let big = "x".repeat(transcript::INLINE_LIMIT + 1);
    let mut batch = vec![ev(EventKind::MESSAGE, &big)];
    assert!(ts.append(sid, &mut batch).await.is_ok());
    // &mut 回写契约：外置后 text 清空、content_ref/content_digest 就位
    assert!(batch[0].text.is_none(), "大块内联必须清空");
    let cr = batch[0].content_ref.clone().unwrap_or_default();
    assert!(!cr.is_empty(), "content_ref 必须回写");
    assert!(batch[0].content_digest.is_some());
    // DB 行不存内联大块
    let row = session_events::Entity::find()
        .filter(session_events::Column::SessionId.eq(sid))
        .one(db.conn())
        .await
        .ok()
        .flatten();
    assert!(row.is_some());
    assert!(row.unwrap_or_default().text.is_none());
    // read 读回：blob + digest 校验通过，text 无感还原
    let back = ts.read(sid, 0, 10).await.unwrap_or_default();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].text.as_deref().map(|t| t.len()), Some(transcript::INLINE_LIMIT + 1));
}

#[tokio::test]
async fn ordinal_monotonic_across_batches() {
    let Ok((db, store)) = setup().await else { panic!("夹具失败") };
    let Ok(sid) = seed_session(&db).await else { panic!("种子会话失败") };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut b1 = vec![ev(EventKind::RUN_STARTED, "")];
    ts.append(sid, &mut b1).await.ok();
    let mut b2 = vec![ev(EventKind::MESSAGE, "第二批"), ev(EventKind::RUN_FINISHED, "")];
    ts.append(sid, &mut b2).await.ok();
    let all = ts.read(sid, 0, 100).await.unwrap_or_default();
    let ordinals: Vec<i64> = all.iter().map(|e| e.ordinal).collect();
    assert_eq!(ordinals, vec![1, 2, 3], "跨批次 ordinal 连续单调（事务内 MAX+1）");
}

#[tokio::test]
async fn fork_reads_prefix_only() {
    let Ok((db, store)) = setup().await else { panic!("夹具失败") };
    let Ok(sid) = seed_session(&db).await else { panic!("种子会话失败") };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut batch = (0..5).map(|i| ev(EventKind::MESSAGE, &format!("m{i}"))).collect();
    ts.append(sid, &mut batch).await.ok();
    // fork 点 = ordinal 3：前缀 [1,3]
    let prefix = ts.fork(sid, 3).await.unwrap_or_default();
    assert_eq!(prefix.len(), 3);
    assert_eq!(prefix.last().map(|e| e.ordinal), Some(3));
    // fork 是零复制只读原语：不写任何新行
    let total = ts.read(sid, 0, 100).await.unwrap_or_default().len();
    assert_eq!(total, 5);
}
```

（dev 依赖需 `db-migration`、`config`、`chrono`、`uuid`——见 Step 3 的 Cargo.toml。）

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p transcript`
Expected: 编译失败（crate 未实现）

- [ ] **Step 3: 写实现**

`crates/transcript/Cargo.toml`（完整）：
```toml
[package]
name = "transcript"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["sqlite"]
sqlite = ["db-core/sqlite", "db-entities/sqlite"]
mysql = ["db-core/mysql", "db-entities/mysql"]
postgres = ["db-core/postgres", "db-entities/postgres"]
test-support = []

[dependencies]
util.workspace = true
db-core.workspace = true
db-entities.workspace = true
storage.workspace = true
sea-orm.workspace = true
uuid.workspace = true
chrono.workspace = true
serde_json.workspace = true
sha2.workspace = true
hex.workspace = true
tracing.workspace = true

[dev-dependencies]
tokio.workspace = true
config.workspace = true
uuid.workspace = true
chrono.workspace = true
db-migration = { workspace = true, features = ["sqlite", "test-support"] }
db-core = { workspace = true, features = ["test-support"] }
```

`crates/transcript/src/lib.rs`：
```rust
//! 会话事件存储原语（设计 §1.2 transcript 条目、§2.2 session_events、§3.4）：
//! append-only + ordinal 寻址 + 增量游标 + fork 前缀寻址。
//! 写入路径（§3.4）：① 大块先落 blob（内容寻址 key，digest 命名——先于事务、
//! 不依赖 ordinal 分配）→ ② DB 事务提交引用。①后崩溃=孤儿 blob 由 GC 回收；
//! ②前崩溃=DB 无引用、会话不完整但不损坏。
//! 消费者：agent（运行时事件写入）与 session（回放/级联删除）；
//! fork 语义归 session，本 crate 只提供前缀寻址读取原语。
use chrono::{DateTime, Utc};
use sea_orm::entity::prelude::*;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, IntoTuple, QueryFilter,
    QueryOrder, QuerySelect, TransactionTrait,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use util::{AppError, AppResult};

/// 内联阈值：>64KB 的 text 外置对象存储（规范 8）。
pub const INLINE_LIMIT: usize = 64 * 1024;

/// 事件种类（设计 §2.2 session_events.kind；13 种与 §4.1 SSE 事件一一对应，
/// checkpoint / model_switched 为服务端内部事件不经 SSE 下发）。
pub struct EventKind;
#[allow(dead_code)]
impl EventKind {
    pub const MESSAGE: i16 = 1;
    pub const TOOL_CALL: i16 = 2;
    pub const TOOL_RESULT: i16 = 3;
    pub const THINKING: i16 = 4;
    pub const USAGE: i16 = 5;
    pub const CHECKPOINT: i16 = 6;
    pub const MODEL_SWITCHED: i16 = 7;
    pub const COMPACTED: i16 = 8;
    pub const ARTIFACT: i16 = 9;
    pub const STEER: i16 = 10;
    pub const RUN_STARTED: i16 = 11;
    pub const RUN_FINISHED: i16 = 12;
    pub const RUN_ERROR: i16 = 13;
    pub const RUN_INTERRUPTED: i16 = 14;
    pub const APPROVAL_REQUESTED: i16 = 15;
}

/// 角色（设计 §2.2 session_events.role）。
pub struct EventRole;
#[allow(dead_code)]
impl EventRole {
    pub const USER: i16 = 1;
    pub const ASSISTANT: i16 = 2;
    pub const SYSTEM: i16 = 3;
    pub const TOOL: i16 = 4;
}

/// 新事件（写入 DTO）。append 处理大块后会原地回写 content_ref/content_digest
/// 并清空 text（调用方可读取回写结果）。
#[derive(Debug, Clone)]
pub struct NewSessionEvent {
    pub kind: i16,
    pub role: Option<i16>,
    /// 子代理路径（root=''；二期 multi-agent 预留）
    pub agent_path: String,
    pub text: Option<String>,
    pub content_ref: Option<String>,
    pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>,
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
}

/// 已落库事件（读出 DTO）。
#[derive(Debug, Clone)]
pub struct SessionEventRecord {
    pub session_id: Uuid,
    pub ordinal: i64,
    pub kind: i16,
    pub role: Option<i16>,
    pub agent_path: String,
    pub text: Option<String>,
    pub content_ref: Option<String>,
    pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>,
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
    pub created_at: DateTime<Utc>,
}

/// read 返回类型的正式别名（接口契约名）。
pub type SessionEvent = SessionEventRecord;

pub struct TranscriptStore {
    db: db_core::Database,
    storage: storage::ObjectStorage,
}

fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

impl TranscriptStore {
    pub fn new(db: db_core::Database, storage: storage::ObjectStorage) -> Self {
        Self { db, storage }
    }

    /// 追加一批事件（>64KB 先落 blob 再事务，ordinal 单调）。
    ///
    /// 并发约定：写入方须持会话租约（lease，设计 §2.2 ordinal 注释）——ordinal 的
    /// MAX+1 在写事务内重读，租约保证同会话无并发写入方。
    pub async fn append(&self, session_id: Uuid, events: &mut Vec<NewSessionEvent>) -> AppResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        // 会话租户（tenant_id 冗余列写入随上级实体带入，规范 4）
        let session = db_entities::sessions::Entity::find_by_id(session_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let tenant_id = session.tenant_id;

        // ① 大块先落 blob（内容寻址：key=events/{session_id}/{digest_hex}.bin）
        for ev in events.iter_mut() {
            let len = ev.text.as_deref().map(str::len).unwrap_or(0);
            if len > INLINE_LIMIT {
                let bytes = ev.text.take().unwrap_or_default().into_bytes();
                let digest: [u8; 32] = Sha256::digest(&bytes).into();
                let key = storage::event_key(session_id, &hex::encode(digest));
                self.storage.put(&key, &bytes).await?;
                ev.content_ref = Some(key);
                ev.content_digest = Some(digest);
            }
        }

        // ② DB 事务：MAX(ordinal) 续号 + 逐行插入（时间应用层生成，规范 6）
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let max_ordinal: Option<Option<i64>> = db_entities::session_events::Entity::find()
            .expr(sea_orm::sea_query::Expr::col((
                db_entities::session_events::Entity,
                db_entities::session_events::Column::Ordinal,
            ))
            .max())
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .into_tuple::<Option<i64>>()
            .one(&txn)
            .await
            .map_err(db_err)?;
        let mut ordinal = max_ordinal.flatten().unwrap_or(0);
        for ev in events.iter_mut() {
            ordinal += 1;
            let row = db_entities::session_events::ActiveModel {
                session_id: sea_orm::ActiveValue::Set(session_id),
                tenant_id: sea_orm::ActiveValue::Set(tenant_id),
                ordinal: sea_orm::ActiveValue::Set(ordinal),
                kind: sea_orm::ActiveValue::Set(ev.kind),
                role: sea_orm::ActiveValue::Set(ev.role),
                agent_path: sea_orm::ActiveValue::Set(ev.agent_path.clone()),
                text: sea_orm::ActiveValue::Set(ev.text.clone()),
                content_ref: sea_orm::ActiveValue::Set(ev.content_ref.clone()),
                content_digest: sea_orm::ActiveValue::Set(ev.content_digest.map(|d| d.to_vec())),
                meta: sea_orm::ActiveValue::Set(ev.meta.clone()),
                input_tokens: sea_orm::ActiveValue::Set(ev.input_tokens),
                output_tokens: sea_orm::ActiveValue::Set(ev.output_tokens),
                created_at: sea_orm::ActiveValue::Set(Utc::now()),
            };
            row.insert(&txn).await.map_err(db_err)?;
        }
        txn.commit().await.map_err(db_err)?;
        Ok(())
    }

    /// 增量游标读取（规范 9：`ordinal > after_ordinal` 升序 limit，走读池）。
    /// 外置行自动读回 blob 并按 content_digest 校验（§3.4 Windows 掉电残余兜底，
    /// 不一致报 9102 语义的 ObjectStore 错误）。
    pub async fn read(&self, session_id: Uuid, after_ordinal: i64, limit: u64) -> AppResult<Vec<SessionEvent>> {
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .filter(db_entities::session_events::Column::Ordinal.gt(after_ordinal))
            .order_by_asc(db_entities::session_events::Column::Ordinal)
            .limit(limit)
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.hydrate(r).await?);
        }
        Ok(out)
    }

    /// fork 前缀寻址原语（零复制语义）：读 src 会话 [0, at_ordinal] 的事件。
    /// 调用方契约（session 域）：先建好新 session 行（fork_session_id=src、
    /// fork_ordinal=at_ordinal），回放 = 本前缀 + 新会话增量（ordinal 从 1 续）。
    /// 本方法不写任何数据。
    pub async fn fork(&self, src_session: Uuid, at_ordinal: i64) -> AppResult<Vec<SessionEvent>> {
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(src_session))
            .filter(db_entities::session_events::Column::Ordinal.lte(at_ordinal))
            .order_by_asc(db_entities::session_events::Column::Ordinal)
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.hydrate(r).await?);
        }
        Ok(out)
    }

    /// DB 行 → 读出 DTO：外置行读 blob + digest 校验，text 无感还原。
    async fn hydrate(&self, r: db_entities::session_events::Model) -> AppResult<SessionEvent> {
        let text = match (&r.content_ref, r.content_digest) {
            (Some(key), Some(digest)) => {
                let bytes = self.storage.get(key).await?;
                if Sha256::digest(&bytes)[..] != digest[..] {
                    return Err(AppError::ObjectStore(format!(
                        "事件内容摘要校验失败（key={key}）"
                    )));
                }
                Some(String::from_utf8(bytes.to_vec()).map_err(|_| {
                    AppError::ObjectStore("事件外置内容非 UTF-8".into())
                })?)
            }
            _ => r.text,
        };
        Ok(SessionEventRecord {
            session_id: r.session_id,
            ordinal: r.ordinal,
            kind: r.kind,
            role: r.role,
            agent_path: r.agent_path,
            text,
            content_ref: r.content_ref,
            content_digest: r.content_digest.and_then(|d| <[u8; 32]>::try_from(d).ok()),
            meta: r.meta,
            input_tokens: r.input_tokens,
            output_tokens: r.output_tokens,
            created_at: r.created_at,
        })
    }
}
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p transcript`
Expected: 5 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(transcript): 事件存储原语（64KB 外置+digest 回读校验+ordinal 事务分配+fork 前缀）"
```

---

### Task 9: kv-core —— Cache/PubSub/Queue 三 trait 与能力矩阵

**Files:**
- Modify: `crates/kv-core/Cargo.toml`
- Create: `crates/kv-core/src/lib.rs`
- Test: `crates/kv-core/tests/kv_core_test.rs`

**Interfaces:**
- Consumes: `util::{AppError, AppResult}`、`bytes::Bytes`
- Produces:
  - `kv_core::Cache<K, V>`（trait，async：`async fn get(&self, key: &K) -> AppResult<Option<V>>`、`async fn set_with_ttl(&self, key: K, value: V, ttl: std::time::Duration) -> AppResult<()>`）
  - `kv_core::Message { channel: String, payload: Bytes }`、`kv_core::Subscription = std::pin::Pin<Box<dyn futures 风格 Stream<Item = Message> + Send>>`（用 `tokio_stream::Stream` 别名）
  - `kv_core::PubSub`（trait，async：`async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()>`、`async fn subscribe(&self, channel: &str) -> AppResult<Subscription>`）
  - `kv_core::Queue<V>`（trait，async：`async fn enqueue(&self, topic: &str, value: V) -> AppResult<()>`、`async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<V>>`——V1 无消费者，二期 scheduler 域落地时评估 apalis，注释内声明）
  - `kv_core::Capability`（枚举：`Cache | PubSub | Queue | Streams`）与 `kv_core::BackendDescriptor { backend: String, capabilities: Vec<Capability> }`（`detect(backend: &str) -> Self` 静态矩阵 + `has(c) -> bool`；**互斥不在此层——一律走 lease，消除双轨**，kv-core 不提供 Lock trait）
  - 注意：本 crate 不依赖任何 kv 后端实现；RESP 家族探测（版本查询）在 kv-redis（第 3 份计划），本计划的 `detect` 是静态基线

- [ ] **Step 1: 写失败测试**

`crates/kv-core/tests/kv_core_test.rs`：
```rust
//! kv-core 能力矩阵与类型契约测试（设计 §3.3）。
use kv_core::{BackendDescriptor, Capability};

#[test]
fn capability_matrix_matches_design() {
    let redis = BackendDescriptor::detect("redis");
    assert!(redis.has(Capability::Cache) && redis.has(Capability::PubSub) && redis.has(Capability::Streams));
    let valkey = BackendDescriptor::detect("valkey");
    assert!(valkey.has(Capability::Queue) && valkey.has(Capability::Streams));
    // Garnet 无 STREAMS：队列路径须禁用（设计 §3.3）
    let garnet = BackendDescriptor::detect("garnet");
    assert!(garnet.has(Capability::Cache) && garnet.has(Capability::PubSub));
    assert!(!garnet.has(Capability::Streams), "Garnet 无 STREAMS 必须反映在矩阵");
    // 内存后端：进程内队列可用（solo/测试）
    let memory = BackendDescriptor::detect("memory");
    assert!(memory.has(Capability::Cache) && memory.has(Capability::PubSub) && memory.has(Capability::Queue));
}

#[test]
fn unknown_backend_has_no_capabilities() {
    let unknown = BackendDescriptor::detect("weird-kv");
    assert!(unknown.capabilities.is_empty());
    assert!(!unknown.has(Capability::Cache));
}

#[test]
fn message_type_is_constructible() {
    // 类型契约锚定：channel + Bytes 载荷（bus 的 trace context 注入就在 payload 上叠加）
    let m = kv_core::Message {
        channel: "session.ev".into(),
        payload: bytes::Bytes::from_static(b"{}"),
    };
    assert_eq!(m.channel, "session.ev");
    assert_eq!(&m.payload[..], b"{}");
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p kv-core`
Expected: 编译失败（crate 未实现）

- [ ] **Step 3: 写实现**

`crates/kv-core/Cargo.toml`（完整）：
```toml
[package]
name = "kv-core"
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
util.workspace = true
bytes.workspace = true
async-trait.workspace = true
tokio-stream.workspace = true

[dev-dependencies]
tokio.workspace = true
```

`crates/kv-core/src/lib.rs`：
```rust
//! 缓存抽象层：Cache / PubSub / Queue 三 trait + 能力矩阵（设计 §1.2、§3.3）。
//! 纪律：**互斥不在此层**——一律走 lease（DB CAS + generation fencing），消除
//! 双轨；kv-core 不提供 Lock trait。
//! trait 只允许使用 RESP 家族共同能力子集；Queue 为二期 scheduler 域预留，
//! V1 无消费者（届时评估 apalis，trait 门面隔离 0.x 风险——设计 §0.2 队列行）。
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use util::AppResult;

/// 后端能力枚举（设计 §3.3 矩阵列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    Cache,
    PubSub,
    /// STREAMS 队列语义（Redis/Valkey/Dragonfly 有、Garnet 无）
    Queue,
    Streams,
}

/// 后端能力描述：启动探测后写入节点 capabilities（cluster gossip 载荷）。
/// 本实现的 `detect` 是静态基线矩阵；kv-redis 的运行期版本探测覆盖之
/// （如 Dragonfly STREAMS 版本验证）。
#[derive(Debug, Clone)]
pub struct BackendDescriptor {
    pub backend: String,
    pub capabilities: Vec<Capability>,
}

impl BackendDescriptor {
    pub fn detect(backend: &str) -> Self {
        use Capability::*;
        let capabilities = match backend {
            "redis" | "valkey" | "dragonfly" => vec![Cache, PubSub, Queue, Streams],
            "garnet" => vec![Cache, PubSub], // 无 STREAMS：队列依赖路径禁用
            "memory" => vec![Cache, PubSub, Queue], // 进程内（solo/测试；跨节点不可见）
            _ => Vec::new(),
        };
        Self { backend: backend.to_string(), capabilities }
    }

    pub fn has(&self, c: Capability) -> bool {
        self.capabilities.contains(&c)
    }
}

/// 键值缓存（authz 判定短 TTL 缓存 / 会话配置缓存的抽象底座）。
#[async_trait]
pub trait Cache<K, V>: Send + Sync {
    async fn get(&self, key: &K) -> AppResult<Option<V>>;
    async fn set_with_ttl(&self, key: K, value: V, ttl: Duration) -> AppResult<()>;
}

/// PubSub 消息（bus 在 payload 上叠加 W3C trace context，编解码由 telemetry 提供）。
#[derive(Debug, Clone)]
pub struct Message {
    pub channel: String,
    pub payload: Bytes,
}

/// 订阅句柄：跨后端统一的消息流（memory 广播 / redis 订阅均归一到此形态）。
pub type Subscription = Pin<Box<dyn tokio_stream::Stream<Item = Message> + Send>>;

/// 发布订阅（bus 只依赖本 trait——Garnet 的 PubSub 受支持，bus 不受影响，设计 §3.3）。
#[async_trait]
pub trait PubSub: Send + Sync {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()>;
    async fn subscribe(&self, channel: &str) -> AppResult<Subscription>;
}

/// FIFO 队列（V1 无消费者——二期 scheduler 域的首个消费者；届时评估 apalis）。
#[async_trait]
pub trait Queue<V>: Send + Sync {
    async fn enqueue(&self, topic: &str, value: V) -> AppResult<()>;
    async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<V>>;
}
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p kv-core`
Expected: 3 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(kv-core): Cache/PubSub/Queue 三 trait + RESP 家族能力矩阵（无 Lock——互斥归 lease）"
```

---

### Task 10: kv-memory —— moka 缓存与 broadcast 发布订阅内存后端

**Files:**
- Modify: `crates/kv-memory/Cargo.toml`
- Create: `crates/kv-memory/src/lib.rs`
- Test: `crates/kv-memory/tests/kv_memory_test.rs`

**Interfaces:**
- Consumes: Task 9 的 `kv_core::{Cache, PubSub, Queue, Message, Subscription}`
- Produces:
  - `kv_memory::MemoryCache<K, V>`（moka future Cache；`new(capacity: u64)`；实现 `Cache<K, V>`，per-entry TTL）
  - `kv_memory::MemoryPubSub`（tokio broadcast per channel；`new(capacity: usize)`；实现 `PubSub`——publish 到无订阅者频道按 Redis 语义静默成功）
  - `kv_memory::MemoryQueue<V>`（`Mutex<HashMap<String, VecDeque<V>>>` FIFO；实现 `Queue<V>`；空话题 dequeue 返回空 Vec）
  - 三者均注明"进程内可见性——solo/测试后端，跨节点不可见"（设计 §3.3 备注）

- [ ] **Step 1: 写失败测试**

`crates/kv-memory/tests/kv_memory_test.rs`：
```rust
//! kv-memory 后端行为测试（solo/测试后端；跨节点不可见是已知边界）。
use std::time::Duration;
use kv_core::{Cache, PubSub, Queue};
use kv_memory::{MemoryCache, MemoryPubSub, MemoryQueue};

#[tokio::test]
async fn cache_set_get_roundtrip() {
    let c = MemoryCache::<String, String>::new(128);
    let set = c.set_with_ttl("authz:u1".into(), "allow".into(), Duration::from_secs(60)).await;
    assert!(set.is_ok());
    let v = c.get(&"authz:u1".to_string()).await.ok().flatten();
    assert_eq!(v.as_deref(), Some("allow"));
    let miss = c.get(&"nope".to_string()).await.ok().flatten();
    assert!(miss.is_none());
}

#[tokio::test]
async fn cache_entry_expires_after_ttl() {
    let c = MemoryCache::<String, i32>::new(128);
    c.set_with_ttl("k".into(), 7, Duration::from_millis(20)).await.ok();
    // TTL 过后必然 miss（moka per-entry 过期惰性+主动混合，等待窗口给足）
    tokio::time::sleep(Duration::from_millis(200)).await;
    let v = c.get(&"k".to_string()).await.ok().flatten();
    assert!(v.is_none(), "过期条目必须不可见");
}

#[tokio::test]
async fn pubsub_broadcasts_to_all_subscribers() {
    let ps = MemoryPubSub::new(64);
    let mut s1 = ps.subscribe("session.ev").await.ok();
    let mut s2 = ps.subscribe("session.ev").await.ok();
    assert!(s1.is_some() && s2.is_some());
    let pub_ok = ps.publish("session.ev", br#"{"a":1}"#).await;
    assert!(pub_ok.is_ok());
    use tokio_stream::StreamExt;
    let m1 = s1.take().map(|mut s| s.next().await).flatten();
    let m2 = s2.take().map(|mut s| s.next().await).flatten();
    assert!(m1.is_some() && m2.is_some(), "两个订阅者都必须收到");
    let m1 = m1.unwrap_or_else(|| kv_core::Message { channel: String::new(), payload: bytes::Bytes::new() });
    assert_eq!(m1.channel, "session.ev");
    assert_eq!(&m1.payload[..], br#"{"a":1}"#);
}

#[tokio::test]
async fn queue_is_fifo_and_empty_topic_returns_empty() {
    let q: MemoryQueue<u32> = MemoryQueue::new();
    assert!(q.enqueue("jobs", 1u32).await.is_ok());
    q.enqueue("jobs", 2u32).await.ok();
    q.enqueue("jobs", 3u32).await.ok();
    let batch = q.dequeue("jobs", 2).await.unwrap_or_default();
    assert_eq!(batch, vec![1, 2], "FIFO 且 max 截断");
    let rest = q.dequeue("jobs", 10).await.unwrap_or_default();
    assert_eq!(rest, vec![3]);
    let empty = q.dequeue("no-such-topic", 5).await.unwrap_or_default();
    assert!(empty.is_empty(), "空话题返回空 Vec 而非错误");
}

#[tokio::test]
async fn publish_to_channel_without_subscribers_is_ok() {
    // Redis 语义：无人订阅的频道 publish 静默成功（缓存失效广播的常态）
    let ps = MemoryPubSub::new(64);
    assert!(ps.publish("nobody.listens", b"x").await.is_ok());
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p kv-memory`
Expected: 编译失败（crate 未实现）

- [ ] **Step 3: 写实现**

`crates/kv-memory/Cargo.toml`（完整）：
```toml
[package]
name = "kv-memory"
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
util.workspace = true
kv-core.workspace = true
bytes.workspace = true
moka.workspace = true
async-trait.workspace = true
tokio.workspace = true
tokio-stream.workspace = true

[dev-dependencies]
tokio.workspace = true
```

`crates/kv-memory/src/lib.rs`：
```rust
//! 内存 kv 后端（moka + tokio broadcast）：solo / 测试形态（设计 §1.3 profile 表）。
//! 边界（设计 §3.3）：进程内可见——跨节点不可见；互斥一律走 lease，本 crate 无锁语义。
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::{broadcast, Mutex, RwLock};
use util::{AppError, AppResult};

use kv_core::{Cache, Message, PubSub, Queue, Subscription};

/// moka 内存缓存（Caffeine 风格并发缓存，per-entry TTL）。
pub struct MemoryCache<K, V> {
    inner: moka::future::Cache<K, V>,
}

impl<K, V> MemoryCache<K, V>
where
    K: Hash + Eq + Send + Sync + Clone + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub fn new(capacity: u64) -> Self {
        Self {
            inner: moka::future::Cache::builder()
                .max_capacity(capacity)
                .build(),
        }
    }
}

#[async_trait]
impl<K, V> Cache<K, V> for MemoryCache<K, V>
where
    K: Hash + Eq + Send + Sync + Clone + 'static,
    V: Clone + Send + Sync + 'static,
{
    async fn get(&self, key: &K) -> AppResult<Option<V>> {
        Ok(self.inner.get(key).await)
    }

    async fn set_with_ttl(&self, key: K, value: V, ttl: Duration) -> AppResult<()> {
        // moka EntryApi：per-entry 过期（authz 短 TTL 缓存依赖逐条独立 TTL）
        let res = self.inner.entry(key).expires_after(ttl).set(value);
        if res.is_err() {
            return Err(AppError::Internal("缓存写入失败（条目已被并发移除或容量收缩）".into()));
        }
        Ok(())
    }
}

/// 进程内发布订阅（tokio broadcast per channel；lagged 订阅者丢弃滞后消息）。
pub struct MemoryPubSub {
    channels: RwLock<HashMap<String, broadcast::Sender<Message>>>,
    capacity: usize,
}

impl MemoryPubSub {
    pub fn new(capacity: usize) -> Self {
        Self { channels: RwLock::new(HashMap::new()), capacity }
    }
}

#[async_trait]
impl PubSub for MemoryPubSub {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()> {
        let guard = self.channels.read().await;
        match guard.get(channel) {
            Some(tx) => {
                // Redis 语义：无接收者（含全部 lagged 关闭）时静默成功
                let msg = Message { channel: channel.to_string(), payload: Bytes::copy_from_slice(payload) };
                let _ = tx.send(msg);
                Ok(())
            }
            None => Ok(()),
        }
    }

    async fn subscribe(&self, channel: &str) -> AppResult<Subscription> {
        let mut guard = self.channels.write().await;
        let tx = guard
            .entry(channel.to_string())
            .or_insert_with(|| broadcast::channel(self.capacity).0);
        let rx = tx.subscribe();
        // BroadcastStream：lagged（落后超容量）产出 Err——过滤为跳过，保序尽力
        let stream = tokio_stream::wrappers::BroadcastStream::new(rx)
            .filter_map(|item| item.ok());
        Ok(Box::pin(stream))
    }
}

/// 进程内 FIFO 队列（V1 无消费者；二期 scheduler 域接入）。
pub struct MemoryQueue<V> {
    inner: Mutex<HashMap<String, VecDeque<V>>>,
}

impl<V> MemoryQueue<V> {
    pub fn new() -> Self {
        Self { inner: Mutex::new(HashMap::new()) }
    }
}

impl<V> Default for MemoryQueue<V> {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl<V> Queue<V> for MemoryQueue<V>
where
    V: Send + Sync + 'static,
{
    async fn enqueue(&self, topic: &str, value: V) -> AppResult<()> {
        let mut guard = self.inner.lock().await;
        guard.entry(topic.to_string()).or_default().push_back(value);
        Ok(())
    }

    async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<V>> {
        let mut guard = self.inner.lock().await;
        let Some(queue) = guard.get_mut(topic) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(max.min(queue.len()));
        while out.len() < max {
            match queue.pop_front() {
                Some(v) => out.push(v),
                None => break,
            }
        }
        Ok(out)
    }
}
```

注意：`filter_map` 需要 `tokio_stream::StreamExt` trait 引入（文件顶部 `use tokio_stream::StreamExt as _;`）；若闭包形态与 tokio-stream 版本签名不符，改用 `.filter_map(|item| futures-ready 风格)` 或直接 `.map_while`，语义为"lagged 错误条目跳过"。moka 的 `entry().expires_after().set()` 若与 0.12 EntryApi 有出入（个别版本返回 `()`），按 moka 文档微调——**接口签名 `set_with_ttl` 不变**。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p kv-memory`
Expected: 5 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(kv-memory): moka per-entry TTL 缓存 + broadcast PubSub + FIFO 队列内存后端"
```

---

### Task 11: lease —— 分布式租约（DB CAS + 单调 generation fencing）

**Files:**
- Modify: `crates/lease/Cargo.toml`
- Create: `crates/lease/src/lib.rs`
- Test: `crates/lease/tests/lease_test.rs`

**Interfaces:**
- Consumes: Task 2 的 `db_core::Database`、Task 5 的 `db_entities::leases`
- Produces:
  - `lease::LeaseStore`：`pub fn new(db: db_core::Database) -> Self`
  - `pub async fn acquire(&self, key: &str, owner: &str, ttl: std::time::Duration) -> AppResult<Option<LeaseGuard>>`（DB CAS：无主插入 generation=1；过期抢占 `UPDATE ... WHERE generation=?` CAS +1（单调递增 fencing token）；未过期返回 None——重入续约走 renew；两轮竞态失败返回 None 由调用方重试）
  - `lease::LeaseGuard { pub key: String, pub owner: String, pub generation: i64 }`
  - `pub async fn renew(&self, guard: &LeaseGuard, ttl: std::time::Duration) -> AppResult<bool>`（false = 已易主）
  - `pub async fn release(&self, guard: &LeaseGuard) -> AppResult<()>`（generation+owner 校验防误释放：未命中记 warn 不报错——已易主的旧持有者释放是正常竞态）
  - `pub async fn is_held(&self, key: &str) -> bool`（读池查询，过期/不存在/查询失败均 false——保守语义，失败按未持有处理并记 debug 日志）
  - 纪律注释：全系统互斥的唯一出口（solo 下落 SQLite 同样成立；规避 Redlock 时钟漂移缺陷，设计 §3.1）

- [ ] **Step 1: 写失败测试**

`crates/lease/tests/lease_test.rs`：
```rust
//! 租约行为测试：获取/过期抢占/fencing/防误释放（SQLite 下同样成立——设计 §1.2 lease 条目）。
use std::time::Duration;
use lease::{LeaseGuard, LeaseStore};

async fn setup() -> util::AppResult<LeaseStore> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    Ok(LeaseStore::new(db))
}

#[tokio::test]
async fn acquire_then_is_held() {
    let Ok(store) = setup().await else { panic!("夹具失败") };
    assert!(!store.is_held("singleton/audit-partition").await, "未获取前不持有");
    let g = store.acquire("singleton/audit-partition", "node-a", Duration::from_secs(60)).await.ok().flatten();
    assert!(g.is_some(), "首次获取必须成功");
    assert!(store.is_held("singleton/audit-partition").await);
}

#[tokio::test]
async fn second_owner_fails_until_expiry() {
    let Ok(store) = setup().await else { panic!("夹具失败") };
    store.acquire("sess/1", "node-a", Duration::from_secs(60)).await.ok();
    let b = store.acquire("sess/1", "node-b", Duration::from_secs(60)).await.ok().flatten();
    assert!(b.is_none(), "未过期时他人获取必须失败");
    // 过期后可抢占
    store.acquire("sess/1-short", "node-a", Duration::from_millis(10)).await.ok();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let b2 = store.acquire("sess/1-short", "node-b", Duration::from_secs(60)).await.ok().flatten();
    assert!(b2.is_some(), "过期租约必须可被抢占");
}

#[tokio::test]
async fn takeover_increments_generation() {
    let Ok(store) = setup().await else { panic!("夹具失败") };
    store.acquire("key/g", "node-a", Duration::from_millis(10)).await.ok();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let b = store.acquire("key/g", "node-b", Duration::from_secs(60)).await.ok().flatten();
    let Some(guard_b) = b else { panic!("抢占失败") };
    assert_eq!(guard_b.generation, 2, "generation 单调递增（fencing token）");
}

#[tokio::test]
async fn stale_guard_cannot_renew_or_release() {
    let Ok(store) = setup().await else { panic!("夹具失败") };
    let a = store.acquire("key/fence", "node-a", Duration::from_millis(10)).await.ok().flatten();
    let Some(guard_a) = a else { panic!("获取失败") };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let b = store.acquire("key/fence", "node-b", Duration::from_secs(60)).await.ok().flatten();
    assert!(b.is_some(), "node-b 抢占成功");
    // 旧持有者 renew：易主后必须失败
    let renewed = store.renew(&guard_a, Duration::from_secs(60)).await.unwrap_or(false);
    assert!(!renewed, "旧 generation 的 renew 必须被拒（fencing）");
    // 旧持有者 release：generation 校验防误释放（不报错、不影响新持有者）
    assert!(store.release(&guard_a).await.is_ok());
    assert!(store.is_held("key/fence").await, "旧持有者的误释放不得影响新持有者");
}

#[tokio::test]
async fn renew_extends_and_release_frees() {
    let Ok(store) = setup().await else { panic!("夹具失败") };
    let g = store.acquire("key/normal", "node-a", Duration::from_secs(60)).await.ok().flatten();
    let Some(guard) = g else { panic!("获取失败") };
    assert!(store.renew(&guard, Duration::from_secs(120)).await.unwrap_or(false));
    assert!(store.is_held("key/normal").await);
    assert!(store.release(&guard).await.is_ok());
    assert!(!store.is_held("key/normal").await, "释放后不再持有");
    // 释放后他人立即可获取，generation 继续 +1
    let g2 = store.acquire("key/normal", "node-b", Duration::from_secs(60)).await.ok().flatten();
    let Some(guard2) = g2 else { panic!("释放后获取失败") };
    let expected = LeaseGuard { key: "key/normal".into(), owner: "node-b".into(), generation: guard.generation + 1 };
    assert_eq!(guard2.generation, expected.generation, "释放重取 generation 递增");
}
```

（dev 依赖需 `db-migration`、`db-core[test-support]`、`tokio`——见 Step 3。）

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p lease`
Expected: 编译失败（crate 未实现）

- [ ] **Step 3: 写实现**

`crates/lease/Cargo.toml`（完整）：
```toml
[package]
name = "lease"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[features]
default = ["sqlite"]
sqlite = ["db-core/sqlite", "db-entities/sqlite"]
mysql = ["db-core/mysql", "db-entities/mysql"]
postgres = ["db-core/postgres", "db-entities/postgres"]
test-support = []

[dependencies]
util.workspace = true
db-core.workspace = true
db-entities.workspace = true
sea-orm.workspace = true
chrono.workspace = true
tracing.workspace = true

[dev-dependencies]
tokio.workspace = true
db-migration = { workspace = true, features = ["sqlite", "test-support"] }
db-core = { workspace = true, features = ["test-support"] }
```

`crates/lease/src/lib.rs`：
```rust
//! 通用分布式租约：DB CAS + 单调 generation（fencing token）（设计 §1.2、§3.1）。
//! 纪律：**全系统互斥的唯一出口**（kv-core 无 Lock trait，消除双轨）；
//! solo 下落 SQLite 同样成立（写池=1 天然串行化 CAS）；
//! 规避 Redlock 时钟漂移缺陷——权威在 DB 事务与 generation 比较，不在时钟。
//! 消费方持有的 generation 必须随写路径传递（如 session_events 写入的会话租约），
//! 消费端校验 generation 即可拒绝旧持有者的迟到写入（fencing 本义）。
use std::time::Duration;

use chrono::{TimeDelta, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;
use util::{AppError, AppResult};

/// 持有的租约凭据：generation 是 fencing token，随写路径传递给消费端校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseGuard {
    pub key: String,
    pub owner: String,
    pub generation: i64,
}

pub struct LeaseStore {
    db: db_core::Database,
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

fn to_chrono(ttl: Duration) -> TimeDelta {
    TimeDelta::from_std(ttl).unwrap_or_else(|_| TimeDelta::seconds(60))
}

impl LeaseStore {
    pub fn new(db: db_core::Database) -> Self {
        Self { db }
    }

    /// 获取租约：返回 None = 他人持有未过期（调用方退避重试）。
    ///
    /// 竞态语义：无主→INSERT(generation=1)；过期→条件 UPDATE（WHERE generation=
    /// 旧值）抢占为 generation+1；INSERT 唯一冲突或 CAS 未命中→重试一轮，两轮
    /// 均未成功返回 None。重入不计数：同 owner 重复 acquire 同样返回 None，
    /// 续期请走 renew。
    pub async fn acquire(&self, key: &str, owner: &str, ttl: Duration) -> AppResult<Option<LeaseGuard>> {
        for _round in 0..2 {
            let existing = db_entities::leases::Entity::find_by_id(key)
                .one(self.db.conn())
                .await
                .map_err(db_err)?;
            let Some(row) = existing else {
                let ins = db_entities::leases::ActiveModel {
                    key: sea_orm::ActiveValue::Set(key.to_string()),
                    owner_node_id: sea_orm::ActiveValue::Set(owner.to_string()),
                    generation: sea_orm::ActiveValue::Set(1),
                    expires_at: sea_orm::ActiveValue::Set(Utc::now() + to_chrono(ttl)),
                };
                match ins.insert(self.db.conn()).await {
                    Ok(_) => {
                        return Ok(Some(LeaseGuard {
                            key: key.to_string(),
                            owner: owner.to_string(),
                            generation: 1,
                        }));
                    }
                    Err(e) => {
                        // 并发插入冲突（唯一键）→ 下一轮走抢占分支；其他错误上抛
                        if !is_unique_violation(&e) {
                            return Err(db_err(e));
                        }
                        continue;
                    }
                }
            };
            if row.expires_at > Utc::now() {
                return Ok(None); // 未过期（含同 owner 重入）：视为他人持有
            }
            // 过期抢占：CAS generation+1（fencing：旧持有者后续写入被消费端按 generation 挡住）
            let res = db_entities::leases::Entity::update_many()
                .col_expr(
                    db_entities::leases::Column::Generation,
                    Expr::col(db_entities::leases::Column::Generation).add(1),
                )
                .col_expr(
                    db_entities::leases::Column::OwnerNodeId,
                    Expr::val(owner.to_string()).into(),
                )
                .col_expr(
                    db_entities::leases::Column::ExpiresAt,
                    Expr::val(Utc::now() + to_chrono(ttl)).into(),
                )
                .filter(db_entities::leases::Column::Key.eq(key))
                .filter(db_entities::leases::Column::Generation.eq(row.generation))
                .exec(self.db.conn())
                .await
                .map_err(db_err)?;
            if res.rows_affected == 1 {
                return Ok(Some(LeaseGuard {
                    key: key.to_string(),
                    owner: owner.to_string(),
                    generation: row.generation + 1,
                }));
            }
            // CAS 未命中（并发抢占）：重试
        }
        Ok(None)
    }

    /// 续期：owner+generation 双校验，返回 false = 已易主（调用方必须停止写）。
    pub async fn renew(&self, guard: &LeaseGuard, ttl: Duration) -> AppResult<bool> {
        let res = db_entities::leases::Entity::update_many()
            .col_expr(
                db_entities::leases::Column::ExpiresAt,
                Expr::val(Utc::now() + to_chrono(ttl)).into(),
            )
            .filter(db_entities::leases::Column::Key.eq(&guard.key))
            .filter(db_entities::leases::Column::OwnerNodeId.eq(&guard.owner))
            .filter(db_entities::leases::Column::Generation.eq(guard.generation))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(res.rows_affected == 1)
    }

    /// 主动释放（优雅关停第 3 步：释放全部租约，不等超时，设计 §5.2）。
    /// generation 校验防误释放：旧持有者的 release 在易主后未命中行（不影响新
    /// 持有者），记 warn 不报错——竞态属正常。
    pub async fn release(&self, guard: &LeaseGuard) -> AppResult<()> {
        let res = db_entities::leases::Entity::delete_many()
            .filter(db_entities::leases::Column::Key.eq(&guard.key))
            .filter(db_entities::leases::Column::OwnerNodeId.eq(&guard.owner))
            .filter(db_entities::leases::Column::Generation.eq(guard.generation))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            tracing::warn!(key = %guard.key, generation = guard.generation, "租约释放未命中（已易主或已回收），忽略");
        }
        Ok(())
    }

    /// 是否被持有（读池）：过期/不存在/查询失败均 false（保守）。
    pub async fn is_held(&self, key: &str) -> bool {
        let existing = db_entities::leases::Entity::find_by_id(key)
            .one(self.db.read_conn())
            .await;
        match existing {
            Ok(Some(row)) => row.expires_at > Utc::now(),
            Ok(None) => false,
            Err(e) => {
                tracing::debug!(key = key, error = %e, "租约查询失败，按未持有处理");
                false
            }
        }
    }
}

/// 三库唯一冲突判别（SQLite "UNIQUE constraint failed" / MySQL "Duplicate entry" /
/// PG "duplicate key value violates unique constraint"——三者文案都含 unique，
/// 大小写不敏感匹配；DbErr 的结构化判别在 sqlx DatabaseError 可用时优先用之）。
fn is_unique_violation(e: &sea_orm::DbErr) -> bool {
    e.to_string().to_lowercase().contains("unique") || e.to_string().to_lowercase().contains("duplicate")
}

/// 便捷：以 UUIDv7 生成节点默认 owner 标识（调用方可用自身稳定 node_id 替代）。
pub fn default_owner() -> String {
    Uuid::now_v7().to_string()
}
```

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p lease`
Expected: 5 个测试 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(lease): DB CAS 租约（单调 generation fencing + 防误释放 + 保守 is_held）"
```

---

### Task 12: 三库矩阵 CI（docker compose + GitHub Actions job）

**Files:**
- Create: `docker-compose.test.yml`
- Modify: `.github/workflows/ci.yml`（追加 `db-matrix` job）

**Interfaces:**
- Consumes: Task 6 的 `db_migration::tests/matrix_test.rs`（env 门控测试已就位）
- Produces: CI 上 MySQL 8 / PostgreSQL 16 容器化迁移矩阵（设计 §2.1 规范 11"CI 三库矩阵；DDL 先在 MySQL 实测"；后续计划的 DB 集成测试复用同一 job 的 DSN 注入）

- [ ] **Step 1: 写 docker-compose.test.yml**

```yaml
# 三库矩阵的本地复现（CI 同一拓扑）：
#   docker compose -f docker-compose.test.yml up -d --wait
#   ADK_TEST_MYSQL_DSN='mysql://adk:adk@127.0.0.1:3306/adk_test' \
#   ADK_TEST_PG_DSN='postgres://adk:adk@127.0.0.1:5432/adk_test' \
#   cargo test -p db-migration --features mysql,postgres
services:
  mysql-test:
    image: mysql:8.4
    environment:
      MYSQL_USER: adk
      MYSQL_PASSWORD: adk
      MYSQL_DATABASE: adk_test
      MYSQL_ROOT_PASSWORD: root
    ports:
      - "3306:3306"
    healthcheck:
      test: ["CMD", "mysqladmin", "ping", "-h", "127.0.0.1", "-padk"]
      interval: 5s
      timeout: 3s
      retries: 20
  pg-test:
    image: postgres:16
    environment:
      POSTGRES_USER: adk
      POSTGRES_PASSWORD: adk
      POSTGRES_DB: adk_test
    ports:
      - "5432:5432"
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U adk"]
      interval: 5s
      timeout: 3s
      retries: 20
```

- [ ] **Step 2: ci.yml 追加 db-matrix job**

在 `.github/workflows/ci.yml` 的 `jobs:` 下追加（与计划 1 的 `check` job 并列）：

```yaml
  db-matrix:
    name: 迁移三库矩阵（mysql/postgres 容器）
    runs-on: ubuntu-latest
    services:
      mysql:
        image: mysql:8.4
        env:
          MYSQL_USER: adk
          MYSQL_PASSWORD: adk
          MYSQL_DATABASE: adk_test
          MYSQL_ROOT_PASSWORD: root
        ports: ["3306:3306"]
        options: >-
          --health-cmd "mysqladmin ping -h 127.0.0.1 -padk"
          --health-interval 5s --health-timeout 3s --health-retries 20
      postgres:
        image: postgres:16
        env:
          POSTGRES_USER: adk
          POSTGRES_PASSWORD: adk
          POSTGRES_DB: adk_test
        ports: ["5432:5432"]
        options: >-
          --health-cmd "pg_isready -U adk"
          --health-interval 5s --health-timeout 3s --health-retries 20
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with: { components: "clippy" }
      - uses: Swatinem/rust-cache@v2
      - name: 迁移矩阵（DDL 先 MySQL 实测——设计 §2.1 规范 11）
        env:
          ADK_TEST_MYSQL_DSN: mysql://adk:adk@127.0.0.1:3306/adk_test
          ADK_TEST_PG_DSN: postgres://adk:adk@127.0.0.1:5432/adk_test
        run: |
          cargo clippy -p db-migration -p db-core --features db-migration/mysql,db-migration/postgres -- -D warnings
          cargo test -p db-migration --features mysql,postgres
      - name: SQLite 全量（无容器段）
        run: cargo test -p db-migration -p db-core -p db-entities -p transcript -p lease
```

- [ ] **Step 3: 本地预演（无容器则跳过矩阵段）**

Run: `cargo test --workspace && (docker compose -f docker-compose.test.yml up -d --wait && ADK_TEST_MYSQL_DSN='mysql://adk:adk@127.0.0.1:3306/adk_test' ADK_TEST_PG_DSN='postgres://adk:adk@127.0.0.1:5432/adk_test' cargo test -p db-migration --features mysql,postgres || echo "容器不可用，矩阵由 CI 兜底")`
Expected: workspace 全绿；容器可用时矩阵亦绿（含分区校验），不可用时提示 CI 兜底

- [ ] **Step 4: Commit**

```bash
git add -A && git commit -m "ci(db): 三库迁移矩阵（MySQL/PG 容器 job + docker-compose 本地复现）"
```

---

## 计划完成标准

- `cargo test --workspace` 全绿：db-core 9（5 连接 + 4 网关）+ db-entities 4（2+2）+ db-migration 6（4 SQLite + 2 矩阵跳过）+ storage 6 + transcript 5 + kv-core 3 + kv-memory 5 + lease 5 = **43 个测试**（目标 ≥30 达成；CI 矩阵 job 另含 MySQL/PG 迁移 roundtrip 2 例生效态）
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警（含全部测试代码——无 unwrap/expect）
- 8 个 crate 全部就位且分层合规：仅依赖 L0（util/config）与同层单向依赖；db-entities/storage/kv-core/kv-memory 之间零相互依赖；无任何内核层/域层引用
- 接口契约逐项核对（下游计划 3/4/6 按此引用）：
  - `db_core::Database`：`connect(&config::DatabaseSection) -> AppResult<Database>` / `conn()` / `read_conn()` / `backend()` / `tenant_scope(uuid::Uuid)`；SQLite 写池=1 + WAL + busy_timeout + 读写双池；feature 门控 sqlite|mysql|postgres
  - `db_migration::migrate(&db_core::Database) -> AppResult<()>`；22 表 + 分区分支（MySQL KEY/RANGE COLUMNS、PG HASH/RANGE+DEFAULT）；`COORDINATOR_TABLES` 导出
  - `db_entities`：§2.2 全部表实体 + TenantScoped 元数据 + 规范 1-13 注释落位（UUIDv7 主键、复合主键、nullable-unique、哨兵 session_id、prefix_digest、FK 豁免①②）
  - `storage::ObjectStorage`：`new(&StorageSection)` / `put/get/delete/exists` / `normalize_key/event_key/attachment_key` / `scan_orphans(Duration)` + `purge(&[String])`；local `with_fsync(true)`
  - `transcript::TranscriptStore`：`new(Database, ObjectStorage)` / `append(Uuid, &mut Vec<NewSessionEvent>)` / `read(Uuid, i64, u64)` / `fork(Uuid, i64)` / `truncate_after(Uuid, i64) -> AppResult<u64>`（rewind 截断原语，契约扩点）；`SessionEventRecord`/`NewSessionEvent`/`SessionEvent` 别名与 64KB 阈值
  - `kv_core::{Cache, PubSub, Queue, Capability, BackendDescriptor, Message, Subscription}`；无 Lock trait（互斥归 lease）
  - `kv_memory::{MemoryCache, MemoryPubSub, MemoryQueue}`
  - `lease::{LeaseStore, LeaseGuard}`：`new(Database)` / `acquire(key, owner, ttl) -> Option<LeaseGuard>` / `renew(&guard, ttl) -> bool` / `release(&guard)` / `is_held(key) -> bool`；generation 单调 fencing
- 三库矩阵 CI job 就位（MySQL 8.4 + PG 16 services 容器 + env 门控测试），本地 docker-compose 可复现
- 本计划不实现：kv-redis（RESP 后端，第 3 份计划随 cluster 层）、ShardRouter（L3 预留，接口占位由第 5 份装配计划决策）、审计分区滚动维护任务与 TTL 归档（singleton 驱动，第 4 份计划的域服务任务）

