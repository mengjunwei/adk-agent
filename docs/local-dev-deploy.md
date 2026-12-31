# 本地开发环境后端启动部署清单

> 部署形态：Windows 本地裸进程 + 脚本；数据库 SQLite 开发默认档；前端 `pnpm dev`（vite dev server）；Tauri 桌面壳不在日常启动范围。
> 本文档面向本地把后端从零跑到服务可用，全部命令在 **main 所在的仓库根目录**执行（Orca 多工作区形态下 main 常驻独立检出，如 `orca workspaces adk-agent/main`——当前工作分支另有检出，部署以 main 检出为准）。

## 1. 入口二进制与启动命令

| 二进制 | 包 | 用途 |
|---|---|---|
| `server` | `bins/server`（包名 `server`） | 无头服务节点：加载配置 → `server_core::serve` → 等待 Ctrl+C / 终止信号优雅关停 |
| `admin-cli` | `bins/admin-cli`（包名 `admin-cli`） | 运维面：bootstrap 引导、迁移、用户/MCP 管理、密钥轮换、集群诊断 |

精确启动命令：

```sh
# 开发编译 + 启动（默认 feature 即含 SQLite 主路径；server 默认 profile = solo）
cargo run -p server

# 指定配置文件 / profile 覆盖
cargo run -p server -- --config config.toml
cargo run -p server -- --profile solo        # 或 cluster（未编 cluster feature 时会给出更早指引）

# release 编译（性能压测 / 长驻）
cargo build -p server --release
target/release/server --config config.toml

# 运维面（首次引导 / 独立迁移见 §4）
cargo run -p admin-cli -- bootstrap --username <管理员名> --password <口令>
cargo run -p admin-cli -- migrate
```

无需 `--features`：server 的默认 feature 已含 SQLite 主路径；`cluster` profile 需要对应 feature（未编时启动给出指引），日常本地开发用 solo 即可。

## 2. 配置与 .env 样例（必填 / 可选 / 默认值）

配置装载顺序（`config::load`，Figment）：**内置默认 → TOML 文件 → `ADK_` 前缀环境变量覆盖（`__` 分层）**。

本仓没有 `.env` 加载器——环境变量直接设置（或写进 `config.toml`，二者等价）。solo profile 下缺省段自动取默认（SQLite 本地 / 本地盘存储 / 内存 kv）。

### 必填

| 变量 | 说明 | 样例 |
|---|---|---|
| `ADK_MASTER_KEY` | 32 字节主密钥（hex 64 字符）：JWT 签名 + provider api_key 信封加密共用；缺省/非法 hex 启动即败 | `ADK_MASTER_KEY=0102...（64 位 hex，重复 16 字节 0102 即可开发用）` |

### 可选（含默认值）

