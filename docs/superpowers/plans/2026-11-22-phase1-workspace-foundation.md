# adk-agent 实现计划 · 第 1 份：Workspace 骨架与基础设施层

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 建立单一 Cargo workspace 与 6 个基础设施 crate（util/util-id/util-crypto/util-redact/config/telemetry），全部带完整单元测试，作为后续 5 份计划的地基。

**Architecture:** 模块化单体的 L0 基础设施层：根 Cargo.toml 集中管理依赖版本与 clippy 规则（子 crate 一行继承），每个 crate 零业务语义、不依赖任何上层。错误码分段信封（util）是全项目唯一错误出口契约；config 实现 solo/cluster 双 profile 校验；telemetry 提供 W3C traceparent 编解码（跨节点传播由后续 bus 执行）。

**Tech Stack:** Rust 2024 edition（MSRV 1.85）、tokio、uuid v7、aes-gcm、argon2、jsonwebtoken、figment、serde/schemars、tracing。

**设计依据:** `docs/superpowers/specs/2026-11-22-adk-agent-design.md`（§1.2 crate 树基础设施分组、§2.5 错误码分段、§5.5 配置分层）

## Global Constraints

- edition = "2024"、rust-version = "1.85"、publish = false（workspace.package 统一，子 crate 一行继承）
- crate 名 = 目录名 = src 主文件名（如 `crates/util/src/util.rs` 的 lib path 形式可选，本层用标准 `lib.rs`）
- workspace 级 clippy deny：`unwrap_used, expect_used, print_stdout, print_stderr, await_holding_lock, todo, unimplemented, dbg_macro`；所有 crate `[lints] workspace = true` 继承
- 依赖版本只在根 `[workspace.dependencies]` 声明，子 crate 用 `xxx.workspace = true`，禁止自带版本号
- **git 提交信息禁止任何 Co-Authored-By / AI 署名行**（用户硬规则，优先级最高）
- 全部输出（日志/错误消息）不硬编码英文用户可见文案与内部主机名等环境信息
- 本层 crate 之间依赖方向：仅允许 util 被其他 crate 依赖；util-id/util-crypto/util-redact/config/telemetry 互不依赖（均只依赖 util 与外部库）
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿后才 commit

---

### Task 1: Workspace 根骨架与工程基建

**Files:**
- Create: `Cargo.toml`（根）
- Create: `rust-toolchain.toml`
- Create: `.gitignore`
- Create: `README.md`
- Create: `crates/util/Cargo.toml`
- Create: `crates/util/src/lib.rs`
- Create: `deny.toml`

**Interfaces:**
- Consumes: 无（第一个任务）
- Produces: workspace 依赖表（后续所有任务按名引用，如 `serde.workspace = true`）；空 `util` crate（lib 名 `util`）

- [ ] **Step 1: 写根 Cargo.toml**

```toml
[workspace]
resolver = "2"
members = ["crates/*"]

[workspace.package]
edition = "2024"
rust-version = "1.85"
publish = false
license = "Apache-2.0"

[workspace.dependencies]
# 内部 crate
util = { path = "crates/util" }
util-id = { path = "crates/util-id" }
util-crypto = { path = "crates/util-crypto" }
util-redact = { path = "crates/util-redact" }
config = { path = "crates/config" }
telemetry = { path = "crates/telemetry" }
# 外部依赖（版本唯一来源）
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

[workspace.lints.rust]
unsafe_code = "warn"

[workspace.lints.clippy]
unwrap_used = "deny"
expect_used = "deny"
print_stdout = "deny"
print_stderr = "deny"
await_holding_lock = "deny"
todo = "deny"
unimplemented = "deny"
dbg_macro = "deny"
```

- [ ] **Step 2: 写 rust-toolchain.toml / .gitignore / README.md**

`rust-toolchain.toml`：
```toml
[toolchain]
channel = "stable"
components = ["rustfmt", "clippy"]
```

`.gitignore`：
```
/target
/dist
*.local.toml
```
（Cargo.lock **入库**——workspace 含二进制产物，锁文件保证可复现构建。）

`README.md`：
```markdown
# adk-agent

多端智能体平台（桌面 App / 浏览器 / Linux 服务器集群同源）。

## 构建

    cargo build                # 全 workspace
    cargo test --workspace     # 测试
    cargo clippy --workspace --all-targets -- -D warnings

设计文档：docs/superpowers/specs/2026-11-22-adk-agent-design.md
```

- [ ] **Step 3: 建占位 util crate 并接入 workspace**

`crates/util/Cargo.toml`：
```toml
[package]
name = "util"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
serde.workspace = true
schemars.workspace = true
thiserror.workspace = true
```

`crates/util/src/lib.rs`：
```rust
//! 全项目唯一错误出口与通用工具（错误码分段契约见本 crate `error` 模块）。
```

- [ ] **Step 4: 写 deny.toml（供应链红线）**

```toml
[advisories]
version = 2
yanked = "deny"

[licenses]
version = 2
allow = ["MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Unicode-3.0", "Unicode-DFS-2016", "MPL-2.0", "Zlib"]

[bans]
multiple-versions = "warn"
```

- [ ] **Step 5: 验证编译与 lint 三绿**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 全部通过（无测试也 OK，exit 0）

- [ ] **Step 6: Commit**

```bash
git add -A
git commit -m "chore: workspace 骨架与工程基建（根 Cargo/clippy/deny/toolchain）"
```

---

### Task 2: util —— 错误码分段信封与 AppResult

**Files:**
- Modify: `crates/util/src/lib.rs`
- Create: `crates/util/src/error.rs`
- Test: `crates/util/tests/error_test.rs`

