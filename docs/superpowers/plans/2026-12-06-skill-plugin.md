# adk-agent 实现计划 · 第 12 份：skill P2（agentskills.io 规范 skill 体系——平台管理面 / DB 单一事实源 + 本地物化 / SkillToolset 渐进披露挂载 / plugin 范围裁决零交付）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 二期第五域（设计文档 §7：memory/skill/plugin 域，本计划只做 skill + plugin 范围裁决，memory 另行立项）。① 内核零新建：adk-skill 3.0.0（本次调研已从 crates.io 实际下载验证存在——**best-practices §132"registry 无 3.0.0"已过时**）提供 agentskills.io 规范全集：`.skills/`+`.claude/skills/` 目录发现、Markdown+YAML frontmatter 解析、内容 hash 索引、加权词法选择、`SkillToolset` 渐进披露工具集（L1 list_skills / L2 load_skill / L3 load_skill_resource，激活后 allowed-tools 业务工具浮现，内容 hash 锚定激活 provenance，路径穿越防护内建）；② 平台面只做四件事：**DB 单一事实源存储 + 管理 API（CRUD/启停）+ 本地物化供给（DB→文件目录，供框架文件系读取）+ 工具注册表适配（`adk_core::ToolRegistry` 平台实现，供激活期解析 allowed-tools）**；③ 挂载路线裁定：`SkillToolset`（impl `adk_core::Toolset`）作为 CombinedToolset member 组装进 `AgentBuildContext.tools`——**agent crate 零改动**、装配面与 mcp toolset 完全同构、load_skill 走 governed tool path（确认门/审计自动接线）；不走 `LlmAgentBuilder::with_skills` prompt 注入路线（需改 agent builder；best-practices 决策点"先用内置跑通，缓存不达标再升级"同款裁决）；④ plugin 范围裁决（零交付）：Claude Code 式插件包格式**任何框架都不给**（best-practices §149 权威），平台不自造统一包格式；adk-runner `plugins` feature（PluginManager）与 adk-agent `enhanced-plugins` feature 均不开——adk-plugin 3.0.0 仅作为 adk-skill 3.0.0 硬依赖传递进树，平台代码零直接依赖；⑤ wire：`SkillDto` REST DTO + capabilities 追加 `"skill"` 能力名；**PROTOCOL_VERSION 不 bump**（无 SSE 变体——wire lib.rs:7 协议流程准确读法："加变体 = bump"，goal/board/subagent 三次 bump 均伴随 SSE 变体，本域纯 REST）；⑥ server-core 装配：kill switch 三断面（cfg.skill.enabled=false → 管理服务不建/工具集不进 CombinedToolset/capabilities 不带）+ serve 两分支同构；⑦ 前端零改动（D6 同款：V1 无 skill 管理页，管理 API 供 admin-cli/二期页面）。

**Architecture:** 存储两件套裁定——**DB 是唯一事实源，文件系统只是运行时供给缓存**：`skills` 表存 `.md` 文件全文（TEXT）+ frontmatter 解析冗余列（description/tags/allowed_tools/references），管理 API 写库即写物化目录（同步落盘，install 即生效）；服务启动时对账（DB 行 → 物化文件缺失重写/多余清理——DB 权威）。物化目录 `{data}/skills/{tenant_id}/{slug}.md`，load 端 `load_skill_index_with_extras` 直接扫 tenant 目录（框架 `SkillDocument.path` 指向真实文件，L3 资源读取/穿越防护全部内建零自研）。**为什么不纯文件（SkillWriter 直写）**：cluster 多节点本地文件不共享，DB 单源 + 启动对账让任意节点重启即收敛；**为什么不纯 DB（运行时从行构造 SkillDocument）**：SkillToolset 的 L3 资源读取是 `fs::read_to_string`（锁定源码 progressive.rs:341），纯 DB 需自研资源面违背"内核零新建"。**单活跃版本**：UNIQUE(tenant_id, slug)——框架 SkillIndex 按 name 去重（项目本地优先），多版本并存无框架语义，V1 更新即覆盖（cortex 同名多版本形态裁剪，deviations 登记）。**安全面**：slug/名字校验复用框架 `validate_skill_name`（[a-z0-9-]{1,64}，即路径安全边界——写路径完全平台控制+框架校验双层）；zip 包安装 V1 不做（解包穿越/资源上限风险面整体消失，单 .md 文本管理，best-practices"压缩包解包路径校验"为 cortex 参照非 V1 必须）；内容上限治理（max_content_bytes/max_per_tenant）管理服务强制；allowed-tools 安装期仅警告不拒绝（工具面随 mcp 动态变化，拒绝会造成安装脆弱），激活期框架默认 Strict 校验保持。**工具注册表适配**：`PlatformToolRegistry` impl `adk_core::ToolRegistry`（同步 `resolve(name)` 签名），V1 聚合平台静态工具面（tools/builtin-tools 注册表装配期快照）；mcp 动态工具的运行时实例同步枚举不可得（`Toolset::tools(ctx)` 带 ctx 异步），V1 不参与 allowed-tools 解析——`SkillToolsetConfig.validation_mode` 用 Permissive（声明 mcp 工具名的 skill 可激活但该工具不绑定，Tracing 留痕），偏差预案见 §风险。

**Tech Stack:** Rust 2024 edition、rust-version 1.95、adk-skill 3.0.0 + adk-plugin 3.0.0（传递依赖，crates.io 锁定源码为唯一 API 权威——本次调研已实际下载至 `~/.cargo/registry/src/` 并全量阅读）、sea-orm 2.0.4（迁移 + 实体——管理面域跟随 mcp_servers 形态）、tokio、axum、ts-rs wire DTO。

**设计依据:** `docs/superpowers/specs/2026-12-05-adk-rust-best-practices.md` §5（Skill 体系 P2 细纲：内核积木现成/平台层自建 install-delete/决策点"先用内置 feature 跑通"）+ §7（hooks vs plugin 辨析：V1 不开 plugin feature；Claude Code 式插件包不做）+ §180（cortex templates/skills_catalog.md 迁移挂账 skill 域——本计划不做，见 deviations）；`docs/superpowers/specs/2026-11-22-adk-agent-design.md` §7 二期路线图（memory/skill/plugin 域）+ §4.1 MCP 行（管理 API 形态先例：V1 前端无页/管理 API 保留）+ 216 行 feature 图（"plugin/skill 二期 `= [\"mcp\"]`"——**与锁定源码不符，偏差登记**：adk-skill/adk-plugin 无 mcp feature，skill 域对 mcp 管理面的依赖是运行时工具供给而非 crate feature）；锁定源码 `adk-skill-3.0.0/src/`（model/discovery/index/select/injector/coordinator/progressive/writer/parser + registry）与 `adk-plugin-3.0.0/src/`（plugin/manager/enhanced_plugin/enhanced_manager/context/callbacks/hook_result/adapted_plugin）全量阅读结论见"上游契约快照"；mcp 域平台先例（mcp_servers 实体/mcp-admin 服务/routes/mcp_servers.rs/state.mcp 挂点/kill switch 惯例）。

