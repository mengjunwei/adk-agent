# adk-agent 实现计划 · 第 12 份：subagent Fork 模式（父会话上下文复制 / fork- invocation 标注 / 大小上限 / snapshot mode 透出）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 解除 subagent P3 deviations ① 的延期裁定：`SubagentMode::Fork` 从 `subagent.refused` 翻转为完整实现。fork 语义对齐锁定源码契约（"A copy of the parent's session as it stands when the sub-agent starts: its history (calls still waiting for a response left out) and its session state"）：host `start(mode=Fork)` 时**物理复制**父会话历史到子会话 `subagent-{id}`（读父 transcript 全量 codec 行 → 业务行跳过 → 尾部修剪"仍在等待响应的调用" → `invocation_id` 加框架 `FORK_INVOCATION_PREFIX="fork-"` 前缀标注 → 一次性 append 到子会话），子会话回放路径（session-store load）**零改动**——复制事件天然成为子代理首轮上下文；记账归属按框架裁定：复制历史零预算消耗（fork- 前缀 = `spent_in_session` 排除语义 + 复制不调 LLM），子代理后续每轮 input token 按实际 usage 计子代理账；大小上限配置兜底（条数 + text 字节，超限 `subagent.refused` 拒绝）；wire `SubagentSnapshot` 增 `mode` 字段（加字段非破坏不 bump PROTOCOL_VERSION）+ 前端 SubagentCard mode 徽标最小消费。

**Architecture:** **物理复制而非前缀引用**——三条平台事实决定：① session-store `load` 只读本会话事件（`transcript.read(sid, 0, ALL_EVENTS_LIMIT)`），`fork_session_id`/`fork_ordinal` 是"只写不读"的登记列，回放引擎不消费前缀——若走引用式需改通用回放路径，波及全部会话；② 锁定源码 `spent_in_session` 以 `invocation_id` 前缀排除 fork 复制事件，要求复制体是**子会话自有事件行**（带前缀标注），引用式无法承载标注；③ transcript `fork` 原语只是前缀读取（调用方契约"回放 = 本前缀 + 新会话增量"从未有实现方），物理复制让该原语维持单一消费者（session.fork）。**复制点在 host.start 校验之后、首轮 enqueue 之前**：此刻子会话零写入方（run 未入队），无租约竞争；父会话只读（读池）。**尾部修剪 = "calls still waiting for a response left out" 的字面实现**：父会话事件流式逐条落库（agent 翻译层 deliver 逐条 transcript_append），start 发生在父轮进行中——从尾向前剪掉最早未配对 tool_call 起的全部 codec 行与 partial 行，自然剪掉父代理发起 `start_subagent` 的调用本身（其 tool_result 尚未落库），子会话历史不含"自己被创建"的残影。**业务行（RUN_STARTED/FINISHED/审批/用量行，meta 非 RowMeta 形态）跳过不复制**——它们是 UI/审计行，回放不消费（审查 C1 口径），复制只会污染子会话显示面。**invocation 改写走 meta JSON 层**（`meta["invocation_id"]` 直改，不经 RowMeta 结构体往返）——规避 codec 结构演化耦合；权威事件 id 是 `"{session_id}:{ordinal}"` 合成（meta.id 仅存档），子会话 ordinal 从 1 重排天然正确。**大块外置自然重落**：read 已 hydrate 全文，append 对 >64KB 文本重新外置到子会话 key（`events/{child}/{digest}.bin`）——子会话拥有自有 blob 引用，父会话 purge 零联动。**子会话 sessions 行不写 fork_session_id/fork_ordinal**：物理拷贝非前缀引用，写引用列会触发 audit 归档 Restrict 联动（父会话 purge/archive 被子会话卡住）——fork 溯源改走 `subagent_launches` 新列 `fork_src_ordinal`（登记属性非状态列，不违派生红线）。**记账口径**：复制不产生模型调用 → 运行时预算（BudgetTracker 逐事件审计增量）零消耗；fork- 前缀保留框架 `spent_in_session` 排除契约（平台 V1 不消费该函数——crash resume 预算重建留后续批次），"复制历史撑大的每轮 input token"按该轮 LLM 响应 usage 计子代理账，无双重记账。**深度与回报链零改动**：fork 子会话同为 `subagent-{id}` 形态，嵌套判定（父前缀 → depth=2 > max_depth=1 拒）原样覆盖——fork 不递归由既有约束保证；notice 回报是子→父方向，fork 只改父→子初始化，`subagent_notice` 文案与投递二分不变。**三断面 kill switch 不变**（enabled=false 全链零装配，fork 无独立开关——fork 是 mode 参数面，随 host 装配启停）。

**Tech Stack:** Rust 2024 edition、rust-version 1.95、adk-core 3.0.0（crates.io 锁定源码为唯一 API 权威）、sea-orm 2.0.4 迁移（AlterTable 加列）、transcript/session-store 既有原语零新依赖、React 19 + vitest（mode 徽标）。