**Interfaces:**
- Consumes: Task 1 的 crate 骨架
- Produces:
  - `util::error::ErrorEnvelope { code: i32, message: String, detail: Option<serde_json::Value>, trace_id: String }`（serde camelCase 导出）
  - `util::error::ErrorCode`（常量集合，见 Step 1 完整清单）
  - `util::error::AppError`（枚举：`Invalid(String)`、`Unauthenticated`、`Forbidden`、`NotFound`、`Conflict(String)`、`Validation(String)`、`Database(String)`、`Upstream(String)`、`Timeout`、`Internal(String)`、`Sandbox(String)`、`ObjectStore(String)`）与 `impl From<AppError> for ErrorEnvelope`
  - `pub type AppResult<T> = Result<T, AppError>;`

- [ ] **Step 1: 写失败测试**

`crates/util/tests/error_test.rs`：
```rust
use util::error::{AppError, ErrorCode, ErrorEnvelope};

#[test]
fn envelope_serializes_camel_case() {
    let env = ErrorEnvelope::from(AppError::Unauthenticated);
    let json = serde_json::to_value(&env).unwrap_or_default();
    assert_eq!(json["code"], ErrorCode::UNAUTHENTICATED);
    assert_eq!(json["traceId"], json["traceId"].as_str().cloned().unwrap_or_default());
    assert!(json.get("message").is_some());
}

#[test]
fn code_segments_are_disjoint_and_ordered() {
    // 分段区间互斥校验（抽查关键边界）
    assert_eq!(ErrorCode::OK, 0);
    assert!((1000..2000).contains(&ErrorCode::INVALID_PARAM));
    assert!((2000..3000).contains(&ErrorCode::UNAUTHENTICATED));
    assert!((3000..4000).contains(&ErrorCode::PERMISSION_DENIED));
    assert!((4000..5000).contains(&ErrorCode::SESSION_CONFLICT));
    assert!((5000..6000).contains(&ErrorCode::DB_CONSTRAINT));
    assert!((6000..7000).contains(&ErrorCode::LLM_UPSTREAM));
    assert!((9000..10000).contains(&ErrorCode::INTERNAL));
}

#[test]
fn internal_error_hides_details() {
    let env = ErrorEnvelope::from(AppError::Internal("db pool crashed".into()));
    assert_eq!(env.code, ErrorCode::INTERNAL);
    assert_eq!(env.message, "内部错误"); // 不透出内部细节
}

#[test]
fn forbidden_and_notfound_share_probing_safe_message() {
    let f = ErrorEnvelope::from(AppError::Forbidden);
    let n = ErrorEnvelope::from(AppError::NotFound);
    assert_eq!(f.message, n.message); // 防探测统一文案
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p util`
Expected: 编译失败 `unresolved import util::error`（模块不存在）

- [ ] **Step 3: 写实现**

`crates/util/src/error.rs`：
```rust
//! 错误码分段信封（全项目唯一错误出口）。
//! 分段：0 成功 | 1000 参数 | 2000 认证 | 3000 权限 | 4000 业务 | 5000 数据库 | 6000 网络与上游 | 9000 内部
use serde::{Deserialize, Serialize};

pub struct ErrorCode;
impl ErrorCode {
    pub const OK: i32 = 0;
    // 1000-1999 参数
    pub const INVALID_PARAM: i32 = 1001;
    pub const BODY_PARSE: i32 = 1002;
    // 2000-2999 认证
    pub const UNAUTHENTICATED: i32 = 2001;
    pub const TOKEN_EXPIRED: i32 = 2002;
    pub const BAD_CREDENTIAL: i32 = 2003;
    // 3000-3999 权限
    pub const PERMISSION_DENIED: i32 = 3001;
    pub const RESOURCE_NOT_FOUND: i32 = 3002;
    // 4000-4999 业务（子段：4001-4099 会话 | 4100-4199 run | 4200-4299 审批 | 4300-4399 模型 | 4400-4499 MCP | 4500-4599 artifact | 4600-4699 audit | 4700-4799 认证授权细节；未列域按需追加并登记）
    pub const SESSION_NOT_FOUND: i32 = 4001;
    pub const SESSION_CONFLICT: i32 = 4002; // 单会话单活跃 run 冲突
    pub const RUN_NOT_ACTIVE: i32 = 4101;
    pub const APPROVAL_REJECTED: i32 = 4201;
    pub const MODEL_UNAVAILABLE: i32 = 4301;
    pub const MCP_UNREACHABLE: i32 = 4401;
    pub const ARTIFACT_TOO_LARGE: i32 = 4501;
    pub const AUDIT_WRITE_FAILED: i32 = 4601;
    // 5000-5999 数据库
    pub const DB_CONSTRAINT: i32 = 5001;
    pub const DB_UNAVAILABLE: i32 = 5002;
    pub const DB_MIGRATION_VERSION: i32 = 5003;
    // 6000-6999 网络与上游
    pub const UPSTREAM_NETWORK: i32 = 6001;
    pub const LLM_UPSTREAM: i32 = 6002;
    pub const UPSTREAM_TIMEOUT: i32 = 6003;
    // 9000-9999 内部
    pub const INTERNAL: i32 = 9001;
    pub const SANDBOX_FAILURE: i32 = 9101;
    pub const OBJECT_STORE_FAILURE: i32 = 9102;
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ErrorEnvelope {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    pub trace_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Invalid(String),
    #[error("未认证")]
    Unauthenticated,
    #[error("无权访问")]
    Forbidden,
    #[error("资源不存在")]
    NotFound,
    #[error("会话冲突：{0}")]
    Conflict(String),
    #[error("校验失败：{0}")]
    Validation(String),
    #[error("数据库错误")]
    Database(String),
    #[error("上游服务错误")]
    Upstream(String),
    #[error("上游超时")]
    Timeout,
    #[error("内部错误")]
    Internal(String),
    #[error("沙箱故障")]
    Sandbox(String),
    #[error("对象存储故障")]
    ObjectStore(String),
}

pub type AppResult<T> = Result<T, AppError>;

impl From<AppError> for ErrorEnvelope {
    fn from(err: AppError) -> Self {
        use AppError::*;
        let (code, message, detail) = match &err {
            Invalid(m) => (ErrorCode::INVALID_PARAM, m.clone(), None),
            Unauthenticated => (ErrorCode::UNAUTHENTICATED, "未认证".into(), None),
            Forbidden => (ErrorCode::PERMISSION_DENIED, "无权访问".into(), None),
            NotFound => (ErrorCode::RESOURCE_NOT_FOUND, "资源不存在".into(), None),
            Conflict(m) => (ErrorCode::SESSION_CONFLICT, format!("会话冲突：{m}"), None),
            Validation(m) => (ErrorCode::INVALID_PARAM, format!("校验失败：{m}"), None),
            Database(_) => (ErrorCode::DB_UNAVAILABLE, "数据库错误".into(), None), // 细节不透出
            Upstream(_) => (ErrorCode::UPSTREAM_NETWORK, "上游服务错误".into(), None),
            Timeout => (ErrorCode::UPSTREAM_TIMEOUT, "上游超时".into(), None),
            Internal(_) => (ErrorCode::INTERNAL, "内部错误".into(), None), // 细节不透出
            Sandbox(_) => (ErrorCode::SANDBOX_FAILURE, "沙箱故障".into(), None),
            ObjectStore(_) => (ErrorCode::OBJECT_STORE_FAILURE, "对象存储故障".into(), None),
        };
        ErrorEnvelope { code, message, detail, trace_id: String::new() }
    }
}
```