## 范围裁剪提案（V1 做 / 不做）

| 项 | 裁定 | 依据 |
|---|---|---|
| skill 格式定义 | **不自造**——agentskills.io 规范（SKILL.md + YAML frontmatter），与 Claude Code 生态同构 | best-practices §5"社区现成 skill 大概率直接能吃" |
| skill 存储/注册/启停 | **平台做**——skills 表 + 管理 API + 启停（enabled） | 任务定位"平台只做平台面" |
| skill 运行时（发现/解析/选择/渐进披露） | **框架做**——adk-skill 3.0.0 全集，平台零自研注入内核 | best-practices 决策点："先用内置 feature 跑通，缓存命中率不达标再升级自建（约 1500 行）" |
| skill 安装形态 | **单 .md 文本**（REST body 直传）；zip 包/资源文件上传**不做** | 安全面（解包穿越/资源上限）整体消失；框架 L3 对不存在资源报错行为自然兜底 |
| skill 同名多版本 | **不做**——单活跃版本，更新即覆盖 | SkillIndex 按 name 去重无多版本语义（锁定源码 index.rs:126-147）；UNIQUE(tenant_id, slug) |
| skill 探测端点 | **不设独立 probe**——create/update 即解析校验（frontmatter 格式 + name 规则 + 上限），错误 422 出口 | 与 mcp probe（网络连通性）性质不同，无需独立端点 |
| plugin 插件包格式 | **零交付**——不自造统一包格式；未来吃现成生态时再兼容 Claude Code plugin.json | best-practices §149 权威拍板 |
| adk-runner `plugins` feature / adk-agent `enhanced-plugins` feature | **均不开**——InvocationHooks 直用（无 feature 门控）已覆盖平台需求 | best-practices §7 表格裁定 |
| adk-skill `vertex-skill-registry` feature | **不开**——Google Vertex 云绑定只读客户端 | 与平台多租户自托管形态不符 |
| `ContextCoordinator` 三段管线 | **V1 不接**——SkillToolset 已覆盖选择+校验+绑定闭环 | 同构能力，避免双入口 |
| slash commands | **不做**——wire + 前端解析约定，随前端批次 | best-practices §5 明确切割 |
| cortex skills_catalog.md 三段式注入 | **不做**——catalog 常驻前缀方案挂账（缓存命中率需求出现再评估） | best-practices 决策点 + §180 |
| 前端管理页 | **不做**——管理 API 保留（D6 同款） | 设计文档 §4.1 MCP 行先例 |

## 上游契约快照（adk-skill/adk-plugin 3.0.0 锁定源码，执行前逐项复核）

```text
—— adk-skill 3.0.0（crates.io 实际下载验证；src 全量 ~4600 行 + registry 子模块）——
格式（model.rs:9-42 SkillFrontmatter，serde(default) 全容错）：
  name(必,1-64 小写字母数字连字符)/description(必)/version/license/compatibility/
  tags[]/allowed-tools(list 或空格逗号串 names_or_list)/references[]/trigger(bool,
  true=仅显式调用)/hint/metadata{任意}/triggers[](文件 glob 激活)
解析：parse_skill_markdown(path,content)->SkillResult<ParsedSkill>（parser.rs:13）
  parse_instruction_markdown（约定文件 AGENTS.md/CLAUDE.md/SOUL.md 等宽松形态）
发现（discovery.rs）：discover_skill_files(root)——扫 {root}/.skills/ 与
  {root}/.claude/skills/ 递归 .md（排除 references/agents/scripts 支持目录）；
  discover_skill_files_with_extras(root,&[extra_dirs])；约定文件全树扫（忽略
  .git/target/node_modules 等）
索引（index.rs）：load_skill_index(root)->SkillResult<SkillIndex> /
  load_skill_index_with_extras(root,extras)——内容 SHA256 hash、id="{name}-{hash12}"
  （normalize_id 保留 CJK）；按 name 去重：项目本地(.skills/.claude/skills)优先于
  extra、同域先路径序（:126-147）；解析失败仅 warn 跳过（:156 有 frontmatter 才告警）
选择（select.rs→model.rs:272-307）：select_skills(index,query,&SelectionPolicy)
  ——加权词法：name+4.0/description+2.5/tag+2.0/body+1.0，除以 sqrt(body 独立
  token 数)；SelectionPolicy{top_k=1,min_score=1.0,include_tags,exclude_tags}
渐进披露（progressive.rs，feature "progressive-disclosure"）：
  SkillToolset{index:Arc<SkillIndex>,tool_registry:Arc<dyn ToolRegistry>,
    config:SkillToolsetConfig} impl adk_core::Toolset（:666 tools(ctx)——
    三核心工具 + 已激活 skill 的 allowed-tools 业务工具浮现）
  SkillToolsetConfig{resource_access:ActivatedOnly(默认)|GoogleCompatible,
    validation_mode:Strict(默认)|Permissive, max_active_skills:8,
    max_instruction_chars:8000, max_resource_chars:16000}(:239-262)
  三工具：list_skills(:704 只读并发安全)/load_skill(:731——激活记录写 session
    state "skill:active:{agent}"(:34) 含 skill_id/name/hash，hash 失配弃用 ：515)/
    load_skill_resource(:767——ActivitedOnly 策略默认需先 load)
  激活流程 activate(:530)→validate_skill_tools(:568 按 validation_mode 校验
    allowed-tools 在 tool_registry)→resolve_business_tools(:632)
  路径安全：resource_path(:589)（限定 skill 目录内）+ validate_resource_path(:605)
  build_skill_system_instruction(:68)——渐进披露指令注入 LlmRequest（:681
    process_llm_request 实现）
  SkillToolset::new(index,tool_registry,config)(:372)
  with_registry_client(Arc<SkillRegistryClient>)(:407——vertex feature，不开)
写入（writer.rs，V1 不用——平台自控写路径）：SkillWriter::new(root)——写
  {root}/.skills/{name}.md；validate_skill_name(:48)——[a-z0-9-]{1,64} 且不
  以连字符开头结尾，即路径安全边界；SkillDraft::to_markdown(:273)
远端 registry（registry/，feature "vertex-skill-registry"，不开）：Vertex AI
  Skill Registry 只读客户端 + zip 解压 MAX_ARCHIVE_BYTES=… 等安全常量
错误：SkillError/SkillResult（error.rs）
依赖（Cargo.toml.orig）：adk-core/adk-plugin(硬依赖,非 optional)/serde/serde_json/
  serde-saphyr(YAML)/walkdir/sha2/tempfile/tracing/thiserror；
  progressive-disclosure = dep:async-trait, dep:tokio

—— adk-plugin 3.0.0（传递依赖；平台零直接 use）——
Plugin/PluginConfig/PluginBuilder（plugin.rs）：13 生命周期回调（on_user_message/
  on_event/before_run/after_run/before_agent/after_agent/before_model/after_model/
  on_model_error/before_tool/after_tool/on_tool_error/close_fn）
PluginManager（manager.rs）impl adk_core::InvocationHooks——挂载点 =
  adk_runner::RunnerBuilder::plugin_manager(Arc<PluginManager>)（builder.rs:284，
  runner feature "plugins"——本计划不开）
EnhancedPlugin trait（enhanced_plugin.rs:161 priority 排序 + before/after
  tool_call/model_call ShortCircuit）——挂载点 = LlmAgentBuilder::enhanced_plugin(s)
  （llm_agent.rs:1869/1896，feature "enhanced-plugins"——本计划不开）
与 skill 关系：adk-skill 硬依赖 adk-plugin（SkillInjector.build_plugin 产出
  Plugin，injector.rs:113）；开 adk-skill 即自动进树，无 2.x 混入

—— 平台挂载点（main 现状）——
adk_core::Toolset：fn name()/async fn tools(ctx:Arc<dyn ReadonlyContext>)->
  Result<Vec<Arc<dyn Tool>>>；SkillToolset 已实现，可直接组合
adk_core::ToolRegistry（tool.rs:846-855）：fn resolve(&self,tool_name)->
  Option<Arc<dyn Tool>>（同步）+ fn available_tools()->Vec<String>（默认空）
```

