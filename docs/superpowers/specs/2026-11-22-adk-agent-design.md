# adk-agent 总体设计方案

> 日期：2026-11-22
> 状态：定稿（已经多视角对抗性评审收敛，可进入实现计划）
> 定位：全新 Rust 智能体平台（多端智能体会话/工具/安全/权限/模型管理），从零设计，无任何历史包袱与存量约束。

---

## 0. 背景与硬约束

本项目是全新 Workspace，以产品功能需求清单（智能体会话/工具体系/命令安全/组织权限/模型管理等）为蓝本全新设计。硬约束：

1. **界面 Tauri 2**，同一前端支持：桌面 App（Windows/macOS/Linux）、浏览器（B/S 直连服务端）、Linux 服务器形态
2. 参考 **zed**（workspace 工程实践）与 **codex**（协议分层/Agent 内核）的 Rust 最佳实践
3. 数据库统一 ORM，同时支持 **SQLite / MySQL / PostgreSQL**
4. 缓存层 **Redis 及同级替代可插拔**（Valkey/Dragonfly/内存等 RESP 家族 + 本地后端）
5. 存储系统**真正分布式**（对象存储纠删码/多副本，节点共享）
6. **多节点集群部署**（大规模 + 强一致要求）
7. 所有模块拆**子 crate**，按编译目标/部署形态/CPU 架构裁剪
8. 表设计针对**性能优化**（高并发写入、大容量演进、三库可移植）
9. **零重复代码**：函数抽离、类型唯一源、trait 扩展点依赖倒置
10. **零历史包袱**：命名、结构、依赖均为全新设计（`mcp`、`worktree` 等为行业通用术语，属全新实现）
11. V1 范围（用户拍板）：MVP 分层 —— **不做知识库 RAG、不做 IM 通道**（架构预留扩展点）；MCP 为 V1 核心、仅前端管理页后置（详见 D6）

**V1 显式非目标**（防止范围漂移）：i18n 多语言界面与时区偏好设置（服务端全 UTC，前端按浏览器本地时区渲染为默认行为）、租户级配额与限流、平台级 token 计费面板、移动端（iOS/Android）、存量外部系统数据迁移（**不提供**，全新部署）。

## 0.1 已拍板的决策记录

| # | 决策点 | 结论 |
|---|---|---|
| D1 | 前端框架 | **React 19** + Vite SPA（Streamdown/AI Elements/TanStack Virtual 生态独占优势；性能靠 rAF 合帧+虚拟滚动） |
| D2 | API 形态 | **REST+SSE + wire 协议 crate**（Rust 类型 ts-rs/schemars 自动导出 TS，前后端唯一类型源；不引入 GraphQL） |
| D3 | 桌面 App 定位 | **混合双模式**：默认进程内嵌服务（本地 SQLite 可离线）；可切换连接远程集群（纯客户端，不入集群） |
| D4 | 集群规模 | **大规模 + 强一致**：chitchat 发现 + openraft 权威元数据/Leader 选举 + 共享 DB 事务（**P5 修订**：chitchat/openraft 已退役——共享 DB nodes 表自注册心跳 + lease fencing 承担成员/互斥，见蓝图 §5 P5） |
| D5 | 多租户 | **显式 tenant_id 列** + 自研租户作用域网关（兼作分片键） |
| D6 | V1 范围 | MVP 分层：无知识库 RAG、无 IM 通道。MCP 属 V1 核心能力（plugin/skill 域依赖其客户端层），仅**前端管理页面**后置（管理 API 保留，前端页面二期） |
| D7 | 架构方案 | **模块化单体 + 协议内核分层**（见 §1.0；否决微服务/微内核，防止实现向每域一服务漂移） |
| D8 | 智能体内核 | **不自研内核——采用 adk-rust 框架**（crates.io 3.0.0，2026-12-05 拍板）：LLM provider（adk-core::Llm + adk-model 的 OpenAI 兼容/Anthropic 等 12 家）、运行循环（adk-runner：run/steer/interrupt）、工具（adk-core::Tool + adk-tool，含 MCP 客户端 McpToolset）、审批（adk-core ApprovalService/ApprovalStore + tool_confirmation 事件）、上下文压缩（IntraCompaction/CompactionConfig）、plugin/skill（adk-plugin/adk-skill）。自研范围收敛为平台层：数据层三库持久化、租户/权限/认证、HTTP/wire 协议、会话域服务、集群、桌面壳；内核侧只保留薄适配 crate（DB→provider 构造、SessionService 三库实现、ApprovalStore DB 实现、事件→wire SSE 翻译） |
| D9 | 任务编排 | **五组件建立在 adk-rust 3.0.0 内置任务编排面上**（2026-12-05 调研拍板，接入细纲唯一权威：best-practices §12）：goal→DurableRunStore（goals 表不带租约列，续跑认领下沉 adk_runs；记账三层分工 RunBudget 单轮/goals 列跨轮/SpendLedger 管钱；审批 pause 默认档+wait 可配）；scheduler→ScheduleStore（**apalis 永久否决**，CronTrigger 仅限进程内维护任务）；子代理→SubagentHost+SubagentLaunch+SubagentTools（**独立子会话 subagent-{id}**，agent_path 列用途改为 notice 标注+回放过滤）；board→纯自建（框架 blackboard 不适用）。自研收敛四件：durable worker claim 循环（开工前必须 spike）、业务状态机表、SSE/回放映射、MySQL 后端实现（**cluster 以 PG 先行**）。【2026-12-06 用户拍板更新：MySQL 后端**不实现**——与 adk-rust 框架保持一致（框架六后端本就无 MySQL），持久面长期 PG 先行；D9 原登记的"MySQL 二期补齐"作废】。双租约划界：leases/session_assignments=会话在哪个节点，adk_runs lease=哪个 worker 认领 run。kv-core::Queue 降级为无消费者预留 |
| D10 | 组织与权限模型 | **平台→租户→团队三域模型，唯一权威为 A1 spec**（docs/superpowers/specs/2026-12-12-org-rbac-foundation-design.md，2026-12-12 定稿、P1 Task 4.3–4.6 落地）：服务命名 tenant_team（OrgService→TenantTeamService，owner 裁定消除「org」歧义）；权限码 30 条三域种子（命名规范 §4.1 同口径，细则以 A1 spec §3.1 为准）；错误码 4701–4705 语义名（LAST_TENANT_ADMIN/BUILTIN_ROLE_IMMUTABLE/ROLE_IN_USE/LAST_PLATFORM_ADMIN/NOT_TENANT_MEMBER）；users 全局化（去租户列，成员归属经 team_members/team_access）；租户角色+团队角色双 scope（Tenant/Team），内置角色不可变（4702）与在用角色保护（4703） |

## 0.2 选型依据（2026-11-22 查证；实现前须按 crates.io 复核版本）

| 维度 | 选型 | 版本基线 | 理由摘要 |
|---|---|---|---|
| ORM | SeaORM 2.0（底层 sqlx 0.9） | 2.0.4 | 唯一"一码三库"主流 async ORM；迁移按方言分支；热点路径可回落 sqlx 裸 SQL |
| 主键 | UUIDv7（uuid crate，应用层生成） | 1.29 | 时间有序、多节点免协调；IdGenerator trait 可插拔雪花 |
| 对象存储 | object_store trait + RustFS（Apache 2.0） | 0.14.2 / 1.0 | 单机 LocalFileSystem 零依赖起步，集群切 S3 后端；备选 Garage（AGPL 需法务确认） |
| 节点发现 | chitchat（SWIM/Scuttlebutt） | **0.11.0**（crates.io 实查 2026-11-22） | Quickwit 生产验证；秒级收敛；gossip 携带负载 KV |
| 强一致 | openraft | **0.9.24**（0.10 线均为 alpha 预发布，不采用） | Databend 生产验证（0.9 系）；仅 cluster profile 引入；trait 门面隔离 |
| 缓存客户端 | redis-rs（覆盖 Redis/Valkey/Dragonfly） | 活跃 | 官方参与维护；fred 已停更 21 个月仅作备选 |
| 内存缓存 | moka | - | Caffeine 风格并发缓存 |
| 队列 | **V1 不引入 apalis**；周期任务由 Raft Leader 节点 tokio interval 驱动 | - | 周期任务轻量自持。**二期 scheduler 已拍板（2026-12-05）：采用 adk-core::ScheduleStore**（3.0.0 内置：幂等键 schedule:{id}:{fire_time}、advance revision CAS 多副本推进、IANA 时区、错过三策略；adk-session 带六后端实现，锁定源码核实）——apalis 永久否决；kv-core::Queue trait 降级为无消费者预留 |
| Web 框架 | axum | 0.8 | SSE 一流支持；与 tower 生态协同 |
| 桌面壳 | Tauri 2 | stable | 三桌面平台成熟；移动端为非目标 |
| 智能体内核 | **adk-rust 框架**（adk-core/adk-model/adk-runner/adk-agent/adk-tool/adk-session 等） | **3.0.0**（cargo search 实查 2026-12-05） | 用户拍板（D8）：内核不自研。覆盖 LLM provider/运行循环 steer+interrupt/工具+MCP/审批/上下文压缩/plugin/skill；本地镜像 ../adk-rust-mirror 同版，API 以镜像源码为准 |