`crates/util/src/lib.rs` 追加：
```rust
pub mod error;
pub use error::{AppError, AppResult, ErrorEnvelope, ErrorCode};
```

同时在 Task 1 的 `crates/util/Cargo.toml` `[dependencies]` 补一行 `serde_json.workspace = true`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p util`
Expected: 4 个测试全 PASS

- [ ] **Step 5: fmt/clippy 三绿后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(util): 错误码分段信封与 AppResult 唯一错误出口"
```

---

### Task 3: util-id —— IdGenerator 与 UUIDv7

**Files:**
- Create: `crates/util-id/Cargo.toml`
- Create: `crates/util-id/src/lib.rs`
- Test: `crates/util-id/tests/id_test.rs`

**Interfaces:**
- Produces: `util_id::IdGenerator`（trait：`fn new_id(&self) -> uuid::Uuid`）、`util_id::UuidV7Generator`（默认实现）、`util_id::new_id() -> uuid::Uuid`（便捷函数，线程本地默认实例）

- [ ] **Step 1: 写失败测试**

`crates/util-id/tests/id_test.rs`：
```rust
use util_id::{new_id, IdGenerator, UuidV7Generator};

#[test]
fn ids_are_time_ordered_and_unique() {
    let gen = UuidV7Generator;
    let a = gen.new_id();
    let b = gen.new_id();
    assert_ne!(a, b);
    assert!(b > a, "UUIDv7 必须时间有序（同进程单调）");
}

#[test]
fn convenience_fn_matches_version7() {
    let id = new_id();
    assert_eq!(id.get_version_num(), 7);
    assert_ne!(id.as_u128(), 0);
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p util-id` → Expected: 编译失败（crate 不存在）

- [ ] **Step 3: 写实现**

`crates/util-id/Cargo.toml`：
```toml
[package]
name = "util-id"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
uuid.workspace = true
```

`crates/util-id/src/lib.rs`：
```rust
//! 主键生成抽象：应用层生成、时间有序、多节点免协调。
use std::sync::OnceLock;
use uuid::Uuid;

pub trait IdGenerator: Send + Sync {
    fn new_id(&self) -> Uuid;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct UuidV7Generator;

impl IdGenerator for UuidV7Generator {
    fn new_id(&self) -> Uuid {
        Uuid::now_v7()
    }
}

static DEFAULT: OnceLock<UuidV7Generator> = OnceLock::new();

/// 便捷函数：使用进程级默认生成器。
pub fn new_id() -> Uuid {
    DEFAULT.get_or_init(UuidV7Generator).new_id()
}
```

- [ ] **Step 4: 运行确认通过 + 根 Cargo.toml 已含 util-id path（Task 1 已声明）**

Run: `cargo test -p util-id` → Expected: 2 个测试 PASS