## 存储裁定

| 数据 | 落点 | 依据 |
|---|---|---|
| skill 元数据 + `.md` 全文 | 业务库新表 `skills`（Task 1 迁移；db-entities 实体 + sea-orm——管理面域跟随 mcp_servers 形态） | 管理面 CRUD/审计/租户隔离需求；mcp_servers 先例 |
| 运行时供给文件 | 本地物化目录 `{data}/skills/{tenant_id}/{slug}.md`（管理操作同步写 + 启动对账） | SkillToolset L3 资源读取是 fs::read（progressive.rs:341）；cluster 多节点经 DB 对账收敛 |
| 选择策略/激活状态/激活 provenance | 不落平台表——SelectionPolicy 平台 config 固定默认；激活状态走框架 session state（`skill:active:{agent}`） | 框架内建（progressive.rs:34/:515），平台零自研 |

`skills` DDL（Task 1）：`id UUID PK / tenant_id UUID NOT NULL / slug TEXT NOT NULL(=frontmatter name, [a-z0-9-]{1,64}) / version TEXT / description TEXT NOT NULL / tags JSON NOT NULL / allowed_tools JSON NOT NULL / refs JSON NOT NULL / trigger_only BOOLEAN NOT NULL / content TEXT NOT NULL / builtin BOOLEAN NOT NULL DEFAULT false / enabled BOOLEAN NOT NULL DEFAULT true / created_at TIMESTAMP NOT NULL / updated_at TIMESTAMP NOT NULL`；`UNIQUE(tenant_id, slug)` + `INDEX idx_skills_tenant ON (tenant_id)`。**无 hash 列**（运行时 hash 由框架按内容现算——`SkillDocument.id` 内容寻址，DB 行更新后物化文件重写，hash 自然更新，零漂移面）。TenantScoped 实现 soft_delete_column=None（启用态由 enabled 布尔管理，mcp_servers 同款）。

## 分域边界（与 mcp / agent / goal 的不重叠）

| 通道 | 归属 | 本计划约束 |
|---|---|---|
| 外部工具供给（MCP server） | mcp 域（McpRegistry/CombinedToolset member） | 零改动；skill 的 allowed-tools **解析** V1 只覆盖平台静态工具面（§风险 2 偏差预案） |
| 工具执行治理（确认门/审计/策略） | tools governed path（框架 Toolset 组装既有链） | load_skill/load_skill_resource/list_skills 是普通 Tool——治理自动生效，零新增治理代码 |
| 提示词注入（prompt caching 敏感） | 框架 SkillToolset::process_llm_request（渐进披露指令） | 平台不写注入内核；static_instruction 缓存纪律不受影响（skill 指令走 LlmRequest 处理器非 static_instruction） |
| 会话激活状态 | adk session state（DbSessionService 经框架接口读写） | 零平台表；执行期核实平台 SessionService 实现对 state 写的兼容（§风险 4） |

## 前置依赖（全部已合 main，开工即满足）

| 节点 | 内容 | 状态 | 本计划依赖点 |
|---|---|---|---|
| mcp 域（V1 已合） | mcp_servers 表/McpAdminService/routes/state.mcp 挂点/kill switch 惯例 | ✅ main | Task 1/2/4/5：管理面域全形态对标（实体/服务/路由/装配四件同构） |
| agent 域 | AgentBuildContext.tools: Arc<dyn Toolset> + CombinedToolset 组装（server-core lib.rs:370/:1641） | ✅ main | Task 5：SkillToolset 追加 member——agent crate 零改动 |
| board/subagent 域 | capabilities push 面（server-core lib.rs:436-451）/config 域段默认关纪律 | ✅ main | Task 4/5：CAPABILITY_SKILL 能力位 + SkillSection 同款 |

## Global Constraints（沿用仓库纪律）

- edition = "2024"、rust-version = "1.95"、publish = false、`[lints] workspace = true` 一行继承；clippy deny 清单不变
- **依赖只从根 `[workspace.dependencies]` 引用**（`xxx.workspace = true`）；本计划新增外部依赖仅 `adk-skill = { version = "3.0.0", default-features = false, features = ["progressive-disclosure"] }` 一行（其传递依赖 adk-plugin/walkdir/serde-saphyr 等随 crate 自带，平台不直接声明）
- **adk API 红线**：全部以 crates.io 锁定源码为唯一权威（`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/adk-skill-3.0.0/` 等），禁止凭记忆；本快照行号为核对起点非权威，执行前逐项复核
- **git 提交信息禁止任何 Co-Authored-By / AI 署名行**（用户硬规则，优先级最高）
- **仓库内禁出现对照工程名称与对照描述**（既有仓库规则）
- 三库口径：SQLite/PG 落地，MySQL 不做（与框架一致）；迁移恒建全表（feature 只裁服务实现不裁 schema——db-migration 头注既有纪律）
- **不做前端管理页面**；无预算治理/计费面板
- wire 改动纪律：本域无 SSE 变体 → **PROTOCOL_VERSION 不动**，capabilities 追加能力名（wire lib.rs:7 协议流程准确读法；对既有客户端零破坏）
- **测试代码不用 `unwrap()/expect()`**：`panic!("...")` 形态断言或 `unwrap_or_default()/is_ok()/is_err()` 风格
- **双面三绿（含 cluster feature 面）+ `-p 单跑`**：默认面与 `--features cluster` 面均编译通过；装配类/测试类任务收尾 `cargo test -p <crate>` 单包跑通；本计划新增 `skill` crate 须出现在 workspace members
- 全部中文注释、代码标识符英文；错误一律经 `util::AppError`/`AppResult` 出口（adk 侧 `SkillError` 经映射收敛到 AppError::Invalid/Internal）
- **模型可见文本英文**：本计划模型可见文本全部来自框架（SkillToolset 三工具 description / build_skill_system_instruction 指令——英文框架文案零自写）；管理 API 错误消息面向运维走中文
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿 + 单跑验收后才 commit