---

## 1. 总体架构

### 1.0 架构风格声明（D7）

本系统是**模块化单体**：一个进程中装配全部域服务（桌面壳内嵌同一装配），集群 = 多个同构无头节点 + 共享存储。**不是微服务**——域间通信是进程内 trait 调用，不引入 RPC；"子 crate 按目标编译"是编译期裁剪，不是运行期拆分。

### 1.1 三端一源

```
┌───────────────────────────────────────────────────────────────┐
│  同一份 React 19 SPA（零 Tauri API 依赖；isTauri() 仅桌面增强）  │
└──────────────┬──────────────────┬─────────────────┬───────────┘
        ┌──────▼──────┐    ┌──────▼──────┐   ┌─────▼─────────┐
        │ apps/desktop │    │   浏览器     │   │ bins/server   │
        │ Tauri 2 壳    │    │  直连远程    │   │ Linux 无头节点 │
        │ 进程内嵌       │    │  集群节点    │   │ ServeDir 托管  │
        │ server-core   │    │             │   │ 同一 SPA dist  │
        │ 127.0.0.1     │    │             │   │ 集群成员       │
        │ SQLite 本地    │    │             │   │ MySQL/PG 共享  │
        └──────┬──────┘    └──────┬──────┘   └─────┬─────────┘
               │    全部消费同一 wire 协议（REST+SSE）│
               └──────────────┬────────────────────┘
                              ▼
                 server-core（DI 装配 + profile + 生命周期）
                              ▼
     域 crate ←trait 扩展点自注册← 内核 crate ← 基础设施 crate
```

- **桌面混合双模式**：默认内嵌（本地 SQLite、可离线、单用户 token + 127.0.0.1 绑定）；设置页切换"连接远程服务器"后为纯客户端（不注册为集群节点，杜绝关机引发成员抖动）
- **进程内直连**：`ApiClient` trait（InProcessClient 与 HttpClient 两实现，codex 模式）——桌面模式零 IPC 开销、远程模式同一套前端代码。注意与 wire crate（DTO 类型）区分：ApiClient 是传输接口，wire 是协议类型

### 1.2 Workspace crate 树

单一 Cargo workspace（zed 实践）。根 Cargo.toml 集中 `[workspace.dependencies]`（内部 path + 外部版本，`default-features=false` 精确裁剪）与 `[workspace.lints]`（clippy deny 40+ 规则，子 crate `[lints] workspace=true` 一行继承）。crate 名平铺无前缀，命名即架构：`*-core` 纯内核、平台 crate 按 target、bins 只组合不写业务。

```
adk-agent/
├─ apps/
│  ├─ web/              React 19 + Vite SPA（唯一前端产物，桌面/浏览器/服务器共用 dist）
│  └─ desktop/          Tauri 2 桌面壳（内嵌 server-core、托盘/更新/快捷键 isTauri 门控）
├─ bins/
│  ├─ server/           无头集群节点二进制（axum + ServeDir，无 GUI/WebView 依赖）
│  └─ admin-cli/        bootstrap 引导 / 迁移执行 / 用户租户管理 / mcp 配置管理
│                       （add/list/patch/enable/probe/import，直写 DB + 进程内 KeyProvider
│                       加密 env/headers，不依赖服务在线）/ 集群诊断 / 密钥轮换 / 备份校验
├─ crates/
│  ├─ 基础设施层（零业务语义，不依赖任何业务 crate）
│  │  ├─ util           错误码分段信封 + AppResult + 通用工具（全项目唯一错误出口，见 §2.5）
│  │  │                 + id：IdGenerator trait + UUIDv7 默认实现（原 util-id）
│  │  │                 + redact：脱敏与日志掩码，工具输出治理第三段复用（原 util-redact）
│  │  │                 + crypto：AES-256-GCM 信封加密 / JWT 签发校验 / argon2id facade
│  │  │                 + KeyProvider trait（env / KMS / Vault 适配，支持轮换）
│  │  │                 （原 util-crypto；feature "crypto" 门控默认关，加密依赖不进
│  │  │                 util 默认编译面——item 160 期 1 微件归并）
│  │  ├─ config         分层配置（默认值+profile+env 覆盖链）+ JSON Schema 导出（见 §5.5）
│  │  └─ telemetry      tracing/OTLP + trace context 编解码（W3C；跨节点传播由 bus 执行）
│  ├─ 数据与持久化层（统一 ORM）
│  │  ├─ db-core        SeaORM 连接工厂 / 方言探测 / 事务助手 / 读写分离（自研双池路由）
│  │  │                 / TenantScope 查询网关（统一注入 tenant_id 与软删过滤，见 §2.1 规范 4）
│  │  │                 / ShardRouter 预留（L3）；feature: sqlite | mysql | postgres
│  │  │                 （SQLite 写池=1 + busy_timeout）
│  │  ├─ db-entities    SeaORM 实体：UUIDv7 主键、显式 tenant_id、全 FK 级联（含豁免条款）
│  │  ├─ db-migration   sea-orm-migration 编号迁移（按后端分支、编译期嵌入、up/down）
│  │  ├─ transcript     会话事件存储原语：append-only + ordinal 寻址 + 增量游标 + 前缀寻址
│  │  │                 写入路径：大块先落 blob → 再提交 DB 事务（崩溃一致性见 §3.4）
│  │  │                 消费者：agent（运行时事件写入）与 session（回放/级联删除）
│  │  │                 fork 语义归 session，transcript 只提供前缀寻址原语
│  │  │                 + storage 模块（原 storage crate，item 160 期 2 并入）：object_store
│  │  │                 封装：local / s3 按 feature 装配（local 默认开）、key 规范、代理读、GC
│  ├─ 缓存/集群协调层（可插拔）
│  │  ├─ kv-core        Cache / PubSub / Queue 三个 trait + BackendCapability 能力探测
│  │  │                 （互斥不在此层——一律走 lease，消除双轨；
│  │  │                  Queue 为二期 scheduler 域预留，V1 无消费者）
│  │  │                 + memory 后端模块（原 kv-memory crate，item 160 期 2 并入）：
│  │  │                 moka 内存后端（solo / 测试），feature "memory" 默认开
│  │  │                 + redis 后端模块（原 kv-redis crate，item 160 期 5 并入）：
│  │  │                 RESP 家族（Redis/Valkey/Dragonfly 共用 redis-rs）+ 降级回退，
│  │  │                 feature "redis" 不进 default（cluster 装配链开启，solo 面零变化）
│  │  ├─ lease          通用分布式租约：DB CAS + 单调 generation（fencing token）+ 心跳回收
│  │  │                 （solo 下落 SQLite 同样成立；全系统互斥的唯一出口）
│  │  └─ （cluster 已于 item 160 期 8 并入 server-core 的 cluster feature 模块——
│  │     节点自注册心跳 NodeSync：共享 DB nodes 表 upsert + 失联清理；chitchat/
│  │     openraft 已随 P5 退役，单消费方收拢进装配层）
│  ├─ Agent 内核层（平台无关；D8——框架采用 adk-rust 3.0.0，本层自研仅薄适配）
│  │  ├─ wire           对外协议：REST DTO + SSE 事件枚举 + PROTOCOL_VERSION + serde alias
│  │  │                 ts-rs + schemars 导出 TS / JSON Schema（前后端唯一类型源，自研）
│  │  ├─ llm            模型解析与 provider 构造薄适配：ModelSource 三级解析（DB llm_providers/
│  │  │                 llm_models → adk_model::OpenAICompatible / AnthropicConfig 等构造）；
│  │  │                 provider 接口唯一源为 adk-core::Llm（不自研 trait）
│  │  ├─ agent          运行服务薄适配：adk-runner Runner 装配（run/steer/interrupt）
│  │  │                 + adk-core Event → wire SSE 事件翻译 + 经 transcript 持久化
│  │  │                 + 会话互斥（进程内存视图；事实在 session_assignments 表 + 租约）
│  │  ├─ session        会话域（item 170 期 1 起原 session-store crate 并入为内含 store
│  │  │                 模块，合并件定层 L2——agent→session 同层横向先例 agent→tools/llm；
│  │  │                 上游 adk-session「service + stores 同 crate」同形）：
│  │  │                 业务面——配置合并 / 历史回放 / fork 语义 / 级联删除（FK 化）；
│  │  │                 存储面（store 模块）——adk_session SessionService trait 的三库实现
│  │  │                 （SQLite/MySQL/PG，后端为 transcript/session_events；MySQL 无内置后端属自研适配点）
│  │  ├─ tools          工具装配薄适配：adk-core::Tool/Toolset 注册、并发策略、输出治理
│  │  │                 三段管线（压缩→截断→脱敏）/ 审批回调桥（ApprovalStore 注入）
│  │  │                 + builtin 模块（原 builtin-tools crate，item 160 期 3 并入，与上游
│  │  │                 adk-tool/src/builtin 同形）：code 五件套（unified diff + 同文件写锁）/
│  │  │                 shell / screenshot（feature 门控）/ ask_user / env_probe——FunctionTool 实现
│  │  ├─ mcp-client     （已删除自研）MCP 客户端能力 = adk-tool::mcp::McpToolset（rmcp：
│  │  │                 stdio 子进程 + StreamableHTTP + OAuth2），L2 运行时挂载；
│  │  │                 消费方为 tools 与二期 plugin/skill
│  │  ├─ context        （已删除自研）窗口治理 = adk IntraCompactionConfig + runner
│  │  │                 CompactionConfig 装配（server-core 注入，含 token 高水位策略）
│  │  └─ attachments    入站多模态归一化：图片长边降采样、文档抽取转 Markdown，
│  │                    输出映射到 adk-core Part 变体（后端 feature 门控）
│  │                    + artifact 模块（原 artifact crate，item 160 期 6 并入，
│  │                    feature "artifact" 门控）：出站产物上传/归属校验代理读/
│  │                    生命周期回收 + adk-artifact 框架适配桥——附件域入站+出站完整形态
│  ├─ 安全域（平台 crate 按 target 裁剪）
│  │  ├─ approval       三层管线：ShellRule 匹配 → 会话审批策略 → 沙箱调度
│  │  │                 常驻审批规则（工具声明指纹失效、offered-only 复核）
│  │  ├─ approval 内 sandbox 模块（原 sandbox crate，item 160 期 4 并入，feature 门控）：
│  │  │                 策略接口 + cfg(target_os) 薄路由（业务代码零平台分支）
│  │  └─ sandbox-linux / sandbox-windows / sandbox-macos
│  │     （bwrap/landlock+seccomp、凭证 mask、.git 保护 ｜ 受限令牌+per-root ACE+DACL ｜ seatbelt）
│  ├─ 业务域层（经扩展点自注册，零中心清单）
│  │  ├─ auth           认证 + 组织权限并列合并（原 authn/authz 双 crate，item 160 期 7
│  │  │                 并入——对标上游 adk-auth 单 crate；authn/authz 双模块无相互依赖）：
│  │  │                 authn——argon2id + OIDC(feature) + API Token + JWT 短时效 access
│  │  │                 + refresh 轮换（无黑名单，消除 fail-closed）
│  │  │                 authz——组织树 / 角色 / 授权簿 grants / 祖孙闭包继承 / 六步判定
│  │  │                 + 短 TTL 缓存（kv-core 随并入带入）
│  │  │                 audit——审计协议面（AuditRecorder/AuditQueryProvider）+ 实现
│  │  │                 （audit_logs 分区表落库 + 治理审计桥；feature "audit" 门控，
│  │  │                 item 170 期 3 随原 audit crate 并入——上游 adk-auth 内嵌审计
│  │  │                 精确同形，唯一 L 层逆向边 audit→http-api 消灭；http-api 经
│  │  │                 re-export shim 消费 call site 零断）
│  │  └─ mcp            MCP 域服务：L2 装配薄适配（配置映射/命名空间/探活）+ admin 模块
│  │                    管理面（原 mcp-admin crate，item 160 期 4 并入，feature "admin"
│  │                    门控）：mcp_servers 配置 CRUD/加密/失效广播；配置消费走
│  │                    adk-tool McpToolset（初始配置经 admin-cli 导入；前端管理页二期）
│  └─ 装配层
│     ├─ server-core    trait→实现 DI 绑定 / 模块生命周期（见 §5）/ solo/cluster 装配 / 入网退网
│     ├─ http-api       axum REST+SSE：统一信封 / 错误码分段 / 两段式删除 / 上传 / 静态托管
│     │                 / 审计 tower layer / egress 守卫挂载
│     └─ bus            kv PubSub 封装：跨节点 SSE 事件转发（sticky 路由）+ 缓存失效广播
│                       + trace context 注入/提取（bus 依赖 telemetry，W3C 编解码由其提供）
└─ 二期扩展域（trait 扩展点已预留，按域成 crate 插入）：
   multi-agent（子代理树，agent_path 列已预留）· board · goal（含 scheduler 模块，item 160 期 4 并入）· plugin ·
   memory · skill · project（共享工作区）· worktree · a2a · acp ·
   channel-core / channel-weixin · kb + vector-core / vector-qdrant / vector-pgvector
```