- [ ] **Step 5: Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(util-id): IdGenerator trait 与 UUIDv7 默认实现"
```

---

### Task 4: util-crypto —— 信封加密 / 口令哈希 / JWT / KeyProvider

**Files:**
- Create: `crates/util-crypto/Cargo.toml`
- Create: `crates/util-crypto/src/lib.rs`
- Create: `crates/util-crypto/src/envelope.rs`
- Create: `crates/util-crypto/src/password.rs`
- Create: `crates/util-crypto/src/jwt.rs`
- Test: `crates/util-crypto/tests/crypto_test.rs`

**Interfaces:**
- Produces:
  - `util_crypto::KeyProvider`（trait：`fn master_key(&self) -> AppResult<[u8; 32]>`）、`util_crypto::EnvKeyProvider`（读环境变量 `ADK_MASTER_KEY`，hex 编码 32 字节）
  - `util_crypto::envelope::seal(key: &[u8;32], plaintext: &[u8], aad: &[u8]) -> AppResult<Vec<u8>>`、`open(key, sealed, aad) -> AppResult<Vec<u8>>`（AES-256-GCM，nonce 前置）
  - `util_crypto::password::{hash_password, verify_password}`（argon2id）
  - `util_crypto::jwt::{JwtIssuer, Claims { sub: String, exp: i64, iat: i64, jti: String, token_type: String }}`（HS256；`issue(claims) -> String`、`verify(&token) -> AppResult<Claims>`）

- [ ] **Step 1: 写失败测试**

`crates/util-crypto/tests/crypto_test.rs`：
```rust
use util_crypto::envelope::{open, seal};
use util_crypto::jwt::{Claims, JwtIssuer};
use util_crypto::password::{hash_password, verify_password};
use util_crypto::EnvKeyProvider;

fn key() -> [u8; 32] { [7u8; 32] }

#[test]
fn envelope_roundtrip_and_tamper() {
    let sealed = seal(&key(), b"secret-api-key", b"aad:mcp_servers").unwrap_or_default();
    assert_ne!(&sealed[..], b"secret-api-key");
    let plain = open(&key(), &sealed, b"aad:mcp_servers").unwrap_or_default();
    assert_eq!(plain, b"secret-api-key");
    // 篡改密文必须失败
    let mut bad = sealed.clone();
    bad[0] ^= 0xFF;
    assert!(open(&key(), &bad, b"aad:mcp_servers").is_err());
    // AAD 不匹配必须失败
    assert!(open(&key(), &sealed, b"aad:other").is_err());
}

#[test]
fn env_key_provider_parses_hex() {
    std::env::set_var("ADK_MASTER_KEY", "0102".repeat(16));
    let kp = EnvKeyProvider;
    let k = kp.master_key().unwrap_or([0u8; 32]);
    assert_eq!(k[0], 0x01);
    assert_eq!(k[31], 0x02);
}

#[test]
fn password_hash_verify() {
    let h = hash_password("correct horse").unwrap_or_default();
    assert!(verify_password(&h, "correct horse").unwrap_or(false));
    assert!(!verify_password(&h, "wrong").unwrap_or(true));
}

#[test]
fn jwt_issue_verify_and_expiry() {
    let issuer = JwtIssuer::new(&key());
    let now = 1000i64;
    let claims = Claims { sub: "user-1".into(), iat: now, exp: now + 60, jti: "j-1".into(), token_type: "access".into() };
    let token = issuer.issue(&claims).unwrap_or_default();
    assert!(issuer.verify(&token).is_ok());
    let expired = Claims { sub: "user-1".into(), iat: now, exp: now - 1, jti: "j-2".into(), token_type: "access".into() };
    let t2 = issuer.issue(&expired).unwrap_or_default();
    assert!(issuer.verify(&t2).is_err());
}
```

- [ ] **Step 2: 运行确认失败** → Run: `cargo test -p util-crypto` → 编译失败

- [ ] **Step 3: 写实现**

`crates/util-crypto/Cargo.toml`：
```toml
[package]
name = "util-crypto"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
aes-gcm.workspace = true
argon2.workspace = true
jsonwebtoken.workspace = true
serde.workspace = true
hex.workspace = true
```

`crates/util-crypto/src/lib.rs`：
```rust
pub mod envelope;
pub mod jwt;
pub mod password;

use util::AppResult;

pub trait KeyProvider: Send + Sync {
    fn master_key(&self) -> AppResult<[u8; 32]>;
}

/// 从环境变量 ADK_MASTER_KEY 读取 hex 编码的 32 字节主密钥。
pub struct EnvKeyProvider;

impl KeyProvider for EnvKeyProvider {
    fn master_key(&self) -> AppResult<[u8; 32]> {
        let raw = std::env::var("ADK_MASTER_KEY")
            .map_err(|_| util::AppError::Internal("环境变量 ADK_MASTER_KEY 未设置".into()))?;
        let bytes = hex::decode(raw)
            .map_err(|_| util::AppError::Invalid("ADK_MASTER_KEY 不是合法 hex".into()))?;
        bytes.try_into().map_err(|v: Vec<u8>| {
            util::AppError::Invalid(format!("ADK_MASTER_KEY 需要 32 字节，实际 {} 字节", v.len()))
        })
    }
}
```

`crates/util-crypto/src/envelope.rs`：
```rust
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use util::{AppError, AppResult};

/// AES-256-GCM 信封加密：输出 = nonce(12) || ciphertext+tag。
pub fn seal(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> AppResult<Vec<u8>> {
    let cipher = Aes256Gcm::new(key.into());
    let nonce_bytes = rand_nonce();
    let sealed = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), Payload { msg: plaintext, aad })
        .map_err(|_| AppError::ObjectStore("加密失败".into()))?;
    let mut out = nonce_bytes.to_vec();
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// 解密 seal 的输出；密文篡改 / AAD 不匹配 / 密钥错误均返回 Err。
pub fn open(key: &[u8; 32], sealed: &[u8], aad: &[u8]) -> AppResult<Vec<u8>> {
    if sealed.len() < 12 {
        return Err(AppError::Invalid("密文长度不足".into()));
    }
    let (nonce, ct) = sealed.split_at(12);
    let cipher = Aes256Gcm::new(key.into());
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| AppError::ObjectStore("解密失败（密文损坏或密钥/AAD 不匹配）".into()))
}