| 变量 / config.toml 键 | 默认值 | 说明 |
|---|---|---|
| `ADK_SERVER__LISTEN`（`[server] listen`） | `127.0.0.1:0` | REST + SSE 监听地址；`0` = 随机端口（桌面内嵌用），**本地开发显式设固定端口**（如 `127.0.0.1:8080`，与前端代理默认目标对齐） |
| `ADK_DATABASE__BACKEND`（`[database] backend`） | `sqlite` | `sqlite` / `postgres`（MySQL 支持已下线，配 `mysql` 启动即报「已下线」） |
| `ADK_DATABASE__DSN`（`[database] dsn`） | 空 → `sqlite://adk-agent.db?mode=rwc`（当前工作目录落 `adk-agent.db`，WAL） | SQLite 文件路径；postgres 必须显式非空 DSN |
| `ADK_TELEMETRY__LOG_LEVEL`（`[telemetry] log_level`） | `info` | 日志级别 |
| `ADK_TELEMETRY__OTLP_ENDPOINT` | 空（不外发） | OTLP 端点，本地留空 |
| `ADK_STORAGE__*`（`[storage] backend/endpoint/bucket`） | `local` + 空 | 对象存储；solo 默认本地盘 |
| `ADK_STORAGE__ACCESS_KEY_ID` / `ADK_STORAGE__SECRET_ACCESS_KEY`（`[storage] access_key_id/secret_access_key`） | 空 | S3 静态凭据（item 156）：backend=s3 时**强烈建议配置**——缺失时 object_store 走 IMDS 探测 169.254.169.254，无该路由的环境每请求先 10 连超时后整体失败；真 AWS IAM 部署可留空保留 IMDS/环境凭据语义；敏感值建议走 env 不落 toml |
| `ADK_STORAGE__REGION`（`[storage] region`） | `us-east-1` | S3 region 缺省；MinIO/RustFS 自建端点保持默认即可 |
| `ADK_PROFILE` | `solo` | 也可 `--profile` 覆盖 |
| `ADK_MEMORY__ENABLED`（`[memory] enabled`） | `false` | 长期记忆域总开关（kill switch 默认关） |
| `ADK_MEMORY__BACKEND`（`[memory] backend`） | `sqlite` | 记忆后端：`sqlite`（单机）/ `postgres`（集群；**cluster 态禁止 sqlite**，启动即拒「集群态须 PG」） |
| `ADK_MEMORY__SQLITE__PATH`（`[memory.sqlite] path`） | `data/adk-memory.db` | SQLite 记忆库文件（独立文件，与业务库双池隔离） |
| `ADK_MEMORY__POSTGRES__DSN`（`[memory.postgres] dsn`） | 空 | PG 记忆库连接串（backend=postgres 必填非空） |

### config.toml 最小样例（本地开发推荐）

```toml
profile = "solo"

[server]
listen = "127.0.0.1:8080"

[database]
backend = "sqlite"
# worktree 本地 data 目录（相对当前检出——不跨工作区共享库文件）
dsn = "sqlite://data/dev-adk.db?mode=rwc"

[telemetry]
log_level = "info"

# 长期记忆域（默认关闭；开启即挂入 Runner 工具面 search_memory/add）
#[memory]
#enabled = true
#backend = "sqlite"                     # sqlite（单机）/ postgres（集群态必选）
#[memory.sqlite]
#path = "data/adk-memory.db"            # 独立 SQLite 文件（与业务库双池隔离）
#[memory.postgres]
#dsn = "postgres://user:pass@db:5432/adk-memory"  # backend=postgres 必填
```

等价环境变量形态（脚本/CI 用）：

```sh
export ADK_MASTER_KEY=<64位hex>
export ADK_SERVER__LISTEN=127.0.0.1:8080
export ADK_DATABASE__BACKEND=sqlite
export ADK_DATABASE__DSN="sqlite://data/dev-adk.db?mode=rwc"
export ADK_TELEMETRY__LOG_LEVEL=info
```

## 3. 数据库两后端选型与迁移执行

### 选型

| 后端 | 适用 | DSN 形态 |
|---|---|---|
| `sqlite`（默认档） | 本地开发 / 单机 | `sqlite://<文件路径>?mode=rwc`（写池 max=4、读池独立、WAL、busy_timeout、foreign_keys=ON 由连接层自动施加） |
| `postgres` | 联调 / 集群 | 标准连接串（须显式非空） |

> MySQL 支持已下线（owner 2026-12-31 裁定）：`[database] backend = "mysql"` 在配置校验即被显式拒绝（仅保留 SQLite/PostgreSQL 两方言）。

### 迁移执行方式：**两条路径并存**

1. **启动时自动执行（主路径，无需手工）**：`server_core::serve` 装配段调用 `db_migration::migrate`，服务每次启动自动把 schema 推到最新（恒建全表，feature 不裁 schema）。**全新库直接 `cargo run -p server` 即完成建表。**
2. **独立命令（显式控制 / 运维窗口）**：

   ```sh
   cargo run -p admin-cli -- migrate
   ```

   与服务读同一份配置（`--config` 可覆盖），适合升级前预演、CI 造库。