**设计依据:** 锁定源码 `adk-core-3.0.0/src/subagent.rs`：`SubagentMode::Fork` 文档（:167-170 "A copy of the parent's session … history (calls still waiting for a response left out) and its session state"）、`FORK_INVOCATION_PREFIX="fork-"`（:138-140 "so the sub-agent's budget never counts the parent's usage"）、`spent_in_session`（:1094-1105 前缀排除实现）、`start_subagent` 工具 schema 文案（adk-agent `subagents.rs:151/:182 "`fork` copies this conversation into its session"）；平台既有面：crates/transcript（`read`/`fork`/`append`/`truncate_after`——本计划只用 read+append）、crates/session-store codec（RowMeta.invocation_id 落 meta JSON / 业务行跳过口径）、crates/session `fork`（前缀引用式既有实现——本计划**不采用**于子会话，裁定见 Architecture）、audit Restrict 联动（fork_session_id FK 语义）；subagent P3 已合 main（45c4fbc 装配链 / 2313f73 notice source 内嵌）；P3 计划 deviations ①（"Fork 模式 V1 拒绝——会话复制 + fork- invocation 重写留后续批次"，即本计划）。历史裁定核实：全仓 grep 无"50 轮历史 token 记账归属"段落存档（progress.md 仅 deviations 登记）——记账归属按锁定源码语义定案，不再追溯旧讨论。

## 上游契约快照（adk-core 3.0.0 锁定源码 + 平台 main 现状，执行前逐项复核）

```text
—— adk-core 3.0.0 src/subagent.rs ——
FORK_INVOCATION_PREFIX = "fork-"(:140)
  "The prefix of the invocation id of an event a fork copied from its parent's session, so
   the sub-agent's budget never counts the parent's usage."
SubagentMode{Fresh(默认)/Fork}(:161-170) as_str "fresh"/"fork"
  Fork: "A copy of the parent's session as it stands when the sub-agent starts: its history
  (calls still waiting for a response left out) and its session state."
spent_in_session(&[Event]) -> BudgetUsage(:1094)
  排除：partial 行 / 非 model 轮 / invocation_id 以 fork- 开头的行
start_subagent 工具 schema（adk-agent-3.0.0 subagents.rs:139-210）
  mode 参数 enum ["fresh","fork"]，description "`fork` copies this conversation into its
  session"——工具壳零改动（P3 已装配），本计划全链在 host 侧

—— 平台 main 现状（crates 行号为核对起点非权威）——
crates/transcript/src/lib.rs
  read(session_id, after_ordinal, limit) -> Vec<SessionEvent>（hydrate 外置行，:182）
  append(session_id, &mut Vec<NewSessionEvent>)（MAX(ordinal)+1 续号 + 事务，:109）
  SessionEventRecord{session_id,ordinal,kind,role,agent_path,text,content_ref,
    content_digest,meta,input_tokens,output_tokens,created_at}（:71）
  EventKind 15 变体（:26-40）——MESSAGE/TOOL_CALL/TOOL_RESULT/THINKING/USAGE/CHECKPOINT/
    MODEL_SWITCHED/COMPACTED/ARTIFACT/STEER/RUN_STARTED/RUN_FINISHED/RUN_ERROR/
    RUN_INTERRUPTED/APPROVAL_REQUESTED
crates/session-store/src/codec.rs
  RowMeta{invocation_id, author, actions(state_delta), parts, usage, partial,
    turn_complete, …}（:30-49，serde 无 rename_all——meta JSON 键为 snake_case）
  row_to_event：meta 非 RowMeta 形态（业务行）→ Ok(None) 跳过（:173-189，审查 C1 口径）
crates/session-store/src/service.rs
  load：transcript.read(sid, 0, ALL_EVENTS_LIMIT) → codec::row_to_event 重建历史（:129-174）
    ——无 fork 前缀拼接；parse_session_key 接受 "subagent-{uuid}"（:113-126）
crates/subagent/src/host.rs
  start 校验段：mode==Fork → refused "fork sessions are not supported yet; use fresh"
    （:466-470——本计划唯一翻转点）
  ensure_session（:288-307 create + session.already_exists 容忍）
  with_launch_fields serde 注入通道（:741-768——non_exhaustive launch 字段注入先例）
crates/subagent/src/store.rs
  COLS/INSERT_COLS 12 列（:28-33）；LaunchRow（:37-62）；row_from_query（:304-330）
crates/session/src/lib.rs
  fork：前缀引用式（fork_session_id/fork_ordinal 零复制，:179-215）——**子会话不采用**
crates/db-entities/src/sessions.rs
  fork_session_id/fork_ordinal 列（:23-25）——audit purge/archive Restrict 联动源
crates/wire/src/dto.rs
  SubagentSnapshot（:335-365，ts export camelCase）
crates/http-api/src/routes/subagents.rs
  subagent_snapshot(record, launch) 映射单一源（:85-111——REST 与 SSE 两消费方同源）
crates/server-core/src/lib.rs
  BusSubagentSink.push → subagent_snapshot（:676-743）；assemble_subagent_for_serve（:120/:888+）
crates/config/src/lib.rs
  SubagentSection{enabled,queue,max_depth,max_running,notice_max_chars,orphan_ttl_secs,
    sweep_interval_secs}（:222-252）
crates/goal/src/worker.rs
  execute_run ①ensure_session → ②三态恢复 → ③RunLimits::of_input → run_with_config
    （:545-660）——首轮上下文 = session load 全量历史 + input.text 本轮 user turn
