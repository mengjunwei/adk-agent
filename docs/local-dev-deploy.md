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
| `ADK_DATABASE__BACKEND`（`[database] backend`） | `sqlite` | `sqlite` / `mysql` / `postgres` |
| `ADK_DATABASE__DSN`（`[database] dsn`） | 空 → `sqlite://adk-agent.db?mode=rwc`（当前工作目录落 `adk-agent.db`，WAL） | SQLite 文件路径；mysql/postgres 必须显式非空 DSN |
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

## 3. 数据库三后端选型与迁移执行

### 选型

| 后端 | 适用 | DSN 形态 |
|---|---|---|
| `sqlite`（默认档） | 本地开发 / 单机 | `sqlite://<文件路径>?mode=rwc`（写池 max=4、读池独立、WAL、busy_timeout、foreign_keys=ON 由连接层自动施加） |
| `postgres` | 联调 / 集群 | 标准连接串（须显式非空） |
| `mysql` | 联调 / 集群 | 标准连接串（须显式非空） |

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
| `mysql/postgres 后端必须配置非空 dsn` | 切了 backend 但没给 DSN | 补 `[database] dsn`；SQLite 无此要求（空 dsn 落当前目录 `adk-agent.db`） |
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
