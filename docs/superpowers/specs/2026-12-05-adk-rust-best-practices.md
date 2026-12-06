# adk-rust 3.0.0 最佳接入实践

> 日期：2026-12-05
> 依据：对 adk-rust 3.0.0（crates.io 锁定源码）与 cortex-agent 自研 CortexAgent（借鉴 OpenAI Codex）的 9-agent 对比审查（3 测绘 + 5 维度对比 + 1 综合，339 次源码抽查），及后续针对性源码验证。所有 文件:行号 均已核实。
> 目标：让 adk-agent 会话 Agent 平台在"内核治理底座不丢"的前提下，把 codex/cortex 验证过的韧性、长会话与扩展能力全部吃到。

---

## 0. 总纲：三条不动摇的结论

1. **内核用内置 `LlmAgent` + `Runner`，不换。** 两者是同一 `adk_core::Agent` trait 下的两种哲学：内置是"平台治理内核"（功能广、治理深、运行韧性薄），cortex 的 CortexAgent 是"任务执行内核"（韧性厚、自愈强、治理缺位——`RunnerConfig` 治理面 10 字段全部显式置 `None`，`stream.rs:687-697` 注释自认）。服务端多租户平台的硬性底线（审批、审计、kill switch、预算）内置全走框架契约，cortex 全弃；底线缺失比增强缺失致命。
2. **韧性/体验全部补在薄适配层与配置上，零侵入内核。** 五维度对比 2:2:1 平手，但内置的两个胜项（审批治理、生态广度）是底线项，cortex 的两个胜项（压缩、韧性）全部可以在不碰内核的情况下后补——本文第 2-5 章就是补法。
3. **任何自研扩展（子代理引擎、压缩策略、审批规则库）必须挂在 adk 的扩展点上，禁止绕过 Runner。** cortex 的前车之鉴：`child_loop.rs:290` 直调 `agent.run` 配自建 ctx，子 run 脱离预算/审计/kill switch/审批，树对框架不可见。

---

## 1. 现状基线（已就位，不要动）

| 项 | 现状 | 位置 |
|---|---|---|
| 依赖六件套 | adk-core/model/agent/runner/session/tool 3.0.0，`default-features=false` 精确裁剪 | `Cargo.toml:91-96` |
| agent 装配 | 内置 `LlmAgentBuilder` + `Runner::builder()`，唯一入口 | `crates/agent/src/builder.rs:51,65` |
| 压缩三层 | intra（100k 阈值）/ events（20 轮换）/ context（TruncationCompaction 60k） | `crates/agent/src/compaction.rs` |
| 审批桥接 | `tools::ApprovalStore` 窄 trait + `AdkConfirmationBridge` + tool_confirmation 事件 | `crates/tools/src/approval.rs` |
| MCP | `adk_tool::mcp::McpToolset`（rmcp 底座，`pub use rmcp` 再导出）+ mcp-admin 管理域 | `Cargo.toml:96`、`crates/mcp` |
| 会话 | `adk_session::SessionService` trait 的自研 DB 三库实现 | `crates/session-store` |

---

## 2. 韧性补强（P0——内置内核最大的短板，全部零侵入可补）

已核实的内核四个韧性空洞：

| 空洞 | 内核行为 | 证据 |
|---|---|---|
| LlmAgent 主循环层零重试 | agent 层对模型失败不重试（仅超窗压缩重发一次 + hooks 兜底）；**但 adk-model client 层有默认开启的统一重试**（见下），实际调用链有韧性 | `llm_agent.rs:4832-4899,5972-5992` |
| 空轮硬失败 | 仅 thinking/空白的响应直接 `empty_response_error` → Err，**不走** `recover_model_error` | `llm_agent.rs:5324-5333` |
| 超步数硬截断 | `max_iterations`（默认 100）超限 `yield Err`，无收尾轮 | `llm_agent.rs:4471-4477` |
| 工具失败上抛 | 不接 hook 时弱工具（MCP/外部 API）故障以 Err 终止 run | `llm_agent.rs:5972-5992` |

**重要修正（2026-12-05 复核）**：adk-model 3.0.0 有完整统一重试模块 `src/retry.rs`（819 行），`RetryConfig` **默认开启**（`enabled: true, max_retries: 3, initial_delay: 250ms, max_delay: 5s, backoff_multiplier: 2.0`），错误分类清晰（`is_retryable_status_code`：408/429/5xx/520-524/529；402 付费类不重试），**尊重服务端 Retry-After**（`max_server_delay: 60s` 内采纳），openai/anthropic client 均暴露 `with_retry_config`。我们 `crates/llm/src/factory.rs:38` 用 `AnthropicClient::new(cfg)` 默认构造——**重试已默认生效，无需自建**。

**补法（按性价比排序）：**