```

## 存储裁定（fork 复制面零新表；launches 加一列登记属性）

| 数据 | 落点 | 依据 |
|---|---|---|
| fork 复制的子会话事件 | `session_events`（子会话自有行，ordinal 从 1 续） | 物理复制裁定（Architecture ①②③）；回放路径零改动；fork- 前缀标注承载 spent_in_session 排除契约 |
| 复制点上界（溯源审计） | `subagent_launches.fork_src_ordinal BIGINT NULL`（Task 1 迁移加列） | 登记属性非状态列（同 task/mode 列性质）；NULL = fresh；**不违"无状态/result/租约列"红线** |
| 子会话 sessions 行 fork_session_id/fork_ordinal | **恒 NULL（不写）** | 物理拷贝非前缀引用；写引用列触发 audit 归档 Restrict 联动卡住父会话 purge；fork 溯源走 launches 列 |
| fork 大小上限 | config `SubagentSection.fork_max_events` / `fork_max_text_bytes` | 超限 `subagent.refused` 拒绝（语义完整性优先，不截断复制） |

`subagent_launches` 加列 DDL（Task 1）：`ALTER TABLE subagent_launches ADD COLUMN fork_src_ordinal BIGINT NULL`（三库 sea_query AlterTable 单列；无索引需求——无按该列查询的面）。

## 分域边界（fork 不新增任何跨域通道）

| 通道 | 归属 | 本计划约束 |
|---|---|---|
| 父→子上下文初始化 | subagent 域内 fork.rs（transcript read + append） | **禁止**改 session-store load / 禁止写 sessions.fork_session_id 引用列 |
| 子→父回报（notice） | 既有投递链零改动 | fork 模式下 `subagent_notice` 文案/Steered-Queued 二分/agent_path 标注原样生效 |
| 会话分叉（用户可见 fork） | session 域既有 `SessionService::fork` | 零接触——那是用户会话 fork（前缀引用式），与子代理 fork（物理复制）是两个语义，互不复用 |
| 执行底座 | goal worker claim 循环 | 零改动——fork 子 run 与 fresh 子 run 同队列同 worker 同停靠原语 |

## 前置依赖（全部已合 main，开工即满足）

| 节点 | 内容 | 状态 | 本计划依赖点 |
|---|---|---|---|
| subagent P3（合并链至 2313f73） | PlatformSubagentHost 五方法 / launches 表 / notice 链 / wire v4 三变体 / 装配 | ✅ main | Task 3：start 校验段翻转点；Task 4：snapshot 映射单一源 |
| transcript 原语 | read(hydrate)/append（MAX+1 续号 + 大块外置） | ✅ main | Task 2：复制引擎两个原语 |
| codec 口径 | RowMeta.invocation_id 落 meta / 业务行跳过 | ✅ main | Task 2：改写与筛选依据 |
| goal worker | execute_run 首轮 = session 历史 + input.text | ✅ main | fork 上下文生效机制（零改动，依赖其既有行为） |

## Global Constraints（沿用仓库纪律）

- edition = "2024"、rust-version = "1.95"、publish = false、`[lints] workspace = true` 一行继承；clippy deny 清单不变
- **依赖只从根 `[workspace.dependencies]` 引用**；本计划零新增外部依赖（subagent crate 增 `transcript.workspace = true` 依赖——既有 workspace 键）
- **adk API 红线**：全部以 crates.io 锁定源码为唯一权威（`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/adk-*-3.0.0/`），禁止凭记忆；快照行号为核对起点非权威，执行前逐项复核
- **git 提交信息禁止任何 Co-Authored-By / AI 署名行**（用户硬规则，优先级最高）
- **仓库内禁出现对照工程名称与对照描述**（既有仓库规则；fork 语义描述一律引锁定源码与平台面，不引外部实现）
- **测试代码不用 `unwrap()/expect()`**：`panic!("...")` 形态断言
- **双面三绿（含 cluster feature 面）+ `-p 单跑`**：默认面与 `--features cluster` 面均编译通过；每任务收尾 `cargo test -p <crate>` 单跑验收
- 全部中文注释、代码标识符英文；错误一律 `util::AppError`/`AppResult`（adk 侧 `subagent_refused` 透协议码）
- **模型可见文本零新增**：fork 不改任何工具 description / notice 文案（框架英文文案原样）；`subagent_refused` 消息是错误面非 prompt
- **wire PROTOCOL_VERSION 纪律**：`SubagentSnapshot` 加 `mode` 字段属**加字段非破坏**——不 bump（v4 内扩展）；旧客户端 reducer default 分支静默忽略不影响（字段级新增前端向后兼容）
- `subagent_launches` 表**仍无状态列、无 result 列、无租约列**——`fork_src_ordinal` 是登记属性（launch 描述的一部分），状态/result 仍全由 `from_runs` 派生（红线不破）
- 每个任务收尾：`cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 三绿 + 单跑验收后才 commit

## 范围裁定（明确做 / 明确不做）

**做**：
1. `SubagentMode::Fork` 完整实现：父会话历史物理复制 + session state 随事件复制 + fork- invocation 标注 + 大小上限 + 登记列溯源
2. 尾部修剪："calls still waiting for a response left out" 字面实现（未配对 tool_call / partial 尾部剪除）
3. wire `SubagentSnapshot.mode` 字段 + 前端 SubagentCard mode 徽标最小消费
4. fork 上下文完整性端到端测试（父两轮对话 → fork → 子会话回放含复制历史 + 首轮 task 追加在后）