**分组 → 四层映射**（依赖铁律按层执行）：

| crate 树分组 | 架构层 | 层内规则 |
|---|---|---|
| 基础设施 | L0 | 不依赖任何上层；层内允许 util←config/telemetry 等单向细依赖 |
| 数据与持久化、缓存/集群协调 | L1（基础设施上层） | transcript→storage（item 160 期 2 起为内含模块）、transcript→lease 允许（同层内单向）；不依赖内核/域 |
| Agent 内核 | L2 | 依赖 L0/L1；内核 crate 间单向（agent→tools/llm/session；session→transcript） |
| 业务域 | L3 | 依赖 L0-L2；**域间禁止横向依赖**（共享抽内核或基础设施） |
| 装配 | L4 | 只被 bins/apps 依赖；依赖全部下层 |

任何 crate 不得依赖 bins/apps；违反分层的 PR 由 CI 断言拦截（§6.4）。

### 1.3 编译裁剪（两级 profile × 能力域 feature × 平台 × 架构）

**（一）基础设施 profile**（选后端，与能力域 feature 正交）：

| profile | 数据库 | 对象存储 | 缓存/PubSub | 集群 |
|---|---|---|---|---|
| **solo**（默认） | SQLite（WAL、写池=1、busy_timeout、读写分离） | LocalFileSystem（`with_fsync(true)`，见 §3.4） | kv-core（memory 后端） | 无（cluster/consensus 不编译） |
| **cluster** | MySQL 8+ / PG 14+（读写分离可选） | S3 后端（RustFS/MinIO/AWS） | kv-core（redis 后端） | chitchat + consensus |

**（二）能力域 feature 组装**（参照 adk-rust 框架的 feature 组织方式）：`bins/server`、`apps/desktop` 与 `server-core` 暴露**每个能力域一个同名 feature**，default = V1 全量；关一个域 = 少编译一组 crate（依赖按 feature 声明，不进依赖图）。域服务经 trait 扩展点注册（inventory 链接期收集，zed 模式），feature 关闭时注册代码不参与编译，主装配零 `cfg` 散布：

| feature（bins/server 上） | 拉入的 crate | 关闭影响 |
|---|---|---|
| `agent`（不可关） | agent/llm/tools（含 builtin 模块）/session（含 store 模块）/wire/transcript + adk-rust 框架依赖（adk-core/adk-model/adk-runner/adk-agent/adk-tool/adk-session，含 McpToolset 与压缩配置） | 对话核心（含会话服务与 MCP 客户端挂载），恒开 |
| `auth`（不可关） | auth（authn/authz 模块）/db-* | 认证与租户隔离基座，恒开 |
| `mcp` | mcp（含 admin 管理面模块） | 无 MCP 管理 API/探测；agent 的 MCP 工具挂载仍在（adk-tool McpToolset 随 `agent` 恒开）；skill 域（已落地）依赖此管理面为**运行时工具供给**（mcp 动态工具不进 allowed-tools 快照，Permissive 兜底）而非 crate feature——adk-skill/adk-plugin 3.0.0 均无 mcp feature（mcp 在 adk-tool），原"feature 图声明 `= ["mcp"]`"表述与锁定源码不符，2026-12-06 偏差留痕更正 |
| `attachments` | attachments（含 artifact 模块） | 无图片/文档归一化与出站产物服务；>64KB 事件外置路径仍在（storage 属基座） |
| `audit` | auth 的 audit 模块（实现面；协议面无条件编译） | 审计 tower layer 无注册者，自动 no-op |
| `sandbox-*` | approval（含 sandbox 模块） | 无沙箱时 shell 执行默认拒绝（Deny-all），需显式审批策略开启 |
| `oidc` | auth/authn 的 SSO 模块 | 仅本地账号登录 |
| 二期域（`scheduler`/`skill`/`plugin`/`board`/…） | 各自 crate | 落地时按同模式追加 feature |

**恒开基座**（不参与能力域裁剪，随 profile 编译）：server-core/http-api/bus/lease/kv-core（含 memory 后端）/telemetry/config/util-*/transcript（含 storage 模块）——transcript 大块写入与 lease 租约互斥是 `agent` 恒开链的传递依赖，transcript 恒开故 storage 模块随之恒开（其 local/s3 后端选择由 profile 决定，与能力域正交）。`bins/admin-cli` 不参与能力域 feature（CLI 按全量编译）：其域相关子命令在目标服务端未编译对应域时给出明确错误指引。