1. ~~模型调用重试下沉~~ → **改为确认项 + 按需调优**（P1 降级）。默认 RetryConfig 已覆盖限流/不可用/超时类错误；多租户高限流场景可经 `with_retry_config` 调 `max_retries`/`initial_delay`/`max_server_delay`。**残差两项确实没有**（可 P2 观察）：流中断无"断流整请求重试"（cortex `model_call.rs:69-82` 独有）；thinking/采样参数错误清参兜底（cortex `model_call.rs:347-487` 独有，且其实现靠 error_message 关键词匹配，脆弱）。
2. **薄 wrapper Agent 做终局软收尾**（P0）。实现 `adk_core::Agent`，内部委托 `LlmAgent`，捕获两类终局错误后补一轮：追加一次禁用工具的纯文本总结 run（复用同一 session），把"整轮上下文价值"保住。参考：cortex `degrade.rs`（关工具 + MAX_STEPS 总结 prompt，断流/超窗均有回退文案）。
3. **注册 `invocation_hooks`**（P0，几行代码）。`RunConfig.invocation_hooks` 七类钩子：`on_model_error` 返回 fallback 应答（备用模型或兜底文案，`llm_agent.rs:5972-5992` 按序询问 hooks——不注册等于白丢内核唯一恢复点）；`on_tool_error` 把工具失败转 `{error}` JSON 回填模型而非上抛。注意：Guardrail 与 ResourceExhausted 类错误被排除在兜底外，预算超限需在上层另行出解释性事件。
4. **`before_model` 回调做 FC/FR 配对归一化**（P1）。删孤立 FunctionResponse、为孤立 FunctionCall 补 aborted 占位（空 id 合成唯一 id）——历史裁剪或模型切换后的孤儿对会触发严格 provider 400 且内核不兜底。参考：cortex `model_call.rs:128-133,213-301` 已验证该归一化是刚需。
5. **自定义长耗时工具在工具体内响应取消**（P1）。工具体内用 `tokio::select!` 检查 `ctx.is_cancelled()`——内核工具体内无取消检查点，取消靠 Runner drop 整条流，正在写的文件/在飞 HTTP 无机会清理；附带 `catch_unwind` 提取 panic payload 回填。参考：cortex `tool_exec.rs:46-133`。

---

## 3. 上下文管理与压缩

### 3.1 不用做：检查点回放（框架已内建）

`adk-runner-3.0.0/src/intra_compaction.rs:10-11`："each compaction is also recorded as a compaction event and later runs start from the summary"。`RunCompactor` 直接持有 `MutableSession`（`runner.rs:1349-1352`），压缩即落库、重启天然恢复。cortex 需要自建检查点是因为它弃用 runner 持久化、自管内存 transcript；adk 架构下这是白拿的。

### 3.2 立刻改：`build_intra` 三条配置（P0，一个函数三行）

`crates/agent/src/compaction.rs:15-33` 现状没吃上三个已验证的口径：

| 改动 | 现值 | 建议值 | 动机 |
|---|---|---|---|
| `chars_per_token` | 4 | **3** | 默认 4 字符/token 对中文（1 token≈1.5 字符）系统性低估 → 冷启动漏压缩；调 3 估算偏保守，提前触发 |
| `token_threshold` | `Some(100_000)` 固定 | **`None` + 调 `context_window_fraction`** | 固定 100k 对 128k 窗口占 78% 已偏晚、对 200k 又偏早；fraction 模式跟随模型窗口，换模型不出错 |
| `background` | `false` | **`true`** | 后台摘要：低于 `background_fraction` 即提前起摘要，"swaps it in before a later model call, **in this run or the session's next**"（`adk-core intra_compaction.rs:90-94`）——跨 run 换入，顺带缓解冷启动 |

### 3.3 P1/P2：自定义 `CompactionStrategy`（替换 `TruncationCompaction`）

trait 是为替换设计的（`adk-runner compaction.rs:106-117`）：

```rust
#[async_trait]
pub trait CompactionStrategy: Send + Sync {
    async fn compact(&self, events: Vec<Event>, budget: usize) -> Result<Vec<Event>, AdkError>;
}
```

自定义 `SummaryPreservingCompaction` 实现：LLM 摘要旧历史（`CompactionConfig` 可传任意 `Arc<dyn Llm>`，支持 compact_model 与主模型分离）+ **user 原文保留**（NEW_TASK/任务指令类 user 消息不摘要）+ 精细切点（工具调用组+夹带图片不切断；`adk_core::history::balanced_cut` 是 pub 的，FC/FR 配对保护可复用）。我们项目 `compaction.rs:54` 现在的 `TruncationCompaction { preserve_recent: 8 }` 只砍不摘，长会话丢任务目标。

### 3.4 已验证的边界（不要浪费时间尝试）

- **`CompactionStrategy` 拿不到 session、不掌握触发权**：签名只有 `(events, budget)`；触发判定在 runner 内部 `compact_history`（`adk-runner intra_compaction.rs:232-238`，`max(字符估算, provider 上报值)` 双口径），`IntraCompactionConfig` 8 字段无"初始占用/种子"注入口。**usage 种子没有 trait 落点。**
- **builder 无 HistoryCompactor 整体替换口子**：只有 `intra_compaction_config` / `intra_compaction_summarizer` / `context_compaction` 三个 setter（`adk-runner builder.rs:70-78`）。能自定义到策略级，不能换触发机制。
- **工具内不能直接调压缩器**：`ToolContext`（`tool.rs:470`）不是 `InvocationContext`，而 `HistoryCompactor::compact` 签名要求后者——"工具亲手压缩"走不通，走 §3.7 的请求-执行间接闭环。

### 3.7 主动压缩三层方案（已验证，全部基于已有 pub trait，零内核改动）