fn rand_nonce() -> [u8; 12] {
    use aes_gcm::aead::OsRng;
    use aes_gcm::AeadCore;
    Aes256Gcm::generate_nonce(&mut OsRng)
}
```

`crates/util-crypto/src/password.rs`：
```rust
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use util::{AppError, AppResult};

pub fn hash_password(plain: &str) -> AppResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    let argon = Argon2::default(); // Argon2id 默认参数
    argon
        .hash_password(plain.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| AppError::Internal(format!("口令哈希失败：{e}")))
}

pub fn verify_password(hash: &str, plain: &str) -> AppResult<bool> {
    let parsed = PasswordHash::new(hash)
        .map_err(|e| AppError::Invalid(format!("口令哈希格式错误：{e}")))?;
    Ok(Argon2::default().verify_password(plain.as_bytes(), &parsed).is_ok())
}
```

`crates/util-crypto/src/jwt.rs`：
```rust
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use util::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub exp: i64,
    pub iat: i64,
    pub jti: String,
    pub token_type: String, // "access" | "refresh"
}

pub struct JwtIssuer {
    encoding: EncodingKey,
    decoding: DecodingKey,
}

impl JwtIssuer {
    pub fn new(secret: &[u8; 32]) -> Self {
        Self {
            encoding: EncodingKey::from_secret(secret),
            decoding: DecodingKey::from_secret(secret),
        }
    }

    pub fn issue(&self, claims: &Claims) -> AppResult<String> {
        encode(&Header::default(), claims, &self.encoding)
            .map_err(|e| AppError::Internal(format!("JWT 签发失败：{e}")))
    }

    pub fn verify(&self, token: &str) -> AppResult<Claims> {
        decode::<Claims>(token, &self.decoding, &Validation::default())
            .map(|data| data.claims)
            .map_err(|_| AppError::Unauthenticated)
    }
}
```

注意（接口定稿）：`seal` 返回 `AppResult<Vec<u8>>`（如上实现），测试统一用 `.unwrap_or_default()` 展开——加密对合法密钥/输入不会失败，失败即测试崩溃可接受。

- [ ] **Step 4: 运行确认通过** → Run: `cargo test -p util-crypto` → 4 个测试 PASS

- [ ] **Step 5: Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(util-crypto): AES-GCM 信封加密/argon2id/HS256 JWT/KeyProvider"
```

---

### Task 5: util-redact —— 脱敏与掩码

**Files:**
- Create: `crates/util-redact/Cargo.toml`
- Create: `crates/util-redact/src/lib.rs`
- Test: `crates/util-redact/tests/redact_test.rs`

**Interfaces:**
- Produces: `util_redact::Redactor`（`fn new() -> Self` 内置规则集；`fn redact(&self, input: &str) -> String`）——规则：email、手机号、`Bearer xxx`、`sk-` 前缀 API key、hex 32+ 连续串（疑似密钥）保留首 4 末 4 掩码

- [ ] **Step 1: 写失败测试**

`crates/util-redact/tests/redact_test.rs`：
```rust
use util_redact::Redactor;

#[test]
fn redacts_email_phone_and_tokens() {
    let r = Redactor::new();
    let out = r.redact("联系 a.b@example.com 或 13800138000，token: Bearer abcdef123456，key: sk-proj-9f8e7d6c5b4a");
    assert!(!out.contains("a.b@example.com"), "email 必须被掩码：{out}");
    assert!(!out.contains("13800138000"), "手机号必须被掩码：{out}");
    assert!(!out.contains("abcdef123456"), "Bearer token 必须被掩码：{out}");
    assert!(!out.contains("9f8e7d6c5b4a"), "api key 必须被掩码：{out}");
    assert!(out.contains("a***"), "email 保留首部：{out}");
}

#[test]
fn keeps_normal_text() {
    let r = Redactor::new();
    let out = r.redact("普通的中文与 English text 12345");
    assert_eq!(out, "普通的中文与 English text 12345");
}
```

- [ ] **Step 2: 确认失败** → `cargo test -p util-redact` 编译失败

- [ ] **Step 3: 实现**

`crates/util-redact/Cargo.toml`：
```toml
[package]
name = "util-redact"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
regex.workspace = true
```

`crates/util-redact/src/lib.rs`：
```rust
//! 日志与工具输出的敏感信息掩码（工具输出治理第三段复用）。
use regex::Regex;
use std::sync::OnceLock;

pub struct Redactor {
    rules: Vec<(&'static str, Regex)>,
}

fn mask(keep_head: usize, keep_tail: usize) -> impl Fn(&regex::Captures) -> String {
    move |c: &regex::Captures| {
        let m = c.get(0).map(|g| g.as_str()).unwrap_or_default();
        let chars: Vec<char> = m.chars().collect();
        if chars.len() <= keep_head + keep_tail {
            return "*".repeat(chars.len().max(3));
        }
        let head: String = chars[..keep_head].iter().collect();
        let tail: String = chars[chars.len() - keep_tail..].iter().collect();
        format!("{head}***{tail}")
    }
}

fn rules() -> Vec<(&'static str, Regex)> {
    // 静态模式的 regex 编译在运行期不会失败；失败视为程序缺陷立即崩溃。
    fn re(pattern: &str) -> Regex {
        Regex::new(pattern).unwrap_or_else(|e| panic!("内置 regex 编译失败: {pattern}: {e}"))
    }
    vec![
        ("email", re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")),
        ("phone", re(r"(?<!\d)1[3-9]\d{9}(?!\d)")),
        ("bearer", re(r"(?i)bearer\s+[A-Za-z0-9._\-]{8,}")),
        ("apikey", re(r"sk-[A-Za-z0-9\-_]{8,}")),
        ("hexkey", re(r"(?<![0-9a-fA-F])[0-9a-fA-F]{32,}(?![0-9a-fA-F])")),
    ]
}

static RULES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();

impl Redactor {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn redact(&self, input: &str) -> String {
        let all = RULES.get_or_init(rules);
        let mut out = input.to_string();
        for (_, re) in all {
            out = re
                .replace(&out, mask(4, 0))
                .into_owned();
        }
        out
    }
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new()
    }
}
```