**不做**（越界即打回）：
1. **fork 不递归**：fork 出的子代理再发子代理仍受 max_depth=1 拒（既有 depth 判定零改动——子会话 `subagent-` 前缀天然触发 depth=2）
2. **不做 fork 撤销/回滚**：复制一次成活，子会话独立演进，无 undo 面
3. **不做引用式 fork**：不改 session-store load 前缀拼接（`fork_session_id`/`fork_ordinal` 在子会话行恒 NULL）
4. **不做摘要压缩式 fork**：全量前缀复制，不注入上下文摘要（intra/context compaction 既有链对子会话照常兜底）
5. **不做跨会话 fork**：源恒为发起方父会话（`SubagentMode::Fork` 框架语义即 "copy of the parent's session"）
6. **不建独立 kill switch**：fork 随 host 装配启停（enabled=false 全链零），无 fork 专用开关
7. **不消费 `spent_in_session`**：平台预算执行走 BudgetTracker 运行时增量（既有），fork- 前缀仅作标注对齐框架契约；crash resume 预算重建留后续批次
8. **前端不建树形视图/历史对比**：仅 SubagentCard 加 mode 徽标一处

---

### Task 1: 数据层——launches 加列 + config fork 上限两字段

**Files:**
- Create: `crates/db-migration/src/m20261206_000004_subagent_fork.rs`（ALTER TABLE 加 `fork_src_ordinal`）
- Modify: `crates/db-migration/src/lib.rs`（迁移链追加）
- Modify: `crates/subagent/src/store.rs`（COLS/INSERT_COLS/INSERT_VALS/Insert params/LaunchRow/row_from_query/launch_to_row 调用方适配——`fork_src_ordinal: Option<i64>`）
- Modify: `crates/config/src/lib.rs`（`SubagentSection` 增 `fork_max_events: usize` 默认 2000、`fork_max_text_bytes: usize` 默认 4_194_304）
- Test: `crates/subagent/tests/store_test.rs`（追加）+ `crates/config/tests/subagent_section_test.rs`（追加）

**Interfaces:**
- Consumes: db-migration 追加形态（m20261206_000003_subagent 先例）；sea_query `Table::alter().add_column()` 三库方言渲染（big_integer 列——SQLite integer/PG bigint/MySQL bigint 同 goals 表 depth 列口径）；LaunchRow 全裸 SQL 互转既有面
- Produces:
  - DDL：`subagent_launches.fork_src_ordinal BIGINT NULL`——fork 复制点上界（父会话 ordinal 口径）；NULL = fresh 或复制前崩溃残条
  - `LaunchRow.fork_src_ordinal: Option<i64>` + insert 参数扩位（`{12}` 占位符）+ row_from_query 读取（NULL→None）；**`launch_to_row(launch, tenant)` 签名不变**——返回行 `fork_src_ordinal` 恒 None，由 host 在 fork 分支构造后赋值（launch 结构 non_exhaustive 不承载平台登记属性，与 created_at 同款注入式）
  - `SubagentSection` 新字段：`fork_max_events: usize`（复制 codec 行条数上限，默认 2000）/ `fork_max_text_bytes: usize`（复制 text 累计字节上限，默认 4 MiB）——超限 host 拒绝 `subagent.refused`（Task 3 消费）
  - 模块注释：`fork_src_ordinal` 列语义（登记属性非状态列红线说明）+ 子会话行不写 fork_session_id 的裁定（audit Restrict 规避）

- [ ] **Step 1: 写失败测试**

`crates/subagent/tests/store_test.rs` 追加：
- `fork_src_ordinal_roundtrip`：insert 带 `fork_src_ordinal=Some(42)` 行 → get 回读 Some(42)；fresh 行（None）回读 None
- `insert_cols_count_unchanged_for_fresh`：既有 insert 测试零改动全绿（None 列默认路径回归）

`crates/config/tests/subagent_section_test.rs` 追加：
- `subagent_fork_limits_defaults`：fork_max_events==2000 / fork_max_text_bytes==4_194_304
- `subagent_fork_limits_overrides_from_toml`：TOML 覆盖生效

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p subagent && cargo test -p config`
Expected: 编译失败（字段/列不存在）

- [ ] **Step 3: 写实现**

迁移文件（AlterTable 单列 + down 反向 drop_column——`if_exists()` 形态照 m20261206_000003 down）；store.rs 六处扩展（COLS/INSERT_COLS/INSERT_VALS/insert params/row_from_query/LaunchRow）；config 两字段 + Default。`launch_to_row` 返回值恒 `fork_src_ordinal: None`（注释：host fork 分支后置赋值）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p subagent && cargo test -p config && cargo test -p db-migration && cargo test -p http-api`
Expected: 新 4 测试 PASS；http-api 既有夹具（subagent_launches 建表路径）回归全绿（新列 NULL 默认零破坏）