## 上游契约消费表（main 现状 + 锁定源码，执行前逐项核对）

```rust
// —— 平台（main 现状）——
// crates/db-entities/src/mcp_servers.rs：实体形态（TenantScoped/soft_delete=None/
//   column_type 显式长度/Json 列——skills.rs 同款）
// crates/mcp-admin/src/lib.rs:51 McpAdminService（db+key+bus 构造；upsert/list/
//   patch/set_enabled/delete 五件套签名形态——SkillAdminService 同构）
// crates/http-api/src/routes/mcp_servers.rs:14-24 svc() cfg 门 + 404 兜底形态；
//   require_perm(&state,&p,authz::perms::MCP_MANAGE) 权限门形态
// crates/http-api/src/state.rs:23-24 #[cfg(feature)] pub mcp: Option<...> 挂点
//   （skill 同款 #[cfg(feature = "skill")]——执行期核对该 feature 是否已存在于
//   http-api/server-core 的 Cargo.toml feature 清单，无则随 Task 4 新增）
// crates/authz/src/perms.rs:10 常量 + :21 导出清单（SKILL_MANAGE 同款追加）
// crates/server-core/src/lib.rs:340-370 mcp toolset 装配段（load_enabled_configs
//   → build_all → members.push 失败 warn 忽略——skill toolset 装配同构）；
//   :370 CombinedToolset 组装；:1641 CombinedToolset 定义；:436-451 capabilities
//   push 面；:44-59 serve 两分支分派 + 域装配段公共函数纪律
// crates/server-core/src/lib.rs:508 assemble_http_state（域服务注入 Inner 面）
// crates/config/src/lib.rs:187-215 SchedulerSection/BoardSection/SubagentSection
//   三段形态（enabled 默认 false kill switch + validate()——SkillSection 同构）
// crates/db-migration/src/lib.rs:16-26 迁移注册序（m20261206_000004_skill 追加；
//   注意既有文件编号乱序先例——按文件名排序注册，新文件编号顺延）
// crates/wire/src/dto.rs:228-250 ProbeResult/McpServerDto 形态（ts-rs export +
//   camelCase——SkillDto 同款）；wire/src/lib.rs:14 PROTOCOL_VERSION（不动）+
//   :16/:19 能力名常量区（CAPABILITY_SKILL 追加）
// crates/tools/（平台静态工具面注册表——Task 3 装配期快照工具名/实例的来源，
//   执行期核实其枚举 API 形态）
// bins/admin-cli/（mcp import 先例——skill V1 无 CLI 导入，裁剪）
```

---

### Task 1: skill 域骨架——skills 表迁移 + 实体 + config SkillSection【建议模型档位：中低（形态对标，无算法）】

**Files:**
- Create: `crates/db-entities/src/skills.rs`（sea-orm 实体——mcp_servers 同款）
- Modify: `crates/db-entities/src/lib.rs`（实体导出追加）
- Create: `crates/db-migration/src/m20261206_000004_skill.rs`（skills 表迁移——三方言语法分支）
- Modify: `crates/db-migration/src/lib.rs`（迁移注册追加）
- Modify: `crates/config/src/lib.rs`（`SkillSection` + AppConfig 挂段 + validate）
- Modify: 根 `Cargo.toml`（workspace.dependencies 加 `adk-skill` 一行；workspace members 增 `crates/skill`——先声明后落盘纪律，Task 2 落 crate 目录）
- Create: `crates/skill/Cargo.toml` + `crates/skill/src/lib.rs`（crate 骨架：域头注——范围裁剪表/存储裁定/分域边界全文落注释）
- Test: `crates/config/tests/skill_section_test.rs`（新建）+ `crates/db-migration` 既有迁移链测试回归

**Interfaces:**
- Consumes: db-migration 迁移追加形态（m20261206_000003_subagent 先例）；config 段默认值纪律（BoardSection enabled=false 同款）；db-entities 实体形态（mcp_servers.rs 全文对标）
- Produces:
  - DDL：`skills` 表（见存储裁定）+ `UNIQUE(tenant_id, slug)` + `INDEX idx_skills_tenant ON (tenant_id)`；恒建全表（feature 不裁 schema）
  - `db_entities::skills::Model`：字段与 DDL 一一对应（tags/allowed_tools/refs 为 Json 列；column_type 显式长度按 mcp_servers 风格）；`TenantScoped for Entity`（tenant_column=TenantId, soft_delete=None）
  - `SkillSection { enabled: bool(默认 false——kill switch 默认关), materialize_dir: Option<String>(默认 None→{data}/skills), max_content_bytes: usize(默认 262144), max_per_tenant: usize(默认 200), max_active_skills: usize(默认 8——透传 SkillToolsetConfig) }` + `AppConfig.skill: SkillSection`；validate()：max_content_bytes ≥ 1024 且 ≤ 4MiB、max_per_tenant ≥ 1（防配置死路）
  - `crates/skill` crate 骨架：lib.rs 头注落范围裁剪表 + 存储裁定 + 分域边界三表全文（后续批次入口文档）；本任务零业务代码

- [ ] **Step 1: 写失败测试**

`crates/config/tests/skill_section_test.rs`：
- `skill_section_defaults`：enabled=false / materialize_dir=None / max_content_bytes=262144 / max_per_tenant=200 / max_active_skills=8
- `skill_section_overrides_from_toml`：TOML `[skill]` 段覆盖生效（figment 分层回归）
- `skill_section_rejects_bad_limits`：max_content_bytes < 1024 → validate Err

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p config && cargo test -p db-migration`
Expected: 编译失败（SkillSection/迁移不存在）

- [ ] **Step 3: 写实现**

实体 + 迁移（UNIQUE 约束三方言语法：SQLite/PG 允许表内 UNIQUE，PG 走约束名显式——照 goals/board 迁移既有分支形态）+ config 段 + crate 骨架 + 根 Cargo.toml 两处追加。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p config && cargo test -p db-migration && cargo test -p db-entities`
Expected: 新 3 测试 PASS；迁移链既有测试全绿（恒建全表矩阵回归）