**核心发现：`HistoryProcessor` 是官方留给压缩类历史改写的挂点**——文档原文（`adk-core callbacks.rs:261-266`）：*"Receives the history the agent continues from and returns its replacement: later steps of the turn append to the returned contents, so a compaction runs once and carries over"*。每轮模型调用前执行、可整体替换历史、本轮后续直接继承；执行顺序在 runner 压缩器之前（`llm_agent.rs:4504` → `4533`），它主动压完 runner 阈值判定自然不触发。这是 cortex"agent 层主动压缩"在 adk 的合法形态，比 §3.3 的 CompactionStrategy 更强（CompactionStrategy 只能被动等 runner 判定）。

| 层 | 组件 | 依赖的 adk API | 量级 |
|---|---|---|---|
| 1. 查询 | `get_context_remaining` 自查工具 | `ToolContext::session()`（`tool.rs:508`）+ `estimate_content_tokens`（pub）+ `Llm::context_window()` + usage 种子 | 半天 |
| 2. 主动压缩 | 自定义 `HistoryProcessor`（自持摘要 `Arc<dyn Llm>`，切点用 `adk_core::history::balanced_cut` 保 FC/FR） | callbacks HistoryProcessor 挂点 | 2-3 天 |
| 3. 主动请求 | `compact_context` 工具：返回层 1 占用信息 + session state 写 `compact_requested=true`；层 2 下一轮即执行 | `ToolContext` + session state | 随层 2 顺带 |

闭环：模型查 → 请求压缩 → **下一轮模型调用即生效**（HistoryProcessor 每轮跑，无需等下个 run）。压缩记录落库无需自己做——runner 压缩事件自动落库；若 processor 自行压缩，`EventActions.compaction: Option<EventCompaction>`（`event.rs:97-99`）+ `ctx.set_actions()` 可挂记录，终态判定已正确排除压缩记录（`event.rs:441-442`）。

### 3.5 P2：run 前预压缩器（usage 种子的完整形态）

种子问题的真实窗口只有"新 run 首次模型调用前"（`reported = None`，纯估算；run 中间 runner 自己的 max 双口径会兜住）。落点在薄适配层 `AgentService`：

- run 启动前读 session 最后一条带 usage 的事件（`adk-core model.rs` 事件带 `usage_metadata`），持久化到 session state 一个 key（下个 run 读它）
- 超阈值则先对 session 历史跑一次压缩（复用 `balanced_cut` + 3.3 的摘要器），再放行 runner
- 用现有 `SessionLease` 做在飞互斥

### 3.6 P1：长会话可观测面（低成本高感知）

- **`get_context_remaining` 自查工具**：普通 `adk_tool::Tool` 注册进 Toolset，读 usage 种子 + IntraCompaction 阈值，近闸时引导模型收尾。参考：cortex `context_tool.rs`。
- **SSE 用量推送**：runner 已把压缩记录为 session 事件，差的只是读出口——http-api 轮询/事件推送用量即可。

---

## 4. 提示词分层纪律（P0，零代码成本，直接决定 token 成本）

内核已有分层骨架（`llm_agent.rs:406-442`），用对即可：

| 层 | 内核机制 | 放什么 |
|---|---|---|
| 缓存锚点 | `static_instruction`（永不模板化，独立 system content） | 租户静态指令、平台规则、**启动时探测的环境清单**（python/node 运行时，参考 cortex `env_probe.rs`，几十行） |
| 动态层 | `instruction` 支持 `{key}` / `{key?}` / `{app:key}` / `{artifact.name}` 会话状态占位符 | 时间、goal 摘要、易变状态 |
| 结构化输出 | `output_schema`/`output_type`/`output_key` | 有结构化产出需求的场景（内置纠错重试 3 次，`llm_agent.rs:5336-5381`，cortex 完全没有的能力，要用起来） |

红线：volatile 内容混进 `static_instruction` 会整段击穿 provider 缓存。runner 另有 prompt cache（按 agent 为 key 创建/轮换，`runner.rs:1534-1637`）。

---

## 5. Skill 体系（P2）

- **内核积木现成**：开 `adk-agent` 的 `skills` + `skills-progressive-disclosure` feature → builder 获得 `with_skills` / `with_auto_skills` / `with_skills_from_root`（`SkillIndex` + `SelectionPolicy` + `max_skill_chars` 预算；渐进披露 = 正文按需拉取）。**SKILL.md + YAML frontmatter 格式与 Claude Code 生态同构**，社区现成 skill 大概率直接能吃。
- **版本事实**（2026-12-06 更正）：`adk-skill` / `adk-plugin` 3.0.0 **均已发布到 registry**（crates.io 实际下载验证），adk-agent 3.0.0 直接声明依赖——开 feature 无 2.x 混入风险。原"registry 无 3.0.0、3.0.0 系经 `dep:` 引入会拉 2.x"的判断已过时作废；skill 域已按 adk-skill 3.0.0 锁定源码落地（`crates/skill`，2026-12-06 收官）。
- **平台层自建**（参照 cortex `server/skill_install.rs` 形态，约 1400 行）：install/upload/delete API、uuidv7 身份 + 同名多版本、组织授权（我们已有 authz/双向闭包底座）、压缩包解包路径校验、内置 skill 保护。
- **决策点**：内置注入位置由 adk-skill 决定；若要 cortex 式"catalog 进 stable 前缀 + read_skill 常驻 + @mention 走 user-role 第三条不持久化"的字节稳定三段式，需自建注入内核（约 1500 行）。**建议先用内置 feature 跑通，缓存命中率不达标再升级自建。**
- slash commands：与内核无关，属 wire 协议 + 前端解析约定（`/xxx` → prompt 模板或工具调用），随前端做，量很小。