- [ ] **Step 5: fmt/clippy 三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p subagent && cargo test -p config && cargo test -p db-migration
git add -A && git commit -m "feat(subagent): launches 加 fork_src_ordinal 登记列 + config fork 大小上限字段"
```

---

### Task 2: fork.rs 复制引擎（读前缀 / 业务行筛选 / 尾部修剪 / invocation 改写 / 上限校验）

**Files:**
- Create: `crates/subagent/src/fork.rs`（`copy_parent_prefix` 纯编排函数 + 修剪/改写/上限内聚）
- Modify: `crates/subagent/src/lib.rs`（模块声明 + 导出）
- Modify: `crates/subagent/Cargo.toml`（增 `transcript.workspace = true`）
- Test: `crates/subagent/tests/fork_test.rs`（新建）

**Interfaces:**
- Consumes: `transcript::TranscriptStore::{read, append}`（read hydrate 外置行全文；append 大块重外置到子会话 key + MAX(ordinal)+1 续号）；`transcript::EventKind` 常量（TOOL_CALL=2/TOOL_RESULT=3 判定用）；codec `RowMeta` 形态认知（serde 无 rename_all——meta JSON 键 snake_case，直接 `serde_json::Value` 层操作）；锁定源码 `FORK_INVOCATION_PREFIX`（本 crate 内常量镜像 + 注释引锁定源码行号，不自造 `"fork-"` 之外写法）
- Produces:
  - `pub struct ForkCopyStats { copied_events: usize, copied_text_bytes: usize, trimmed_tail: usize }`（复制结果统计——host 测试/e2e 断言面）
  - `pub async fn copy_parent_prefix(transcript: &TranscriptStore, parent_session: Uuid, child_session: Uuid, cfg_limits: (usize, usize)) -> adk_core::Result<ForkCopyStats>`
    编排五步（模块头注全文落五步图）：
    1. **读**：`transcript.read(parent_session, 0, i64::MAX)` 全量（hydrate 后全文在手）
    2. **筛**：跳过业务行——`meta` 为 None 或非 RowMeta 形态（`serde_json::from_value::<serde_json::Value>` 探测 `invocation_id` 键缺失即跳过——不依赖 RowMeta 结构体，JSON 层判定）；跳过 RUN_*/CHECKPOINT 类业务 kind 兜底（kind ∈ {6,7,11,12,13,14,15} 一律跳——生命周期/审批/错误行是业务行，即使 meta 畸形也不复制）
    3. **修**（尾部修剪，"calls still waiting for a response left out" 字面实现）：从尾向前扫 codec 行，收集 tool_call id 集合与 tool_result 应答 id 集合（text/`meta.parts` 里 FunctionCall/FunctionResponse part 的 id——执行前以锁定源码 `Part::FunctionCall{id}/FunctionResponse{id}` 字段名复核）；最早一个"未配对 tool_call"或 `partial==true` 行起的尾部 codec 行全部剪除；`meta.actions.state_delta` 有值的行**不因修剪丢 state**——修剪只剪尾部未闭合段，state_delta 行在中段原样保留
    4. **改**：逐行 `meta["invocation_id"] = format!("fork-{orig}")`；其余字段（author/parts/usage/finish_reason/timestamp）原样——**usage 字段保留但 fork- 前缀使 spent_in_session 排除**（对齐锁定源码）；kind/role/agent_path/input_tokens/output_tokens 列原样透传（`NewSessionEvent` 直构，text 取 hydrate 后全文、content_ref/digest 置 None 让 append 对 >64KB 重外置）
    5. **限**：筛选+修剪后行数 > `fork_max_events` 或 text 累计字节 > `fork_max_text_bytes` → `subagent_refused("fork copy exceeds … limit …")` 拒绝（**先校验后 append**——零半写状态：读改全程在内存，append 一次批量事务）
    - append 空 vec（父会话零历史/全剪光）→ Ok 零统计（fork 空会话合法——子代理只见 task）
  - 模块头注：五步图 + "物理复制非引用"裁定 + "复制不调 LLM 故运行时预算零消耗，fork- 前缀对齐框架 spent_in_session 排除契约（平台 V1 不消费——resume 重建留后续）"记账口径 + audit Restrict 规避（子会话行不写 fork_session_id）
- 测试纪律：断言全 panic! 形态

- [ ] **Step 1: 写失败测试**

`crates/subagent/tests/fork_test.rs`（sqlite 内存库 + ObjectStore 内存后端——transcript_test 夹具形态；父会话预置事件直写 transcript.append）：
- `fork_copies_complete_history_with_prefix`：父会话 3 个完整 codec 行（user msg / model turn_complete / tool_call+tool_result 配对）→ copy → 子会话 read 3 行、ordinal 1..3、meta.invocation_id 全带 `fork-` 前缀、text/author 逐行等值
- `fork_trims_unclosed_tool_call_tail`：父会话尾部 tool_call 无应答（+其后 1 行 model 行）→ copy → 子会话不含该 tool_call 及其后行、含其前全部行（stats.trimmed_tail==2）
- `fork_trims_partial_tail`：尾部 partial==true 行 → 剪除
- `fork_skips_business_rows`：父会话混入 RUN_STARTED（kind=11，meta 非 RowMeta）与 CHECKPOINT（kind=6）行 → 子会话不含（kind 兜底 + meta 双防线）
- `fork_preserves_state_delta_mid_history`：中段行带 state_delta → 子会话对应行 actions.state_delta 等值（session state 复制语义）
- `fork_refuses_over_event_limit`：fork_max_events=2、父会话 3 codec 行 → Err（`subagent.refused` 码）且子会话零行（先限后写）
- `fork_refuses_over_text_bytes`：fork_max_text_bytes 极小值 → Err
- `fork_empty_parent_ok`：父会话零事件 → Ok、子会话零行
- `fork_large_text_reexternalized`：>64KB text 行 → 子会话行 content_ref Some（重外置到子会话 key 前缀）、text None

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p subagent --test fork_test`
Expected: 编译失败（fork.rs 不存在）

- [ ] **Step 3: 写实现**