- [ ] **Step 5: fmt/clippy 三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p config && cargo test -p db-migration
git add -A && git commit -m "feat(skill): skill 域骨架——skills 表迁移/实体/config SkillSection/crate 骨架"
```

---

### Task 2: SkillStore 实体访问 + SkillAdminService（解析校验/上限治理/物化写穿）【建议模型档位：中】

**Files:**
- Create: `crates/skill/src/store.rs`（实体访问薄层 + 行↔frontmatter 映射）
- Create: `crates/skill/src/admin.rs`（SkillAdminService 五件套 + 物化写穿）
- Create: `crates/skill/src/error.rs`（SkillError → AppError 映射）
- Modify: `crates/skill/src/lib.rs`（导出面）
- Modify: `crates/skill/Cargo.toml`（依赖：db-entities/db-core/util/util-id/sea-orm/tokio/adk-skill/serde_json/tracing.workspace = true）
- Test: `crates/skill/tests/admin_test.rs`（新建）

**Interfaces:**
- Consumes: `adk_skill::{parse_skill_markdown, validate_skill_name, SkillFrontmatter}`（锁定源码 parser.rs:13/writer.rs:48——格式校验唯一权威）；`db_entities::skills`；`db_core::Database`；`util::{AppError, AppResult}`；`util_id` 生成
- Produces:
  - `SkillAdminService::new(db: db_core::Database, cfg: SkillSection, materialize_root: PathBuf)`
  - `create(tenant_id, input: SkillInput) -> AppResult<Uuid>`：input{slug/content/enabled?} → 校验链（validate_skill_name(slug) → parse_skill_markdown 解析成功 → frontmatter.name == slug（不一致 422——防双名漂移）→ content 字节数 ≤ max_content_bytes → tenant 计数 < max_per_tenant）→ INSERT（解析产物冗余列：description/tags/allowed_tools/refs/trigger_only/version）→ 物化写穿（`{materialize_root}/{tenant_id}/{slug}.md` 同步写——失败回滚删除行，写库与落盘原子性裁定：先写文件后插行、插行失败删文件）→ 返回 id
  - `update(tenant_id, id, patch: SkillPatch{content?, enabled?, version?})`：content 变更 → 重新解析校验 + 冗余列刷新 + 物化重写；slug 不可改（V1 裁剪——改名即删除重建，偏差登记）
  - `set_enabled(tenant_id, id, enabled)`：启用 → 物化写文件；禁用 → 删物化文件（**表保留**——管理面历史不丢）；builtin=true 拒禁用（内置保护——V1 无内置数据但语义先行）
  - `delete(tenant_id, id)`：builtin=true 拒删；删行 + 删物化文件
  - `list(tenant_id) -> AppResult<Vec<wire::dto::SkillDto>>`（列表不带 content 全文）；`get_content(tenant_id, id) -> AppResult<String>`
  - 物化对账：`reconcile(&self) -> AppResult<()>`——启用行 → 文件缺失重写；物化目录多余 `.md`（无对应启用行）→ 删除；DB 权威
- 测试纪律：断言全 panic! 形态

- [ ] **Step 1: 写失败测试**

`crates/skill/tests/admin_test.rs`（sqlite 内存库迁移后测——真物化目录 tempfile）：
- `create_valid_skill_writes_row_and_file`：合法 frontmatter + body → 行存在（冗余列正确）+ 物化文件内容与 input.content 一致
- `create_rejects_bad_name_and_parse`：slug 大写/超长/含点 → 422；content 无 frontmatter → 422；frontmatter.name != slug → 422
- `create_enforces_content_and_tenant_limits`：超 max_content_bytes → 422；超 max_per_tenant → 422
- `update_refreshes_derived_columns_and_file`：改 content → description/tags 刷新 + 文件重写
- `set_enabled_toggles_materialized_file`：禁用 → 文件消失行保留；重新启用 → 文件回来
- `builtin_protected_from_delete_and_disable`：builtin 行 delete/set_enabled(false) → 拒绝
- `delete_removes_row_and_file`：删除后 get None + 文件消失
- `reconcile_restores_missing_and_removes_orphan`：手删启用行文件 + 手放孤儿文件 → reconcile → 文件恢复 + 孤儿清除
- `list_excludes_content_get_content_roundtrip`：list DTO 无 content 字段；get_content 返回全文

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p skill --test admin_test`
Expected: 编译失败（store/admin 不存在）

- [ ] **Step 3: 写实现**

store.rs：实体 find/insert/update/delete 薄封装 + frontmatter 冗余列映射函数。admin.rs：校验链 + 物化写穿（先文件后行）+ reconcile。error.rs：SkillError → AppError::Invalid（校验类）/AppError::Internal（IO 类）映射。模块注释：写穿原子性裁定（先文件后行 + 失败互补删除）与 reconcile DB 权威语义。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p skill`
Expected: 新 9 测试 PASS

- [ ] **Step 5: fmt/clippy 三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p skill
git add -A && git commit -m "feat(skill): SkillAdminService 五件套——解析校验/上限治理/物化写穿/启动对账"
```

---

### Task 3: SkillToolset 组装——PlatformToolRegistry 适配 + tenant 索引装载【建议模型档位：高（adk 集成面，锁定源码行为对齐密集）】

**Files:**
- Create: `crates/skill/src/registry.rs`（PlatformToolRegistry impl adk_core::ToolRegistry）
- Create: `crates/skill/src/runtime.rs`（tenant SkillIndex 装载 + build_skill_toolset 组装函数）
- Modify: `crates/skill/src/lib.rs`（导出面）
- Modify: `crates/skill/Cargo.toml`（如需补 async-trait/futures 等既有 workspace 键）
- Test: `crates/skill/tests/runtime_test.rs`（新建）

**Interfaces:**
- Consumes: `adk_skill::{SkillToolset, SkillToolsetConfig, ResourceAccessPolicy, load_skill_index_with_extras, SkillIndex, ValidationMode}`（锁定源码 progressive.rs:372/:239、index.rs:94）；`adk_core::{ToolRegistry, Toolset, Tool}`（tool.rs:846 同步 resolve）；平台静态工具面（crates/tools 注册表——**执行期核实点①**：其工具名枚举 API 形态，锁定消费面后快照）；`SkillSection`
- Produces:
  - `PlatformToolRegistry::new(snapshot: HashMap<String, Arc<dyn Tool>>)` impl `ToolRegistry`：resolve 查快照 + available_tools 列键——**装配期快照**（同步 resolve 签名决定的形态；静态工具面装配期可枚举）
  - `build_skill_toolset(materialize_root: &Path, tenant_id: Uuid, registry: Arc<dyn ToolRegistry>, cfg: &SkillSection) -> AppResult<Option<Arc<dyn Toolset>>>`：`load_skill_index_with_extras(materialize_root.join(tenant_id), &[])` → 空索引 → Ok(None)（零 skill 零工具面——不空挂三工具）；非空 → `SkillToolset::new(Arc::new(index), registry, SkillToolsetConfig{ resource_access: ActivatedOnly, validation_mode: Permissive（V1 裁定——mcp 动态工具不在快照，Strict 会拒绝声明 mcp 工具的 skill 激活；偏差预案见 §风险 2）, max_active_skills: cfg.max_active_skills, ..框架默认 })` → Some(Arc::new(toolset) as Arc<dyn Toolset>)
  - 索引装载纪律：`load_skill_index_with_extras(root=tenant 物化目录)`——项目本地/extra 去重语义天然适配（物化目录即唯一 extra，无重名冲突面）；解析失败行框架 warn 跳过（索引装载不因单个坏文件失败——管理侧已校验，物化损坏容错）
  - 模块注释：快照形态裁定（同步 resolve vs 异步 Toolset::tools 的错位——mcp 动态工具 V1 不参与解析的边界）+ Permissive 裁定理由 + 升级路径（Strict + 动态注册表留后续批次）