裁剪示例：`cargo build -p server --no-default-features --features agent,auth,sandbox-linux` → 最小对话内核（CI feature 组合测试用同一组合）；`cargo build -p server` → default 全量；`cargo build -p server --features cluster` → 全量集群节点。**apps/desktop 发布产物 = default 全量**（sandbox-* 按 target 自动三选一；桌面为成品 App，不提供编译期裁剪）。前端 SPA 不做编译期裁剪（同一 dist 全功能，入口显隐判定顺序：能力清单为主 → API 404 兜底 → 权限码管可见性，见 §4.1）。

**feature 关闭的连带行为矩阵**（统一策略）：

| 维度 | 策略 |
|---|---|
| 数据库迁移 | **恒建全表**：db-migration 属恒开基座，迁移含全部域表且版本号线性递增——feature 只裁服务实现不裁 schema，保证任意组合的库结构一致、后续开启即用 |
| API 路由 | 域路由经 inventory 注册，feature 关闭 = 编译期不存在；统一回退路由返回 404 + 标准信封（防探测文案） |
| wire 协议面 | **恒定**：DTO/SSE 事件枚举全部照常导出（TS 类型不随 feature 变化） |
| 权限码种子 | perm_items 恒定播种全部码（含 `mcp:manage` 等）；feature 关闭时该码无对应端点 |
| DB 配置 | 域 feature 关闭但 DB 存量配置行存在 → 启动**忽略 + 告警日志**（不报错不加载） |
| admin-cli | 子命令先探测目标服务端能力（health 能力清单）再执行；域未编译时明确报错指引 |

**（三）平台与架构**：
- **数据库 feature 与集群 feature 绑定**（solo=SQLite，cluster=MySQL|PG）。单机 MySQL/PG 场景（§2.4 L1）使用 cluster profile 单节点部署——单成员 Raft + 单节点 gossip 合法且无额外运维，写清楚部署文档即可
- 平台差异收敛为"接口 crate + cfg(target) 路由 crate"
- `default-members = ["bins/server", "apps/desktop"]`；每 crate 带 `test-support` feature（SQLite 测试后端贯通）
- **架构矩阵**：CI 至少覆盖 linux/amd64 + linux/arm64（服务器双架构）；桌面按平台原生架构。Docker 镜像 multi-arch 构建（buildx）。aarch64 风险标注：bwrap/landlock 在 aarch64 可用（landlock 为内核特性与架构无关，bwrap 有 arm64 包），交叉编译工具链用 cross-rs，实现期实测验证
- **部署红线**：solo 的 SQLite 文件严禁多节点共享（NFS/网络盘上 WAL 会损坏）；桌面 App 内嵌模式永远 solo profile
- **对象存储拓扑**（硬约束 5 验收项）：cluster 部署的存储配置必须声明 EC 4+2（RustFS 最小纠删码拓扑）或 3 副本（Garage）；单节点 + S3 后端仅限 POC，生产验收要求 ≥4 存储节点（EC）或 ≥3（副本）

## 2. 数据模型

### 2.1 全库规范（13 条，面向性能与三库可移植性）

1. **主键**：单列代理主键一律 UUIDv7（应用层生成）；纯关联表与 append-only 事实表允许**租户内复合主键**（如 session_events 的 (session_id, ordinal)）。存储：PG `uuid` / MySQL `BINARY(16)` / SQLite `BLOB`，ORM 归一
2. **外键**：业务库内关联列全 FK + ON DELETE（CASCADE 或 RESTRICT）。**豁免条款**（两类）：① 独立协调库白名单表（见 §2.4）的跨库引用不建 FK，引用完整性由应用层校验；② **分区表不建 FK**（MySQL 分区 InnoDB 不支持外键，ERROR 1506），级联删除由应用层执行（session 域删除与 TTL 归档任务负责清理 session_events）
3. **列宽/命名统一**：`*_id` 一律 16 字节二进制
4. **显式 `tenant_id`**：所有业务表（含 session_events）带 tenant_id 列，写入时随上级实体带入；查询经 db-core 的 **TenantScope 查询网关**统一注入（自研 Repository 模式：域 crate 只经网关访问实体，禁止直接 `Entity::find()`，CI clippy 自定义规则强制）。无 tenant_id 的纯关联表（org_unit_members 等）经上级表 join 实现租户过滤，网关封装此路径。**注意**：SeaORM 无全局查询过滤器（QueryFilter 只是逐查询条件 trait，官方 issue 长期未落地），网关为自研组件，工作量已计入
5. 布尔统一 BOOLEAN；枚举统一 SMALLINT + CHECK（三库公共子集，禁 PG 专属语法如 `CHECK ANY(ARRAY)`、部分索引 `WHERE`）
6. 时间统一 timestamptz / UTC，应用层生成（禁 DB 端默认时间函数）
7. JSON 仅用于真正无结构字段；唯一索引禁含 JSON 原串 → digest 列替代
8. **大块外置**：>64KB payload 落对象存储（solo=本地盘），DB 行存 `content_ref + content_digest`（读路径按 digest 校验，兜底 §3.4 的 Windows 残余风险）
9. 热查询索引全覆盖；回放一律增量游标（`ordinal > :cursor`），禁全量拉取
10. **分区**：session_events 按 **session_id** 分区（MySQL `PARTITION BY KEY(session_id)`、PG `PARTITION BY HASH(session_id)`——分区键天然含于复合主键，回放查询 100% 带 session_id 可分区裁剪）；audit_logs 按月 RANGE 分区（**主键改为 (created_at, id)**，跨分区 id 唯一性由 UUIDv7 应用层保证）。TTL 归档为**会话级**（按 sessions.archived_at 触发整会话事件归档）而非自然月切分；audit_logs TTL 默认保留 12 个月，租户可配（0=永久）
11. 迁移：sea-orm-migration 编号 + 按后端分支 + 编译期嵌入 + CI 三库矩阵（DDL 先在 MySQL 实测——审查确认 MySQL 对部分语法最严格）
12. **三库通吃的"至多一个生效行"写法**（nullable-unique）：唯一列存"业务值或 NULL"，NULL 免检三库行为一致。**软删改名场景禁止把时间戳 NULL 塞进唯一键**（多行 NULL 允许会令约束失效）——正确写法见 users 表：软删时 username 原值迁 deleted_username、username 置 NULL
13. **租户内唯一约束必须以 tenant_id 为前导**（如 mcp_servers 的 UNIQUE(tenant_id, slug)）——否则 L3 分片后跨租户撞名且无法路由

### 2.2 核心表

**会话域（性能关键路径）**

```sql
sessions (
  id             uuid PK,                      -- UUIDv7
  tenant_id      uuid NOT NULL,
  owner_user_id  uuid NOT NULL FK→users,
  title          varchar(256),                 -- 应用层物化（截断），列表排序用
  model_id       uuid NULL FK→llm_models,
  settings       jsonb,                        -- 仅会话级覆盖项（思考级别/审批策略/沙箱档）
  source         smallint CHECK (source BETWEEN 1 AND 3),  -- 1 web / 2 desktop / 3 api
  fork_session_id uuid NULL FK→sessions,
  fork_ordinal   bigint NULL,                  -- fork 点（前缀共享零复制）
  last_active_at timestamptz NOT NULL,         -- 物化，列表不碰 events
  created_at / updated_at / archived_at
);
索引：(tenant_id, owner_user_id, last_active_at DESC)

session_events (                                -- transcript 事实源，append-only；分区表（FK 豁免条款②）
  session_id     uuid NOT NULL,                 -- 分区表不建 FK（规范 2 豁免②）；
                                                -- 级联删除由 session 域应用层执行
  tenant_id      uuid NOT NULL,                 -- 冗余列：分片路由与租户过滤（写入随会话带入）
  ordinal        bigint NOT NULL,               -- 会话内单调；写入方持会话租约
  kind           smallint NOT NULL,             -- message/tool_call/tool_result/thinking/usage/
                                                -- checkpoint/model_switched/compacted/artifact/steer/
                                                -- run_started/run_finished/run_error/
                                                -- run_interrupted/approval_requested
                                                -- （其中 13 种与 §4.1 SSE 事件映射表一一对应；checkpoint/model_switched 为服务端内部事件，不经 SSE 下发）
  role           smallint NULL,                 -- 1 user / 2 assistant / 3 system / 4 tool
  agent_path     varchar(128) NOT NULL DEFAULT '',  -- 子代理路径（二期预留，root=''）
  text           text NULL,                     -- ≤64KB 内联
  content_ref    varchar(512) NULL,             -- >64KB 外置对象存储 key
  content_digest binary(32) NULL,
  meta           jsonb NULL,                    -- 工具名/耗时/模型 id 等（可索引字段抽列）
  input_tokens   int NULL, output_tokens int NULL,
  created_at     timestamptz NOT NULL,
  PRIMARY KEY (session_id, ordinal)
);
索引：(tenant_id, session_id, ordinal)  -- 复合主键已覆盖回放；分区见规范 10
-- 回放：WHERE session_id=? AND ordinal>:cursor ORDER BY ordinal
-- 压缩：compacted 事件打 checkpoint，重放遇之即停
-- L3 分片：hash(tenant_id) 定位租户分片；session_events 带 tenant_id 冗余列使路由自包含
```