fork.rs 按 Produces 五步落；`Part::FunctionCall/FunctionResponse` 的 id 字段名与 `RowMeta` 键名（invocation_id/partial/actions）执行前对照锁定源码 `adk-core-3.0.0/src/core.rs`（Event/Part 定义）与本仓 codec.rs 复核；上限校验在 append 之前（内存面完成读改限三步）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p subagent`
Expected: 新 9 测试 PASS；store_test 回归全绿

- [ ] **Step 5: fmt/clippy 三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p subagent
git add -A && git commit -m "feat(subagent): fork 复制引擎——父会话前缀物理复制/尾部未闭合修剪/fork- invocation 标注/大小上限"
```

---

### Task 3: host.start Fork 分支（校验翻转 / 复制编排 / 登记列 / 拒绝面）

**Files:**
- Modify: `crates/subagent/src/host.rs`（start 校验段 Fork 臂翻转 + 复制编排 + `PlatformSubagentHost` 增 `transcript` 依赖 + `new` 签名扩展）
- Modify: `crates/server-core/src/lib.rs`（`assemble_subagent` 构造面——transcript 实例传入 host；编译器暴露调用点清单）
- Modify: `crates/subagent/src/lib.rs`（导出面如需）
- Test: `crates/subagent/tests/host_test.rs`（追加）

**Interfaces:**
- Consumes: Task 2 `copy_parent_prefix`；Task 1 `LaunchRow.fork_src_ordinal` 后置赋值；既有 start 链（start_key 幂等预检 → 活跃上限 → carve → ensure_session → 登记 → enqueue → on_started——**复制插在 ensure_session 之后、launch 登记之前**：复制失败则零登记零 enqueue，与 carve 失败同语义零残条）
- Produces:
  - **校验段翻转**：删除 `mode==Fork → refused` 早退臂；fork 与 fresh 共走既有校验（depth/target/scope UUID/幂等预检/活跃上限/carve 全不变——fork 不豁免任何治理面）
  - **fork 编排臂**（`request.mode == SubagentMode::Fork` 时，ensure_session 之后）：
    1. 解析父会话行键 `Uuid::parse_str(&parent.session_id)`（既有 scope 段已解析——复用 `parent_session` 局部）+ 子会话行键（`subagent-{id}` 去前缀 id——复制目标与 sessions 行同键）
    2. `copy_parent_prefix(&self.transcript, parent_session, child_session, (cfg.fork_max_events, cfg.fork_max_text_bytes)).await?`——Err（含超限 refused）全链中止返回（此刻零登记零 run——幂等键未消耗，重放安全）
    3. 复制点游标 = `child` 首行前的父会话 max ordinal——实现取 `copy` 前 `transcript.read(parent_session, 0, u64::MAX)` 已在 copy 内部，游标回传改经 `ForkCopyStats` 增 `src_ordinal: i64` 字段（Task 2 面扩一字段——复制行数=0 时取父 max ordinal，零事件取 0）
    4. `row.fork_src_ordinal = Some(stats.src_ordinal)`（登记后置赋值——Task 1 通道）
  - **`PlatformSubagentHost::new` 签名扩展**：增 `transcript: Arc<transcript::TranscriptStore>` 第 2 参（runs 之后）——测试直构与装配调用点编译器暴露清单同步
  - 模块头注 start 治理顺序段更新（复制臂插入位置 + 失败零残条语义 + fork 空会话合法性）
- 测试纪律：断言全 panic! 形态

- [ ] **Step 1: 写失败测试**

`crates/subagent/tests/host_test.rs` 追加（真 sqlite + 真 TranscriptStore + 假 sink/steerer 既有夹具扩展）：
- `start_fork_copies_parent_history_into_child_session`：父会话预置 2 完整 codec 行 → start(mode=Fork) → 子会话 transcript 2 行全带 fork- 前缀；launch 行 fork_src_ordinal==父 max ordinal；record 正常返回（status==Queued）
- `start_fork_child_sees_parent_history_plus_task`：首轮 run input.text==task（既有形态）且子会话 load 语义（codec::row_to_event 重建）事件数==复制数（task 不落会话历史——由 run 执行时落，断言 run input 即可）
- `start_fork_refused_over_limit_zero_residue`：fork_max_events=1、父会话 2 行 → start Err（refused）→ launches 表零行、runs 零行、子会话 sessions 行存在但零事件（ensure_session 在复制前——残会话无登记，属可接受；注释留痕：与 fresh 路径 ensure_session 先行的既有顺序一致，孤儿会话行由既有 sweeper 语义外——无害空行，purge 随父）
- `start_fork_respects_max_depth_and_active_limit`：depth>max（subagent- 前缀父）→ refused；活跃上限满 → refused（fork 无豁免）
- `start_fork_idempotent_by_start_key`：同 start_key 重放 → 同一 record、复制不重跑（子会话事件数不翻倍——幂等预检在复制前短路）
- `start_fresh_zero_copy_regression`：mode=Fresh（缺省）→ 子会话零事件（既有回归形态）
- `start_fork_then_child_run_budget_zero_carryover`：子 run 执行后（构造 RunRecord 直写 runs store 模拟）from_runs 派生 budget==input slice（复制历史不进 budget——派生只读 runLimits 既有面回归）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p subagent --test host_test`
Expected: 编译失败（new 签名/复制臂不存在）

- [ ] **Step 3: 写实现**

host.rs 校验段翻转 + 复制臂 + new 签名；server-core `assemble_subagent` 构造面 transcript 实例（装配链已有 db/storage——`TranscriptStore::new` 复用或从 session-store 装配处共享实例，编译器暴露调用点逐一同步）。注释更新 start 治理顺序段。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p subagent && cargo test -p server-core`
Expected: 新 7 测试 PASS；host 既有 10 测试 + 装配既有套件回归全绿（new 签名扩展由编译器暴露全部调用点）