- 测试纪律：断言全 panic! 形态；工具假实现（MockTool 名字表）

- [ ] **Step 1: 写失败测试**

`crates/skill/tests/runtime_test.rs`（tempfile 物化目录 + admin service 预置两个 skill）：
- `empty_tenant_returns_none`：零 skill tenant → build_skill_toolset → Ok(None)
- `nonempty_tenant_builds_toolset_with_three_tools`：预置 1 skill → Some(toolset)；`toolset.tools(ctx假).await` 含 list_skills/load_skill/load_skill_resource 三名（ctx 用框架 ReadonlyContext 假实现或工具集测试可达面——执行期按框架测试形态对齐）
- `registry_resolves_snapshot_tools`：PlatformToolRegistry 快照 {alpha, beta} → resolve("alpha") Some / resolve("gamma") None / available_tools 排序全列
- `skill_load_activates_declared_tool`：skill A allowed_tools=["alpha"]（快照含 alpha）→ 经 toolset 走 load_skill 工具 execute → 激活后 tools(ctx) 追加 alpha（SkillToolset 框架行为端到端——验证装配正确性）
- `validation_permissive_tolerates_unknown_tool`：skill B allowed_tools=["not-in-snapshot"] → load_skill 激活成功（Permissive）、tools 不追加未知工具

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p skill --test runtime_test`
Expected: 编译失败（registry/runtime 不存在）

- [ ] **Step 3: 写实现**

registry.rs 快照形态 + runtime.rs 组装函数（按 Produces 顺序）；Toolset::tools 的 ctx 参数用框架假实现（board/subagent 域测试同款先例——执行期核对）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p skill`
Expected: 新 5 测试 PASS；admin_test 回归全绿

- [ ] **Step 5: fmt/clippy 三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p skill
git add -A && git commit -m "feat(skill): SkillToolset 组装——PlatformToolRegistry 快照适配/tenant 索引装载/渐进披露端到端"
```

---

### Task 4: wire SkillDto + capabilities 能力名 + http-api 管理 API + 权限码【建议模型档位：中（形态对标 mcp_servers 路由）】

**Files:**
- Modify: `crates/wire/src/dto.rs`（`SkillDto` + ts export）
- Modify: `crates/wire/src/lib.rs`（`pub const CAPABILITY_SKILL: &str = "skill"`——能力名常量区追加；**PROTOCOL_VERSION 不动**注释留痕）
- Modify: `crates/authz/src/perms.rs`（`pub const SKILL_MANAGE: &str = "skill:manage"` + 导出清单）
- Modify: `crates/db-migration/src/m20261206_000004_skill.rs`（perm_items 种子追加 `skill:manage`——权限码维护只经迁移纪律，设计 §4.1）
- Create: `crates/http-api/src/routes/skills.rs`（管理端点五件）
- Modify: `crates/http-api/src/routes/mod.rs` + `crates/http-api/src/lib.rs`（路由注册：GET/POST `/api/skills`、PATCH/DELETE `/api/skills/{id}`、GET `/api/skills/{id}/content`）
- Modify: `crates/http-api/src/state.rs`（`#[cfg(feature = "skill")] pub skill: Option<Arc<skill::SkillAdminService>>` 挂点——mcp 同款；feature 名执行期核对 http-api Cargo.toml feature 清单，无则新增）
- Modify: `crates/http-api/Cargo.toml` + `crates/server-core/Cargo.toml`（feature "skill" 清单追加——连带行为矩阵口径）
- Modify: `docs/superpowers/specs/2026-11-22-adk-agent-design.md` §4.1 端点表追加 skill 行（文档同步——管理 API 与 MCP 行同款措辞：V1 前端无页）
- Test: `crates/wire/tests/skill_dto_test.rs`（新建）+ `crates/http-api/tests/skills_route_test.rs`（新建）

**Interfaces:**
- Consumes: `SkillAdminService`（Task 2 五件套）；routes/mcp_servers.rs 三形态（svc() cfg 门 404 兜底/require_perm/Body→Input 映射）；`authz::perms` 常量形态；wire DTO ts-rs export 形态（McpServerDto 同款）
- Produces:
  - `SkillDto`：`{ id, slug, version: Option<String>, description, tags: Vec<String>, allowedTools: Vec<String>, triggerOnly, builtin, enabled, createdAt, updatedAt }`（**无 content**——全文走 GET /content 端点）；映射函数落 server-core 或 skill crate（**裁定：落 skill crate**——admin.rs 内 `to_dto`，wire 保持纯协议 crate，subagent P3 同款裁决）
  - 端点语义：GET list（列表 DTO）/POST create（body: slug/content/enabled?）/PATCH（body: content?/enabled?/version?）/DELETE/GET content；权限门全 `SKILL_MANAGE`；svc 未装配 404 兜底；校验失败 422（error_map 既有映射）
  - capabilities："skill" 能力名由 server-core 装配段追加（Task 5）——本任务只落常量
  - perm_items 种子：`skill:manage` 进迁移（新库播种 + 既有库升级路径同批生效）
- ts 绑定：执行期 `pnpm` 导出流程再生（前端零消费——仅协议面完备性）

- [ ] **Step 1: 写失败测试**

`crates/wire/tests/skill_dto_test.rs`：
- `skill_dto_serializes_camel_case`：serde_json 字段断言（allowedTools/triggerOnly）
- `capability_skill_name`：常量断言 "skill"
- `protocol_version_unchanged`：常量断言不变（防误 bump——与 subagent v4 断言同款反向形态）

`crates/http-api/tests/skills_route_test.rs`（goals_route_test 夹具形态 + skill feature 开启面）：
- `create_and_list_skill_roundtrip`：POST 合法 skill → 200 id；GET list → 1 条 DTO（无 content 字段）
- `create_invalid_returns_422`：坏 frontmatter → 422
- `patch_enabled_toggles`：PATCH enabled=false → list enabled=false
- `get_content_returns_fulltext`：GET /content → 全文
- `delete_skill`：DELETE → list 空
- `route_requires_skill_manage_perm`：无 skill:manage 权限用户 → 403（既有权限面回归形态）；无 token → 401

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p wire --test skill_dto_test && cargo test -p http-api --test skills_route_test`
Expected: 编译失败（DTO/路由/权限码不存在）

- [ ] **Step 3: 写实现**

wire 两文件 + perms 常量 + 迁移种子追加 + 路由五件（mcp_servers.rs 同构）+ state 挂点 + feature 清单 + 设计文档 §4.1 行追加。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p wire && cargo test -p http-api && cargo test -p authz && cargo test -p db-migration`
Expected: 新 9 测试 PASS；既有路由/迁移链回归全绿