迁移为单向追加式（`crates/db-migration/src/m2026121x_*.rs`），不使用 `data/` 下的开发库做验证——测试一律临时库。

## 4. 端口约定

- **REST 与 SSE 同端口同源**：全部 API 走 `[server] listen` 单一端口；会话事件流为 SSE（`GET /api/sessions/{id}/events/stream`），无独立 WS 端口。
- **前端 dev server：vite 5173**（`strictPort`，双栈监听）。`apps/web/vite.config.ts` 已配 `/api` 代理 → `http://127.0.0.1:8080`，可用 `ADK_DEV_API_TARGET` 覆盖目标：

  ```sh
  cd apps/web && pnpm dev          # 5173；/api → 127.0.0.1:8080（即后端默认约定端口）
  ```

- 因此本地约定：**后端 8080 / 前端 dev 5173**，浏览器只访问 5173，跨端口由 vite 代理消化（同源判定探测依赖此代理——无代理时 `/api/*` 会被 SPA fallback 误判为同源可达）。

## 5. 健康检查 / 自检

- 端点：`GET /api/health`（**无鉴权**），启动即挂载。
- 期望响应（200，标准信封 `data` 字段）：

  ```json
  { "code": 0, "message": "ok", "data": { "status": "ok", "version": "0.1.0", "capabilities": ["agent", "auth", "..."] } }
  ```

  `status` 恒 `ok`（进程活着即健康），`capabilities` 上报本节点装配的能力域（agent/auth 恒有；mcp/skill 等随 feature 与配置出现）。
- 自检命令：

  ```sh
  curl http://127.0.0.1:8080/api/health
  ```

  启动日志同时打印实际监听地址（`listen` 为 `:0` 随机端口时以日志为准）。

## 6. 从零到服务可用的最小步骤序列

```sh
# 0) 前置：Rust 工具链（stable）；前端开发另需 Node + pnpm（见 §4）
# 1) 首次编译（编译统一由部署 agent 执行，见 §8——开发 worker 不自行编译）
cargo build -p server -p admin-cli

# 2) 设置主密钥（必填）
set ADK_MASTER_KEY=<64位hex>          # PowerShell: $env:ADK_MASTER_KEY="<64位hex>"

# 3) 首次部署前必跑迁移——bootstrap 不做迁移，全新库直接 bootstrap 会报
#    [5002] DB 错误；「自动迁移」仅对 server 启动成立（serve 链自动执行）
cargo run -p admin-cli -- migrate

# 4) 首次部署引导（幂等可重入：建默认租户 + 内置角色 + 默认团队 + 首管理员，并授予租户管理员/团队管理员身份）
cargo run -p admin-cli -- bootstrap --username admin --password <口令>

# 5) 启动服务
cargo run -p server                   # 读 config.toml 或环境变量；日志打印监听地址

# 6) 健康自检
curl http://127.0.0.1:8080/api/health

# 7)（前端联调）另开终端
cd apps/web && pnpm dev               # 5173，/api 代理 → 8080
```

二次启动：库已迁移、租户已建——跳过步骤 3/4 直接 `cargo run -p server`（bootstrap 幂等可重入，重复执行不产生第二个租户/管理员）。

## 7. 常见启动失败排查