- [ ] **Step 5: fmt/clippy 三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p subagent && cargo test -p server-core
git add -A && git commit -m "feat(subagent): host.start Fork 分支——父会话上下文复制编排/登记列/超限拒绝面"
```

---

### Task 4: wire snapshot mode 透出 + 前端 mode 徽标最小消费

**Files:**
- Modify: `crates/wire/src/dto.rs`（`SubagentSnapshot` 增 `pub mode: String`——"fresh"|"fork"，ts export）
- Modify: `crates/http-api/src/routes/subagents.rs`（`subagent_snapshot` 映射补 `mode: launch.mode.as_str().to_string()`——REST 与 SSE 单一映射源零漂移）
- Modify: `apps/web/src/components/SubagentCard.tsx`（mode=="fork" 显示 Fork 徽标一处；fresh 不显示——视觉零噪音）
- Modify: `apps/web/src/api/`（ts 绑定再生——既有 pnpm 导出流程）
- Test: `crates/wire/tests/`（既有 snapshot 往返测试补 mode 字段断言）+ `apps/web/src/components/SubagentCard.test.tsx`（追加）

**Interfaces:**
- Consumes: `SubagentMode::as_str()`（锁定源码 :174-179）；subagent_snapshot 单一映射源（http-api :85-111）；wire 加字段非破坏纪律（不 bump PROTOCOL_VERSION——v4 内扩展；旧客户端字段级向后兼容）
- Produces:
  - `SubagentSnapshot.mode: String`——camelCase serde（`mode` 单词自同形）；`#[serde(default)]` 不加（新字段恒写入——加字段非破坏对旧客户端语义：未知字段忽略）
  - 映射单一源补字段（BusSubagentSink 与 REST GET 两消费方自动生效——零改）
  - 前端 SubagentCard：`subagent.mode === "fork"` 时标题旁渲染 Fork 小徽标（纯展示）
- 测试纪律：断言全 panic! 形态（Rust）/ vitest 断言（前端）

- [ ] **Step 1: 写失败测试**

wire 既有 snapshot 测试补：
- `snapshot_mode_field_roundtrip`：DTO serde 往返 mode=="fork"/"fresh"；SSE 三变体序列化含 mode 字段

`SubagentCard.test.tsx` 追加：
- `renders_fork_badge_only_for_fork_mode`：mode=="fork" → 徽标可见；mode=="fresh" → 无徽标

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p wire && pnpm --dir apps/web test`
Expected: 编译失败（字段不存在）/ 前端断言失败

- [ ] **Step 3: 写实现**

dto.rs 字段 + 映射补 + ts 绑定再生（`pnpm` 导出流程）+ 徽标。**SSE 变体零改动**（三变体结构不变，快照字段扩展自动携带——预计不动兑现）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p wire && cargo test -p http-api && cargo test -p server-core && pnpm --dir apps/web test`
Expected: 新 2 Rust + 1 前端测试 PASS；既有套件回归全绿（snapshot 构造点由编译器暴露——subagent_snapshot 单一源之外无第二构造面）

- [ ] **Step 5: fmt/clippy 三绿 + 前端 lint + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test -p wire && cargo test -p http-api && pnpm --dir apps/web test
git add -A && git commit -m "feat(wire/web): SubagentSnapshot mode 字段透出（加字段非破坏不 bump）+ 前端 fork 徽标最小消费"
```

---

### Task 5: fork 上下文完整性端到端 + 全量回归

**Files:**
- Test: `crates/subagent/tests/fork_e2e_test.rs`（新建——装配形态真链）
- Test: `apps/web/src/state` 既有 chat 测试（快照 mode 字段透传回归——如 reducer 直构 fixture 需补字段，编译器/类型面暴露）

**Interfaces:**
- Consumes: Task 2/3/4 全产物；goal 集成测试 Rig 形态（integration_test.rs——假模型装配先例）；`DbSessionService::load`（子会话回放断言通道——fork 上下文生效的最终消费者）
- Produces:
  - **e2e 全链（fork 上下文完整性）**：装配 enabled=true（真 sqlite runs + 真 TranscriptStore + 内存 bus + 假模型 ScriptedLlm + 真 worker）→ 父会话预置两轮完整对话（user/model/tool_call+tool_result）+ 追加一条未闭合尾部 tool_call → attended/工厂链 start_subagent(mode="fork") → 断言链：
    1. 子会话 transcript：父完整行全复制且带 fork- 前缀、未闭合尾部被剪、ordinal 1..N 续排
    2. `DbSessionService.load(子会话)` 重建事件 == 复制行集合（回放路径零改动即生效——fork 上下文完整性最终断言）
    3. 子 run 被 worker claim 执行（假模型产出文本）→ finish → notice 回报父会话（既有链在 fork 模式下原样工作——零回归断言）
    4. GET `/api/sessions/{父}/subagents` 快照 mode=="fork"
    5. 派生 status==Completed、result 文本为假模型产出
  - **fresh 对照**：同链 mode 缺省 → 子会话零事件（fork 与 fresh 行为分叉锚定）
- 测试纪律：断言全 panic! 形态

- [ ] **Step 1: 写失败测试**

`crates/subagent/tests/fork_e2e_test.rs` 两测试（上述全链 + fresh 对照，每步断言照 Produces 编号）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p subagent --test fork_e2e_test`
Expected: 编译失败（测试文件新建期即红——若 Task 3 已使链路可用则直接核对断言完整性，此步允许转绿即跳；SDD 纪律以断言覆盖度为准）