## 6. MCP（已就位，补装配端即可）

`crates/mcp` + `mcp-admin` 已合并。剩余工作：把 mcp-admin 管理的 server 配置动态装配成 `McpToolset` 注入 builder（`AgentBuildContext.tools` 已是 `Arc<dyn adk_core::Toolset>`，组合多个 Toolset 即可），配置变更时触发 `model_changed` 式整套重建（builder.rs 注释已约定模型变化整套重建，工具集同理）。

## 7. 扩展面辨析：hooks vs plugin（V1 不开 plugin feature）

| 层次 | 机制 | 要 feature 吗 | V1 建议 |
|---|---|---|---|
| 调用级钩子 | `RunConfig.invocation_hooks` 七类（before/after agent、before/after model、before/after tool、`on_tool_error`、`on_model_error`） | ❌ 不需要 | **用这个**（第 2 章韧性补强全靠它） |
| Runner 级插件 | `adk-runner` `plugins` feature → `adk-plugin` crate `PluginManager`（before_run/on_user_message/on_event/after_run） | ✅ | V1 不开（2.x 依赖，等真有第三方扩展注册需求） |
| 调用拦截 | `adk-agent` `enhanced-plugins` feature → `EnhancedPlugin` 四拦截点 | ✅ | V1 不开 |

Claude Code 式"插件包"（plugin.json 清单 + 可安装分发）：**任何框架都不给，是平台层产品功能**。V1 不做统一包格式；skill 与 MCP 两条通道各自跑通，未来要吃现成生态时清单格式再兼容 Claude Code plugin.json。

## 8. 审批与确认（平台底线，用好内核的完整闭环）

内置确认门是五维度对比中 A 胜出的核心，全部走框架契约，接上即得：

- **三源策略并集**：builder `ToolConfirmationPolicy` ∪ `ctx.requires_tool_confirmation` ∪ `RunConfig.tool_confirmation_decisions`（`llm_agent.rs:1741-1756,3272`）
- **held call 跨 run 挂起-幂等恢复**：Pending 工具不执行、确认事件终止 run，决策持久于 ApprovalStore，下次 run 首个模型调用前按同 ID 重派发（`llm_agent.rs:4154-4196,5711-5720`）——我们的 `AdkConfirmationBridge` 已桥接
- **P2 增强：standing approvals 常驻规则库**。在 `ToolConfirmationHandler`（`RunConfig.tool_confirmation_decisions` 同层）实现"总是允许此类工具/参数前缀"：TTL 缓存 + 命中审计 + 仅认可协议本身发出的 offer（防伪造回填）。内置按工具名 Never/Always 粒度太粗，编码场景逐条审批不可用；用户会绕过审批的宽松配置，规则库是安全与可用性的折中。参考：cortex `approval_rules.rs`（TTL、offered-only 复核、命中审计）。

## 9. 多 agent / 动态子代理（V1 不做；二期正确姿势）

- **事实**：`SubagentHost` trait 悬空（`adk-core subagent.rs:866-910`，adk-agent/adk-runner 内 `impl` 零实现）——动态 spawn 引擎框架没交付；工具壳（`start_subagent`/`subagent_status`/`message_subagent`/`cancel_subagent` + fork/fresh + 预算 carve）、TeamSpec 声明式团队、workflow 六编排是现成的。
- **二期正确姿势**：自建 `SubagentHost` 实现（引擎逻辑可参考 cortex 的 child_loop 休眠复活/树/信封设计——那是对比中单点最强的实现），**子 run 必须经 Runner**（共享 RunBudget/审计/kill switch/确认门），树覆写 `topology()`/`govern_transfer()` 让框架可见。禁止 cortex 式直调 `agent.run`。
- V1 需要多步拆解时：单 agent 多工具批覆盖（确定性编排已按 2026-12-05 拍板移除，不上动态树）。

## 10. 落地路线图

### 10.1 提示词迁移总清单（2026-12-06 用户拍板：模型可见提示词统一英文 + 尽量采用 codex/cortex 原文；各域开工时的强制检查项）