- [ ] **Step 5: fmt/clippy 三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p wire && cargo test -p http-api && cargo test -p db-migration
git add -A && git commit -m "feat(wire/http-api): skill 管理 API 五端点 + SkillDto + skill:manage 权限码种子 + capabilities 常量"
```

---

### Task 5: server-core 装配——kill switch 三断面 / 两分支同构 / tools 组装 / capabilities / 启动对账【建议模型档位：高（装配面依赖顺序与两分支纪律）】

**Files:**
- Modify: `crates/server-core/src/lib.rs`（`assemble_skill` + materialize_root 解析 + 启动 reconcile spawn + CombinedToolset member 追加 + capabilities push + DomainServices/http state 注入）
- Modify: `crates/server-core/Cargo.toml`（依赖 skill crate + feature "skill"）
- Modify: `bins/server/Cargo.toml`（如 feature 继承面需要——执行期按 mcp feature 继承形态核对）
- Test: `crates/server-core/tests/skill_assembly_test.rs`（新建）

**Interfaces:**
- Consumes: `SkillSection.enabled`（kill switch 总开关）；mcp toolset 装配段形态（server-core lib.rs:340-370：装配失败 warn 忽略 member 不进）；`assemble_http_state`（:508）注入面；capabilities push 面（:436-451）；serve 两分支公共域装配段纪律（:44-59 + 注释"域装配段与 cluster 分支共用防漂移"）；`config` data 目录解析（materialize_dir 默认 {data}/skills——**执行期核实点②**：既有 data 目录基准路径形态，storage fs root 或显式 data 配置，对齐后取默认）
- Produces:
  - `assemble_skill(cfg, db) -> Option<SkillAssembly>`：enabled=false → Ok(None)（零装配）；true → materialize_root 解析（目录不存在创建）→ `SkillAdminService::new` → `reconcile()` 启动对账（失败 **panic**——kill switch 开启而对账失败是配置级故障，build_schedule_store 同款纪律；注释留痕）→ 返回 `SkillAssembly { admin: Arc<SkillAdminService> }`
  - **工具集装配**（tools_set 组装段）：assembly Some → 按 tenant 逐个 build_skill_toolset？——**裁定：V1 工具集按"默认租户"装配**（装配段已有 default_tenant 先例——goal 装配消费面；多租户动态 per-request 工具集是框架 Toolset::tools(ctx) 能力范畴，V1 单默认租户即可用，多租户全租户工具面留后续批次，deviations 登记）：`build_skill_toolset(root, default_tenant, platform_registry, cfg)` → Some(toolset) → `members.push`（与 mcp toolset 同槽同构）
  - **PlatformToolRegistry 快照来源**：装配段既有平台静态工具注册点（tools/builtin-tools 构造处）——快照工具名→实例映射传入 registry（**执行期核实点③**：静态工具面在装配段的可达形态；board/subagent 工具走 runtime_toolsets 不进快照——skill allowed-tools V1 只解析核心静态工具面，边界注释留痕）
  - **两分支同构**：`assemble_skill_for_serve` 单入口，solo/cluster 公共域装配段同点调用（goal/mcp 同款防漂移纪律）
  - **http state**：`Inner.skill` 注入（feature 门控 Option 槽——Task 4 挂点）；http-api svc() 门消费
  - **capabilities**：assembly Some 且 build 成功 → `capabilities.push(wire::CAPABILITY_SKILL)`（goal 同款：装配成功才上报，降级零上报——health 是能力探针）
  - 模块注释：kill switch 三断面图（admin 服务/工具集 member/capabilities 全零）+ 默认租户裁定 + 快照边界
- 测试纪律：断言全 panic! 形态

- [ ] **Step 1: 写失败测试**

`crates/server-core/tests/skill_assembly_test.rs`（真 sqlite + tempfile 物化目录 + admin service 预置）：
- `disabled_section_zero_assembly`：enabled=false → assemble None + DomainServices capabilities 不含 "skill" + CombinedToolset members 不含 skill 工具集
- `enabled_section_wires_all_three`：true → admin 就绪 + reconcile 幂等（二次调用零变化）+ capabilities 追加 "skill" + 组装后工具集在 members（经 CombinedToolset 可达面或 members vec 断言——按装配可达面裁定）
- `reconcile_failure_panics_when_enabled`：物化目录不可写（只读目录模拟）→ 装配 panic（配置级故障纪律）
- `empty_tenant_no_toolset_member`：enabled=true 但零 skill → members 不含 skill 工具集（空索引 Ok(None) 路径）但 admin 就绪 + capabilities **仍上报**（管理面可用与工具面独立——裁定留痕：能力位表态"域开启"非"有 skill"）
- `toolset_member_resolves_after_install`：装配后经 admin create 新 skill → 重跑 build_skill_toolset 路径含新工具（运行时重装载路径——**执行期核实点④**：toolset 是装配期快照，install 后需重建 member；V1 裁定"install 后下一次 agent 装配周期生效"（配置变更整套重建先例——best-practices §6 MCP 行"model_changed 式整套重建，工具集同理"），本任务先落重建函数，热重建触发挂 goal/model 变更链属后续接线，deviations 登记）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p server-core --test skill_assembly_test`
Expected: 编译失败（装配函数不存在）

- [ ] **Step 3: 写实现**

server-core 装配段（按 Produces 顺序；materialize_root 解析 + reconcile spawn 于装配内同步调用——非后台任务，启动路径阻塞语义与 db migrate 同级）；http state 注入；capabilities push。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p server-core`
Expected: 新 5 测试 PASS；既有 goal/board/subagent/mcp 装配套件回归全绿

- [ ] **Step 5: fmt/clippy 双面三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p server-core && cargo test --features cluster -p server-core
git add -A && git commit -m "feat(server-core): skill 装配接线——kill switch 三断面/两分支同构/CombinedToolset 追加/启动对账"
```

---

### Task 6: 端到端集成测试 + 偏差登记收尾【建议模型档位：中（全链组装，无新逻辑）】

**Files:**
- Create: `crates/skill/tests/e2e_test.rs`（新建——Rust 端全链集成）
- Modify: `docs/superpowers/specs/2026-12-05-adk-rust-best-practices.md`（§132 版本事实更正：adk-skill/adk-plugin 3.0.0 已发布，2.x 混入风险消除——本次调研实证；§205/§300 状态更新）
- Test: 全 workspace 回归