- [ ] **Step 3: 写实现**

纯测试任务（零实现文件——若暴露 Task 2-4 缺口，修复回归对应 crate 后重跑）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test --workspace && pnpm --dir apps/web test`
Expected: e2e 新 2 测试 PASS；全仓既有套件（goal 记账/停靠、board、subagent 全套、session-store、wire）回归全绿

- [ ] **Step 5: fmt/clippy 双面三绿 + 单跑验收后 Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --features cluster 2>/dev/null; cargo test -p subagent -p server-core -p http-api
git add -A && git commit -m "test(subagent): fork 上下文完整性端到端（复制/回放/回报/快照全链）+ fresh 对照"
```

---

## 计划完成标准

- `cargo test --workspace` 全绿，本计划交付约 **21 个 Rust 测试 + 2 个前端测试**：
  - store/config 4（fork_src_ordinal roundtrip/None 路径/两默认/两覆盖）
  - fork 引擎 9（完整复制前缀/未闭合剪/partial 剪/业务行跳/state_delta 保留/条数超限/字节超限/空父/large 重外置）
  - host 7（fork 全链复制+登记列/上下文+task 分层/超限零残条/depth+上限无豁免/start_key 幂等不重跑/fresh 零复制/budget 派生）
  - wire 1 + 前端 2（mode 往返+三变体携带/徽标二态/chat 透传回归）
  - e2e 2（fork 上下文完整性全链五步断言/fresh 对照）
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警；默认面与 `--features cluster` 面均编译通过
- **契约对齐检查**（执行 Task 2 前立即做）：锁定源码逐项复核——`FORK_INVOCATION_PREFIX` 值与文档（subagent.rs:138-140）、`Part::FunctionCall/FunctionResponse` id 字段名（core.rs）、`SubagentMode::Fork` 语义文档（:167-170）、工具 schema mode 参数（adk-agent subagents.rs:182）；本仓 codec RowMeta 键名（invocation_id/partial/actions——serde 无 rename_all）、EventKind 常量值（transcript lib.rs:26-40）、transcript read/append 签名；出入以锁定源码为准修订 Consumes 块
- **协议验收**：PROTOCOL_VERSION 保持 4 不变（加字段非破坏）；三变体快照携带 mode 字段；旧客户端（reducer default 分支）静默忽略回归断言
- **集成验收（全部本地可跑，无外部容器依赖）**：
  1. fork 上下文完整性全链五步断言（Task 5 e2e 覆盖）——父历史复制/前缀标注/回放生效/回报原样/快照透出
  2. 治理面无豁免：fork 与 fresh 同受 depth/活跃上限/start_key 幂等/预算 carve 约束（Task 3 覆盖）
  3. 大小上限拒绝零残条（Task 2/3 覆盖——先限后写）
  4. kill switch 三断面不变：enabled=false 全链零装配，fork 无独立开关（既有装配套件回归覆盖）
- **登记 deviations（执行期裁决留痕，`.superpowers/sdd/progress.md` 既有惯例）**：
  ① 复制为**物理拷贝**（子会话自有事件行），非 transcript `fork` 前缀引用——三条平台事实裁定（load 无前缀拼接/spent_in_session 要求自有行/引用列 audit Restrict 联动）；transcript.fork 原语消费者不变（仅 session 域）
  ② 子会话 sessions 行 `fork_session_id`/`fork_ordinal` 恒 NULL——fork 溯源走 `subagent_launches.fork_src_ordinal`（登记属性非状态列，红线不破）
  ③ 尾部修剪只处理"未配对 tool_call / partial"两形态；"修剪后尾部是 tool_result 但 model 总结轮未落库"的中间态快照属 fork "as it stands" 本义，不做跨轮等待（start 即刻快照）。**已知限制（fork T5 评审补充）**：锁定源码 "calls still waiting for a response left out" 按全量读法应排除中段未闭合 calls，"只剪尾部"是本偏差的计划期收窄解释——由此子会话历史中段的未闭合 tool_call 在复制后保留，真实 LLM API 下可能触发请求校验失败（e2e ScriptedLlm 不校验请求故未暴露）；如实际出现，后续批次可加"复制时全量扫描未闭合 call 一并剪除"的强化路径
  ④ 复制失败（超限/store 错）时子会话 sessions 行已建但零事件零登记——空会话行无害（零可见零寻址），不回滚 ensure_session（与既有失败路径同口径，sweeper 语义不覆盖空会话行——留痕不修）
  ⑤ fork- 前缀标注为框架契约对齐（spent_in_session 排除语义）；平台预算执行仍走 BudgetTracker 运行时增量（复制零 LLM 调用天然零消耗）——crash resume 预算重建消费 spent_in_session 留后续批次
  ⑥ 复制事件的 usage 字段/usage 种子 state 原样保留——子会话压缩窗口种子继承父会话值（fork 忠实拷贝语义；独立窗口基线调整留后续按需）
- **零回归红线**：goal 全套件（记账/连击/停靠）、board B4-b、subagent P3 交付面（fresh 路径/notice 链/装配/sweeper）零行为变化——唯一行为翻转点 = host.start 的 Fork 早退拒绝臂；session-store/transcript/session 三 crate **零改动**（transcript 仅被新依赖读取）