**身份与权限域**

```sql
tenants (id PK, name, brand_ref varchar NULL /*对象存储引用，禁 data URL 入库*/, created_at)
users (
  id PK, tenant_id,
  username        varchar(64) NULL,          -- 软删时置 NULL（三库通吃唯一，见规范 12）
  deleted_username varchar(64) NULL,        -- 软删时迁入原值
  password_hash, display_name,
  is_admin BOOLEAN, created_at, deleted_at,
  UNIQUE (tenant_id, username)              -- 普通唯一约束，无 WHERE 子句
)
user_identities (id PK, user_id FK CASCADE, provider, external_id, raw jsonb,
  UNIQUE (provider, external_id))           -- 全局小白名单表（认证入口，见 2.4）
api_tokens (id PK, user_id FK CASCADE, name, token_hash binary(32) UNIQUE,
  last_used_at, expires_at, revoked_at)     -- 全局小白名单表（认证入口）
org_units (id PK, tenant_id, parent_id NULL FK, name, is_leaf)
org_unit_members (unit_id FK CASCADE, user_id FK CASCADE, PK(unit_id, user_id))   -- 经上级表租户过滤
roles (id PK, tenant_id, code, UNIQUE (tenant_id, code))
role_permissions (role_id FK CASCADE, perm_code, PK(role_id, perm_code))   -- perm_items 在协调库：FK 豁免①，应用层校验
user_roles (user_id FK CASCADE, role_id FK CASCADE, PK(user_id, role_id))
perm_items (id PK, code UNIQUE, parent_id)  -- 协调库白名单；种子与迁移分离
grants (                                        -- 授权簿
  id PK, tenant_id, subject_type, subject_id,
  resource_type, resource_id,                    -- 统一 uuid（命名资源也发号）
  relation, created_by uuid FK→users(id), created_at,
  UNIQUE (tenant_id, subject_type, subject_id, resource_type, resource_id, relation))
```

**模型域**

```sql
llm_providers (id PK, tenant_id, name, protocol /*1 openai-compatible 2 anthropic*/,
  base_url varchar(512), api_key_enc blob /*AES-GCM*/, key_suffix varchar(8), enabled)
llm_models (id PK, tenant_id, provider_id FK, model_key varchar(128), display_name,
  capabilities jsonb /*上下文窗口/思考/视觉*/,
  default_chat_model_id uuid NULL,               -- 自引用 FK（nullable unique 三库通吃）：
                                                 -- = 本行 id 或 NULL（注意存的是 id，
                                                 -- 非 model_key 字符串）
  UNIQUE (tenant_id, provider_id, model_key),
  UNIQUE (tenant_id, default_chat_model_id),
  FOREIGN KEY (default_chat_model_id) REFERENCES llm_models(id))
```

**工具与安全域**

```sql
mcp_servers (id PK, tenant_id, slug, transport /*1 stdio 2 http*/,
  command varchar(512), args jsonb, env_enc blob, env_mask jsonb,
  base_url varchar(512), headers_enc blob, headers_mask jsonb, enabled,
  UNIQUE (tenant_id, slug))                     -- 租户内唯一（规范 13）
approval_rules (id PK, tenant_id, user_id FK CASCADE,
  scope /*0 user 1 session；二期补无人值守档（映射框架 ApprovalService 的 quorum/delegation/escalation/expiry，approval.rs:1801-1830）*/,
  session_id uuid NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
                      -- 哨兵值而非 NULL（NULL 免检会令唯一约束对 scope=0 整体失效，规范 12）；
                      -- scope=1 时为真实会话 id，应用层校验归属
  tool varchar(64), prefix varchar(512),
  prefix_digest binary(32),                     -- 摘要进唯一索引（禁原串）
  fingerprint varchar(64),                      -- 工具声明指纹（变更即失效）
  enabled, expires_at, created_at,
  UNIQUE (user_id, scope, session_id, tool, prefix_digest))
shell_rules (id PK, tenant_id, priority, pattern, action /*0 deny 1 ask 2 allow*/, enabled)
```

**文件域 / 审计域 / 集群域**

```sql
attachments (id PK, tenant_id, owner_user_id FK CASCADE, session_id uuid NULL FK SET NULL,
  kind /*1 image 2 doc 3 file*/, mime, size bigint, object_key varchar(512),
  digest binary(32), created_at; 索引 (tenant_id, owner_user_id, created_at))
audit_logs (                                     -- 按月 RANGE 分区，主键 (created_at, id)；分区表（FK 豁免②）
  created_at timestamptz NOT NULL,
  id uuid NOT NULL,                              -- UUIDv7，应用层保证全局唯一
  tenant_id, user_id,                            -- 分区表不建 FK；user 归属应用层校验
  operation varchar(64),
  resource_type varchar(32), resource_id uuid NULL, detail jsonb, ip varchar(45),
  PRIMARY KEY (created_at, id);
  索引：(tenant_id, created_at) / (tenant_id, user_id, created_at) / (tenant_id, operation, created_at)
  —— 分区表索引自动含分区键)
nodes (node_id PK, addr, version, capabilities jsonb, state, last_heartbeat_at, joined_at)
session_assignments (session_id PK, node_id, lease_expires_at, generation)
leases (key varchar PK, owner_node_id, generation bigint /*单调 fencing*/, expires_at)
-- 集群域三表：实体定义在 db-entities；cluster profile 下装配进独立协调库（业务库之外），
-- 与业务库的引用（session_assignments.session_id → sessions）走 FK 豁免条款①（规范 2）。
-- solo profile 下"协调库"退化为同一 SQLite 文件内的逻辑表组（无独立库概念），
-- 全局白名单表（perm_items/user_identities/api_tokens）solo 下同样位于同一 SQLite 文件
```

### 2.3 读路径性能预算

| 查询 | 路径 | 手段 |
|---|---|---|
| 会话列表/分页 | sessions 单表 | 覆盖索引，零 events 扫描 |
| 历史回放 | session_events | 增量游标 + 主键序扫描 + 分区裁剪 |
| authz 判定 | grants 单点 | 短 TTL 缓存（kv-core）+ 判定链折叠；缓存 miss 直查 DB |
| 审计检索 | audit_logs | 三组覆盖索引 + 分区裁剪 |

### 2.4 大数据量演进路线

| 层级 | 触发条件 | 手段 | V1 状态 |
|---|---|---|---|
| L0 单机 | <10GB | SQLite（solo profile） | ✅ |
| L1 分区+冷热分离 | 单库 <500GB | cluster profile 单节点起步：session_events 按 session_id 分区、audit_logs 按月分区；会话级 TTL 归档对象存储，查询透明回源 | ✅ V1 实现 |
| L2 读写分离 | 读压测 >70% | db-core 自研双池路由（写主读从） | ✅ 预留接口 |
| L3 水平分片 | 写 >5k TPS 或 >2TB | 按 tenant_id hash 分片 | 🔒 V1 保证可分片性 |
| L4 分析卸载 | OLAP 变重 | Parquet 导出 / 外部分析库，exporter trait | 🔒 二期 |

L3 可分片性保证（表设计已内建）：分片键 = tenant_id（session_events 冗余列使路由自包含）；所有业务 FK 均租户内引用（分片后 FK 闭合）；无跨分片事务（单会话写入落单租户单分片）；`ShardRouter` trait 预留在 db-core。

**全局小表白名单**（不随租户分片，cluster 下进独立协调库）：`perm_items`（种子）、`nodes`/`leases`/`session_assignments`（集群协调）、**`user_identities`/`api_tokens`**（认证入口：查询天然不带租户上下文，hash(tenant_id) 无法路由；表小，独立库代价可忽略）。

### 2.5 错误码分段规范（util crate 契约，第一天定稿）

错误信封（HTTP 与 SSE 通用，ts-rs 导出 TS）：

```rust
struct ErrorEnvelope { code: i32, message: String, detail: Option<Json>, trace_id: String }
```

| 分段 | 区间 | 语义 |
|---|---|---|
| 成功 | 0 | OK |
| 参数 | 1000-1999 | 请求校验失败（1001 通用参数、1002 请求体解析） |
| 认证 | 2000-2999 | 2001 未认证、2002 token 过期、2003 凭证错误（防探测统一文案） |
| 权限 | 3000-3999 | 3001 权限不足、3002 资源不存在（防探测合并） |
| 业务 | 4000-4999 | 会话/run/审批等域错误（每域分配子段：4001-4099 会话、4100-4199 run、4200-4299 审批、4300-4399 模型、4400-4499 MCP、4500-4599 artifact/文件、4600-4699 audit、4700-4799 认证授权细节；未列域按需追加子段并登记于本表） |
| 数据库 | 5000-5999 | 5001 约束冲突、5002 连接失败、5003 迁移版本不符 |
| 网络与上游 | 6000-6999 | 6001 上游网络、6002 LLM 上游（含 provider 子码入 detail）、6003 超时 |
| 内部 | 9000-9999 | 9001 内部错误、9101 沙箱故障、9102 对象存储故障 |