| 症状 | 根因 | 处置 |
|---|---|---|
| `监听失败 127.0.0.1:8080: ...`（进程退出） | 端口被占（上次进程未退 / 其他服务占用） | `netstat -ano \| findstr :8080` 找 PID `taskkill /PID <pid> /F`；或换 `[server] listen` 端口（记得同步前端 `ADK_DEV_API_TARGET`） |
| `环境变量 ADK_MASTER_KEY 未设置` / `不是合法 hex` / `需要 32 字节` | 主密钥缺失或格式错 | 按 §2 设置 64 位 hex（32 字节）；同库数据此前用别的密钥加密过 provider api_key 的话须保持一致（换钥走 `admin-cli key-rotate`） |
| SQLite 报 `database is locked` | 另一进程（别的 server 实例 / admin-cli 长事务）持有同一 `adk-agent.db` 写锁 | 确认只有一个 server 实例；不同用途用不同 DSN 文件；连接层已带 busy_timeout + WAL，偶发锁等待通常自愈 |
| 启动日志 `配置加载失败：配置文件不存在：...` | `--config` 指向的文件不存在 | 核对路径；不带 `--config` 时仅尝试当前目录 `config.toml`（无则纯默认 + env） |
| `postgres 后端必须配置非空 dsn` | 切了 backend 但没给 DSN | 补 `[database] dsn`；SQLite 无此要求（空 dsn 落当前目录 `adk-agent.db`） |
| `数据库后端 mysql 已下线（仅支持 sqlite/postgres）...` | 存量配置仍写 `[database] backend = "mysql"` | 改 `postgres` 并补 `[database] dsn`（MySQL 支持已下线） |
| capabilities 里缺 `mcp`/`skill` 等 | 对应域 kill switch 默认关 | 在 config.toml 开 `[skill] enabled = true` 等相应段（属于功能开关，非故障） |
| 前端 5173 打不开 / 接口 404 | vite 未启动或代理目标不对 | 确认 `pnpm dev` 在跑；`ADK_DEV_API_TARGET` 指向后端实际端口 |

## 8. 执行注意（编译统一归部署 agent）

本机多个 bot/worker 并行工作，编译资源统一调度：

- **所有 cargo 编译与测试**（开发验证编译、测试执行、最终编译）**由部署 agent 统一执行**，开发 worker 不自行跑 `cargo build` / `cargo test`。
- 开发 worker 需要编译/测试验证时，按 orchestration 协议向 `bot:adk-agent 部署` 发请求：注明工作区路径（`D:/code/rust/adk-agent`）、分支、要跑的命令与判定标准；**等待结果期间不得改动该工作区的代码文件**（避免部署 agent 编译到改一半的状态），结果回来后再继续修改或推进。
- 文档/说明类文件（`docs/` 下的 Markdown）不参与编译，可随时编辑。

## 9. 集群形态（cluster profile）：节点环境变量与成员注册（P5）

集群节点须以 `cluster` feature 编译的 server 启动（`cargo run -p server --features cluster -- --config <cluster 配置>`），必设环境变量：

| 变量 | 含义 |
|---|---|
| `ADK_NODE_ID` | 节点数据目录隔离号（u64；P5 起无共识语义——仅用于 `data/node-<ADK_NODE_ID>` 目录隔离，多节点同机部署必设且互异，缺省拒启防身份互踩） |
| `ADK_ADVERTISE_ADDR` | 本节点对外地址（含 scheme，如 `http://10.0.0.1:8080`）——未配置时以 `[server] listen` 兜底（`0.0.0.0` 兜底地址不可路由，生产必配）。该地址随自注册心跳写进 nodes 表，供运维视图/寻址 |
| `ADK_NODE_UUID` / `ADK_DATA_DIR` | 可选：节点 UUID（P5 起的集群唯一节点身份；缺省首启生成 UUIDv7 持久化于数据目录 `node-uuid` 文件）与数据目录（缺省 `./data/node-<ADK_NODE_ID>`） |

**P5 起无 raft、无 gossip（7946 端口不再监听）、无 leader 概念**：成员/活性事实源 = 共享 DB `nodes` 表——节点启动即自注册心跳（每 `[ha].node_sync_interval_secs` 缺省 5s upsert 本节点行，state=active；心跳超 30s 未续的行由任意存活节点置 gone），`ADK_BOOTSTRAP_MEMBERS` 组建回路已随 raft 退役（环境变量不再被读取，设置了也无效果）。