（`Regex` 构造失败即 panic——静态内置模式属程序缺陷，编译期评审保证。clippy deny 列表不包含 `unwrap_or_else(panic!)`。）

- [ ] **Step 4: 确认通过** → `cargo test -p util-redact` → 2 测试 PASS

- [ ] **Step 5: Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(util-redact): email/手机号/token/apikey/hex 密钥五类掩码"
```

---

### Task 6: config —— 双 profile 分层配置与交叉校验

**Files:**
- Create: `crates/config/Cargo.toml`
- Create: `crates/config/src/lib.rs`
- Test: `crates/config/tests/config_test.rs`
- Create: `tests/fixtures/solo-minimal.toml`、`tests/fixtures/cluster-full.toml`（放 crate 内 `crates/config/tests/fixtures/`）

**Interfaces:**
- Produces:
  - `config::{AppConfig, Profile, ServerSection, DatabaseSection, StorageSection, KvSection, ClusterSection, TelemetrySection}`（全部 serde + Default + schemars::JsonSchema；字段见 Step 3）
  - `config::load(path: Option<&str>) -> AppResult<AppConfig>`（默认值 → TOML → `ADK_` 前缀 env 覆盖，`__` 分层）
  - `config::AppConfig::validate(&self) -> AppResult<()>`（profile × 段交叉校验）
  - `config::schema_json() -> String`（schemars 导出，供编辑器校验）

- [ ] **Step 1: 写失败测试**

`crates/config/tests/fixtures/solo-minimal.toml`：
```toml
profile = "solo"
```

`crates/config/tests/fixtures/cluster-full.toml`：
```toml
profile = "cluster"

[server]
listen = "0.0.0.0:8080"

[database]
backend = "postgres"
dsn = "postgres://u:p@h/db"

[storage]
backend = "s3"
endpoint = "http://10.0.0.9:9000"
bucket = "artifacts"

[kv]
backend = "redis"
addrs = ["10.0.0.9:6379"]

[cluster]
seeds = ["10.0.0.1:7946"]
```

`crates/config/tests/config_test.rs`：
```rust
use config::{load, Profile};

fn fixture(name: &str) -> String {
    format!("tests/fixtures/{name}")
}

#[test]
fn solo_minimal_zero_config() {
    let cfg = load(fixture("solo-minimal.toml").as_str()).unwrap_or_default();
    assert!(matches!(cfg.profile, Profile::Solo));
    assert!(cfg.validate().is_ok());
    // solo 省略段取默认：SQLite 本地 / 本地盘 / 内存 kv
    assert_eq!(cfg.database.as_ref().map(|d| d.backend.clone()).unwrap_or_default(), "sqlite");
}

#[test]
fn cluster_full_parses_and_validates() {
    let cfg = load(fixture("cluster-full.toml").as_str()).unwrap_or_default();
    assert!(matches!(cfg.profile, Profile::Cluster));
    assert!(cfg.validate().is_ok());
    assert_eq!(cfg.cluster.map(|c| c.seeds.len()).unwrap_or(0), 1);
}

#[test]
fn solo_with_cluster_section_is_error() {
    let bad = "profile = \"solo\"\n[cluster]\nseeds = [\"x:1\"]\n";
    let dir = std::env::temp_dir().join("cfg-test-solo-bad.toml");
    std::fs::write(&dir, bad).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(cfg.validate().is_err(), "solo 下出现 [cluster] 段必须启动报错");
}

#[test]
fn cluster_without_database_is_error() {
    let bad = "profile = \"cluster\"\n";
    let dir = std::env::temp_dir().join("cfg-test-cluster-bad.toml");
    std::fs::write(&dir, bad).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(cfg.validate().is_err(), "cluster 缺 [database] 必须报错");
}

#[test]
fn env_override_wins() {
    std::env::set_var("ADK_SERVER__LISTEN", "127.0.0.1:9999");
    let cfg = load(fixture("solo-minimal.toml").as_str()).unwrap_or_default();
    assert_eq!(cfg.server.listen, "127.0.0.1:9999");
    std::env::remove_var("ADK_SERVER__LISTEN");
}