规则：错误码是 **wire 导出类型**的一部分（前端中文映射消费同一定义）；SSE 流内错误用 `run_error` 事件携带同一信封；域 crate 各自的 error 枚举实现 `Into<ErrorEnvelope>`（唯一出口）；未知错误一律 9001 且 message 不透出内部细节。

## 3. 集群与存储

### 3.1 集群分层

> **P5 退役注记（2026-12-27，权威口径以蓝图 §5 P5 落地记录为准）**：本节的
> chitchat 发现层与 openraft 权威层已整体退役——分层收敛为「共享 DB（含 nodes 表
> 自注册心跳）→ lease（fencing）」两层；成员资格=nodes 表（admin-cli 直读直写 +
> 节点自注册心跳），无 sticky 路由（P4 退役）、无 Leader singleton（审计归档随
> 软删退役后 Leader 位零注册，P5 随 raft 一并删除）。下文原设计保留作决策史对照。

```
chitchat（发现层：秒级存活/负载 gossip，脑裂容忍，视图可能过期）
   ↕
openraft（权威层：成员表/Leader 选举/集群配置；Raft log 落节点本地独立 SQLite）
   ↕
共享 DB（业务事实：事务强一致，SKIP LOCKED / 条件更新）
   ↕
lease（fencing 层：DB 单调 generation，一切互斥的最终裁判）
```

- **职责分离**：发现要快要容忍过期；权威要准；业务强一致全走 DB 事务（不经 Raft，避免吞吐瓶颈）
- **成员资格仲裁**：gossip 视图与 Raft 集群配置冲突时，**以 Raft 集群配置为唯一权威**；`change_membership` 只由运维经 admin-cli（走 Raft 提交）触发，gossip 只影响流量调度不改变成员资格
- **会话路由**：sticky by session；SSE 网关节点 ≠ 执行节点时事件经 bus（kv PubSub）转发；节点宕机 → 租约超时回收 → 任一节点接管（transcript 在 DB+对象存储，接管零数据迁移）；**非优雅宕机（无人写中断标记）由接管方取得租约后补写 `run_interrupted` 事件**，保证重放语义完整
- **singleton 驱动**（V1：会话 TTL 归档、审计分区维护、密钥轮换巡检）由 Raft Leader 持有，**tokio interval 驱动**（不引入 apalis/cron 库）；Leader 切换自动漂移
- **双租约划界（2026-12-05 定案，D9）**：`leases`/`session_assignments` 管"会话在哪个节点"（sticky 路由+宕机接管）；`adk_runs` lease（adk DurableRunStore）管"哪个 worker 认领这个 run"（epoch fencing）——两套租约各管其事，goals 等业务表**不带租约列**
- **锁正确性**：互斥一律 leases 表 CAS + generation fencing（规避 Redlock 时钟漂移缺陷）；kv-core 不提供 Lock trait，消除双轨
- **桌面 App**：内嵌模式不入集群；远程模式是纯客户端

### 3.2 consensus 实现风险（显式标注；P5 起整节随 openraft 退役作废）

openraft 的 RaftStorage 无官方 SQLite 参考实现，**为自研组件**：独立 SQLite 文件（与业务库分离）+ `PRAGMA synchronous=FULL` + WAL；实现期须做 log 追加吞吐基准（目标：管理面元数据写入 <1k ops/s 足够，远低于 SQLite 能力）。consensus crate 用自有 trait 门面隔离 openraft 0.9 API，0.10 stable 后再评估迁移。

### 3.3 BackendCapability 能力矩阵（kv-core 启动探测降级）

| 后端 | Cache | PubSub | Queue | 备注 |
|---|---|---|---|---|
| Redis 7.x / Valkey | ✅ | ✅ | ✅（STREAMS） | 能力基线 |
| Dragonfly | ✅ | ✅ | ✅（STREAMS，版本验证） | BSL 许可注意商用审查 |
| Garnet | ✅ | ✅ | ❌（无 STREAMS） | 仅缓存角色；探测到即禁用队列依赖路径 |
| memory 后端（moka，kv-core 内含） | ✅ | ✅（进程内） | ✅（进程内） | solo/测试；跨节点不可见 |
| kv-disk（redb，二期） | ✅ | ❌ | ❌ | 单机离线持久，明确不做共享 |

trait 只允许使用 RESP 家族共同能力子集；启动时探测后端能力并写入节点 capabilities。**bus 只依赖 PubSub**（Garnet 的 PubSub 受支持，bus 不受其影响）；Queue 相关路径（二期 scheduler）在 Garnet 部署下探测到无 STREAMS 即禁用。

### 3.4 大块写入崩溃一致性（storage/transcript 契约）

写入顺序：**① blob 写入对象存储 → ② DB 事务提交引用**。各故障点行为：

- ① 后崩溃：孤儿 blob（无引用）——由 GC 回收
- ② 前崩溃：DB 无引用，会话不完整但不损坏
- 持久性缺口：object_store LocalFileSystem 的 put 是临时文件+rename 原子写，但 **fsync 默认关闭**——solo/桌面装配必须 `with_fsync(true)`；Windows 上目录项 fsync 为 no-op，存在掉电丢 blob 残余风险 → **读路径按 content_digest 校验**，不一致报 9102；损坏事件的发现与修复走 **admin-cli `scan-events` 运营命令**（全量/增量校验 digest、输出损坏清单、支持从对象存储第二副本恢复），不在 schema 内建状态标记
- **GC 两阶段水位线**：只删 `last_modified` 早于安全窗（默认 24h）且无 DB 引用的对象；删除前先标记复查（二次扫描确认仍无引用才物理删）
- cluster 用 S3 后端（读后写一致），风险低于本地盘

## 4. 前端与通信

### 4.1 V1 API 面（wire crate 定稿清单）

REST（统一信封 `{code, message, data}`；**除登录/refresh 外全部 Bearer**——上传与 SSE 亦不例外）：

**SSE 鉴权定稿**：前端不用原生 EventSource（无法携带 Authorization header），一律 **fetch 流式消费 SSE**（ReadableStream + Bearer header）；服务器模式浏览器直连同此方案，token 不入 URL query（与 §4.3 一致）。

**SSE 事件 ↔ 落库 kind 映射**（两套枚举的对应关系，实现必须遵守）：

| SSE 事件（前端消费） | 落库 kind（session_events） | 说明 |
|---|---|---|
| run_started / run_finished | run_started / run_finished | **落库**：接管方据此区分"进行中/已结束" |
| run_error | run_error | 落库；ErrorEnvelope 存 meta |
| run_interrupted（SSE 事件共 13 种） | run_interrupted | 优雅关停写入；**非优雅宕机由接管方取得租约后补写** |
| text_delta / thinking_delta | message / thinking（终态） | 增量不落库，仅终态落库 |
| tool_call_started / tool_call_finished | tool_call / tool_result | 终态落库 |
| approval_requested | approval_requested | 落库：重启后未决审批可恢复 |
| context_usage / context_compacted | usage / compacted | 落库 |
| artifact_created | artifact | 落库（meta 含 object_key/digest） |
| steer_accepted | steer | 落库 |

| 域 | 端点 | 说明 |
|---|---|---|
| 健康 | GET /api/health | 探针（无鉴权）。响应定稿：`{status, version, capabilities: ["agent","auth","mcp","attachments","audit",…]}`——能力名与 feature 名一一对应，类型入 wire 并 ts-rs 导出；无鉴权暴露的仅为此粗粒度能力布尔清单（信息泄露面可接受） |
| 认证 | POST /api/auth/login、/refresh、/logout；GET /api/auth/me | 本地账号；OIDC 回调 feature 门控 |
| 会话 | GET/POST /api/sessions、PATCH/DELETE /api/sessions/{id} | 列表分页/创建/改名配置/两段式删除 |
| 运行 | POST /api/sessions/{id}/run（SSE）、POST .../steer、POST .../cancel | 单活跃 run；steer 打断 |
| 回放 | GET /api/sessions/{id}/events?cursor= | 增量游标 |
| 审批 | POST /api/runs/{id}/approve、POST /api/ask-answer | 反向 REST（带 run 幂等键，处理"run 已结束"竞态→幂等丢弃并回执） |
| 上传 | POST /api/uploads（≤20MB）、GET /api/files/{id} | 归属校验代理读 |
| 模型 | GET/POST/PATCH/DELETE /api/providers、/api/models；POST /api/providers/{id}/probe | 探测模型列表 |
| MCP | GET/POST/PATCH/DELETE /api/mcp-servers；POST .../probe | 管理 API（供 admin-cli 与二期页面，以 `mcp` feature 开启为前提）；**V1 前端无管理页**；初始配置经 admin-cli `mcp import`（JSON/TOML 文件导入，密钥现场加密直写 DB，不依赖服务在线）；桌面 solo 经首访向导可选步骤导入后调内嵌服务此 API；连通性探测 |
| Skill | GET/POST /api/skills、PATCH/DELETE /api/skills/{id}、GET .../{id}/content | 管理 API（以 `skill` feature 开启为前提，权限码 `skill:manage`）；**V1 前端无管理页**（同 MCP 行先例——admin-cli/二期页面消费）；创建/更新即 frontmatter 解析校验（校验失败出参数段错误信封，无独立 probe）；列表 DTO 不带 content 全文（全文走 /content 专用回读） |
| 规则 | GET/POST/DELETE /api/shell-rules、/api/approval-rules | 管理面 |
| 审计 | GET /api/audit-logs | 分页（管理权限） |
| 管理 | GET/POST… /api/org-units、/roles、/users、/tenants、/grants；GET /api/perm-tree（只读） | 管理面 CRUD；权限码见命名规范 |