组建/扩容：**节点以共享 DB 配置启动即自注册入集群**，无需任何 bootstrap 步骤；预登记地址（节点进程未起先占位）或手工修复用 admin-cli（与自注册同一注册面，幂等 upsert；成员身份=节点 UUID，见数据目录 `node-uuid` 文件）：

```sh
# 成员预注册（一次多个或逐个皆可；节点起来后心跳自动接管刷新）
cargo run -p admin-cli -- cluster init --config config.toml \
  --member <节点1UUID>=http://10.0.0.1:8080 --member <节点2UUID>=http://10.0.0.2:8080

# 单成员加入 / 状态视图 / 退网
cargo run -p admin-cli -- cluster join --config config.toml --member <节点UUID>=http://10.0.0.2:8080
cargo run -p admin-cli -- cluster status --config config.toml
cargo run -p admin-cli -- cluster leave --config config.toml --node <节点3UUID>
```

`cluster status` 输出成员表状态视图（`initialized` + members 数组：node_id/addr/state/alive/心跳时距）——P5 起成员表即集群状态（无 leader 字段）。存量部署升级：旧节点本地 `raft.db` 直接废弃不迁移（成员以共享 DB 为准）；旧配置 toml 中的 `[cluster] seeds` 段被忽略（chitchat 已退役），可留可删。

部署硬前提（代码注释之外在此登记）：`/internal/*` 内部端点已全部退役（无 ACL 面）；节点间时钟偏差须远小于租约 TTL（NTP/chrony 数秒内）；集群共享存储为 PG + Redis + S3；节点间只需业务端口互通（无 gossip 端口、无 raft RPC 端口）。

## 10. 开发效率基线（item176）：profile 分层 / rust-lld / 迭代纪律 / 并行度墙

2026-12-28 落地（案A/B/C/D，分支 `mengjunwei1/feat-dev-velocity`）。本机口径：AMD 8945HX 16C32T / RAM 32G / **pagefile 仅 7.7G**（多 bot 并行的真实约束），同窗口对照组实测：

### 10.1 已入库配置与实测

| 配置 | 内容 | 实测（同窗口 cargo 默认基线对照） |
|---|---|---|
| 根 Cargo.toml `[profile.dev]` | `debug = 1`（line tables only）+ `split-debuginfo = "packed"`（工作区面）；`[profile.dev.package."*"]` `debug = false`（依赖面） | target 磁盘 16G→**5.7G（-64%）**（独立评审 build 面全量 target 复测；作者落地复测 4.9~5.3G 同量级散布，build/test 面与窗口差异所致）；冷构建 141s→**107s（-24%）**；test 编译默认 -j32 从 rustc-LLVM OOM 变 **EXIT=0（94s）**。作用域注记：dev 档随根 manifest **全局生效——CI 的 dev 档 test 编译同样适用**（无「CI 保持默认」豁免），release 档才是真默认 |
| `.cargo/config.toml` | Windows MSVC 链接器 = `rust-lld`（rustup 工具链自带，零安装） | edit→`build -p server` 12.6s→**5.6s**；edit→`build --workspace`（全量 run-ready，含桌面/管理端重链）29s→**10s**；全仓兼容（含 tauri/aws-lc-sys）冷构建 EXIT=0。回退=删本文件（target 整目录失效重编一次）。**作用域披露**：linker 键对该 target 的**全部 profile** 生效——CI 矩阵 windows 腿（check 的 fmt/clippy/test 与 desktop-compile）与 Windows 本地 **release** 构建同样切至 rust-lld（随工具链自带，无可用性风险；Linux/macOS 腿 target 不匹配不受影响） |
| 与镜像的一处实测偏差 | 镜像依赖面另有 `opt-level = 1`；本仓实测其 LLVM 代码生成 **+38~45s 冷构建**（141→142~146s，抵消全部 debuginfo 收益且与数值目标互斥），故不加——dev 依赖保持 opt0（与既有开发运行态一致）。需要 dev 运行更快时改回一行即可（代价见 Cargo.toml 注释） | 冷构建 146s→**107s** |

