# CLAUDE.md

本文件为 Claude Code 在本仓库工作提供指引。

多端智能体平台：Rust 模块化单体 workspace（28 crates——item 160 归并 + item 170 期 1/2/3 后：25 lib + 3 bin）+ React 19 SPA，三端（桌面 Tauri 壳 / 浏览器 / Linux 无头节点）同源同协议。架构权威源：`docs/superpowers/specs/2026-11-22-adk-agent-design.md`（总体设计，含 crate 全树与逐 crate 职责）；分期任务清单在 `docs/superpowers/plans/`；本地启动/部署细节与启动失败排查在 `docs/local-dev-deploy.md`。

## 常用命令

### Rust（三绿口径，与 CI 一致）

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -j 8   # 本机门禁口径（item176）：默认 -j 编译可过但多 bot 满载窗口 -j 8 为稳态；CI 保持默认并行
```

- 裸 `cargo build` / `cargo test` 只覆盖 default-members（bins/server + 桌面壳及其依赖树），不是全量——全量验证必须带 `--workspace`。
- 迭代 loop 固定单一模式（`cargo check --workspace` 或 `cargo build -p server`），勿 `-p`↔`--workspace` 交替——两套 feature 单元空间首触互踹近全量重编（~76s）；dev profile 已分层（调试器无变量值，需全量变量临时 `CARGO_PROFILE_DEV_DEBUG=2`）；链接器已切 rust-lld；并行度墙/毒缓存处置/规避法详见 docs/local-dev-deploy.md §10。
- 单 crate / 单测：`cargo test -p http-api`、`cargo test -p http-api skills_route_test`。集成测试在 `crates/*/tests/`，http-api 经 test_support 夹具（临时文件 SQLite + kv-core memory 后端）进程内起 router，无需网络端口。
- cluster feature 不在默认集，其腐化不被上面三绿捕获；验证 cluster 面（CI cluster-feature job 同款；P5 起 consensus crate 已退役，item 160 期 5/8 起 kv-redis 并入 kv-core、cluster 并入 server-core——四 crate 口径 + server-core/cluster 形态）：

```sh
cargo clippy -p http-api -p server-core -p server -p kv-core --features server-core/cluster --all-targets -- -D warnings
cargo test -p http-api -p server-core --features cluster
```

- 依赖许可/告警检查：`cargo deny check`（deny.toml）。

### 前端（apps/web，React 19 + Vite + antd；pnpm workspace 只含 apps/*，根目录无 package.json）

```sh
pnpm --filter web lint            # eslint --max-warnings 0
pnpm --filter web fmt:check       # prettier
pnpm --filter web test -- --run   # vitest 单次；进 apps/web 后裸 pnpm test 是 watch 态
pnpm --filter web build           # tsc -b && vite build
```

### 服务启动（本地开发，细节见 docs/local-dev-deploy.md）

```sh
cargo run -p server -- --config config.toml     # solo profile，监听 127.0.0.1:8080
cargo run -p admin-cli -- migrate               # 独立迁移（bootstrap 自身不做迁移——全新库先 migrate 再 bootstrap）
cargo run -p admin-cli -- bootstrap --username admin --password <口令>   # 首次引导，幂等可重入
cd apps/web && pnpm dev                         # vite 5173，/api 代理 → 127.0.0.1:8080（ADK_DEV_API_TARGET 可覆盖）
```

- `ADK_MASTER_KEY`（64 位 hex）必填，缺失/非法启动即败。配置装载：内置默认 → TOML → `ADK_` 前缀环境变量（`__` 分层）。REST 与 SSE 同端口同源；健康检查 `GET /api/health`（无鉴权）。
- E2E 全功能验证的 server 启动形态：`cargo run -p server -- --config data/flow-test-full.toml`（127.0.0.1:8080；goal/scheduler/subagent/skill/board 等域全开）。该配置与 E2E 库在主检出 `data/` 下，不入库。

### wire 协议类型再生（改 wire DTO 后必做，产物随批入库）

```sh
cargo test -p wire                  # 再生 crates/wire/bindings/（ts-rs export 测试）
cargo run -p wire --bin export_ts   # 直写 apps/web/src/api/types/（前端唯一类型源）
```

## 架构大局

- **模块化单体**（设计 D7）：一个进程装配全部域服务，域间是进程内 trait 调用而非 RPC；集群 = 多个同构无头节点 + 共享存储（kv-redis/chitchat/openraft，全部 cfg(feature = "cluster") 门控）。三端一源：桌面内嵌 server-core（本地 SQLite）、浏览器直连远程、无头节点 ServeDir 托管——全部消费同一 SPA dist 与同一 wire 协议（REST + SSE）。
- **crate 分层**（依赖只能向下）：L0 基础设施（util 错误信封 / config / telemetry）→ L1 数据（db-core 连接与 TenantScope 网关 / db-entities / db-migration / transcript（含 storage 对象存储模块）/ kv-core（trait + memory 后端；redis 后端随 cluster 门控））→ L2 内核（wire / llm / tools / agent / session（含 store 模块——原 session-store，item 170 期 1 并入）等，建在 adk-rust 3.0 框架上）→ L2.5 域（board / goal（含 scheduler 模块）/ subagent / skill / plugin）→ L3 服务端（bus / auth（authn+authz 并列合并，期 7；audit 协议面+实现面并入，item 170 期 3）/ approval（含 sandbox 模块）/ http-api / server-core）→ bins 只组合不写业务。完整树见设计文档 §1.2。
- **bins**：`server` 无头节点（main 只透传配置，装配与生命周期在 `server_core::serve`——启动时自动执行迁移）；`admin-cli` 运维面（bootstrap 引导 / 迁移 / 用户与 MCP 管理 / 密钥轮换 / 集群诊断）。
- **crates/http-api**（axum 唯一入口）：`build_router` 组装全部路由（routes/ 一域一文件）与中间件链（CORS → Origin 白名单 → audit_mw 审计）。响应统一信封 `{code,message,data}`；错误码分段唯一出口在 `util::ErrorCode`（0 成功 / 1000 参数 / 2000 认证 / 3000 权限 / 4000 业务——子段含 4301 模型、4701-4705 组织保护规则 / 5000 数据库 / 6000 上游 / 9000 内部）——新增错误码先在分段表登记。
- **组织权限层（authn/authz/tenant_team）**：权限码 `域:动作` 分菜单类/资源类，三作用域（平台/租户/团队），字面源 `auth::authz::perms::CATALOG`；判定经 GrantsBook（用户+作用域 30s 缓存、epoch 即时失效；实例级 grants viewer/editor 不缓存，撤销即时生效）。**成员行是权限唯一入口，平台管理员对租户/团队资源无隐式旁路**。组织写面在 `auth::authz::tenant_team::TenantTeamService`（默认租户/团队/项目播种、保护规则 4701-4705）。db-core TenantScope 统一注入 tenant_id 与软删过滤——查询勿绕过它手写租户条件。
- **GLOBALVIEW 聚合列表口径**（QA-DEF-P3-GLOBALVIEW）：providers/mcp_servers/skills/projects 等资源域的跨团队聚合列表 = 用户所在团队集 × 行级可见性（TEAM ∨ own ∨ 团队 manage ∨ grant），行内带 teamId 供前端 join；新增聚合端点照此口径实现（范例 `routes/providers.rs`）。
- **SeaORM + 迁移链**：`crates/db-migration` 单向追加式编号迁移（mYYYYMMDD_NNNNNN_*，当前 22 层）；server 启动自动迁移，admin-cli migrate 显式执行。迁移测试一律临时库；PG 方言由 CI db-matrix 容器矩阵覆盖（MySQL 支持已下线：仅 SQLite/PostgreSQL 两方言）。
- **wire 协议**：前后端唯一类型源——REST DTO + SSE 事件枚举（tag snake_case、字段 camelCase）+ `PROTOCOL_VERSION`（SSE 加变体须 bump，当前 v8；纯 REST 域变更不 bump，由反向断言锁定）。契约改动流程：改 wire → 再生两处 TS 产物 → 前端 `api/client.ts` 增方法 → 产物随批提交。
- **feature 门控**：能力域（cluster/skill/board/goal…）走 Cargo feature + 配置 kill switch；未装配域零上报 capabilities，且迁移恒建全表（schema 不随 feature 裁剪）。

## 仓库惯例

- **提交信息**：中文长描述式，前缀 `feat(域)` / `fix(域)` / `refactor(域)` / `chore(域)` / `docs` / `test`，域取 crate 或页面名（web/tenant/llm/approval/wire…）。**禁止任何智能体署名**（Co-Authored-By、Generated with 等）。
- **clippy 工作区强制**（子 crate `[lints] workspace = true` 一行继承）：unwrap_used / expect_used / print_stdout / print_stderr / todo! / unimplemented! / dbg_macro 一律 deny，unsafe_code warn——错误经 `util::AppError` + AppResult 传播，util 是全项目唯一错误出口。
- **依赖版本唯一来源**：根 Cargo.toml `[workspace.dependencies]` 集中声明（内部 path + 外部版本）；新增内部 crate 先注册 path 键再落盘（path 未引用前不解析的既有纪律）。
- **测试**：单元测试随 crate（src 内 `#[cfg(test)]`），协议改动配套 wire 断言（含 PROTOCOL_VERSION unchanged 反向断言）；web 域 DTO 变更须同步前端测试 fixture。
- 本机多 bot 并行开发：cargo 编译/测试由部署 agent 统一调度（docs/local-dev-deploy.md §8）；docs/ 下 Markdown 可随时编辑。

## 禁区

- **data/**（整体 gitignore，按检出独立）：库文件（adk.db、adk-runs.db、adk-schedules.db、e2e-*）与 master.key 等本地件**禁用禁删**——迁移/测试/手工验证一律不得指向它们（测试用临时库）；`flow-test-full.toml` 是 E2E 启动配置（见上）。
- **adk-agent.db**（仓库根，solo 零配置默认落盘）：冒烟产物，禁用禁删。
- **.zcode/ 与 _cargo_msvc.bat**：未跟踪的本地件（本地工具脚本 / Windows 编译辅助），勿动勿入库。
- **apps/desktop/src-tauri/gen/**：tauri-build 运行期生成物，不入库。