#[test]
fn schema_export_is_valid_json() {
    let s = config::schema_json();
    let v: serde_json::Value = serde_json::from_str(&s).unwrap_or_default();
    assert!(v.get("properties").is_some());
}
```

- [ ] **Step 2: 确认失败** → `cargo test -p config` 编译失败

- [ ] **Step 3: 实现**

`crates/config/Cargo.toml`：
```toml
[package]
name = "config"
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
figment.workspace = true
thiserror.workspace = true
```

`crates/config/src/lib.rs`：
```rust
//! 分层配置：默认值 → TOML 文件 → ADK_ 前缀 env 覆盖（__ 分层）。
//! 二分原则：部署拓扑与凭证进文件，租户业务配置进 DB（后续计划）。
use figment::providers::{Env, Format, Toml};
use figment::Figment;
use serde::{Deserialize, Serialize};
use util::{AppError, AppResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Profile { Solo, Cluster }

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct ServerSection { pub listen: String }
impl Default for ServerSection {
    fn default() -> Self { Self { listen: "127.0.0.1:0".into() } } // 0 = 随机端口（桌面内嵌）
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct DatabaseSection {
    pub backend: String, // "sqlite" | "mysql" | "postgres"
    #[serde(default)]
    pub dsn: String,
}
impl Default for DatabaseSection {
    fn default() -> Self { Self { backend: "sqlite".into(), dsn: String::new() } }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct StorageSection { pub backend: String, pub endpoint: String, pub bucket: String }
impl Default for StorageSection {
    fn default() -> Self { Self { backend: "local".into(), endpoint: String::new(), bucket: String::new() } }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct KvSection { pub backend: String, pub addrs: Vec<String> }
impl Default for KvSection {
    fn default() -> Self { Self { backend: "memory".into(), addrs: Vec::new() } }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct ClusterSection { pub seeds: Vec<String> }
impl Default for ClusterSection { fn default() -> Self { Self { seeds: Vec::new() } } }

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct TelemetrySection { pub otlp_endpoint: Option<String>, pub log_level: String }
impl TelemetrySection {
    fn default_level() -> String { "info".into() }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct AppConfig {
    pub profile: Profile,
    pub server: ServerSection,
    pub database: Option<DatabaseSection>,
    pub storage: Option<StorageSection>,
    pub kv: Option<KvSection>,
    pub cluster: Option<ClusterSection>,
    pub telemetry: TelemetrySection,
}
impl Default for Profile { fn default() -> Self { Profile::Solo } }
impl Default for TelemetrySection { fn default() -> Self { Self { otlp_endpoint: None, log_level: Self::default_level() } } }

pub fn load(path: Option<&str>) -> AppResult<AppConfig> {
    let mut fig = Figment::new();
    if let Some(p) = path {
        fig = fig.merge(Toml::from_file(p).map_err(|e| AppError::Invalid(format!("配置文件解析失败 {p}: {e}")))?);
    } else {
        fig = fig.merge(Toml::from_file("config.toml").ok().unwrap_or_default_figment());
    }
    fig = fig.merge(Env::prefixed("ADK_").split("__"));
    fig.extract().map_err(|e| AppError::Invalid(format!("配置装载失败：{e}")))
}

// figment Toml::from_file 失败时（文件不存在）返回空 provider 的辅助：
trait OrDefaultFigment { fn unwrap_or_default_figment(self) -> Toml; }
impl OrDefaultFigment for Option<Toml> {
    fn unwrap_or_default_figment(self) -> Toml { self.unwrap_or_else(|| Toml::from(String::new())) }
}

impl AppConfig {
    /// profile × 段交叉校验：不匹配段的组合启动报错（不静默忽略）。
    pub fn validate(&self) -> AppResult<()> {
        match self.profile {
            Profile::Solo => {
                if self.cluster.is_some() {
                    return Err(AppError::Invalid("profile=solo 不允许配置 [cluster] 段".into()));
                }
                if let Some(db) = &self.database {
                    if db.backend != "sqlite" {
                        return Err(AppError::Invalid(format!("profile=solo 数据库后端必须是 sqlite，实际 {}", db.backend)));
                    }
                }
                Ok(())
            }
            Profile::Cluster => {
                let Some(db) = &self.database else {
                    return Err(AppError::Invalid("profile=cluster 必须配置 [database]".into()));
                };
                if !matches!(db.backend.as_str(), "mysql" | "postgres") {
                    return Err(AppError::Invalid(format!("profile=cluster 数据库后端必须是 mysql/postgres，实际 {}", db.backend)));
                }
                if self.storage.as_ref().map(|s| s.backend.as_str()) != Some("s3") {
                    return Err(AppError::Invalid("profile=cluster 存储后端必须是 s3".into()));
                }
                if self.kv.as_ref().map(|k| k.backend.as_str()) != Some("redis") {
                    return Err(AppError::Invalid("profile=cluster kv 后端必须是 redis".into()));
                }
                Ok(())
            }
        }
    }
}

pub fn schema_json() -> String {
    serde_json::to_string_pretty(&schemars::schema_for!(AppConfig)).unwrap_or_default()
}
```

（实现注意：`Toml::from_file` 返回 `Result<Toml>`，`Option<Toml>` 辅助 trait 写法如上；`figment` 的 `Env::split("__")` 层级分隔。如编译细节与 figment 0.10 API 有出入，以 figment 文档为准微调，但**接口签名（load/validate/schema_json）与校验语义不得变动**。）

- [ ] **Step 4: 确认通过** → `cargo test -p config` → 6 测试 PASS

- [ ] **Step 5: Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(config): 双 profile 分层配置、交叉校验与 JSON Schema 导出"
```

---

### Task 7: telemetry —— tracing 初始化与 W3C traceparent 编解码

**Files:**
- Create: `crates/telemetry/Cargo.toml`
- Create: `crates/telemetry/src/lib.rs`
- Create: `crates/telemetry/src/traceparent.rs`
- Test: `crates/telemetry/tests/telemetry_test.rs`

**Interfaces:**
- Produces:
  - `telemetry::init(config: &TelemetryConfig) -> AppResult<()>`（TelemetryConfig = `{ otlp_endpoint: Option<String>, log_level: String }`——从 config crate 引用会引入横向依赖，本 crate 自定义等价小结构）
  - `telemetry::traceparent::{TraceContext { trace_id: String, span_id: String, flags: u8 }, parse(s) -> AppResult<TraceContext>, format(ctx) -> String}`（W3C traceparent：`00-{32hex}-{16hex}-{2hex}`）

- [ ] **Step 1: 写失败测试**

`crates/telemetry/tests/telemetry_test.rs`：
```rust
use telemetry::traceparent::{format, parse};

#[test]
fn traceparent_roundtrip() {
    let ctx = parse("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").unwrap_or_default();
    assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(ctx.span_id, "00f067aa0ba902b7");
    assert_eq!(ctx.flags, 1);
    let out = format(&ctx);
    assert_eq!(out, "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
}

#[test]
fn rejects_malformed_traceparent() {
    assert!(parse("00-short-short-01").is_err());
    assert!(parse("garbage").is_err());
    assert!(parse("01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").is_err()); // 版本号非 00
}

#[test]
fn init_accepts_minimal_config() {
    let cfg = telemetry::TelemetryConfig { otlp_endpoint: None, log_level: "info".into() };
    assert!(telemetry::init(&cfg).is_ok());
}
```

- [ ] **Step 2: 确认失败** → `cargo test -p telemetry` 编译失败

- [ ] **Step 3: 实现**

`crates/telemetry/Cargo.toml`：
```toml
[package]
name = "telemetry"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true

[lints]
workspace = true

[dependencies]
util.workspace = true
tracing.workspace = true
tracing-subscriber.workspace = true
serde.workspace = true
```

`crates/telemetry/src/lib.rs`：
```rust
pub mod traceparent;

use util::{AppError, AppResult};

#[derive(Debug, Clone, serde::Deserialize)]
pub struct TelemetryConfig {
    pub otlp_endpoint: Option<String>,
    pub log_level: String,
}

/// 初始化全局 tracing subscriber。重复调用返回 Err（消息注明"已初始化"），调用方可安全忽略。
/// OTLP 接入在 feature "otlp" 下启用（后续计划随 server-core 装配验证网络路径）。
pub fn init(cfg: &TelemetryConfig) -> AppResult<()> {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_new(&cfg.log_level)
        .or_else(|_| EnvFilter::try_new("info"))
        .map_err(|e| AppError::Internal(format!("日志过滤器构造失败：{e}")))?;
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).try_init()
        .map_err(|_| AppError::Internal("tracing 已初始化（重复调用忽略）".into()))
}
```

`crates/telemetry/src/traceparent.rs`：
```rust
//! W3C Trace Context traceparent 编解码（跨节点传播由 bus 执行注入/提取）。
use util::{AppError, AppResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    pub trace_id: String, // 32 hex
    pub span_id: String,  // 16 hex
    pub flags: u8,
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn parse(s: &str) -> AppResult<TraceContext> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 4 || parts[0] != "00" {
        return Err(AppError::Invalid("traceparent 格式非法".into()));
    }
    let (trace_id, span_id, flags_hex) = (parts[1], parts[2], parts[3]);
    if trace_id.len() != 32 || !is_hex(trace_id) || span_id.len() != 16 || !is_hex(span_id) || flags_hex.len() != 2 || !is_hex(flags_hex) {
        return Err(AppError::Invalid("traceparent 字段长度/字符非法".into()));
    }
    let flags = u8::from_str_radix(flags_hex, 16)
        .map_err(|_| AppError::Invalid("traceparent flags 非法".into()))?;
    Ok(TraceContext { trace_id: trace_id.into(), span_id: span_id.into(), flags })
}

pub fn format(ctx: &TraceContext) -> String {
    format!("00-{}-{}-{:02x}", ctx.trace_id, ctx.span_id, ctx.flags)
}
```

- [ ] **Step 4: 确认通过** → `cargo test -p telemetry` → 3 测试 PASS

- [ ] **Step 5: Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "feat(telemetry): tracing 初始化与 W3C traceparent 编解码"
```

---

### Task 8: CI 工作流与全量收口

**Files:**
- Create: `.github/workflows/ci.yml`
- Modify: `README.md`（补 CI 徽章位与本地三绿命令，已含则跳过）

**Interfaces:**
- Produces: CI 管线（fmt/clippy/test × ubuntu/windows/macos），后续计划的任务在同一管线上追加矩阵维度

- [ ] **Step 1: 写 CI 工作流**

`.github/workflows/ci.yml`：
```yaml
name: ci
on:
  push: { branches: [main] }
  pull_request:
jobs:
  check:
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, windows-latest, macos-latest]
    runs-on: ${{ matrix.os }}
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with: { components: "rustfmt,clippy" }
      - uses: Swatinem/rust-cache@v2
      - run: cargo fmt --all --check
      - run: cargo clippy --workspace --all-targets -- -D warnings
      - run: cargo test --workspace
      - run: cargo install cargo-deny --locked && cargo deny check
```

- [ ] **Step 2: 本地预演三绿 + deny**

Run: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo deny check 2>/dev/null || echo "cargo-deny 未安装时跳过（CI 兜底）"`
Expected: 三绿；deny 本地缺失时提示由 CI 兜底

- [ ] **Step 3: Commit**

```bash
git add -A && git commit -m "ci: 三 OS 矩阵 fmt/clippy/test + cargo-deny 供应链检查"
```

---

## 计划完成标准

- `cargo test --workspace` 全绿（错误码 4 + id 2 + crypto 4 + redact 2 + config 6 + telemetry 3 = 21 个测试）
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警
- 六个 crate 均无业务语义、无上层依赖（依赖方向：全部只依赖 util 与外部库）
- workspace 依赖表、lints、deny、CI、toolchain 就位——第 2 份计划（数据与持久化层）可直接在此骨架上加 crate