**V1 SSE 事件枚举**（定稿 13 种；全部 ts-rs 导出）：`run_started`、`run_finished`、`run_error`（含 ErrorEnvelope）、`run_interrupted`（本节点优雅关停或接管方补写的中断通知）、`text_delta`、`thinking_delta`、`tool_call_started`、`tool_call_finished`、`approval_requested`（合并 shell 审批与确认）、`context_usage`、`context_compacted`、`artifact_created`、`steer_accepted`。（子代理活动流/goal 更新/异步用户消息等事件——随二期域扩展。**二期扩展策略（2026-12-05 定案）**：加变体 + `PROTOCOL_VERSION` bump + health capabilities 新能力名 + 前端"未知 type 一律忽略"消费约定；二期变体清单：`GoalUpdated` + `subagent_started/finished/waiting_approval`。）

**权限码命名规范**（perm_items 种子清单遵循，`域:动作` 二段式小写下划线）：V1 管理面至少包含 `session:manage_any`（代管他人会话）、`audit:read`（审计检索）、`org:manage`（组织/角色/用户管理）、`tenant:manage`（租户管理）、`rules:manage`（shell/审批规则管理）、`provider:manage`（模型供应商管理）、`mcp:manage`（MCP server 管理，V1 供 admin-cli/API 消费）；新增码按需追加并登记于迁移（§5.3）。`/api/perm-tree` 为**只读**端点（权限码维护只经迁移，无 POST 写路径）。组织域权限码（平台/租户/团队三域 30 码种子，Task 4.3 落地）**以 A1 spec §3.1 为准**（D10）——本节清单为 V1 通用域最小集，与组织域并行不悖。

**V1 前端页面范围**：登录、会话列表、聊天（流式/审批卡/附件/工具卡）、会话设置、个人设置、模型供应商配置。**管理面页面（组织/角色/用户/租户/授权/审计检索/规则管理/MCP 管理）为二期**——V1 期间这些 API 由 admin-cli 与运维消费；前端对未授权/未启用入口的显隐判定顺序：能力清单（health capabilities）为主 → API 404 兜底 → 权限码管可见性。

### 4.2 通信与渲染

- **wire crate**：REST DTO + SSE 事件枚举 + `PROTOCOL_VERSION` + serde rename/alias（N-1 滚动升级兼容）；ts-rs + schemars 导出 TS / JSON Schema（预生成产物入库）
- **流式**：SSE 主通道（token 流）；打断/steer/审批回答回反向 REST（§4.1 竞态处理）
- **渲染链**（React 19；rAF 合帧为前端通用实践，非特定框架专利）：token → rAF 合帧 → Streamdown 块级 memo → TanStack Virtual 虚拟滚动；CI 长会话（5k 消息）性能基准
- **API 地址运行时发现**：先同源 `/api`，失败提示配置远程地址

### 4.3 桌面 solo 安全模型（威胁模型显式声明）

- **威胁模型**：防护远程网络攻击者与浏览器上下文；**同用户本机进程不在防护范围**（loopback TCP 无用户级 ACL、同用户进程可读应用数据目录——这是桌面单用户产品的行业通行边界，文档明示）
- http-api 内嵌模式中间件：Host/Origin 白名单（仅 `127.0.0.1:{port}`，防 DNS rebinding）、默认禁 CORS、token 只经响应体与安全存储传递（不出现在 URL query）
- 首次配对码：一次性、短时效（5 分钟）
- 启动编排：先起服务、健康轮询通过再加载 WebView（杜绝白屏竞态）；退出走 §5 优雅关停

## 5. 模块生命周期与运维

### 5.1 启动顺序（server-core 装配契约）

```
config → telemetry → db(迁移校验) → kv → storage → lease → cluster/consensus(仅 cluster)
→ 域服务(authn/authz/session/mcp/…) → http 监听 → 健康探针转 ready
```

每模块实现 `start(ctx) / stop(ctx)` 钩子 trait；启动失败按依赖逆序回滚已启动模块。

### 5.2 优雅关停（严格逆序）

1. http 停止接新连接/新 run；存量 run 给截止窗口（默认 30s），未完成**写中断标记事件**（独立 kind：`run_interrupted`）供其他节点接管重放；二期 goal 记账缺口：abort 路径跳过 pump 收尾，关停钩子需补记 goal 用量或声明该轮丢失下轮重算（best-practices §12.2）
2. SSE 连接排空（发 `run_error` + 关闭提示）
3. 释放全部租约（主动让渡，不等超时）
4. Raft：Leader 先 transfer 再快照关停（仅 cluster）
5. chitchat leave 广播退群（仅 cluster）
6. kv 断连（bus PubSub 退订）、storage 客户端收尾
7. DB 池关闭（等待在途事务）
桌面壳关停超时上限 10s，超时强制退出。其余未列出的基础设施模块一律按 §5.1 启动逆序统一走 `stop(ctx)` 钩子。

### 5.3 首次部署引导

- **服务器形态**：`admin-cli bootstrap`（幂等可重入）——创建首租户 + 首管理员 + 写种子 perm_items + 绑定超管角色；种子权限码维护方式：迁移内固定清单 + 版本升级追加规则（不修改既有行）
- **桌面 solo**：首访向导创建本地管理员（argon2id），可选步骤导入 MCP server 配置（本地文件 → 调内嵌服务 /api/mcp-servers）
- **显式声明**：不提供存量数据迁移工具（全新部署）

### 5.4 备份与恢复

| 数据 | 方案 | 基线 |
|---|---|---|
| 业务 DB | SQLite `.backup` / mysqldump 或物理备份 / pg_basebackup | 每日全量 + WAL/归档日志 |
| 对象存储 | 开版本化桶或定期同步第二桶（含 audit 归档对象） | 每日增量 |
| 节点本地 Raft 状态 | **定义为可丢弃重建**（从集群快照 + 共享 DB 恢复；步骤入运维手册） | - |

admin-cli 提供 `backup`（触发/编排）与 `restore-verify`（恢复演练校验）子命令；V1 至少文档化操作手册。

### 5.5 配置分层（config crate 契约）

**二分原则：部署拓扑与凭证进文件，租户业务配置进 DB**（llm_providers/mcp_servers/shell_rules 等表即第二层配置）。

**profile × 配置段交叉校验**：config crate 在加载后校验——profile 不匹配的段（如 solo 下出现 `[cluster]` 或 `database.backend=mysql`）**启动报错**而非静默忽略（防配置漂移）；solo 下 `[database]/[storage]/[kv]` 全部省略时取默认值（SQLite 本地文件 / LocalFileSystem / kv-core memory 后端），即零配置启动。**profile × 编译期 feature 校验**：配置为 cluster 但二进制未编译 `cluster` feature 时，config 于加载期报错（能力未编译入本二进制）。

cluster 最小配置示例（合法 TOML，JSON Schema 导出供编辑器校验）：

```toml
profile = "cluster"            # solo | cluster

[server]
listen = "0.0.0.0:8080"

[database]
backend = "postgres"
dsn = "..."

[storage]
backend = "s3"
endpoint = "..."
bucket = "..."

[kv]
backend = "redis"
addrs = ["..."]

[cluster]
seeds = ["10.0.0.1:7946"]

[telemetry]
otlp_endpoint = "..."
```

solo 最小配置（可整文件省略）：

```toml
profile = "solo"

[server]
listen = "127.0.0.1:0"         # 0 = 随机端口（桌面内嵌模式）
```

DB 内配置读取路径：启动加载 + 变更后经 bus 失效广播热生效（MCP/规则/模型）；仅重启生效项（数据库后端本身）在文档标注。桌面 solo 配置文件：`{数据目录}/config.toml`，默认值可零配置启动。

### 5.6 依赖故障降级矩阵