调试口径变化：dev 面调试器**无变量值**（行号/回栈保留）；需全量变量时临时 `CARGO_PROFILE_DEV_DEBUG=2` 重编（env 覆盖，零改仓）。

### 10.2 迭代 loop 单一模式纪律（D3 根因与规避）

`-p <crate>` 用包级 feature 解析、`--workspace` 用全 workspace feature 统一化——**两套互不相通的编译单元空间**，首次交替 = 依赖子树按另一套 feature 变体近全量重编（实测且与 profile 无关：`build -p server` 首触 **76s/204 单元** ≈ 冷构建 55%；`check -p http-api` 首触 **38s/160 单元**；`cargo tree -e features` 两视角溯源树可证结构差异）。cargo 无配置可消除（feature 解析语义面，1.100 无 unification 开关）。

**纪律：开发 loop 全程固定一种模式，勿交替**——

- 快反馈：`cargo check --workspace`（改 util 等底层也是稳态 4~6s）；
- 要跑起来：`cargo build -p server`；
- 全量 run-ready（含桌面壳/管理端重链）才 `cargo build --workspace`。

新检出/清缓存后首触任一 `-p` 必然一次性 churn，属已知税，勿误判为代码回归。

### 10.3 并行度墙（D1/D2）：test/clippy 门固定 `-j 8`，禁用 `-j16`

- 本机 pagefile 仅 7.7G：基线（全量 debuginfo）`cargo test --workspace` 编译默认 -j32 = **rustc-LLVM OOM**；**-j16 = os error 1455（页面文件溢出）且腐蚀缓存**（见 10.4）。
- profile 分层落地后**默认 -j 已可跑**（复测 94s EXIT=0）；**门禁仍固定 `-j 8`**——多 bot 满载窗口的稳态口径（另一 bot 编译叠加时余量仍在）。门禁脚本 -j6→-j8 由 DevOps 同步修改。
- cargo 无 profile 级 `jobs` 键（cargo 1.100.1 实证：`[profile.test] jobs` 报 unused manifest key 静默忽略）；`[build] jobs` 是全局开关会拖慢全部构建，**不进 config**，门面固定在文档/命令行层。
- 全量 test 执行面（编译缓存后）@-j8 实测 ~10.5 分钟，230 套件全绿。

### 10.4 E0786 毒缓存处置（D2 后遗排障）

test/clippy 编译半路 1455/OOM 失败后，缓存可能留毒：重跑报 **`E0786 invalid metadata`**（极易误判为代码回归）。处置：`cargo clean -p <报错 crate 列表>` 后降并行度重跑（实测实例：axum/bus/http_api/moka/sea_orm 五 crate 计 5.5G）。**见到 1455 先按毒缓存处理，不要先怀疑代码。**

### 10.5 前端测试池实测负结果（案C 收尾，2026-12-28）

vitest 5.1.2 / node 26 全量实测（80 文件 / 1060 用例）：

| 池形态 | 耗时 | 结果 | 结论 |
|---|---|---|---|
| `forks`（默认，现网） | 50.7s | **全绿** | 维持现状 |
| `vmThreads` | 14.9s（-71%） | **20 文件 / 11 用例红** | 两类结构性失败：① VM 上下文不注入 Node 的 `ReadableStream`——`src/api/client.test.ts` SSE 面全红；② VM 模块解析过不了 pnpm `.pnpm` 符号链/exports——ChatPage 面 `Cannot find module khroma` |
| `forks` + `isolate: false` | 14.5s | **202 用例红** | 跨文件全局状态泄漏实锤（与调研保留意见一致） |

结论：调研案C 的「jsdom 29% 面收益」在本套件上不可达（两种实现形态都过不了全绿硬约束），收益维持零。复审条件：vitest 升级修复 vmThreads 的全局注入与符号链解析短板后，单点重验 `pool: 'vmThreads'`（警示注释已留在 `vite.config.ts` test 块）。