| 提示词 | cortex/codex 源 | 迁移状态 | 承接域/任务 |
|---|---|---|---|
| BASE_INSTRUCTION（默认 instruction） | templates/base_instruction.md | ✅ 已迁（裁剪版八段落，prompts.rs + 测试锚点；ARTIFACT marker 段裁剪——机制未实现） | 薄适配层（已落 a6bdf7d） |
| COMPACT_PROMPT（压缩摘要指令） | templates/compact/prompt.md | ✅ 已迁→**已升级**（f5cc077：cortex 基底 + Claude Code 压缩体系四层增强——no-tools guard/keep_recent 范围声明/6 段结构化骨架/防漂移三约束；蓝本 `_study_notes/p0a-压缩体系.md`） | 薄适配层（已落） |
| COMPACT_SUMMARY_PREFIX（摘要引导行） | templates/compact/summary_prefix.md | ✅ 已迁→**已升级**（f5cc077：cortex 基底保留 + 回注骨架四句——摘要非新指令/跨会话消息非用户/一次性批准只覆盖原动作/占位符不可猜） | 薄适配层（已落） |
| MAX_STEPS_PROMPT（步数上限总结指令） | builder.rs:34-37（opencode 原文） | ✅ 已迁（soft_finish SOFT_FINISH_INSTRUCTION 句式对齐） | 薄适配层（已落） |
| 板工具 11 description + 参数 description | tools/board Op::desc() | ✅ 已迁（board/tools.rs 逐字对齐，参数名适配） | board P4（已落） |
| 板信封渲染 + digest 引导行 | board mod.rs:278-294/1570-1611 | ✅ 已迁（envelope.rs 英文形态 + digest 引导行） | board P4（已落） |
| **environment 层**（OS/shell/runtime 清单注入 stable 段，对齐 codex environment_context） | cortex prompt.rs:161-164 | ✅ 已迁（092f96b：env_probe OnceCell 探测 + compose_instruction 拼装；裁剪三项 deviations——cwd 注入/expose_port 提示/volatile 时间层） | 薄适配层（已落） |
| **permissions 层**（按 PermissionPolicy 选 sandbox/approval 模板，对齐 codex permissions context） | cortex prompt.rs:214-215 | ⬜ 待迁（依赖审批域档位语义定稿——standing approvals 后） | 审批域 |
| **multi-agent hints**（EXPLICIT_REQUEST_ONLY/PROACTIVE 两模式 + root/subagent 身份段，codex multi_agents_v2 逐字） | cortex prompt.rs:242-322/mod.rs:51-53 | ⬜ 动态子代理域开工时迁（§12/§B4-b 关联——子代理树上线前必须落，防未授权 spawn） | 动态子代理域 |
| **skills catalog header**（SKILLS_CATALOG_HEADER 渐进披露指令） | cortex templates/skills_catalog.md | ⬜ skill 域开工时迁 | skill 域 |
| **AGENTS.md 项目约定层**（对齐 codex agents_md） | cortex prompt.rs:30-32 | ⬜ project workspace 域开工时迁 | project 域 |

纪律：各域 SDD 时本清单为强制检查项——对应提示词未迁移不得关闭该域任务；迁移形态=逐字平移 cortex 模板（include_str! 或常量），按本项目工具面裁剪适配并加测试锚点（参照 prompts.rs 的段落完整性+预算锚点双测试形态）。