**Interfaces:**
- Consumes: Task 2/3/5 全部产物（真 sqlite + tempfile 物化 + 假 LLM 或工具集直驱——不依赖真模型）；goal/board 集成测试 Rig 形态先例
- Produces:
  - `e2e_install_activate_load_resource_guard`：admin create（skill 带合法 allowed_tools 引用快照工具）→ enable → build_skill_toolset → tools 含三核心工具 → 经工具面 list_skills 列出 → load_skill 激活（激活后快照工具浮现——session state 经框架假 ctx）→ load_skill_resource 请求 `../escape` 路径 → 框架穿越防护拒绝（锁定源码 progressive.rs:589-623 行为端到端实证）
  - `e2e_disable_removes_surface`：set_enabled(false) → reconcile → 重建 toolset → 三工具消失（list 为空索引 None 路径）
  - `e2e_reconcile_converges_across_restart`：手删物化文件模拟"另一节点写库本节点未物化"→ reconcile → toolset 恢复完整（cluster 多节点收敛语义实证）
  - 文档同步：best-practices 三处更正（执行期留痕，不属代码验收但入本任务清单）

- [ ] **Step 1: 写失败测试**

`crates/skill/tests/e2e_test.rs`：上述三链（每步断言落点：行状态/文件存在性/工具面名单/拒绝错误码）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p skill --test e2e_test`
Expected: 编译失败或断言失败（装配/重建路径缺口暴露）

- [ ] **Step 3: 写实现/修补**

e2e 暴露的装配缺口修补（预期集中在重建函数与 reconcile 时序——编译器/断言暴露清单为准）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test --workspace`
Expected: 新 3 测试 PASS；全套件回归绿

- [ ] **Step 5: fmt/clippy 双面三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
git add -A && git commit -m "test(skill): 端到端集成三链（安装→激活→资源穿越防护/禁用收面/跨重启对账收敛）+ best-practices 版本事实更正"
```

---

## 计划完成标准

- `cargo test --workspace` 全绿，本计划交付约 **29 个 Rust 测试**：
  - config 3（默认/覆盖/校验拒）+ admin 9（写穿/双校验/上限/更新刷新/启停物化/内置保护/删除/对账/列表形态）
  - runtime 5（空租户/三工具/快照解析/激活浮现/Permissive 容忍）+ wire 3（DTO camelCase/能力名/版本不动）+ http-api 6（往返/422/启停/全文/删除/权限）
  - server-core 5（kill switch 三断面/三接线/对账失败 panic/空租户形态/install 后重装载）+ e2e 3（激活全链+穿越防护/禁用收面/跨重启收敛）
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警；默认面与 `--features cluster` 面均编译通过；装配类任务收尾 `-p 单跑` 验收
- **契约对齐检查**（执行 Task 3 前立即做）：上游契约快照逐项核对（SkillToolsetConfig 字段默认值/tools(ctx) 签名/激活 state 键/validate_resource_path 行为——均以锁定源码为唯一权威），出入以锁定源码为准修订 Consumes 块
- **协议验收**：PROTOCOL_VERSION 保持 4（不 bump——无 SSE 变体裁决）；health capabilities 带 "skill"（enabled 且装配成功时）；旧客户端零影响（纯 REST 新端点 + capabilities 数组追加）
- **集成验收（全部本地可跑，无外部依赖）**：
  1. 管理全链：POST 创建 → 列表 → PATCH 启停 → GET 全文 → DELETE（Task 4 覆盖）
  2. 运行时全链：install → enable → agent 工具面出现 list_skills/load_skill/load_skill_resource → 激活后业务工具浮现 → 资源穿越被框架防护拒绝（Task 3/6 覆盖）
  3. kill switch 三断面：enabled=false → 管理服务 404 兜底/工具集缺席/capabilities 不带（Task 5 覆盖）
  4. 多节点收敛语义：DB 单源 + 启动对账（Task 6 跨重启链覆盖）
- **登记 deviations（执行期裁决留痕，`.superpowers/sdd/progress.md` 既有惯例）**：
  ① best-practices §132"adk-skill registry 无 3.0.0"**已过时**——本次调研 crates.io 实际下载验证 adk-skill-3.0.0/adk-plugin-3.0.0 均已发布且 adk-agent-3.0.0 直接声明依赖；开 feature 无 2.x 混入；Task 6 文档更正
  ② 设计文档 feature 图 216 行"plugin/skill `= [\"mcp\"]`"与锁定源码不符——adk-skill/adk-plugin 无 mcp feature（mcp 在 adk-tool）；skill 域对 mcp 管理面的依赖是运行时工具供给非 crate feature；Task 6 顺带留痕
  ③ plugin 域零交付（插件包格式不自造/plugin feature 不开/EnhancedPlugin 不接）——adk-plugin 3.0.0 仅作为传递依赖进树；未来吃现成生态时清单格式兼容 Claude Code plugin.json（best-practices §149 权威）
  ④ skill allowed-tools 解析 V1 只覆盖平台静态工具面快照；mcp 动态工具不参与（同步 resolve vs 异步 Toolset::tools 错位）——validation_mode 用 Permissive 兜底；Strict + 动态注册表留后续批次
  ⑤ skill 工具集 V1 按默认租户装配（单租户可用）；多租户全租户动态工具面（per-request tenant ctx → tenant 索引）留后续批次
  ⑥ install 后工具集热重建触发链（配置变更整套重建先例）本计划只落重建函数，挂接 model_changed 式自动重建留后续接线批次
  ⑦ 同名多版本/slash commands/zip 包安装/资源文件上传/独立 probe 端点/admin-cli 导入/ContextCoordinator 接线/vertex-skill-registry/cortex skills_catalog 三段式注入——全部 V1 裁剪（范围裁剪表）；多版本与 zip 两条是 cortex 形态参照的显式偏差
  ⑧ 物化写穿原子性为"先文件后行 + 失败互补删除"的应用层补偿（非事务）——极端崩溃残留由启动 reconcile 收敛兜底
  ⑥补充（T5 评审 I-2 裁决，2026-12-06）：装配段 build_skill_toolset **Err** 时 warn 忽略 member 不进，但 capabilities **仍上报**（skill_caps_ready 取 (admin, true)——T5 报告原"assembly Some 且 build Ok 才上报"描述与代码不符，以代码为准）——能力位表态"域开启"非"有工具面"（board 同款，管理面可用与工具面独立）；测试锁定 skill_assembly_test::build_err_caps_still_reported（Err 触发机制：租户物化路径被同名文件占据 → 框架 discover_convention_files 报 InvalidSkillsRoot）。T5 评审 I-1 同批落地：reconcile_failure_panics_when_enabled 更名 materialize_root_uncreatable_panics（实际 panic 点是装配期 create_dir_all）+ 新增 reconcile_write_failure_panics_when_enabled 锁定 reconcile 直败场景（租户目录文件占位 → 对账重写 create_dir_all 必败）
- 零回归红线：mcp/goal/board/subagent 四域全套件零行为变化——本计划对既有 crate 的改动面收敛为：db-entities/db-migration/authz/wire/config 五处追加型改动 + http-api/server-core 各一个 feature 门控段；agent crate **零改动**