| 依赖 | 检测 | 降级行为 |
|---|---|---|
| DB 不可用 | 连接池健康检查 | 探针转 not-ready；拒绝新请求；存量 SSE 发 run_error——**fail-closed**（事实源不可降级） |
| kv-redis 不可用（cluster） | PING 探测 + 命令超时 | **fail-open 降级**：authz/会话配置缓存 miss 直查 DB；bus 不可用时跨节点 SSE 降级为"仅本节点直连会话可流"（前端提示重连到执行节点）；租约心跳暂停窗口内继续信任现有持有者（fencing 保安全）——**缓存层故障绝不升级为全站不可用** |
| 对象存储不可用 | HEAD 探测 | 新上传/大块写入失败（明确报 9102）；既有会话回放不受影响（小事件内联 DB） |
| LLM provider 不可用 | 退避重试 + 熔断 | run 报 6002；多 provider 用户可切换模型重试 |
| MCP server 不可用 | 健康探测回收 | 工具集摘除（标记不可用），不阻塞其他工具 |

## 6. 安全 / 测试 / 可观测性 / CI

### 6.1 安全

- 认证：argon2id + OIDC（feature）+ API Token；短时效 access + refresh 轮换
- 密钥：KeyProvider trait（env/KMS/Vault），admin-cli 轮换命令（新密钥写入 + 旧密钥解密重加密迁移）；严禁密钥入源码
- SSRF：用户可配 base_url（LLM provider / MCP server）统一过 egress 守卫（私网段拦截 + DNS rebinding 检查 + 租户 allowlist）
- 供应链：cargo-deny（license/advisory）进 CI
- 沙箱三层模型保留；上传 mime sniff + 大小限制；前端 CSP

### 6.2 测试

| 层 | 手段 |
|---|---|
| ORM/迁移 | 同套集成测试跑三库矩阵（test-support 强制 SQLite；DDL 先 MySQL 实测） |
| LLM | Provider trait + VCR 录制回放（CI 不烧真钱） |
| 集群 | 单进程多节点（内存 gossip/raft）+ 故障注入（宕机/脑裂/时钟漂移对租约与接管） |
| consensus | RaftStorage SQLite 追加吞吐基准（§3.2） |
| MCP | mock MCP server（进程内 stdio echo + 容器化 http 双 transport）集成测试：建连/probe/不可用摘除/配置变更 bus 失效广播热生效 |
| 沙箱 | 每平台逃逸对抗测试 |
| 前端 | 组件测试 + 长会话性能基准 |
| 工程 | workspace clippy deny 40+；lib crate deny print_stdout；cargo-shear 未用依赖清理 |

### 6.3 可观测性

telemetry：tracing + OTLP；bus 在 PubSub 载荷注入/提取 W3C trace context（跨节点 SSE 转发不断链，编解码由 telemetry 提供）；RED 指标 + token 用量/成本聚合（usage 事件 → 聚合表。**边界**：聚合仅供租户内用量观测的 RED 口径，非平台级计费口径——计费面板见 §0 显式非目标）；日志采样与 util::redact 联动。

### 6.4 CI/CD 与分发

- 矩阵：**{win, macos, linux×amd64, linux×arm64} × {solo(SQLite), cluster(MySQL/PG 两容器)}**；sccache；cargo-deny；**分层单向断言**（依赖铁律 CI 红线）+ cargo-shear；**feature 组合测试**：`--no-default-features` 最小内核（agent,auth）与全量两组合必须编译并跑冒烟测试（防 feature 组装腐化，adk-rust 式组装的代价控制）
- 桌面：Windows 签名 / macOS 公证 / Linux AppImage+deb+rpm；自动更新通道
- 服务器：Docker multi-arch（amd64+arm64）+ systemd unit；admin-cli 迁移/bootstrap 流水线
- 版本纪律：wire 版本协商；schema N-1 兼容窗口；0.x 依赖（chitchat/openraft）锁次版本 + trait 门面隔离
- **工程治理**：`docs/adr/` 目录 + 纪律"架构级决策必须落 ADR"（本设计为 ADR-0001 前置输入）；实践来源标注——workspace 集中依赖/lints（zed）、default-members（zed）、协议类型导出（codex）、InProcessClient（codex）、test-support feature（zed collab）、能力域 feature 组装（adk-rust 公开框架的 feature 组织方式）、rAF 合帧/sccache（社区通用实践）

## 7. 二期路线图（trait 扩展点已预留；本清单为二期范围的唯一权威源，散落各章的"二期"标注以本清单为准）

任务编排四域（2026-12-05 拍板重排；接入细纲唯一权威：docs/superpowers/specs/2026-12-05-adk-rust-best-practices.md §12）：**前置 spike**（durable worker claim 全链路 claim→run→heartbeat→checkpoint→finish+崩溃恢复；adk-runner 3.0.0 无消费端 worker，唯一无参考实现风险项）→ **goal 无人值守**【P1：use_adk=DurableRunStore（续跑认领+AwaitingApproval 停靠）+RunBudget；self_build=goals 五态表（不带租约列）+worker+记账挂点+审批 pause 默认档】→ **scheduler**【P2：use_adk=ScheduleStore；self_build=驱动循环约 200 行；apalis 否决】→ **multi-agent 子代理树**【P3：use_adk=SubagentHost+SubagentLaunch+SubagentTools 四工具，独立子会话 subagent-{id}；self_build=PlatformSubagentHost 引擎+subagents 表+SSE 三变体；先定 §4.1 wire 扩展】→ **board**【P4：纯自建，cortex pending_injections SKIP LOCKED 模式平移】→ memory/skill/plugin（依赖内核 MCP 客户端（adk-tool McpToolset），V1 已就位）→ project 共享工作区 + worktree → a2a/acp → channel（IM 通道接入）→ kb + vector（若届时需要）→ 移动端评估 → i18n/配额限流 → **管理面前端页面（组织/角色/用户/租户/授权/规则/审计检索/MCP 管理，API 均已就位）** → kv-disk（redb 离线持久后端）→ L4 分析卸载（exporter trait / Parquet）。

## 8. 风险与对策

| 风险 | 对策 |
|---|---|
| SeaORM 2.0 生态偏新 | 新项目直接 2.0 语法无历史包袱；热点路径回落 sqlx；DDL 先 MySQL 实测 |
| SeaORM 无全局查询过滤器 | TenantScope 网关自研（工作量已计入），CI clippy 禁直接 Entity::find() |
| SQLite WAL 单写者 | 写池=1 + busy_timeout + 读写分离；严禁多节点共享 SQLite 文件 |
| openraft 0.9 / RaftStorage 自研 | consensus crate trait 门面隔离；0.10 stable 后评估迁移；吞吐基准入 CI |
| chitchat 0.11 | 发现层非权威，视图过期由 Raft+租约仲裁，升级影响面小 |
| Tauri Linux 兼容（webkit2gtk 要求新发行版） | CI 多发行版矩阵 + 环境变量绕行清单；服务器形态绝不跑 Tauri |
| SSE 经企业代理被缓冲 | 禁用代理缓冲 + HTTP/2；保留 WS 降级路径（同一连接层） |
| 全量自研工程量重 | MVP 分层 + 扩展点预留；V1 不含 KB/IM 通道/多智能体树 |
| 本地 blob 掉电丢件（Windows） | with_fsync(true) + digest 读校验 + 两阶段 GC（§3.4） |
| Garnet 部署无 STREAMS | 能力矩阵启动探测，队列路径禁用并降级（§3.3） |

## 9. V1 功能域清单

| 功能域 | 归属 crate | V1 |
|---|---|---|
| SSE 流式对话 / 单活跃 run / steer | wire + agent（adk-runner） + http-api | ✅（13 种事件，落库映射见 §4.1） |
| 上下文压缩 | adk IntraCompaction + runner CompactionConfig | ✅ |
| code 五件套 / shell / 输出治理 | tools（含 builtin 模块） | ✅ |
| 三层命令安全 + 常驻审批 | approval + sandbox* | ✅ |
| 多模型供应商（AES 密钥/探测） | llm 适配（adk-model OpenAI 兼容/Anthropic 等） | ✅ |
| 认证 / 组织权限 / 多租户 | auth（authn/authz 模块） | ✅ |
| MCP 客户端集成 | mcp | ✅（核心集成+管理 API；前端管理页二期） |
| 截图/上传/产物 | attachments（含 artifact 模块）+ transcript/storage | ✅ |
| 审计 | audit + http-api 拦截 layer | ✅（面板二期） |
| 任务编排四域：goal 无人值守（P1）/ scheduler 定时（P2）/ 多智能体树（P3）/ board（P4）——use_adk/self_build 边界见 §7 与 best-practices §12 | 二期 crate | 🔒 |
| A2A / ACP / IM 通道 / 插件包 / KB / project+worktree / kv-disk / L4 分析卸载 / 管理面前端页 | 二期 crate（扩展点预留） | 🔒 |