**Claude Code 提示词学习蓝本（2026-12-06 补充登记）**：单线程精读 Piebald-AI 提示词仓库 175 文件，6 份笔记落盘 `D:\code\claude-code-system-prompts\_study_notes\`（p0a 压缩/p0b 主提示行为段/p1 工具描述/p2 子代理/p3 reminder 注入形态/p4 演进脉络）。已消费：压缩三件套升级（上两行 f5cc077）。**未消费高价值要点**（各域开工时按笔记索引取用）：
- **p0b**：积木化插桩架构（BASE_INSTRUCTION 骨架化候选——只重排文本层不动 builder API）；后果导向约束 + 判据枚举两大条款写作范式
- **p1**：工具描述"一句功能定义 + Usage 清单 + 约束带原因"模板（板工具描述下次修订对照）
- **p2**：动态子代理域开工时——"Never delegate understanding"/防再委托链/fresh 代理零上下文 brief 纪律/`result:`-`needs input:`-`failed:` 单行信号协议（board 状态机可用）
- **p3**：digest/pending 注入形态对照；跨会话 peer 消息权威警告三代形态
- **p4**：安全条款删了会恢复（A/B 试验）、提醒库随真实失败逐条增长——提示词变更台账的演进纪律参照

| 优先级 | 事项 | 量级 |
|---|---|---|
| **P0 立即** | §3.2 压缩三配置（一个函数）；§2.3 注册 invocation_hooks；§4 提示词分层纪律 + 环境探测 | 半天级 |
| **P1 短期** | §2.2 软收尾 wrapper Agent；§2.4 FC/FR 归一化；§2.1 确认 RetryConfig 生效并按需调优；§3.6 context 自查工具 + SSE 用量；§3.7 层 1 自查工具（与 §3.6 合并实现） | 各 1-2 天 |
| **P2 中期** | §3.7 层 2 HistoryProcessor 主动压缩 + 层 3 compact_context 工具；§3.5 run 前预压缩器；§3.6 /compact 手动入口；§8 standing approvals | 各 2-4 天 |
| **二期**（详见 §12） | **前置 spike**：durable worker claim 全链路验证 → **P1** goal 无人值守（DurableRunStore）→ **P2** scheduler（ScheduleStore）→ **P3** 子代理树（SubagentHost+SubagentTools，先定 wire 扩展）→ **P4** board（纯自建）→ skill 体系、插件包格式 | 排期另议 |

## 11. 红线与陷阱清单（全部实测核实）

1. `adk-runner` builder **没有** `history_compactor` 注入口；`CompactionStrategy` 签名 `(events, budget)` 无 session、无触发权——种子/检查点类需求走 §3.5/已内建，别在 trait 里找。
2. 空轮 `empty_response_error`（`llm_agent.rs:5324-5333`）与超限 Err（`4471-4477`）**不走** `recover_model_error`——hook 兜不住这两类，必须 wrapper 层补收尾。
3. `llm_agent.rs:5742-5746` 的 `all_calls_are_long_running` 是空注释块——"最后一轮标记"语义未实现，不要依赖。
4. Guardrail 与 ResourceExhausted 类模型错误被排除在 `recover_model_error` 兜底外——预算超限要上层自己出解释性事件。
5. ~~`adk-skill` / `adk-plugin` 目前是 2.x（3.0.0 系经 `dep:` 引入）~~ **已消除（2026-12-06 更正）**：两者 3.0.0 均已发布，依赖树无 2.x 混入——skill 域（adk-skill 3.0.0）已落地实证，无核对负担。
6. agent 级 approval policy 保持镜像默认 Never，避免与 PerTool 元组变体语义混淆（`builder.rs:49-50` 既有约定）。
7. 版本口径红线：一切 API 以 crates.io 3.0.0 锁定源码为唯一权威（`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/adk-*-3.0.0`），本地镜像 `D:\code\rust\adk-rust-mirror` 只是开发版参考。
8. cortex 代码只作设计参照，**零旧代码/命名痕迹**入仓（既有仓库规则）。

---

## 12. 任务编排面（二期四组件，2026-12-05 调研拍板）

> 依据：7-agent 调研（设计预留盘点 / adk trait 面 / cortex 参照 + 3 接入设计 + 综合，267 次源码验证）。五个决策已拍板：ScheduleStore 替代 apalis、审批 pause 默认档、独立子会话 `subagent-{id}`、cluster PG 先行 MySQL 二期补、kv-core Queue 降级。

### 12.0 总结论

**adk-rust 3.0.0 已内置完整任务编排面**，五组件几乎全盘建立在框架 trait 上。自研收敛为四件：

1. **durable worker claim 循环**——唯一无参考实现的大风险项（adk-runner 只有取消/回填消费端 `runner.rs:2332-2450`，参考宿主 adk-server 3.0.0 系未发布）。**二期开工前必须先 spike**：claim→run_with_config→heartbeat→set_checkpoint→finish 全链路 + 崩溃恢复路径
2. 业务状态机表（goals 等）
3. SSE/回放映射
4. MySQL 后端：**用户拍板（2026-12-06）——不实现，与 adk-rust 框架保持一致**（框架六后端本就无 MySQL；cluster 与 goal/scheduler 的持久面以 PG 先行交付并长期保持；如有 MySQL 需求届时随框架后端演进再评估，不自建手写实现）

### 12.1 接入总表

| 组件 | 用 adk 什么 | 自建什么 | 优先级 |
|---|---|---|---|
| goal 无人值守 | `DurableRunStore` 全套 + `RunBudget`/`resume` + builder 一行接入（`adk-runner builder.rs:531`，挂点 `crates/agent/src/builder.rs:65-87`）+ Runner 消费端（interrupt 直通取消/`recover_unanswered_calls` 回填） | goals 五态表、worker claim 循环、记账挂点、SSE `GoalUpdated`、审批桥无人值守分支 | **P1** |
| scheduler 定时 | `ScheduleStore`（`schedule.rs:703-756`）+ `plan_fires`/`MissedFirePolicy`/`firing_idempotency_key` | 驱动循环约 200 行（挂 Raft Leader 位，Leader 仅省轮询非正确性依赖） | **P2** |
| 子代理树 | `SubagentHost`（五方法，`subagent.rs:866-913`）+ `SubagentLaunch`（框架内建互斥/排序、`session_id()=subagent-{id}`）+ **SubagentTools 四工具即插即用**（scope/预算 carve/幂等全自动，`subagents.rs:68/85`）+ `RunBudget::narrowed` 子 run 只窄不宽 | PlatformSubagentHost 引擎、subagents 表、SSE 三变体、孤儿清理 sweeper | **P3**（被 wire 协议扩展阻塞） |
| board | **无对应物**（框架 `team/blackboard.rs:21-93` 是团队内黑板，非跨会话用户消息板，不强行复用） | 全自建（cortex `pending_injections` 的 `SKIP LOCKED` at-most-once 模式平移到 crates/board） | **P4** |

### 12.2 goal 无人值守（P1）

- **续跑认领走 `DurableRunStore` 而非 lease crate**：lease 恢复的是"互斥权"（不知道任务与进度），durable run 恢复的是"任务本体+进度"（claim 候选含租约过期恢复 `run_store.rs:750-761`、attempt≥max_attempts=3 判死防循环、checkpoint 记续跑点、恢复轮先回填悬空工具调用 `runner.rs:2423-2450`）。`crates/lease` 只用于 worker singleton 选举
- **双租约划界（写入设计文档的定案）**：`leases`/`session_assignments` 管"会话在哪个节点"（sticky 路由+接管）；`adk_runs` lease 管"哪个 worker 认领这个 run"（epoch fencing）
- **goals 表不带租约列**（`adk_runs` 已带 `lease_owner/lease_epoch/checkpoint`，adk-session `run_store.rs:64-94` DDL 实证）；五态 active/paused/blocked/budget_limited/complete 三条 CASE SQL 平移 cortex `goal/mod.rs:433-548`；`UNIQUE(tenant_id, session_id)` 单会话单 goal
- **记账三层分工**：`RunBudget`=单轮硬顶（随 run input 走，`budget.rs:122-124`；`resume` 续跑恢复）；goals 表 `tokens_used`=跨轮累计（数据源=已落库 usage 事件 `translate.rs:216-238`，两段式幂等+连击置 blocked 平移 cortex）；`SpendLedger`=管钱（micro-USD，V1 不接，二期计费面板复用）
- **审批无人值守档**：默认 **pause**（遇审批即 `pause_for_approval` 落库等人工，联动现有审批卡 UI）+ **wait** 可配（`DurableRunStore.wait` + `RunCheckpointRef::AwaitingApproval` 停靠，决定经 `wake_pending` 闭环，expires_at 控时）。wait 档要求平台 approval 域实现完整 ApprovalStore（请求/委托面默认 `approval.store_unsupported`）
- **SSE**：单一 `GoalUpdated` 变体；goal 不进 session_events（goals 表是唯一事实源，前端重进经 GET 回读——cortex `types.rs:246-252` 同一裁决先例）
- **记账缺口**：§5.2 优雅关停 abort 跳过 pump 收尾——关停钩子补记或声明该轮用量丢失下轮重算

### 12.3 scheduler 定时（P2）

- **`ScheduleStore`**：幂等键 `schedule:{id}:{RFC3339}`（重复触发天然合并）、`advance` revision CAS（多副本安全不依赖 Leader 正确性）、IANA 时区 cron、错过三策略 Skip(grace 60s)/FireOnce/CatchUp(n)
- **明确否决**：apalis（0.x 风险+全重复造轮）；ambient `CronTrigger` 做用户任务（交付契约明文 at-most-once 且 6 字段无时区，`cron_trigger.rs:53-60/44-45`）——仅可留作 V1 singleton 维护任务的进程内触发实现细节
- 执行队列与 goal 共享：`DurableRunStore` + 同一 worker

### 12.4 子代理树（P3）

- **独立子会话模型**（拍板）：`SubagentLaunch::session_id() = subagent-{id}`（`subagent.rs:669-671`），回放/审计干净，代价是前端树形聚合视图；`agent_path` 列用途改为"notice 注入父会话事件的来源标注 + 回放 `?agent_path=` 过滤"（设计 :294 原预留语义按此改写）
- **工具壳零胶水**：`SubagentTools` 四工具即插即用，治理（确认门/审计/kill switch/预算 carve）自动接线；子 run 经 Runner（既有结论不变）
- **树内通信**：`SubagentHost.send` 的 Steered/Queued 二分（SteeringInbox/Queued FollowUp），**不复制 cortex pending_injections 双写**；board 严格分域（跨会话用户消息板才走 board）
- 前端双驱动抢单机制不迁移：headless 轮事件经既有 bus 跨节点转发保实时视图；在线打断走 `OnConflict::Interrupt`

### 12.5 board（P4）

零框架对应物，纯自建且域独立。表模式（boards/pending_injections/订阅关系）、`UPDATE...FOR UPDATE SKIP LOCKED...RETURNING` at-most-once 投递、订阅制 opt_out、按 `{thread_id}::{path}` 身份路由——全部平移 cortex `board/mod.rs:1631-1677`。排在任务编排三件落地后。

### 12.6 协议与依赖登记

- wire SSE 扩展：加变体 + `PROTOCOL_VERSION` bump + health capabilities 新能力名 + 前端"未知 type 一律忽略"消费约定（`SseEvent` 未标 non_exhaustive，`sse.rs:13`，加变体对 match 是破坏性变更，workspace 内可控但需协议流程兜底）。二期变体清单：`GoalUpdated` + `subagent_started/finished/waiting_approval`
- **依赖登记**：根 `Cargo.toml:91` adk-core 需补 `features=["cron"]`（现 default-features=false 未开；不开则运行时 `schedule.cron_unavailable`，`schedule.rs:694-700`）——scheduler 实施时加
- **双池风险**（登记进设计 §8）：SQLite 下 sea_orm 池与 adk-session sqlx 独立池双池写并发撞 WAL 单写者，solo 形态需评估共池或串行化；MySQL 手写实现不在框架 conformance 宏覆盖内，需自建一致性测试
- 口径勘误：`session_events` 事件 kind 为 **15 种**（13 SSE + checkpoint/model_switched），此前"17 种"口径作废

---

## 附：五维度对比结论摘要（内置 LlmAgent vs CortexAgent）

| 维度 | 胜者 | 一句话 |
|---|---|---|
| 主循环与迭代控制 | 平 | B 赢模型迭代韧性，A 赢工具控制面（四策略/有序批/信号量/确认挂起） |
| 运行中控制与审批 | adk | A 确认门是内核级通用机制；B 审批只在 shell 单工具内、oneshot 重启即丢、治理面 10 字段全 None |
| 上下文管理与压缩 | cortex | B 全套内置压缩流水线；A 只有挂点（但 §3 的补法可追平大半） |
| 流式事件与调用韧性 | cortex（差距缩小） | A 的 LlmAgent 层零重试/空轮硬 Err；但 adk-model client 层有默认统一重试（含 Retry-After 采纳）——B 残差仅剩断流重试与参数兜底两项 |
| 多agent与扩展生态 | adk | A 有 guardrails/TeamSpec/workflow/三范式；B 动态 spawn 引擎单点最强但绕治理面 |

分场景：通用对话 A 优（结构化输出+Refusal 结构化错误）；编码任务 B 优；超长会话 B 优；多 agent 分形态；平台集成（多租户）A 完胜。→ **A 是本项目的正确内核，B 的价值 = 可吸收的工程实践（本文第 2-9 章）。**

---

## 附录 B：adk-rust 扩展点总清单（本次会话全部验证过的"可加能力挂点"）

以下全部为 pub trait / feature 扩展点，零内核改动，升级安全：

| 能力 | adk 扩展点 | 位置 | 我们的状态 |
|---|---|---|---|
| 模型调用重试（默认开启） | `RetryConfig` + `client.with_retry_config` | `adk-model retry.rs`；openai/anthropic client | ✅ 已默认生效 |
| 调用级韧性钩子 | `RunConfig.invocation_hooks`（七类，无需 feature） | `adk-core invocation_hooks.rs` | ⬜ P0 待注册 |
| 主动压缩（每轮检查） | `HistoryProcessor`（官方压缩类挂点） | `adk-core callbacks.rs:261` | ⬜ P2 |
| 被动压缩策略 | `CompactionStrategy` trait（context-compaction feature） | `adk-runner compaction.rs:106` | ⬜ P2 替换 Truncation |
| run 前预压缩 | wrapper Agent + `ctx.run_config().history_compactor`（需 InvocationContext） | `adk-core context.rs:631` | ⬜ P2 |
| 窗口自查工具 | `adk_core::Tool` + `ToolContext::session()/run_config()` | `adk-core tool.rs:470,508,529` | ⬜ P1 |
| 压缩记录落库 | `EventActions.compaction` + `ctx.set_actions()` | `adk-core event.rs:97-99` | （runner 自动） |
| 结构化输出 | `output_schema`/`output_type`/`output_key`（内置纠错重试 3 次） | `llm_agent.rs:5336-5381` | ⬜ 按需 |
| 审批规则库 | `ToolConfirmationHandler`（RunConfig 同层） | `llm_agent.rs:5567-5592` | ⬜ P2 |
| 后台摘要 | `IntraCompactionConfig.background: true` | `adk-core intra_compaction.rs:90-94` | ⬜ P0 配置 |
| Skill 加载 | ~~`skills` + `skills-progressive-disclosure` feature（adk-skill 2.x）~~ **已交付（2026-12-06，skill 域收官）**：adk-skill 3.0.0 `SkillToolset` 经平台装配直挂 CombinedToolset member（DB 单源 + 管理 API + 本地物化供给 + 启动对账；不经 adk-agent feature 注入面——`crates/skill` 平台版形态） | `crates/skill`（admin/registry/runtime） | ✅ P2 已交付 |
| MCP 工具集 | `adk_tool::mcp::McpToolset`（rmcp） | `adk-tool mcp/` | ✅ 已接入 |
| 声明式团队/编排 | ~~TeamSpec / workflow 六编排~~ **不适用**：通用场景平台拓扑不可预知，确定性管道价值低（2026-12-05 用户拍板） | `adk-agent team.rs`、`workflow/` | ❌ 移除 |
| 动态子代理 | `SubagentHost` trait + `SubagentLaunch`（内建互斥/排序/独立子会话 `subagent-{id}`）+ **SubagentTools 四工具即插即用**——通用平台的唯一多 agent 路径，引擎 PlatformSubagentHost 自建、子 run 必须经 Runner | `adk-core subagent.rs:866-913` | ⬜ 二期 P3 |
| goal 无人值守 / scheduler 定时 / board | `DurableRunStore` / `ScheduleStore` / 无对应物（纯自建）——任务编排面全套接入细纲见 §12 | `adk-core run_store.rs:738-826`、`schedule.rs:703-756` | ⬜ 二期 P1/P2/P4 |
| 三层护栏 | `guardrails` feature（input/output/tool） | `adk-agent guardrails.rs` | ⬜ 按需 |
| prompt cache | runner 内建（按 agent key 创建/轮换） | `adk-runner runner.rs:1534-1637` | ✅ 随 Runner |
| **沙箱执行层** | `adk-sandbox` 3.0.0（ProcessBackend + 三平台 OS enforcer 同名 feature + WasmBackend 全隔离 + egress-proxy + workspace-docker/E2B）——**2026-12-06 用户拍板迁移**：自研 sandbox 四件（519 行"最小可用"，D8 转向前 11-22 设计的遗留）执行层委托 adk-sandbox；策略层（has_shell_metachar/can_sandbox 白名单 + shell_rules 三层裁决）保留 | `adk-sandbox lib.rs`/`process.rs:136-200`（with_sandbox + get_enforcer + SandboxPolicyBuilder） | ⬜ 迁移中（Windows run_confined 形态单独验证） |
| **遥测基座** | `adk-telemetry` 3.0.0（init_telemetry + OTLP 导出 + AdkSpanExporter 进程内保留 + SQLite/GCP 导出 + **genai-semconv 默认开启**（OpenTelemetry GenAI 标准：LLM content capture/token 事件）+ JSON 日志；adk-agent 直接依赖）——2026-12-06 登记：tracing init 建议迁移 `adk_telemetry::init_telemetry`（薄适配，免费获得 OTLP/GenAI 全能力）；我们独有的 W3C traceparent 编解码（50 行，bus/error_map 3 消费点）保留 | `adk-telemetry lib.rs`（re-export 面）/`init.rs`/`semconv.rs` | ⬜ 待排期（与设计 §6.3 可观测性增强一起；75 行薄基座不阻塞） |
| **沙箱执行层** | `adk-sandbox` 3.0.0（ProcessBackend + 三平台 OS enforcer 同名 feature + WasmBackend 全隔离 + egress-proxy + workspace-docker/E2B）——**2026-12-06 用户拍板迁移**：自研 sandbox 四件（519 行"最小可用"，D8 转向前 11-22 设计的遗留）执行层委托 adk-sandbox；策略层（has_shell_metachar/can_sandbox 白名单 + shell_rules 三层裁决）保留 | `adk-sandbox lib.rs`/`process.rs:136-200`（with_sandbox + get_enforcer + SandboxPolicyBuilder） | ⬜ 迁移中（Windows run_confined 形态单独验证） |
