# adk-rust 原生多节点执行内核与控制面无状态化：垂直切片实证与落地蓝图

> 文档状态：随 item 132 垂直切片分支提交（基线 main `1e3d414`，adk-rust 3.1.0 / adk-server 3.1.0）。
> 适用范围：attended 在线会话执行/协调层（保留 goal/subagent 既有 `tasks` 队列，不改前端协议、不 bump `PROTOCOL_VERSION`）。
> 阅读约定：下文 `worker.rs` 指 `adk-server-3.1.0/src/background/worker.rs`；`background/mod.rs` 指 `adk-server-3.1.0/src/background/mod.rs`；`core/run_store.rs` 指 `adk-core-3.1.0/src/run_store.rs`；`session/run_store.rs` 指 `adk-session-3.1.0/src/run_store.rs`；`runner.rs` 指 `adk-runner-3.1.0/src/runner.rs`；`llm_agent.rs` 指 `adk-agent-3.1.0/src/llm_agent.rs`；`governance.rs` / `approval.rs` / `steering.rs` 未特别注明 crate 时均在 `adk-core-3.1.0/src/`（adk-session 同名文件会写全 `adk-session-3.1.0/src/approval.rs`）。行号以 3.1.0 发布源码实测读取为准。

---

## 0. 一页结论（老板问题直答）

1. **是否真正用 adk-rust 原生实现多节点？**
   是。本切片把执行生命周期全部交给框架原生 `adk_server::background::DurableWorker`：`claim`、租约心跳（`ttl/3`）、`lease_epoch` fencing、`request_cancel` 心跳传播与协作停止、`wait`/`wake` 停靠恢复、崩溃后过期租约再认领（attempt 计数与预算账本衔接）。宿主不再写任何执行循环 claim 或心跳循环——`NativeWorker` 只是 `DurableWorker::new(store).with_workflows(exec).with_hooks(hooks).with_config(cfg).spawn()`（`crates/agent/src/native_kernel.rs:1960`）。
2. **执行体选 `WorkflowExecutor` 还是 `with_agent`？**
   选 **`WorkflowExecutor`（实现 `execute_durable`，`background/mod.rs:318-351`）**。理由见 §2.1：`with_agent` 是静态 `target → Arc<Runner>` 映射且执行时强制用 `runner.app_name()`（`worker.rs:700-703,1518,1566,2320-2342`），与按租户 `app_name=tenant_id`、每会话 `runtime_toolsets`（board/subagent）和每会话模型/审批参数硬冲突；`AgentTable` 也是**进程内内存表**（`adk-server-3.1.0/src/background/table.rs:42-50`），不能跨节点共享动态 target。`WorkflowExecutor` 是框架公开、按 `target` 每 run 回调的动态分派扩展点，任意节点上的 worker 都能按 `record.app_name` 现场解析本租户的 `Runner`。
3. **多租户 `app_name=tenant_id` 要迁移历史会话数据吗？**
   **零数据迁移。** `DurableWorker` 的 claim 循环只按 `config.queue` 过滤（`worker.rs:1006-1009` 调 `runs.claim(&self.config.queue, ...)`；`core/run_store.rs:761` 签名只有 `queue/worker/ttl`；`session/run_store.rs:150` SQL `WHERE r.queue = $1`，无 `app_name` 过滤）。`DurableWorkerConfig` 根本没有 `app_name` 字段（`worker.rs:306-339`；`app_name` 只在 `BackgroundState` REST 包装层用于它自己提交路由，`background/mod.rs:549,614`，本方案不走那层 REST，直接 `NewRun` 入队）。因此一个 worker 同队列可混领 `app_name = tenant_A` 与 `tenant_B` 的 run，切片 `t8` 双租户双 worker 实测不漏领、不串上下文。`DbSessionService` 与 `sessions`/`session_events` 的 `app_name = tenant_id` 完全不变。
4. **跨节点实时 SSE 需要自造持久 delta 事件表吗？**
   **不需要。** 本仓 SSE 流已从共享 bus 订阅回流（`crates/http-api/src/routes/run.rs:134` `state.bus.subscribe_session(id)`、`:257` `run_stream`、`:308-350` `BusSink` 发布到 `EventBus`，集群为 Redis pubsub topic `session:{id}`，`crates/bus/src/lib.rs:67-130`）。本切片执行器复用同一 `translate::plan` 把 partial 增量/工具/审批/steer 事件发到共享 `SessionFrameBus`，订阅节点（B）仅凭自己节点的 bus 实例收全增量与唯一终态，全程不连执行节点（A）本机 SSE、不需要 307。非 partial 正文与生命周期行同时落 `transcript`/`session_events`（断线回放兜底，见 §1.2）。
5. **跨节点 `run_status` / `cancel` 摆脱本机内存了吗？**
   是。`run_status` 只查 `DurableRunStore::list`（精确 `queue + app_name + session_id + states=[Queued,Running,Waiting]`，`native_kernel.rs:2130`），不读 `RunRegistry`；`cancel` 只调 `DurableRunStore::request_cancel(run_id)`（`native_kernel.rs:2178`），执行节点由框架 worker 自身心跳在 `ttl/3` 内读到 `cancel_requested` 并 cancel `WorkflowRunContext.cancel`（`worker.rs:1292-1298, 1723-1729`），我们用它触发 `invocation.interrupt_token()`（**绝不调用 `Runner::interrupt`**）。切片 T2/T3 由 B 发查询/取消、A 执行实测通过。
6. **跨节点审批有框架现成 SQL `ApprovalStore` 吗？**
   **有。** `adk-session` 3.1.0 直接提供 `SqliteApprovalStore`（`adk-session-3.1.0/src/approval.rs:622`）与 `PostgresApprovalStore`（`:655`），导出见 `adk-session-3.1.0/src/lib.rs:255,257`，实现 `ApprovalStore` trait（`:346` 起）。建 4 张表：`adk_approval_pending`、`adk_approval_decisions`、`adk_approval_requests`、`adk_approval_delegations`（`:35-96`），迁移登记表 `_adk_approval_migrations`，SQLite/PG 都是原子消费决定（`DELETE ... RETURNING`）和 CAS `replace_request`。同样 `SqliteActionLedger`/`PostgresActionLedger` 也是现成的（`adk_action_ledger` 表）。**无需自建 ApprovalStore 表结构**，只调框架 trait 与 `DurableRunStore::wake`（或 `StoreApprovalService::with_run_store` 自动 wake）。切片 T4 实证 A 执行挂起 → A worker 关闭 → B 写 SQL `ApprovalStore` 决定 + `wake` → 全新节点 C 的 worker 认领恢复 → 已完成工具与获批工具各恰执行 1 次、模型上下文完整。
7. **steer 能跨节点吗？**
   框架 `Runner::steer` 的作用域是**单个 Runner 实例的内存 `active_runs`**（`runner.rs:2753-2765`），`SteeringInbox` 是 `Arc<Mutex<VecDeque>>`（`adk-core/src/steering.rs:175-182`），本身不跨进程。跨节点 steer 必须有一层共享持久收件箱。本切片实现了纯增量表 `adk_native_steer_inbox` + 执行节点 attempt 桥接任务（拉取后调本机 `Runner::steer`），由框架在安全点（工具结果入史后、下一次模型请求前，`llm_agent.rs:4904-4923`）发出带 `SteeringMarker` 的 user 事件落会话并经 pump 推 SSE。切片 T9 实测 B 发 steer → A 下一轮模型请求看到 steer 文本、B 收到 `SteerAccepted`、会话恰 1 条 steering user 事件。
8. **能不能去掉自研第二把锁（`SessionLease` guard）？**
   **作为「执行互斥 + 心跳寿命管理 + guard 残留等待」的第二把租约锁，可以退役**（实证见 §6）。但**「只靠框架 `concurrency_key` + run-store fencing、不加任何会话写保护」不够**：框架 epoch fencing 只约束 `adk_runs` 表写（`session/run_store.rs:184-191,210-222`），`DbSessionService` 写 `session_events` 不带 `lease_epoch`，旧主迟醒仍能向共享会话表追加消息。最小必要保护不是另一把锁，而是**无租约生命周期的写时 epoch 校验装饰器**（本切片 `FencedSessionService` + `AttemptFenceHook`）：每次持久化事件前核对 `DurableRunStore` 行仍 `Running` 且 `lease_epoch == 本 attempt epoch`（不满足即返回 `run_store.stale_epoch`），并在 before/after model & tool 四钩子同查。T5b 实测旧 epoch 的心跳/checkpoint/finish/会话 append 全部被 fencing 拒绝、user 行恰 1 条、无孤儿心跳。

---

## 1. 目标架构与切片架构对照

### 1.1 目标架构图（生产终态，P1–P5 完成后）

```
                        客户端（浏览器 / Tauri / 无头节点反向代理）
                                   │  HTTPS / SSE（任意节点接入，无 307、无 sticky）
          ┌────────────────────────┼────────────────────────┐
          ▼                        ▼                        ▼
   ┌──────────────┐         ┌──────────────┐         ┌──────────────┐
   │ 节点 A 控制面 │         │ 节点 B 控制面 │         │ 节点 C 控制面 │
   │ run/status/  │         │ run/status/  │         │ run/status/  │
   │ cancel/steer/│         │ cancel/steer/│         │ cancel/steer/│
   │ approve/SSE  │         │ approve/SSE  │         │ approve/SSE  │
   └──────┬───────┘         └──────┬───────┘         └──────┬───────┘
          │ enqueue / list / request_cancel / steer INSERT / decide
          │ SSE subscribe_session  │                        │ approve + wake
          ▼                        ▼                        ▼
   ┌───────────────────────────────────────────────┐  ┌────────────────────────┐
   │ 共享 PostgreSQL（集群唯一执行与状态事实源）        │  │ 共享 Redis Pub/Sub      │
   │ • adk_runs（框架 DurableRunStore：租约/epoch/     │  │ topic session:{id}     │
   │   queue/app_name/concurrency_key/checkpoint/     │  │ • 实时增量 TextDelta   │
   │   cancel_requested/wake_pending/state/result）   │  │ • Tool/Approval 帧     │
   │ • adk_approval_*（框架 SQL ApprovalStore 4 表）   │  │ • SteerAccepted        │
   │ • adk_action_ledger（框架 SQL ActionLedger）     │  │ • 唯一终态 RunFinished │
   │ • sessions / session_events（DbSessionService， │  │   RunInterrupted /     │
   │   app_name=tenant_id，跨节点同库读全量上下文）     │  │   RunError（在 store    │
   │ • transcript 表 + 对象存储（回放与生命周期行）     │  │   finish 落库后才发）  │
   │ • adk_native_steer_inbox（纯增量 1 张新表）        │  │ （pubsub 至多一次，     │
   │ • nodes（如需节点清单展示，来自 worker 租约心跳，  │  │  断线重连读 transcript）│
   │   非粘性路由）                                   │  └───────────┬────────────┘
   └───────────────────┬───────────────────────────┘              │ subscribe
                       │ claim(queue, worker, ttl) / heartbeat     │
          ┌────────────┼────────────────┐                          │
          ▼            ▼                ▼                          │
   ┌──────────────┐ ┌──────────────┐ ┌──────────────┐               │
   │ 节点 A 原生   │ │ 节点 B 原生   │ │ 节点 C 原生   │               │
   │ DurableWorker│ │ DurableWorker│ │ DurableWorker│               │
   │ WorkflowExec │ │ WorkflowExec │ │ WorkflowExec │               │
   │ (同机/远端都跑│ │              │ │              │               │
   │  队列任意 run)│ │              │ │              │               │
   └──────┬───────┘ └──────┬───────┘ └──────┬───────┘               │
          │ 执行中 partial/事件经共享 bus 发布（发布节点≠客户端订阅节点） │
          └────────────────┴────────────────┴───────────────────────┘
```

- **无状态判定口径**：每个节点的「控制面」对任意会话都不保存权威活跃状态；进程内只保留有界 `LlmAgent` 装配缓存（key 含 `tenant_id + team_id + model_id + model_name + thinking + toolset 名/skill 字符指纹`，`native_kernel.rs:1220 起的 cached_agent`），缓存丢了只是下次重建 Agent，不影响正确性。steer 请求落共享表，执行节点桥接拉取；目标执行节点宕机后，未消费的 steer 仍在表里（已 `dispatched` 但 run 死亡的窄窗口见 §9 风险与改进）。
- **实时与回放分工**：bus pubsub 负责「在线实时帧」（与现状一致，`crates/http-api/src/routes/run.rs:134,308` 本来就是这个通道）；`transcript` + `session_events` 负责断线/刷新回放。因此**不新建持久 delta 表**，也不把 Redis pubsub 伪装成可靠消息队列。若未来要消除「pubsub 抖动期丢增量帧」的既有残余风险，只需把 worker `with_hooks` 的 `on_event` 或执行器 `publish_frame` 增加按 revision 拉取补齐即可，属增强项而非本架构成立的前提。
- **租约参数选择**：切片测试用 `lease_ttl = 900ms`（心跳 300ms）证明跨节点取消 <5s 收口；生产建议 `lease_ttl = 10s`（心跳 3.3s）或 `15s`（心跳 5s），审批 `wait(None)` 停靠不占租约、不计 attempt，**停靠时长不再占用任何心跳/guard TTL**。

### 1.2 本切片与目标架构的边界（诚实声明）

本切片是**独立 feature 模块 + 默认关闭配置开关**，为了不破坏现有生产路径与测试：
- 代码位置：`crates/agent/src/native_kernel.rs`（`feature = "native-kernel"`，默认关），配置开关 `[ha] native_kernel_enabled`（`crates/config/src/lib.rs:123`，默认 `false`）映射到 `NativeKernelConfig.enabled`。
- 生产接线（`http-api` 路由 handler、`sse_routing_mw`、`server-core` `build_domain_services` 启动 worker）**本切片刻意未默认改接**，列为 P1 的具体落点（§5 P1 给出逐行接线映射）。控制面方法（`submit/run_status/cancel/approve/steer/subscribe_session`）已在切片模块全部实现并以多实例测试实证。
- 测试中的「节点」是**独立 `AgentDeps`、独立 `SliceRunStore` wrapper、独立 `NativeStores`（各自独立 SQLite 连接池指向同一临时库文件）与独立 `EventBus` 实例共享同一 `MemoryPubSub` broker**。它证明「不共享进程内对象、只共享数据库与 pubsub broker」语义；**未在本机起 Redis/PG（硬纪律禁起服务/Docker/WSL）**，真 Redis pubsub + PG `SELECT ... FOR UPDATE SKIP LOCKED` 多进程验证列在 P1 验收前置的 WSL 真验清单（§8、§9）。

---

## 2. 关键选型与源码级论证

### 2.1 为什么选 `WorkflowExecutor`，不用 `with_agent` / `AgentTable`

| 维度 | 框架 `with_agent` / `AgentTable`（源码事实） | 本仓现实与冲突 | `WorkflowExecutor`（本切片采用） |
|---|---|---|---|
| target 解析 | `DurableWorker.agents: BTreeMap<String, Arc<Runner>>` 静态映射，先查 `self.agents.get(target)` 再查 `table`（`worker.rs:731-736`） | 静态 target→Runner 不能按 run 动态切模型/团队工具集 | `has_workflow` + `execute_durable(workflow_id, input, ctx)` 每 run 回调（`background/mod.rs:318-351`；`worker.rs:1344-1396`），按 `record.app_name` 动态解析租户模型与工具 |
| `AgentTable` 跨进程 | `AgentTable` 内部是 `Arc<RwLock<Entries>>` **进程内 HashMap**（`background/table.rs:42-50,74-80`） | 在节点 B `insert` 的 target 对节点 A 不可见；worker 只在本机手里 hand back 给本队列（`worker.rs:1224-1250`） | 同一份 `WorkflowExecutor` 代码在每个节点本地实例化，任何节点 claim 到任意租户 run 都能本地解析执行 |
| `app_name` | `ensure_session` 用 `runner.app_name()`（`worker.rs:2320-2342`），`ApprovalScope::new(runner.app_name(), ...)`（`worker.rs:1566`），`run_agent` 用 `runner.run_config().clone()`（`worker.rs:1518`） | 本仓 `DbSessionService` 强制 `app_name` 为租户 UUID（`crates/session-store/src/service.rs:330-333`），且历史会话全在 `tenant_id` 名下，不能改成单一固定 `app_name` | 每个 attempt 按 `record.app_name`（= `tenant_id`）构造 `Runner::builder().app_name(tenant_id)` 与 `RunConfig`（`native_kernel.rs:1271 起的 build_runner_for_attempt 与 1344 起的 run_attempt`），历史会话零迁移 |
| 每会话 `runtime_toolsets` | `run_agent` 只合并 `runner.run_config().clone()` 与预算/tool ceiling（`worker.rs:1518-1527`），不接受宿主按 run 传任意 `runtime_toolsets` 的钩子 | board 工具带 `(tenant_id, user_id, session_id)` 身份（`service.rs:657-670`），subagent 四工具按会话注入 | 本切片 `run_attempt` 在 `RunConfig` 中每 attempt 注入 board + subagent `runtime_toolsets`（`native_kernel.rs:1537-1556` 的 `runtime_toolsets.push` 与 `push_subagent_toolsets`） |
| 原生好处能否保留 | `run_agent` 自带 `LeaseFence`、`SuspendGate`、自动 `AwaitingApproval` park、budget 合并 | 因上述硬冲突无法直接用它做 attended 多租户执行 | `LeaseFence` 在 workflow 路径**不装**（`worker.rs:1544` 只在 `run_agent`）——本切片用 `AttemptFenceHook` 补齐同等四钩子（见 §6）；park/wake/cancel 全部仍用框架 `DurableRunStore` 原语 |

### 2.2 R-1：非重试错误为什么不能用「executor 内自行 finish 后返回 Ok」？我们的正确做法

源码事实（全部已核对）：

1. `WorkflowExecutor::execute_durable` 返回类型只有 `Result<Value, String>`（`background/mod.rs:329-350`），**`Err(String)` 没有携带 retryable 分类的通道**：外层 `run_target` 把任何 `Err(error)` 硬编码映射为 `Failure { error, retryable: true, backs_off: false, retry_after: None }`（`worker.rs:1387-1396`）。
2. 外层 `execute` 在拿到 `Attempt` 后**必然自己再写一次 `finish`**：
   - `Ok(Ok(Attempt::Done(value)))` → `RunOutcome::Completed(value)`（`worker.rs:1156`）；
   - 统一 `self.runs.finish(&run_id, epoch, outcome).await`（`worker.rs:1183`）；
   - `Ok` 返回时外层不会去检查「行是否已被 executor 自己 finish 成 Failed」。
3. 若 executor 内自行调 `runs.finish(run_id, epoch, Failed{retryable:false})` 然后返回 `Ok(value)`：
   - 第一次 `finish` 把行改成 `Failed`；
   - 外层紧接着发起第二次 `finish(Completed)`；SQL `FINISH` 带 `WHERE run_id = $7 AND lease_epoch = $8 AND state = 'running'`（`session/run_store.rs:210-218`），因 `state` 已是 `failed` 而 0 行命中，返回 `Err(stale_epoch)`，外层走 `worker.rs:1191-1194` 记 WARN `"could not write the outcome; another worker owns it"` 并返回 `None`。
   - 所以在当前 SQLite/PG SQL 后端上「结果恰好不会被覆盖成 Completed」是靠 `state='running'` 谓词兜底的**副作用**，代价是：(a) 每次失败都产生一条误导性「被另一 worker 接管」错误日志；(b) `run_next()` 返回 `None` 而非终态记录；(c) 语义依赖后端 SQL 恰好拒绝二次写，非框架契约承诺。

**本切片采用的原生正确做法（零二次 `inner.finish`）**：
- 不自行调 `finish`。`WorkflowExecutor` 把终态意图编码为内部指令 JSON（`Ok({"__adk_native_kernel_directive": {...}})`），返回给外层 worker；
- 传给 `DurableWorker` 的 `runs` 是我们对框架 `DurableRunStore` 的薄装饰器 `SliceRunStore`（`native_kernel.rs:482`，只实现框架公开 trait，内部委托给真正的 `SqliteRunStore`/`PostgresRunStore`）。外层在唯一一次 `self.runs.finish(...)`（`worker.rs:1183`）调进来时，装饰器把指令翻译为框架原生结果后**恰好调用一次**底层 `inner.finish`：
  - 非重试失败 → `RunOutcome::Failed { error, retryable: false, backoff: None }`；
  - 可重试失败（如 429）→ `RunOutcome::Failed { retryable: true, backoff: Some(RetryBackoff 计算值) }`，框架原生 `FINISH` SQL 在 `attempt < max_attempts && !cancel_requested` 时自动转回 `Queued` 并排定 `not_before_us`（`session/run_store.rs:211-216`）；
  - 取消 → `RunOutcome::Cancelled`；
  - 审批挂起 → `inner.set_checkpoint(AwaitingApproval{...})` + `inner.wait(run_id, epoch, None)`，并读回 `state = Waiting` 的真实行返回给外层（详见 §2.3）。
- 终态 SSE/生命周期行的下发放在框架原生 `WorkerHooks::on_finish`（`native_kernel.rs:993-1020`）：外层 worker 只在 `inner.finish` 成功后才调 `on_finish`（`worker.rs:1183-1188`；失败分支 `1191-1194` 不调钩子；park 分支装饰器返回 `Waiting` 记录同样触发 `on_finish`，此时行已是 `Waiting`）。`on_finish` 内先落终态 transcript 行、再发终态帧到共享 bus，从代码顺序上消除了「客户端先收到 `RunFinished`、立刻查 `run_status` 却仍 `Running`」的毫秒级倒挂（切片首轮测试实测抓到过该倒挂，改挂 `on_finish` 后 T1/T4 稳定通过）。同时用 `outbox` 记录 `(run_id, epoch)`，只有 `epoch == 本次写入的 lease_epoch` 才发出对应终态帧——租约丢失导致外层 `finish` 被 fencing 拒绝时 `on_finish` 根本不触发。

**测试结果（T6）**：用 `MockLlm` 第 0 轮注入 `ErrorCategory::InvalidInput`（HTTP 400 语义，`error.retry.should_retry = false`，`adk-core/src/error.rs:195-200,633-635`），`max_attempts = 3`（刻意不靠 `max_attempts=1` 掩盖错误分类），且模型脚本第 2 轮本来能成功——若误重试就会变 Completed：实测 `attempt == 1`、`state == Failed`、`error` 含 `llm.http_400`、模型只被调 1 次、SSE 只有 1 帧 `RunError` 且 0 帧 `RunFinished`。另有 T6b 对照组注入 `RateLimited`（429）：重排为 `Queued` 并在 `attempt=2` 以 `Completed` 成功，证明分类而非「一刀切不重试」在起作用。
**重要装配细节**：既有 `PlatformHooks::on_model_error` 会把包括 400 在内的所有模型失败改写成「兜底文本终答」（`crates/agent/src/hooks.rs:95-108`），在旧自研路径是产品选择，但在原生持久执行里会把非重试失败伪装成 `Completed`。因此本切片 `build_runner_for_attempt` 的 base `RunConfig` 不装 `PlatformHooks`（`native_kernel.rs:1307` 注释处），保留真实 `AdkError` 上抛与 `is_retryable()` 分类；`build_agent` 内建的 `LoopGuard`、FC/FR 归一化与审批错误回调照常保留（`builder.rs:94-118`）。

### 2.3 R-2：自动 prune 跨队列污染与 `.with_retain_finished(None)`

- `session/run_store.rs:232-236` `PRUNE` SQL：`DELETE FROM adk_runs WHERE seq IN (SELECT seq FROM adk_runs WHERE state IN ('completed','failed','cancelled') AND updated_at_us < $1 LIMIT $2)` —— **没有 `queue` 或 `app_name` 过滤**。attended 队列与 goal/subagent 的 `tasks` 队列共享同一 `adk_runs` 表（`crates/agent/src/durable.rs:34-36` 也明确指出 `tasks` 与 `attended` 共用 store 实例分队列隔离）。
- `DurableWorker` 在 `claim_loop` **第一轮循环就会执行 prune**（`worker.rs:977-992`：`last_prune` 初值 `None` → `is_none_or(...)` 恒真），默认 `retain_finished = Some(24h)`（`worker.rs:350`）。
- 确切 builder 方法是 **`DurableWorkerConfig::with_retain_finished(None)`**（`worker.rs:428-431`，`#[derive(Clone)]` builder 风格方法在 config 结构体上，不是 `DurableWorker` 上的同名方法；`DurableWorker` 上只有 `.with_config(cfg)`，`worker.rs:761`）。
- 本切片 `NativeKernelConfig::worker_config` 把 `.with_retain_finished(None)` **硬编码**（`native_kernel.rs:128-139`），不给调用方误开入口。
- T7 验证：在相邻队列建完成行 + 本队列建完成行，并用 SQL 把两者 `updated_at_us` 回拨到 2 天前（默认 24h retain 若开着必删）；启动原生 worker 跑新 run 后断言两行仍在。同时测试断言 `DurableWorkerConfig::default().retain_finished` 为 `Some` 而本模块输出为 `None`。

### 2.4 审批自动 park 与恢复防重机制（T4 为什么能成立）

**为什么切片不走 `with_agent` 的自动 `AwaitingApproval` park 也不会死循环**：
- `DurableWorker` 的自动 park（`Attempt::Parked` → `runs.wait`）只在 `run_agent` 路径产生（`worker.rs:1836-1897`），触发条件是流结束后 `held_by_invocation` 找到 held 工具调用（`worker.rs:1902` 起）并写 `AwaitingApproval` checkpoint + 返回 `Attempt::Parked(until)`；workflow 路径根本不经过这段，它只会把 `Ok` 映射为 `Completed`（`worker.rs:1387-1390`）。如果不加处理，工具被 hold 后我们的 workflow run 会被误判 `Completed`（不是「自动 park 死循环」，而是更糟的「假完成」）。
- 切片做法（`native_kernel.rs` `run_attempt`）：
  1. `RunConfig` 配 `approval_store = Some(SQL ApprovalStore)`、`deny_on_confirmation_timeout = false`、`tool_confirmation_handler = None`。在 governed path `resolve_confirmation` 里，`handler` 为 `None` 时**立即**返回 `Resolution::Undecided`（`governance.rs:4496-4498`），不会等 `tool_confirmation_timeout`；随后 `record_held_call` 落 SQL `ApprovalStore` 的 `adk_approval_pending` 并产出 `Pending`（`governance.rs:3505-3535`），`LlmAgent` 发出 `actions.tool_confirmation` 确认事件并结束本轮（`llm_agent.rs:289-305` `confirmation_event`）。同时 `approval_service` 本切片置 `None`，held 调用直接留在 SQL `ApprovalStore`，不被转进额外 inbox 审批链（生产若接 `ApprovalGateImpl` 宽视图见 §5 P2 适配说明）。
  2. 泵流时收集 `tool_confirmation` 事件的指纹；流干净结束且 `held` 非空时，把 park 指令交给外层唯一一次 `finish`，由 `SliceRunStore` 翻译为 `set_checkpoint(AwaitingApproval{session_id, invocation_id, fingerprints, expires_at: None})` + `wait(run_id, epoch, None)`（`session/run_store.rs:194-199` `WAIT`：状态改 `waiting`、释放 `lease_owner`/`lease_expires_at`、`not_before_us` 置 NULL）。
  3. `WAIT` 后 `not_before_us IS NULL`：根据 `claim_candidate` 条件 `r.state='waiting' AND r.not_before_us IS NOT NULL AND r.not_before_us <= $2`（`session/run_store.rs:162`），**该 parked run 绝不会被空闲 poll 反复认领造成 park 死循环**，只能被 `wake` 唤醒。`wake` SQL（`session/run_store.rs:201-206`）把 `Waiting` 的 `not_before_us` 置为当前时间使其立即可认领；若 `wake` 提前在 `Running` 期到达则置 `wake_pending = TRUE`，下一次 `wait` 会读 `wake_pending` 落成「已唤醒」状态不丢唤醒（`core/run_store.rs:30-32`）。
  4. 恢复：外部节点 `control.approve` 调 `ApprovalStore::decide(scope, fingerprint, ToolApproval::approve())`（`adk-session/src/approval.rs` `RECORD_DECISION` upsert + `CLEAR_PENDING` 删除 pending），随后对 checkpoint 指纹命中的 run 调 `DurableRunStore::wake`（`native_kernel.rs:2206-2245`）。生产若使用 `StoreApprovalService`（`approval.rs:2157`）配 `.with_run_store(runs)`（`:2244`），其 `apply` 原生同时写决定、按 `RunCheckpointRef::AwaitingApproval` 指纹扫 `Waiting/Running` 并 wake（`approval.rs:2348-2384`）——两条路径的 store 操作完全一致。
  5. **唤醒 claim 不增加 `attempt`**：`CLAIM` SQL `attempt = attempt + CASE WHEN state = 'waiting' THEN 0 ELSE 1 END`（`session/run_store.rs:175-178`），T4 实测恢复前后 `attempt` 恒为 1、`lease_epoch` 从 1 变 2。
  6. **恢复执行与零二次执行**：
     - `approval_resume = matches!(record.checkpoint, Some(RunCheckpointRef::AwaitingApproval{..}))` 时，**绝不调用** `recover_unanswered_calls`，只给 `Content::new("user")` 空 user turn 调 `runner.start_with_config`。
     - 框架 `LlmAgent` 在空 user turn 下扫描会话里仍 held 的调用（`llm_agent.rs:483-503`），经 governed path 先查 `approval_store.has_decision`（`governance.rs:5360-5367` `confirmation_decision_available`）再 `take_approval` 从 `approval_store` 取走决定（`governance.rs:4472-4474`）并进入执行分支；已完成的工具调用在会话历史里已有对应 `FunctionResponse` 结果（非 pending），不会重跑；恢复执行的工具结果回到历史后模型继续下一轮直到最终文本。
     - 切片 T4 用 `prep_step`（不需审批先执行 1 次）→ `danger_step`（需审批 hold）双工具脚本实证：park 时 `done_calls=1, held_calls=0`；审批 wake 后由全新节点 C worker 恢复，`done_calls` 仍 1、`held_calls` 变 1、模型总调用恰 3 次且第 3 次请求同时含原始用户文本与两条工具 `FunctionResponse` 结果、run 以 `Completed` 收尾（不回落 `AwaitingApproval` 循环）。
     - **崩溃恢复（非审批）路径**用 `runner.recover_unanswered_calls_with_config`（`runner.rs:2587-2665`）：对没有 `FunctionResponse` 的悬空 `FunctionCall` 查 `ActionLedger` 账本（key 形如 `{app}/{user}/{session}/{invocation_id}/{call_id}`，`runner.rs:2610-2611`）补答账本结果或 `outcome_unknown`，**补答过程本身不重新执行工具**（`runner.rs:2556-2570` 文档语义）。本切片在 Runner builder 与 `RunConfig` 双挂 SQL `ActionLedger`（`SqliteActionLedger`/`PostgresActionLedger`），替掉目前生产 `server-core/src/lib.rs:2230-2232` 的 `InMemoryActionLedger`（其注释自承生产重启丢账本）。
     - 注意（诚实边界）：`ActionLedger` 的防重记录只对 `ToolEffect::NonIdempotent` 工具生效（`adk-core/src/action_ledger.rs:3,245` 设计约定；本切片测试工具显式实现 `fn effect() -> ToolEffect { ToolEffect::NonIdempotent }`）。审批恢复路径的防重不依赖账本，而依赖「held 调用已有 pending 响应 + decision 一次性 `DELETE RETURNING` 消费」的原生状态机，所以 T4 的 `NonIdempotent` 工具获批后恰好执行一次。

### 2.5 R-3：跨节点恢复的模型上下文完整性与 `DbSessionService` 生命周期

- `Runner` 每次 `start_with_config` 都从 `session_service.get_for_identity(identity)` 重新加载会话事件并投影上下文（`runner.rs` `start_invocation` 内部 session 加载；`llm_agent.rs` 由 `ctx.session()` 构建 `session_history`）。`DbSessionService` 的 `get`/`load` 从共享 `session_events` + `transcript` 读出全部事件按序构造 `DbSession`（`crates/session-store/src/service.rs:395-425`）。
- 因此 attempt 2 在节点 C 恢复时，不需要节点 A 内存里的 Runner 或消息列表：它用同一 `tenant_id`/`user_id`/`session_id` 从共享库读出完整历史（含 attempt 1 已落库的 user turn、partial 合并后的模型轮、已完成工具 `FunctionResponse`）。T5b 实测恢复轮模型请求 `contents` 中包含首 attempt 已持久化的 `unique-crash-prompt-xyz` 用户文本；T4 跨节点 C 恢复实测模型第 3 次请求含完整前序上下文。

### 2.6 R-4：solo（单进程 SQLite）与 cluster（PG + Redis bus）统一内核

- `NativeStores` 提供双后端同构装配：
  - SQLite：`SqliteRunStore::from_pool` + `migrate()`、`SqliteApprovalStore::from_pool` + `migrate()`、`SqliteActionLedger::from_pool` + `migrate()`、`SteerInboxStore::Sqlite` + `migrate()`（`native_kernel.rs:208-226`），WAL + `busy_timeout(30s)`（`native_kernel.rs:190-207`）。
  - PostgreSQL（`feature = "postgres"`）：`PostgresRunStore`、`PostgresApprovalStore`、`PostgresActionLedger` 各自 `from_pool` + `migrate()`（PG 迁移用 advisory lock 串行，多节点同时启动安全：`adk-session/src/run_store.rs:873`；`adk-session/src/approval.rs:664-668`）+ `SteerInboxStore::Postgres`（SQL 全部使用 `$N` 占位符，SQLite/PG 同形）（`native_kernel.rs:228-250`）。
- 两档装配只换存储后端与总线实现（solo 用内存 PubSub 或同进程共享 broker，cluster 用 `kv-redis` `EventBus`），**`NativeExecutor` / `NativeWorker` / `NativeControlPlane` / `DurableWorker` 代码零分支差异**。
- 测试覆盖两类形态：
  - 单进程 SQLite：`solo_single_process_sqlite_same_kernel_end_to_end`（单个 `NativeStores` 池、同一个 `SliceRunStore` 与 `SessionFrameBus` 被 worker 与控制面共享，`WorkerHandle::shutdown()` 优雅停机验证通过）。
  - 多实例共享 SQLite 文件：T1–T9 其余测试每节点各自 `connect_sqlite` 独立池指向同一临时 SQLite 文件（验证 SQLite `BEGIN IMMEDIATE` 单赢家 claim 在跨连接/跨实例下无双双执行）。

---

## 3. 逐项退役 / 保留清单

### 3.1 保留清单（目标架构长期保留）

| 模块 | 位置 | 保留理由与原生内改造方式 |
|---|---|---|
| `bus::EventBus` / `kv_redis` `PubSub`（Redis pubsub） | `crates/bus/src/lib.rs:67-130` | 实时帧广播唯一通道（切片 `SessionFrameBus` 生产直接桥 `EventBus::publish_session_event` / `subscribe_session`）。可选保留 `PubSubWithFallback`（`cluster_setup.rs:211-214`）做 pubsub 抖动降级，但降级期跨节点实时性本来就不保证，前端应以断线回放兜底 |
| `transcript` / `TranscriptStore` + 对象存储 + `DbSessionService` | `crates/transcript/`、`crates/session-store/src/service.rs` | 会话持久化、非 partial 正文与生命周期行、断线/刷新回放。`app_name=tenant_id` 不变 |
| `DurableRunStore`（框架 SQLite / PG 实现） | 框架 `adk-session` | `adk_runs` 队列、租约、epoch、`concurrency_key` 互斥、checkpoint、wake、cancel 唯一权威源（goal/subagent 继续用它走 `tasks` 队列） |
| 框架 `ApprovalStore` SQL 实现 + 业务审批权限/归属校验 | `adk-session` SQL `ApprovalStore`；`http-api` 审批路由鉴权逻辑 | 原生决策存取走 `adk_approval_*` 表；REST `approve/deny/ask-answer` 的归属/成员/策略鉴权仍保留业务层校验（见 §5 P2 迁移映射） |
| 框架 `ActionLedger` SQL 实现 | `SqliteActionLedger` / `PostgresActionLedger` | 非幂等工具恢复账本（attended 与 goal/subagent 共用，替换 `InMemoryActionLedger`） |
| `tools::gating` / 三档策略 / `PlatformHooks` 的**工具错误**部分 | `crates/tools/src/gating.rs`、`crates/agent/src/hooks.rs:110-138` | 工具权限裁决保留；但持久执行模型的 `on_model_error` 吞错兜底须按 §2.2 移出原生内核执行路径 |
| `wire` SSE 枚举、`translate::plan`、前端 SSE 消费 | `crates/agent/src/translate.rs`、`apps/web` | 事件变体与协议版本完全不变（`PROTOCOL_VERSION` 不动、前端零改动） |
| `kv_redis` Cache（非路由用途） | 缓存、配置失效广播（`bus::publish_invalidation`） | 普通缓存用途保留，仅退役其路由/互斥耦合面 |

### 3.2 逐模块退役映射表（在哪一 Phase 退、前置条件、替代机制）

| 退役对象 | 现位置 file:line | 现状职责 | 退役 Phase 与前置条件 | 替代机制（原生或切片模块 file:line） |
|---|---|---|---|---|
| 自写执行心跳 `AttendedDurable::spawn_heartbeat` / `HeartbeatHandle` | `crates/agent/src/durable.rs:419-467`、`:501-521`（`lost` watcher 消费在 `service.rs:327-330,1235-1284`） | 自写 `tokio::spawn` 每 `ttl/3` 心跳、置 `lost` 旗标再由 watcher 轮询调 `runner.interrupt` | **P1**（切流完成后本批即不再产生心跳任务）；物理删除代码在 **P4** 灰度观察期结束 | 框架 `DurableWorker::heartbeat`（`worker.rs:1278-1317`）与 `execute` 内 `tokio::select!`（`worker.rs:1087-1091`）：心跳看到 `cancel_requested` 直接 `cancel.cancel()`，看到 `stale_epoch`/`not_found` `lease.lose()` + `cancel.cancel()` 并立即 drop `work` future；本切片桥到 `invocation.interrupt_token()`（`native_kernel.rs` 主循环 `cancel.cancelled()` 分支，对标 `worker.rs:1723-1729`） |
| 自写 `AttendedDurable::begin` inline claim 排干 + `backlog` 交接 + `hand_off` + `settle` + `hold_until_guard_release` | `crates/agent/src/durable.rs:128-321`（排干 `for _ in 0..16` `:182`、`:191-197` hand_off、`:293-321`、`:62-65` settle、`:338-388` guard 等待） | 请求进程内 enqueue 后立刻抢 claim、抢不到就降级内存簿记、把别人的 run 塞 mpsc 交接；guard 残留期自写等待循环 | **P1**（原生内核开启时 `attended_runs` 不再注入 `AgentDeps`，enqueue 归 `NativeControlPlane::submit`） | `NativeControlPlane::submit` 只做 `DurableRunStore::enqueue`（`native_kernel.rs:2080-2128`，`concurrency_key = session:{id}` + `OnConflict`），由共享队列上所有 `DurableWorker` 竞争 `claim`（`worker.rs:1006-1009`）；异常 attempt 由框架过期租约再 claim（`core/run_store.rs:16-19`），不再有跨节点 backlog mpsc 与「降级本地裸跑」（降级裸跑正是脑裂根因） |
| `attended_recovery.rs` 三回路（backlog 交接消费、空闲 claim 轮询、EXHAUST 判死 sweep） | `crates/server-core/src/attended_recovery.rs`：backlog 分支 `:139-144`、空闲 claim 分支 `:145-174`、spawn 两个 `tokio::spawn` `:136` 与 `:189`（sweep 循环 `:191-197`、`:380` `sweep_exhausted`、`:419` `translate_exhausted`）；装配调用点 `crates/server-core/src/lib.rs:182-193`（solo）与 `cluster_setup.rs:276-294`（cluster） | 自研接管 worker：双源 claim → 等 guard 释放 → takeover assignment → `AgentService::resume_run`；再用周期 sweep 补框架 EXHAUST 静默判死无 SSE 的坑 | **P1** 对新原生 run 停用（原生 `DurableWorker` 自己认领恢复队列）；**P4** 删除旧 worker 与模块 | 框架 `DurableWorker::claim_loop` 自带 claim/容量闸/恢复（`worker.rs:963-1040`），每个 attempt 由 `on_finish` 写真实终态帧；EXHAUST 静默判死由 `max_attempts` 配合理 + `SliceRunStore` 对失败统一显式 `Failed` outcome 收口，取消的 run `request_cancel` 不会复活（`session/run_store.rs:212-214` `AND NOT cancel_requested` 阻止重排，worker 收尾 `lease.cancel_requested` 优先归 `Cancelled`，`worker.rs:1114`）。残余「EXHAUST 进程内未起模型即判死」窗口见 §9 风险 3 与 P1 加固项 |
| `AgentService::resume_run` 自研接管续跑 + `spawn_guard_renewal` / `LeaseRenewal` | `crates/agent/src/service.rs:1301-1587`（guard 等待循环 `:1315-1346`、`spawn_heartbeat` `:1355`、空 turn 补发判定 `:1433-1470`）；`LeaseRenewal` `:61-78` 与 `spawn_guard_renewal` `:1184-1225` | 自研恢复 + 第二把 guard 续租生命周期 | **P1** 原生路径不调用；**P4** 删除（legacy 队列排空后） | 原生恢复在 `NativeExecutor::run_attempt`：只按 `record.checkpoint` 三态（首跑 `Graph` / 恢复 `Session` / 审批 `AwaitingApproval`）分支，`Session` 恢复先 `recover_unanswered_calls_with_config` 再决定空 turn 或补发未持久化输入（`native_kernel.rs:1576-1615`）；attempt 租约由框架心跳覆盖装配窗口，**不需要 guard 续租任务** |
| `SessionLease` guard + `hold_until_guard_release` + `StoreSessionLease` / `NodeScopedSessionLease` | `crates/agent/src/deps.rs:41-70`（trait）、`:78-217`（`StoreSessionLease`）；`service.rs:106-112`（`acquire`）、`:184-186`（释放）、`:706-718`（resume 冲突等待）、`durable.rs:338-388`（`hold_until_guard_release`）；`crates/server-core/src/cluster_setup.rs:197-200,799-835`（`NodeScopedSessionLease`） | 框架 `LeaseStore` 上再叠防重入门闩 + `current` 三读双检 + 600s guard TTL 续租 + 节点 UUID owner 映射 | **P1** 原生 `run_attempt`/`submit` 不再 acquire 该 guard（本切片已实证不依赖它）；`SessionRouter` 仍占用旧 lease 域做 sticky 期间不能共 key，原生不再写它 → 自然互不干扰；**P4** 连同 `NodeScopedSessionLease` 删除 | ① 执行排他：`NewRun.concurrency_key = "session:{id}"` + `OnConflict`（PG 用 `pg_advisory_xact_lock` 串行入队、单赢家 `SKIP LOCKED` claim，`session/run_store.rs:129-156,426-445`）+ 单赢家 claim（`core/run_store.rs:756`）；② 防双写：run-store epoch fencing + 切片 `FencedSessionService`（`native_kernel.rs:793`）与 `AttemptFenceHook`（`native_kernel.rs:749`）写时核对 `lease_epoch`。**注意：第②层会话写 epoch 校验必须保留，不是多余锁而是 fencing 本身**（论证见 §6） |
| 本地 `RunRegistry` 活跃判定与单活跃登记 | `crates/http-api/src/routes/run.rs:11-72`（`register_or_fail` `:32`、`active_run` `:64`）；`run()` 登记 `:156` 与收尾 `:194,432`；`run_status` `:220-234`（读 `state.runs.active_run` `:228`）；`run_stream` `:249-277`（`:260` 无活跃即空 EOF）；`state.rs` `runs` 字段、`server-core/src/lib.rs:4257` 测试 | 进程内 HashMap 判断 `running` 与活跃 run_id，是 307 存在的主要理由之一 | **P1** 原生开关命中会话时 `run_status`/`run_stream` 改读 `NativeControlPlane`；**P4** 全量删除 `RunRegistry` | `NativeControlPlane::run_status`（`native_kernel.rs:2130`）查 `RunFilter`（queue+app_name+session_id+非终态）。`run_stream` 订阅顺序改为：**先 `bus.subscribe_session`（`run.rs:257` 已有正确顺序）→ 再查 `DurableRunStore` 非终态**；无则空 EOF，有则用共享 bus 流。`run_stream` 终态关流沿用 `async_stream_sse`（`run.rs:416-438`），只需去掉其中的 `runs.remove` |
| 进程内审批状态（宽接口 `Tables.adk_pending/adk_decisions` 内存 HashMap + 跨节点镜像补偿逻辑） | `crates/approval/src/lib.rs:114-124`（`Tables` 内 `HashMap` `:120,122`）、`Mutex<Tables>` `:134`；`impl adk_core::ApprovalStore for ApprovalGateImpl` `:1801` 起（`:1808-1811` 写 `t.adk_pending`）；跨节点镜像/withdraw 补偿注释与代码 `:356-377,425,1334-1355,1551-1565` | 框架宽 `ApprovalStore` 视图存进程内存，导致他节点 `has_decision`/`take` 看不见本机决定，被迫叠窄表镜像与跨节点宽视图扫描补丁（WSL CROSS 臂踩坑注释 `:22-26,356-364`） | **P2** 原生 run 的 `RunConfig.approval_store` 指向共享 SQL `ApprovalStore`；**P4** 待窄桥 `AdkConfirmationBridge`（`tools/src/approval.rs:263-330`）与旧 resume 补丁退役后清理 `Tables` 内存三视图 | 框架 `SqliteApprovalStore`/`PostgresApprovalStore`（`adk-session-3.1.0/src/approval.rs:271-615` 宏实现）落到 `adk_approval_pending` / `adk_approval_decisions`；决策 `take_approval` 用 `DELETE ... RETURNING` 原子消费（多节点只有一个 worker 能取走同一指纹的决定）。业务 REST `approval_pending` 窄表（`db-entities/src/approval_pending.rs:15` 表名 `approval_pending`）在 P2 过渡保留作卡片列表展示，P4 改为直接查 `adk_approval_pending`/`adk_approval_requests`（`ApprovalStore::pending` / `list_requests`） |
| `session_assignments` + `SessionRouter` + 307 `sse_routing_mw` + M4 三后台回路（assignment 心跳、周期 takeover、负载上报） | `crates/http-api/src/routing.rs:37`（`ClusterRouter`）、`:59-86`（`decide` 判 holder/redirect）、`:115-122`（`extract_session_id`）、`:128-207`（`sse_routing_mw`，307 在 `:203`）；挂载 `crates/http-api/src/lib.rs:75`；`crates/cluster/src/router.rs:45`（`SessionRouter`）、`:100-105`（`session_assignments` 查询）；`crates/server-core/src/cluster_setup.rs:222-231` 构造与 `:299-365` 三后台回路（① assignment 续租 10s `:306-322`、② takeover 扫描 15s `:325-345`、③ `discovery.report_load` 10s `:348-362`） | 让执行面请求必须打到持 guard 节点；否则 307 重定向；靠 3 个后台循环维持 assignment 租约 | **P1 可选直去**（原生会话的 run/run_status/run_stream/cancel/steer 无本机依赖，开关命中时 `sse_routing_mw` 直接 `next.run(req)` 放行，不走 `ClusterRouter::decide`）；**P4** 删除 `sse_routing_mw`、`ClusterRouter`、`session_assignments` 写入与三回路 | 去 307 的依据已被切片 T1–T4 + T9 实证：所有跨节点交互只剩 `DurableRunStore`、`ApprovalStore`、共享会话表、共享 steer 表与共享 bus，没有必须本机处理的请求。`extract_session_id` 对原生路径直接返回 None/放行。`session_assignments` 旧表可留作历史只读（不删表防回滚丢状态），代码停写后于后续清理迁移考虑归档 |
| chitchat `Discovery` | ~~`crates/cluster/src/discovery.rs`~~ **P5 已物理删除**（含 `MembershipView` trait、gossip 7946 端口、`report_load` 负载上报） | gossip 成员存活视图、给 sticky 路由和负载选点供数、同步 `nodes` 表 | **P4** 从 `SessionRouter`/`ClusterRouter` 摘除；**P5 已退役**：`NodeSync` 改为节点自注册心跳直写共享 DB `nodes` 表（每 `[ha].node_sync_interval_secs` upsert 本节点行 + 心跳超 30s 的 active 行置 gone），`[cluster] seeds` 配置段随 Discovery 一并从 config 删除（旧 toml 中该段被 serde 忽略） | 节点存活/寻址由共享 PG `nodes` 表心跳承担（自注册 upsert，零共识、零 gossip 端口）；读取侧活性按 `last_heartbeat_at` 新鲜度计算（admin-cli `cluster status` 与 NodeSync 清理同口径 30s 阈值） |
| openraft `consensus`（`RaftNode` / `raft_routes` / `LeaderElectionDrive`） | ~~`crates/consensus/`~~ **P5 已整 crate 物理删除**（`RaftNode`/raft store/`HttpRaftNetwork`/`raft_routes`/`LeaderElectionDrive`/`ClusterMeta`/`NodeRecord` 全套；workspace `openraft`/`rusqlite` 依赖一并移除） | 节点本地 `raft.db` 维护成员元数据（`ClusterMeta`）；`LeaderElectionDrive` 生产注册任务数为 0，业务/goal 正确性均走 DB CAS / `ScheduleStore` revision CAS 而非 Raft Leader | **P5 已退役**（前置全部满足：① sticky/307 P4 已退；② `/internal/cluster/*` 与 admin-cli 三命令 M1 已迁共享 DB；③ raft RPC 端口随 `raft_routes` 摘除后无外部消费面） | 成员清单 = 共享 PG `nodes` 表（自注册心跳为写入面）；未来需单副本运行的周期任务用 `ScheduleStore` CAS（框架自带）或 `DurableRunStore` 定时 run + 幂等键即可。「leader」概念随 raft 消失——集群状态 = `admin-cli cluster status` 成员表视图；存量部署旧 `raft.db` 文件直接废弃（成员以共享 DB 为准） |

---

## 4. 第 5 条命题实证结论：`SessionLease` 能不能只靠框架去掉了？

### 4.1 结论分层回答

**命题 A：能不能去掉「自研 `SessionLease` guard + 续租任务 + `hold_until_guard_release` 等待」这一整套第二把锁？**
**能，切片代码就是这么跑的。** `NativeExecutor` 与 `NativeControlPlane` 全流程**没有一次调用 `deps.leases`**（切片测试给 `AgentDeps.leases` 注入的是空的 `InMemoryLeaseStore`，未做任何 acquire/renew/release，T1–T9 与 solo 测试照样全过）。
依据与对应机制：
- **新 run 互斥**：`NewRun.concurrency_key = "session:{id}"` + `OnConflict::Reject`（拒绝并发第二 run）或 `OnConflict::Enqueue`（排队串行）。框架把并发键仲裁做在 `enqueue` 事务和 `claim` 候选子查询里（PG 侧 `pg_advisory_xact_lock` 串行化同键入队，`session/run_store.rs:426-445`；`claim_candidate` 里 `NOT EXISTS` 更早未完结同键行，`session/run_store.rs:152-160`）。这比旧 `AttendedDurable::begin` 的「排干他人 claim 塞 mpsc 再本地降级裸跑」强得多：被 `Reject` 的提交**根本没产生 run**，被 `Enqueue` 的提交**在原节点本地 loop 里也根本不会被执行**，因为没有任何进程在本地 loop 里跑它——只有 worker 的 `claim` 能启动它。
- **崩溃接管互斥**：`DurableWorker` 过期租约再 claim 令 `lease_epoch` 单调递增（`session/run_store.rs:176` `lease_epoch = lease_epoch + 1`），旧主所有 run-store 写（heartbeat/set_checkpoint/wait/finish）都因 `WHERE lease_epoch=$` 失败（`session/run_store.rs:186,191,214`）。

**命题 B：那能不能连「会话写前的 epoch 校验装饰器」也不加，裸用框架 fencing 直接跑？**
**不能，裸用会把迟到消息写进会话。** 我们读源码并验证到这一点：
- 框架 `DurableRunStore` 的 fencing 只管 `adk_runs` 表。`DbSessionService` 写 `session_events`/`transcript`（`service.rs:543-551`）**没有任何 epoch 列或 epoch WHERE 条件**。
- `DurableWorker` 的 `LeaseFence`（before/after model & tool 四钩子，`worker.rs:2236-2283`）只安装在 `run_agent`（`worker.rs:1544`）；我们采用 `WorkflowExecutor` 时**框架不会帮我们装它**（`worker.rs:1544` 不在 workflow 分支 `worker.rs:1344-1397` 里）。虽然外层 `DurableWorker` 的 `execute` 在租约丢失时 select 会 drop `work` future（`worker.rs:1089-1090`），但已经 await 进入工具内部的非取消副作用、或 fork 出去的任务/延迟到达的响应仍可能晚醒，不能只做「future drop 就够」的假设。
- 切片因此补了最小、无独立锁的两件东西：
  1. `AttemptFenceHook`（`native_kernel.rs:749`）在四钩子边界检查本 attempt 最近心跳新鲜度（`last_heartbeat + lease_ttl` 未过期，与原生 `LeaseState::is_valid` `worker.rs:2218-2220` 同口径）+ 库里 epoch 匹配；
  2. `FencedSessionService`（`native_kernel.rs:793`）拦截 `append_event` 与 `append_event_for_identity`（Runner 所有持久会话写都汇聚到这两个方法：`runner.rs:359,365,498,1546,1669,2262,2416,2659`），**每次落库前** `get(run_id)` 验证 `state == Running && lease_epoch == epoch`，不符返回 `run_stale_epoch_error`（Runner 流收到该错误即中止）。
  3. 同时抑制**恢复空 user turn 的落库**：源码 `runner.rs:1658-1674` 对空 `Content` 也照样 `append_event_for_identity` 写一条 `author="user"`、`content.parts=[]` 的事件，`DbSessionService` `append_event` 原样落 transcript（`service.rs:543-551`，codec `kind=MESSAGE, role=USER`）。若不抑制，每次恢复都会多一条空白 user 行，违反「user 行恰 1 条」与回放整洁。`FencedSessionService::skip_event` 只跳过「非 steer、无 FunctionResponse、文本全空白」的 user 事件，不影响工具回填、steer 与真实用户消息（空 turn 本来就不进模型历史投影，`llm_agent.rs:483-487,526-534`）。

### 4.2 切片实证覆盖（对应 T5）

- `t5a_two_workers_concurrency_key_no_double_execution`：双 worker 同队列竞争，同一 session 先后 `Enqueue` 两 run，工具并发峰值 = 1、模型循环并发峰值 = 1；`OnConflict::Reject` 在首 run 活跃期精确返回 `AppError::Conflict`（映射业务 4002）。
- `t5b_crash_worker_takeover_single_user_row_old_epoch_fenced_no_orphan_heartbeat`：worker A 在首 attempt 用户 turn 落库、checkpoint 落库、输出 1 帧 partial 后流内挂起时直接 `WorkerHandle::abort()`（框架语义：drop 所有 in-flight attempt、不写 finish，等价崩溃，`worker.rs:2013-2017`）。实证：
  - 崩溃后 350ms `heartbeat_at` 与 `lease_epoch` 完全不变（**无孤儿心跳续租**，原生心跳跑在 `execute` 的 `select!` 内而非游离后台任务，`worker.rs:1087-1090`，随 abort 一起消亡）；
  - worker B 在租约过期后接管，`attempt` 1→2、`lease_epoch` 1→2；
  - 趁 B 仍在 `Running` 窗口内，以旧 `epoch=1` 依次尝试 `heartbeat`、`set_checkpoint`、`finish(Completed)` 和经 `verify_stale_session_write_rejected` 旧 epoch 会话 `append_event_for_identity`——**四者全部返回 `run_store.stale_epoch`**，会话无 zombie 文本；
  - B 完成后 `state = Completed`、`lease_owner/lease_expires_at` 清空；会话 `author == "user"` 事件**恰 1 条**、`transcript` 回放 `MESSAGE + role=USER` 行**恰 1 条**；恢复模型请求里能看到原用户消息。
- 诚实残余边界（分布式不可消除项，不靠文字宣称消灭）：若旧主某个工具调用已经在租约过期瞬间向**外部系统**发出了不可逆请求且该工具没走幂等键/`ActionLedger` 账本，DB fencing 拦不住「已经发出去的外部网络包」。我们的组合（心跳新鲜度门 + `before_tool` 前远端核对 + 非幂等工具挂 `ActionLedger` + 恢复 `recover_unanswered_calls` 答 `outcome_unknown` 而非盲目重试）已把窗口压到最小，但工具自身幂等键/幂等执行规范仍是非幂等外部副作用的最终保险（蓝图 P1 给非幂等工具统一要求/透传幂等键约定）。

---

## 5. 分 Phase 实施计划（含灰度开关、蓝绿队列隔离、回退、人日与验收）

### 通用灰度与回退原则（蓝绿队列隔离防双消费）

- **开关**：沿用本分支已加的 `[ha] native_kernel_enabled`（`crates/config/src/lib.rs:123`，默认 `false`；环境变量 `ADK_HA__NATIVE_KERNEL_ENABLED=true` 可覆盖，配置加载链不变）。生产编译侧需打开 Cargo feature `agent/native-kernel`（cluster 加 `agent/postgres`）——P1 将 Cargo feature 由 `server-core` 的 profile/cluster 依赖面按需引用（先在灰度构建产物开启，`native_kernel_enabled=false` 时**零 worker 启动、零路由切换、零行为变化**）。
- **队列隔离（硬约束）**：
  - legacy 自研 attended 用队列 `attended`（`durable.rs:36`）；
  - 原生 attended 用新队列 `attended-native`（`native_kernel.rs:78` `NATIVE_QUEUE`，可配置）；
  - goal/subagent 继续用 `tasks` 队列。
  两套 worker **各自只 claim 自己的队列名**，在 `DurableRunStore::claim(queue, ...)` SQL `WHERE r.queue = $1` 层物理隔离，**绝不发生双消费**。
- **单一全路由共用谓词 `use_native(session_id)`（`NativeAdmissionGate` / `NativeRoutePredicate`，`crates/agent/src/native_kernel.rs`）**：
  - 公式：`use_native = (native 队列存在该 session 非终态行 Queued/Running/Waiting) OR (native_kernel_enabled && (白名单命中或确定性 hash(session_id) < rollout_percent%) && 生效审批策略为免确认 auto_approve && 该团队/租户无启用的强制 Ask 规则)`。**不做任何会话级 TTL 缓存**，杜绝开关切换时缓存导致的读链漂移。
  - `POST /run`、`run_status`、`run_stream`、`cancel`、`steer` 与 `sse_routing_mw` **全部调用这同一个 `gate.use_native(session_id)`**，不允许各写一份或从 hash 单独决定读链。
  - **drain-pin 钉会话直到排空**：有 native 非终态行的会话即使运维把 `rollout_percent`/`native_kernel_enabled` 调 0（回退开关只调「新会话命中率」），仍恒 `use_native=true`（`POST /run` 进 native 分支由 `concurrency_key`+`OnConflict::Reject` 拒第二活跃 run 4002；`run_status/run_stream/cancel/steer` 全部继续指向 native 存量 run）；只有 native 非终态行清空后该会话才允许回 legacy。原生 worker 在排空期持续运行，绝不停止 worker 让存量 run 烂在队列，也不把行改 queue 名塞回 `attended`。
- **双向非终态交叉检查 + 原子互斥段（防 check-then-act TOCTOU）**：
  - 仅靠 check-then-act 后查 SELECT 不够：`concurrency_key` 索引含 `queue` 跨队列互不约束，而 PG `transcript` 按 `MAX(ordinal)+1` 分配序号。切片用**与 legacy `AgentService::run` 完全同一把会话租约锁**（`AgentDeps.leases`，底层同一 `LeaseStore` 的 `adk_leases` `resource = "session:{id}"` 行：SQL 单语句原子 `INSERT ... ON CONFLICT DO UPDATE ... WHERE released OR expired OR owner=...`，`adk-session/src/lease.rs:44-53`）作跨链准入互斥锁：
    - native `submit`：先以短 TTL（15s，防中途崩溃长占）调用 `deps.leases.acquire`（复用同一实例/同一锁域）取得会话 guard → 持 guard 期间查 legacy `attended` 队列非终态行（有则释放并拒 409/4002）→ `DurableRunStore::enqueue` 提交落库 → 释放 guard。
    - legacy `AgentService::run`：在 `service.rs` 原有 `guard` acquire 成功之后、装配/写会话之前插入可选钩子 `AgentDeps.native_cross_guard.check_legacy_can_start`（由 server-core 在 native 开关开启时装配，查 `attended-native` 非终态行，有则释放刚取得的 guard 并抛 Conflict 409）；开关关闭时字段恒 `None` 零行为差异。
    - 两个方向都在持有同一把 `session:{sid}` 锁期间完成「检查对方队列 + 本方落关键事实」：native 先拿锁则 legacy 抢锁失败；legacy 先拿锁则 native 抢锁失败，legacy 若后于 native 拿锁则在其钩子里必读到已提交的 native 非终态行而中止（legacy 正常执行全程持 guard，结束时 legacy `attended` 已 settle 终态才放 guard）。由此串行化两个队列的入队/执行起点，消除双向 TOCTOU 双执行。内部绕过 HTTP 直调排查见蓝图 P1 审计注释：全仓生产代码唯一直调 `AgentService::run` 的位置是 `http-api/src/routes/run.rs`；`attended_recovery.rs` 只调 `resume_run` 且只 claim `attended` 队列；`CompositeSteerer` 只调 `steer`（`RunNotActive` 时上层走 Queued 兜底），goal/subagent/board notice 走 `tasks`/各自队列不经 `AgentService::run`。

### P0（已完成，本切片交付）— 原生内核垂直切片与离线实证

- 交付：`agent/native_kernel` 模块（默认 feature 关、`[ha] native_kernel_enabled` 默认 false）、SQLite/PG 双后端 `NativeStores`、SQL ApprovalStore 接入、ActionLedger SQL 接入、共享 steer 表、attempt 级 fencing 与无 guard 执行、post-commit 终态 SSE `WorkerHooks`。
- 验收：T1–T8 全部离线通过，另加 solo 单进程测试、steer 跨节点测试 T9、429 重试对照 T6b、配置默认关测试；默认与 cluster clippy/fmt 不腐化。
- 人日：已投入（本任务）。

### P1 — 执行内核接管 attended + `DurableRunStore` `run_status`/`cancel`（去 307 按风险先直去原生会话）

- 工作内容与精确落点：
  1. `server-core` 域装配：`crates/server-core/src/lib.rs` `build_domain_services`（现有 `attended_durable` 构造在 `:640-655`，`AgentDeps` 注入在 `:706-710`）中，当编译 feature 开且 `cfg.ha.native_kernel_enabled` 为真时：
     - 构造 `NativeStores`（cluster 用 `PostgresRunStore`/`PostgresApprovalStore`/`PostgresActionLedger` 连共享 PG DSN；solo 复用现有 `adk-runs.db` 路径或同 DSN 池 `SqliteRunStore` 等，**复用现有 run store 库文件即可，不新增业务库**）；
     - 实现 `SessionFrameBus` 生产桥（6 行 newtype 包 `bus::EventBus` 调 `publish_session_event`/`subscribe_session`），实现 `ResolverModelProvider`（切片已提供现成实现）并构造 `Arc<NativeExecutor>`、`Arc<NativeWorker>`（`NativeWorker` 用 `tokio::spawn` 生命周期挂 `shutdown` CancellationToken 或 `Drop` 句柄托管到 server 关停任务里：目前 `NativeWorker` 提供 `.shutdown(self).await`，server 关停钩子调它保证优雅收尾）；
     - 把 `Arc<NativeControlPlane>` 挂进 `DomainServices` 与 `http_api::state::Inner` 新 `Option<Arc<...>>` 字段（`Inner` 字面量构造点仅 `server-core/src/lib.rs:901` 与 `http-api/src/test_support.rs:217` 两处，改动面小）。
     - 原生开关开启时不向 `AgentDeps.attended_runs` 注入旧镜像面（或仅非灰度会话注入——更干净做法：`AgentService::run` 的旧镜像调用保留给非灰度会话，由 http 层决定路由到 `AgentService.run` 还是 `NativeControlPlane.submit`）。
  2. `http-api` 路由改接（灰度会话命中 `use_native` 谓词）：
     - `POST /sessions/{id}/run`（`crates/http-api/src/routes/run.rs:110-209`）：原生分支**先** `state.bus.subscribe_session(id)`（保持 `:134` 订阅先于入队的零丢帧顺序）→ `NativeControlPlane::submit`（`OnConflict::Reject` 冲突直接映射 4002 HTTP 409）→ 返回 `async_stream_sse` SSE 响应；**不执行 `state.runs.register_or_fail`（`:156`），不本地 `tokio::spawn(agent.run)`（`:183`）**。`async_stream_sse` 内的 `runs.remove`（`:432`）对原生 run 是无害 no-op，可在原生流包装中跳过。
     - `GET /run` `run_status`（`run.rs:220-234`）：原生分支 `control.run_status(tenant, id)` 映射 `{running, runId: business_run_id}`（`unfinished` 字段内部供需要处使用；对外 wire JSON 形状保持 `{running, runId?}` **零协议变更**）。
     - `GET /run/stream` `run_stream`（`run.rs:249-277`）：先订阅 bus 再查 `DurableRunStore` 非终态（native `unfinished` 含 Running/Queued；P1 准入排除审批会话故正常无 `Waiting`）→ 有则转发该 run 的总线帧直到匹配 `run_id` 的终态帧后关流，无则空 EOF 立即收尾（不读本地 `RunRegistry`）。**修正原 `:265` 矛盾表述**：现有 `async_stream_sse`（`run.rs:426-438`）对**任何** `RunInterrupted`（含 Held）都会在发完后 `break` 关流；因此不能承诺「跨审批保持同一 SSE 连接」。P1 准入排除会触发人工确认的会话，运行期若意外触发确认也显式 `Failed` + `RunError` 收口关流；P2 审批挂起后重挂应走刷新/`run/stream` 查询 `unfinished=true` 重新订阅。
     - `POST /cancel`（`run.rs:507-528`）：原生分支调 `control.cancel(tenant, session)`（内部 `request_cancel`），返回 `{canceled: fired}` 与既有 `false` 幂等语义一致（前端只认 `canceled` 字段）。
     - `POST /steer`（`run.rs:478-505`）：P1 原生会话**强制直连** `control.steer`（写共享 `adk_native_steer_inbox`），立即返回 `{steerId}`；执行端拉取调本机 `Runner::steer` 后经 bus 推 `SteerAccepted`，**删去任何 legacy 307 兜底**（legacy `AgentService::steer` 在猜测的 307 目标节点上找不到本机 Runner，约 1-1/N 概率失败）。
  3. **307 处置决策（P1 建议「原生命中直去 307，旧会话保留 307 兼容过渡」）**：
     - `sse_routing_mw`（`crates/http-api/src/routing.rs:128`）在按 `extract_session_id` 命中 `/run|run/stream|cancel` 且该会话灰度钉住为原生时，**直接放行不调用 `ClusterRouter::decide`**。这比「P1 先保留 307」更彻底且风险更低：因为原生路径根本不读本机内存，307 到任何其他节点也一样工作，307 只剩一个额外跳转开销和「目标节点停机导致自环/不可达」风险；在 `ClusterRouter` 里加 `native_kernel: bool` 或 middleware state 传入 `AppConfig` 只读开关即可（`routing_test.rs` 两处字面量同步）。
     - `sse_routing_mw` 拦截面中的 `/run`、`/run/stream`、`cancel`、`steer` 对 `use_native(session_id)==true` 一律直接 `next.run(req)` 本机处理（在既有 Bearer 鉴权、会话存在性与 `set_audit_scope` 之后短路放行，审计作用域不丢），不调 `ClusterRouter::decide` 不发 307；`/events` 与 legacy 会话逻辑一行不动。
     - **P1 审批边界选定方案 A（M-5）**：P1 灰度准入只放行生效策略为免确认（`auto_approve` 即本仓 Never 等价档，`wire::dto::resolve_approval_policy` 解析）且无团队/租户生效强制 `Ask` 规则（`shell_rules` `action=1 enabled=true` 且团队锚匹配或为租户全域）的会话；解析失败/拿不准一律留 legacy。原生 attempt 若意外触发工具确认（`tool_confirmation` / Undecided held），**不静默 park 成 Waiting**，而是 WARN「非免确认会话漏入 native」并显式 `Failed`（retryable:false）+ `RunError` 终态帧与 transcript 错误行收口。窄表卡片投影与 `/api/runs/{run_id}/approve` 原生闭环完整留 P2。P1 顺手修复 H-2（`control.approve` 非幂等与泛化 wake）供 P2 复用。
  4. 执行 parity（P1 已落地项与剩余小项）：
     - **已落地附件归一化**：`user_content_of` 复用 `deps.attachments.normalize`（与 `service.rs:998-1002` 同一入口）；`run_input_to_json`/`run_input_from_record` 以 base64 携带附件字节，跨节点崩溃恢复轮也不丢附件（优于旧 `restore_run_input` 附件为空的局限）。测试 `parity_attachments_normalized_in_native_turn_and_json_roundtrip`。
     - **已落地预压缩 `precompact_if_needed`**：在首 attempt（非 `lease_resume`/`AwaitingApproval`）且 user turn 写入前调用，与 `service.rs:210-233` 同一函数同一触发点；崩溃恢复 attempt 不重跑摘要（测试 `parity_precompact_runs_initial_attempt_only_not_on_crash_recovery`）。
     - **已落地 board drain**：`inject_board_once` 按 `service.rs:344-361` 的 digest + `drain_pending` 合并到实际发送用户 turn 的分支（首跑或入队后用户行未落库窗；已有用户行的恢复轮不重 drain）。测试 `parity_board_pending_drained_once_into_user_turn`。
     - **已落地 `user_turn_persisted`（M-P1-5 二次加固）**：恢复判据按 checkpoint `invocation_id` 匹配非 steer user 事件（零跨节点时钟比较，steer user 行不掩盖首条未落），并扩展 `user_turn_already_persisted`：任何 `attempt > 1` 统一做入队基线 `base_event_count`（入队时写进 `NewRun.input` 顶层 JSON，旧行缺省 0）之后最后一条非 steer user 文本与本次 input 文本的**去空白精确相等**比对（复审 #1 删掉 `contains` 并排除上一轮残留同文本/子串误判，含 checkpoint 仍为 `Graph`/`None` 窗口），命中则发空 user turn 并由 `FencedSessionService` 跳过落库；`precompact` 同样限 `attempt <= 1` 首跑。确定性故障注入测试 `mp1_5_crash_between_user_persist_and_session_checkpoint_no_duplicate_user` 锁定。
     - **剩余小项（留 P2 前评估）**：容量面板七桶分解 `measure_breakdown` 暂传 `None`（`context_usage` 仍发，仅 `breakdown` 字段为空数组——前端既有契约允许空数组）；goal/subagent `tasks` 队列自身的 `InMemoryActionLedger`（`server-core/src/lib.rs` goal 装配处）未在 P1 顺手改（attended 原生执行已全程用 SQL `ActionLedger`）。**P2 进展**：七桶 breakdown 已在 P2 补齐（见「P2 落地记录」A.4）；`tasks` 队列的 `InMemoryActionLedger` 仍未改，留 P3/P4 评估。
  5. **P1 评审返工批落地记录（High-1、M-P1-1/2/5、M-P1-3①②）与明确留项归属**：
     - **High-1（会话硬删）已闭环**：
       - `ensure_session` 彻底去掉 `svc.create` 分支（纯 `get_for_identity`）；worker 端遇 `NotFound` 直接返回 `cancelled` directive 收口 `Cancelled`——不重建 `sessions` 行、不写会话事件、不重试、不烧模型。HTTP `POST /run` 会话存在与归属校验仍在 `submit`/`enqueue_native_run_inner`（`get_for_identity`）保证。
       - `session` crate 新增窄接口 `SessionPurgeListener`（`before_session_purge` / `after_session_purge`），`SessionService::purge` 在业务删除事务前调 `before`（返回 Err 中止 purge、可重入），提交后调 `after`；server-core 在 `native_kernel_enabled=true` 时注入 `NativePurgeBridge`（开关关闭时 listener 为 `None` 零行为差异）。**复审 #1 1c 修正职责划分**：`before` 只做非破坏的 `request_cancel`（取消 native 非终态行）与 `heartbeat_now`——不写不可逆跳过标记、不物理删派生行，因此若业务事务回滚，存活会话被取消 run 的 `RunInterrupted` 终态行/帧照常发出、原有 pending steer 不丢；`after`（commit 后会话行已物理删除）才做幂等二扫取消 + 写 `mark_terminal_skipped`（`ON CONFLICT DO NOTHING` 防迟到 on_finish）+ 物理清理 `adk_native_steer_inbox`、框架 `adk_approval_pending`/`adk_approval_decisions`（`DELETE ... WHERE session_id=$1`）。同时 HTTP `native_async_stream_sse` 增加 **500ms 会话存活周期探测**（`NATIVE_SSE_SESSION_POLL`）：会话行已不存在（无论走 `purge` 还是绕过 `purge` 的批删）直接 break 关闭流 EOF，不补 wire 终态事件、不靠 15s KeepAlive 永久挂流；`run_stream` 只在 `NativeRunStatus.has_active_row` 为 true（`adk_runs` 确有非终态活跃行）时挂流，仅终态收尾窗口直接空 EOF 走回放。
       - 在途 attempt 防线：`AttemptFence::verify` 除核对 `lease_epoch`/`Running` 外主键点查 `sessions` 行存活（`FencedSessionService` 写前与写锁内双重调用），`AttemptFenceHook` 四边界全部过 fence；泵流每 ~150ms 调 `pump_state()` 主动核对 `cancel_requested` 与会话行存活——会话被删立即 `interrupt.cancel()` 并按 `Cancelled` 收口，不等框架 `ttl/3` 心跳（默认 30s 租约心跳 10s）。
       - 终态幂等与 EXHAUST 防循环：`emit_terminal_once` 先只读 `has_terminal_marker`（命中 0 DB 写），再查会话存活——会话不存在只写一次 `mark_terminal_skipped`（`ON CONFLICT DO NOTHING`）后直接返回，绝不写 transcript/bus、绝不释放标记；即使会话删前未写标记，也绝不做每轮 INSERT/DELETE 循环。
       - M-5 防呆 `confirmation_leak` 在返回 `Failed` directive 前精确删除本会话框架 `adk_approval_pending` 残留行（T4 已加零残留断言）。
       - 后台对账周期由硬编码 500ms 改为可配 `[ha].native_kernel_reconcile_interval_secs`（默认 5s，`>=1` 校验），`reconcile_approved_waits` / `sweep_exhaust_failures` 的 `RunFilter` 均显式带 `queue`+`states` 与 `.limit(256)` 服务端过滤。
     - **其他删除路径核查（如实）**：会话级 `DELETE /api/sessions/{id}`（`http-api/src/routes/sessions.rs:513` → `session::SessionService::purge`）是 `purge` 唯一生产调用方，已全量接入清理钩子。但 `TenantTeamService::delete_tenant`（`authz/src/tenant_team.rs:203`，`:307` 批量 `DELETE FROM sessions WHERE tenant_id=...`）与 `authn::AuthService::delete_account`（`authn/src/lib.rs:329` 按 `owner_user_id` raw SQL 批删会话）**不走 `SessionService::purge`**，不会触发 `SessionPurgeListener` 同步删除 native 库派生行；未启用 native 前已有的 SeaORM 迁移孤儿清理同理。对这类绕过 `purge` 的级联删除， defense-in-depth 已生效并经 `h1_tenant_cascade_bypass_delete_sessions_fence_stops_and_never_resurrects` 实测：`sessions` 行消失后 fence/泵流立即停 attempt、收口 `Cancelled` 且不复活会话、不写新会话事件、EXHAUST sweep 零写循环；仅 native 库 `adk_native_steer_inbox`/框架 `adk_approval_pending` 残留行未被同步删除，列为 **P2 前待办**（将 `delete_tenant`/`delete_account` 改为先收集会话 id 并复用同一清理 listener/批量清理，或后台按孤儿 `session_id` 定期清理）。
     - **M-P1-1 连续 run 终态窗口**：`adk_native_terminal_marks` 增量列 `session_id`、`completed_at_us`（迁移含 SQLite `pragma_table_info` 探测补列与 PG `ADD COLUMN IF NOT EXISTS`，PG 仍在 `pg_advisory_xact_lock` 事务内）。`completed_at_us` 严格在 transcript 终态行落库 **且** 终态 bus 帧 `publish_frame` 完成后才写入；读取端（`run_status` 的未完结判定与 `use_native` 的收尾 drain-pin）在见到未完结标记时做最多 300ms（5ms 步长）的有界宽限轮询——帧刚送达而完成 SQL 晚 ~2ms 提交的窗口内会平滑等到完成立即报空闲，若发射仍阻塞超时仍报未完结（绝不早于帧发布完成报空闲）；外 run `RunStarted`/增量帧由 SSE `NativeSseFilter` 硬过滤；`session_pending_terminal_biz` 同时探测「已抢占未完成的标记（120s 陈旧超时兜底防崩溃节点永久卡会话）」与「最近 3s 刚翻终态但尚无标记的 `adk_runs` 行（覆盖 `finish` 提交与 `on_finish` 抢标间的亚毫秒窗）」。`run_status` 在该窗口 `unfinished=true`（HTTP `run_status` 因用 `unfinished` 继续回 `running:true`）、`use_native` drain-pin 保持 `true`、`enqueue_native_run_inner`（覆盖 `submit` 与 steer follow-up）在跨链准入锁内短退避最多等 2s 沉降（超时显式 409 供重试），杜绝 `Run2` 提前入队。HTTP `native_async_stream_sse` 改 `NativeSseFilter`：`expected=Some` 时外 run `RunStarted` 及后续无 id 增量帧一律不转发但仍等本 run 终态帧下发关流；`expected=None` 锁定首个 `RunStarted` 的 `run_id` 为归属，绝不用 `.is_none_or` 匹配任意终态。
     - **M-P1-2 写短锁独立命名空间**：`SessionLease` 新增默认方法 `raw_lease_store()`（`StoreSessionLease` 与集群 `NodeScopedSessionLease` 透传底层 `Arc<dyn LeaseStore>`），`with_session_write_lock` 在 `native-tx-write:{session_id}` 资源上用底层 `LeaseStore` 单次原子 `acquire` + 单次 `release`（随机 owner 避免同 owner 重入），完全不触碰 `session:{id}` 锁行；测试 mock 无 `raw_lease_store` 时回退进程内 per-session `tokio::Mutex`（同样不碰 `session:{id}`）。锁顺序纪律：跨链准入锁内只查行/入队，写短锁闭包内绝不申请跨链准入锁（注释已写于 `fence.rs` 与 `node.rs`）。`submit` 的跨链准入 guard acquire 保持单次 fail-fast 不重试（保住 H-1「legacy 持锁在跑 → native 当场 409」语义，不退化为排队等锁后插入；假 409 根因已由写短锁命名空间隔离根除，`concurrency_key`+`Reject` 仍是最终仲裁）。测试断言 run 执行/终态写全程底层 `LeaseStore::acquire` 资源键中 `session:{id}` 计数为 0、`native-tx-write:` 计数 >=2，且外部持有写短锁时 `submit` 成功。顺带：`AppState::inject_native_kernel` 返回 `bool`（失败不静默吞）；`bus` `forward_loop` 在 `sub.next()` 与退避 sleep 上 `select!` `tx.closed()`，接收端释放立即退出回收订阅任务（消除 409 空闲会话下 `forward_loop` 滞留）。
     - **M-P1-3（新表与 `adk_runs` GC）**：① `adk_native_terminal_marks` 与 `adk_native_steer_inbox` 已加保留期 GC（保留 7 天，后台 reconcile 每小时跑一次，steer 只删非 `pending/dispatched` 终态行且分批 `LIMIT 500`；对正常会话有 `terminal_lifecycle_row_exists` 防重、对已删会话有会话存活检查兜底不会引发重发/循环）；② reconcile 的 `list` 已加 `.limit(256)` 与 `queue`/`states` 服务端过滤；③ **`adk_runs` 完成行无 GC 留 P2 前待办**——框架 `prune` 无 queue 过滤绝不可调用，需在 P2 写显式 `queue='attended-native'` + `updated_at_us` 的按批删除 SQL 并定保留期（legacy `attended`/`tasks` 存量同问题另案处理）。
     - **M-P1-4（steer `dispatched` 回收触发面与 attempt 粒度）留 P3**：当前 30s `steer_reclaim_after` 超时回收与 `SteeringMarker` 去重已在活 attempt 的 `SteerBridge::tick`（40ms）中实现并测试，但仍有两处边界未做：① 回收只在有活跃 attempt 桥 tick 时运行（无活跃 run 时 `dispatched`/`handle_returned` requeue 回的 `pending` 行不被常驻任务拉取，要等下轮 run）；② `dispatched_run_id` 记的是 durable `run_id` 而非 `:lease_epoch` 后缀，若崩溃后新 attempt 极快把同一 durable run 拉回 `Running`，死 attempt 的 `dispatched` 行会延迟到该 run 结束后才回收。P3 计划：把 stale reclaim 与「无活跃 run 会话的滞留 `pending` 兜底转 follow-up」纳入 `spawn_native_reconcile_loop`（带 limit），`dispatched_run_id` 记录 `durable_run_id:lease_epoch` 并在回收时核对当前 `lease_epoch` 是否已变，复用 `session_has_marker` 去重，`handle_returned` 入队改走带跨链准入锁的 submit helper。
- 独立验收标准：
  1. 本切片 T1–T8 全绿 + 新增 **HTTP 端到端测试**（`http-api` 内 test_support router + 两个 `AppState` 实例共享 bus/SQLite 或 WSL PG+Redis）：`POST /run` 打节点 B、执行 worker 在 A，`GET /run` 打节点 C 返回 `running:true` 正确 `runId`，`POST /cancel` 打节点 D 后 B 的 SSE 收到唯一 `RunInterrupted` 且 `GET /run` 回 `running:false`；全过程无 307（响应 `StatusCode != 307` 且 Location 无）。
  2. 既有 `cargo test -p http-api -p server-core -p agent` 全绿（默认开关 `false` 零回归）。
  3. WSL 3 节点 PG + Redis 环境：杀掉执行节点进程（`kill -9` 等价强制结束 worker 所在进程，非正常 shutdown），其余节点在 `lease_ttl` 内接管，客户端 SSE（或重连 `run/stream` + transcript 回放）收到终态，模型看到完整历史、user 消息不重复。
- 回退方式：灰度白名单/hash 调回 0 → 新 run 全回 legacy `attended`；`attended-native` 存量由保留的原生 worker（排空模式）跑完或显式 cancel；`native_kernel_enabled=false` 且存量排空后可下线原生 worker。
- 人日估算：**8–11 人日**（http-api/inner 接线与测试 3d；装配 parity（附件/board/压缩/breakdown）2–3d；WSL 3 节点 PG+Redis 多进程真验与崩溃注入 2–3d；review 与灰度脚本 1–2d）。

### P2 — 共享 SQL ApprovalStore 审批 + wake 生产闭环（已完成，本批交付，见下方「P2 落地记录」）

- 工作内容：
  1. 将原生 `RunConfig.approval_store`（本切片已用 SQL `ApprovalStore`）与生产业务审批卡片/收件箱统一：
     - 短期并存映射：`adk_approval_pending`（框架 held 寻址与决定事实源）与现有窄表 `approval_pending`（前端卡片列表、`function_call_id`/`request_id` 归属鉴权，`crates/approval/src/lib.rs`）的桥接从「轮询内存桥 + 内存 `Tables` 宽视图镜像」改为**SQL 落库 + 事件驱动**：
       - 方案 A（推荐，改动小）：实现一个薄 `ApprovalStore` 适配器组合「框架 SQL `ApprovalStore` 主写主读 + 业务 `approval_pending` 卡片行投影」，或在 pump 检测到 `actions.tool_confirmation` 时已落 `APPROVAL_REQUESTED` 与卡片行（`translate.rs:189` 区域已生成审批 SSE/行）——保持卡片展示不变；`POST /approve`/`/deny` 在鉴权后调 `control.approve(scope, fingerprint, ToolApproval)`（内部 `ApprovalStore::decide` + `wake`），**不再创建 resume 新 run**，直接唤醒同一个 durable run（前端 `RUN_HELD_REASON` 分支收到后续帧即可——注意：前端当前在收到 Held `RunInterrupted` 后关流，审批回填后前端既有逻辑会发起一次 resume POST 或重挂 `run/stream`；需核对前端 `approval` 回填后的行为！若前端固定发 resume run，则原生路径对「审批恢复」提供 `POST /run` 特殊兼容：当同 session 有 `Waiting`+`AwaitingApproval` run 时不新 `enqueue`，改为先 `approve` 落决定再 `wake` 既有 run，并立即返回订阅共享 bus 的 SSE 流。这一兼容点**必须在 P2 前端联调中核实**，不改 wire 协议也能支持）。
     - 或方案 B（更彻底）：接入框架 `ApprovalRequest` 收件箱（`StoreApprovalService` + `adk_approval_requests` 表，`approval.rs:2157` 自带版本 CAS `decide` 和 `.with_run_store(runs)` 自动 wake，`approval.rs:2348-2384`），将 `ApprovalStore` 的 `list_requests` 作为审批列表数据源，下线自建 `approval_pending` 窄表读写。工作量大但彻底收敛两套审批收件箱。推荐 P2 用方案 A 保住前端零改动，P4 再评估方案 B 清表。
  2. 把 `ApprovalGateImpl` 中 `Tables.adk_pending/adk_decisions` 内存宽视图（`crates/approval/src/lib.rs:120-122`）与跨节点镜像补偿函数退出原生路径。
  3. 生产 worker 装配将 goal/subagent 的 `InMemoryActionLedger` 切到 SQL ActionLedger 并验证非幂等工具崩溃恢复。
- 独立验收标准：
  - 多进程跨节点审批：节点 A 执行遇审批 `Waiting`（不占租约、心跳停止但 run 不过期）；节点 B 调 REST 审批批准与拒绝各一例；同一 run 被任意 worker 恢复，批准例获批工具恰执行 1 次（`ActionLedger` 与计数双验证）、拒绝例工具 0 次且模型收到拒绝原因继续作答；`adk_approval_pending` 在恢复后清空（被 `take_approval` 消费）；重复提交同一审批决定幂等安全（第二次 `decide` 后 run 已非 `Waiting`，`wake` 对非 `Waiting/Running` 行 SQL `WHERE state IN ('waiting','running')` 不动行，`session/run_store.rs:206`）。
  - 同会话多个兄弟挂起/顺序多工具挂起不出现「批第一个误清第二个」的旧回归（参考 `service.rs:695-702` 历史缺陷，写多 pending 测试）。
- 灰度/回退：审批恢复接口按会话灰度开关分流；回退前必须先把 `Waiting` 的原生 run 显式 `wake` 或直接 `request_cancel` 收口并让用户重发，**不能让 legacy 窄桥接管 SQL ApprovalStore 的未决指纹**（两套 store 键不同：窄表 `function_call_id` vs 宽表 `(scope, fingerprint)`）。因此回退单元是「在途挂起 run 清单全部清零或取消」，写进灰度脚本硬检查。
- 人日估算：**6–8 人日**（前端 resume/关流交互核对与兼容桥 2d；SQL ApprovalStore 与卡片列表统一 2d；跨节点 approve/reject/多 pending/重复决定测试与 WSL 真验 2–3d）。

#### P2 落地记录（已完成；提交 `4cae54e` / `6ffe680` / `1a6c16d` / `e739954` / `a099bf4`）

> 独立评审 PASS（`D:\worker-targets\native-p2-independent-review.md`，0 Blocking/High/Medium；Low×4 + 观察×2）。

**A. 前置硬任务（P1 移交）**

1. **启动迁移 PG 全局锁**：`db_migration::migrate` 在 PG 后端用**会话级 `pg_advisory_lock`**（`crates/db-migration/src/lock.rs`；专用物理连接 + `close_on_drop` RAII；锁键 `729_417_365_777`，与框架迁移锁族不同键空间）包裹 `Migrator::up`，成功/失败都显式解锁；SQLite/MySQL 分支零动作。**不用 `pg_advisory_xact_lock` + 外层事务**：`Migrator::up` 逐迁移 `db.begin()`（`sea-orm-migration-2.0.4/src/migrator/exec.rs:271`）会另起连接/事务，外层事务锁不住全部迁移语句；会话级锁是数据库级互斥键，「先取同键锁再迁移」即整体串行。
2. **批删路径接 native 派生行物理清理**：`delete_tenant` / `delete_account` 的 raw SQL 批量 `DELETE FROM sessions` 绕过 `SessionService::purge`、不触发 `SessionPurgeListener`。共享层新增 `db_core::SessionBatchPurgeListener`（L1，零新增依赖边）+ 两处批删前后钩子（`before` 失败中止整批、业务零删除可重试；`after` 仅告警不回滚已提交删除）；server-core 在 native 开启时注入 `NativePurgeBridge`（复用 P1 单会话清理语义逐会话执行），关闭时置 None 行为同 main。
3. **`adk_runs` 终态行按 queue 显式过滤分批 GC**：`SteerInboxStore::gc_finished_runs` 用主键子查询 `DELETE FROM adk_runs WHERE seq IN (SELECT seq FROM adk_runs WHERE queue = $1 AND state IN ('completed','failed','cancelled') AND updated_at_us < $2 LIMIT 500)` 循环到删完或达单轮上限（`GC_FINISHED_RUNS_MAX_ROUNDS = 20`，单轮 ≤ 10000 行）。只清 `queue = attended-native` 且终态且过保留期的行，**绝不碰 legacy `attended` 与 goal/subagent `tasks`，绝不调用框架无 queue 过滤的 `.prune()`**。配置 `[ha] native_kernel_finished_retain_secs`（默认 7 天 = `7*24*3600`，`validate` 下限 3600；`NativeKernelConfig.finished_retain` 再 `.max(3600)` 双保险）；接入 reconcile 每小时 GC 段；`!config.enabled` 零动作。
4. **`context_usage` 七桶 breakdown 补齐**：`context_breakdown::measure_for_attempt` 作为统一装配入口，legacy `service::measure_breakdown` 改为委托、native 执行器同源调用并把 `Some(&breakdown)` 传进 `plan(...)`（原传 `None` → 空数组）。线协议字段与格式不变（`ContextBreakdownItem{source, chars}` / `ContextUsage{used, window, breakdown}`）。

**B. 审批闭环（P2 主体；wire 协议与前端代码零改动，`PROTOCOL_VERSION` 保持 8）**

- **准入放开**：`admission.rs` `native_policy_allows_no_confirm`（只放 `auto_approve`）→ `native_policy_supports_approvals`（`auto_approve` / `ask_when_needed` / `always_confirm` 三档全支持）；`session_admits_native_policy` 去掉 P1「排除启用 Ask 规则」收窄（工具侧 Ask 挂起由原生 park 承接）。默认 `native_kernel_enabled=false` / `rollout_percent=0` 不变；DB 读失败仍 fail-closed 留 legacy。
- **挂起（park）双视图投影**（`executor.rs::park_for_approval`，替换 P1 `confirmation_leak` 防呆）：泵流收集 `actions.tool_confirmation`（不再 break + 报 Failed）→ ① 框架 SQL `ApprovalStore::record_pending`（`adk_approval_pending`，fingerprint 键控）；② 业务窄表 `approval_pending`（`request_id/tenant_id/session_id/owner_user_id/run_id=biz/tool/preview/created_at` 字段齐，与前端 `GET /api/sessions/{id}/approvals` 卡片对得上）；③ park 进 `Waiting(not_before=NULL)` + `AwaitingApproval` checkpoint（fingerprints 精确）；④ `on_finish(Waiting)` 经 `emit_held_once` 发 legacy 同形 Held 帧 `RunInterrupted{reason: RUN_HELD_REASON}` + 同名落行。
  - 配套修正：`terminal_lifecycle_row_exists` 忽略 `RUN_HELD_REASON` 挂起行；挂起用带 `lease_epoch` 的独立标记键 `native-held:{queue}:{biz}:{epoch}`（不吞唤醒后的真 `RunFinished`）；`emit_marked_once` 在 `complete_terminal_marker` 失败时释放标记自愈（不留「已抢占未完成」悬挂态卡住 `run_status`）。
  - `call_id ↔ (session_id, fingerprint)` 映射：`pending(scope)` 按 `request.function_call_id` 精确反查（不同工具/不同参数指纹天然不同，绝不串卡）。
- **HTTP 审批分流**：`POST /api/runs/{run_id}/approve`（含 `?scope=invocation` 批量）与 `POST /api/ask-answer` 在既有 `resolve_pending`（`can_write` 同源 RBAC/归属）之后按 `use_native_session` 分流 → `NativeControlPlane::approve_by_call`（框架 `decide` + 精确 `wake` + 窄表 `decide_by_call` 卡片消失 + H-2 pending 前置检查防重放；重复 approve 4101/`Ok(false)` 绝不重建 decision）；查无即回落 legacy 双寻址路径（历史 legacy 会话一行不动）。`remember`（standing 规则 / `rememberTokens` 词前缀复核）与 `ApprovalResolved` SSE/落行与 legacy 同源。deny 走 `ToolApproval::deny().with_message(reason)`：恢复轮工具 0 执行、模型收到拒绝文本、run 正常收尾。
- **恢复与 SSE 重挂**：前端 approve/ask 后调的是**空文本 `POST /run`**（`ChatPage.tsx:799`），不是 `run/stream`。native `POST /run` 空文本且有在途 run → `resume_target` 挂回该 run 的共享 bus 流（不新建 run，避免同 `concurrency_key` + `OnConflict::Reject` 4002）；无在途 run → 正常 `submit`（「分先后批准」时第二轮 `RESUME HELD CALLS` 消费）。同一 durable run 唤醒恢复：`attempt` 不增、user 行不重发、已完成工具不重跑、`take_approval` 单次消费。`run_status` 对 `Waiting`（审批挂起）报 `running:false`（与 legacy 挂起后 `RunRegistry` 已清同口径），前端刷新不转圈。
- **审批列表零改 SQL**：`inbox_by_session` 窄表段读 `approval_pending` 未决行，native 卡直接可见（`requestId/callId/tool/preview/createdAt` 齐、跨租户/团队过滤同一 `ensure_access`）。

**C. 评审 Low 登记（4 个，非阻断，均已在评审报告核实）**

1. **同工具同参数并发调用折叠**（B7）：框架 `ToolConfirmationRequest::fingerprint` 不含 `call_id`，`adk_approval_pending` PK 为 `(app,user,session,fingerprint)`，`held_tool_calls` 文档明示「one decision resumes one call」。先点「影子卡」时 `approve_by_call` 反查 miss → 回落 legacy 窄面（卡片消失但工具不执行，恢复轮因 `confirmation_decision_available=false` 不重派，模型重发再 park，直至点中锚点卡闭环）。**legacy 全同**（`decide_native` 同样按 call_id 反查 `adk_pending`）；非 P2 回归 → 建议 P3 独立缺陷单（框架层：hold 按 (tool,args) 去重或决定面按 call_id 可寻址）。
2. **批删 `doomed` 快照与提交间竞态窗**（A2）：`before` 收集的会话清单与事务提交之间新建的会话会被级联 `IN` 子查询删掉但不在清理清单 → native 派生行留孤儿。窗口极小（管理面批删期间新建会话），P1 fence + 500ms 会话存活探测兜住实际危害 → P3 收敛（或后台按孤儿 `session_id` 定期清理）。
3. **`pg_advisory_lock` 无超时**（A1）：持锁进程活锁会阻塞其他节点迁移启动；进程死亡 = 连接断 = 锁自动释放，与框架 `PostgresRunStore`/`PostgresApprovalStore` 迁移先例同语义，可接受。
4. **路由 RBAC native 403 单测观察项**（B8）：测试覆盖「未知 id → 4101 幂等」「无凭据 → 401」，未单测「已认证但非成员/无写权 → 403」的 native 分支；该 403 由 `resolve_pending`（与 legacy 共有前置）产生、分流在其后，行为同源。

**D. 测试、门禁与 flake 结论**

- 本批新增 30 个测试（`native_kernel_p2_approval_test` 6 / `native_approval_route_test` 5 / `native_kernel_p2_ops_test` 5 / `batch_purge_hook_test` 3 / `advisory_lock_test` 3 / `lock.rs` 单测 6 / `admission.rs` 单测 2）+ 改写既有 3 个（`t4_p2_...` 替 `t4_p1_...`、P2 准入、native legacy 会话制造方式）。
- 门禁（tip `e739954`）：`cargo fmt --all --check` 0、`cargo clippy --workspace --all-targets -- -D warnings` 0、cluster clippy 0、`cargo test --workspace` 275 个测试二进制全 `ok`（0 failed）。
- **flake 结论**：`native_kernel_hard_delete_test::purge_business_rollback_preserves_terminal_state_for_surviving_session` 的间歇失败根因经评审运行期 DB 取证锁定为**测试场景自竞争**（用例自身 `steer` 在 `before` 取消前被 SteerBridge 40ms tick 拉走 → P1 `SteerOutcome::Returned` 以幂等键 `steer-returned:<id>` 在取消后追加 follow-up run → 无限流 mock 下永久运行 → `run_status.unfinished` 合法恒真），**非产品缺陷、非 P2 代码**。已修**测试观测口径**（`a099bf4`：`InfinitePartialLlm.followup_terminates` 让 follow-up 正常收尾 + 终态帧断言按原 run_id 精确匹配 + 恢复原 3s/8s 观测窗），30 连跑 0 失败；`steer-returned` 语义与产品代码零改动。

#### P2 返工记录（WSL 三节点真机 QA FAIL 收口，修复提交 `78de2c7`；`61b4193`→`de59343`→`388e014`→`78de2c7`）

> 真机 QA 报告：`D:\worker-targets\qa-native-p2-wsl\QA-P2-native-wsl-report.md`（FAIL：D-P2-1/D-P2-2 High、D-P2-3 Medium、D-P2-4 Low + PLAUSIBLE-1 并发重复 approve）。四项均位于 native 审批路径（我方装配/分流与框架 inline 确认语义接缝），修复如下：

1. **D-P2-1（High）native Ask 判「Approval not enabled」**：`server-core/src/lib.rs` 三个既有审批包装（`ApprovalShellTool`/`ApprovalUrlTool`/`ApprovalActionTool`）Ask 臂原先以 `ctx.run_config().tool_confirmation_handler.is_some()` 作审批启用判据——那是 legacy attended（`AdkConfirmationBridge`）形状；native `RunConfig` 装 `approval_store`（框架 SQL ApprovalStore）而 handler 恒 None。`crates/agent/src/native_kernel/executor.rs` 的 `tool_confirmation_handler: None` 保留（governed path `resolve_confirmation` 无 handler 立即 `Undecided` → hold 不等超时），三包装改经 `confirmation_channel_wired` 判「`approval_store` 或 `handler` 任一在场」，与 `crates/tools/src/gating.rs` `GatedTool` 的 Ask 契约对齐。shell / web_fetch / browser 动作 Ask 在 native 现与 `ask_user` 同链：`hold_or_take_decision` → 窄表卡 + `actions.tool_confirmation` → park Waiting + Held 帧。离线锚：`server-core` 单测 `native_shaped_run_config_shell_url_action_ask_holds_and_second_confirm_reholds`（真包装 + native 形状 RunConfig：挂起/批准执行 1 次/同参二次再挂起/无通道仍拒绝）。
2. **D-P2-2（High）inline 确认残留框架决定 + reconcile 误唤醒 → 同指纹二次确认被跳过**：
   - 根因：`approve_by_call` 写框架 `adk_approval_decisions` + 窄表决定；inline 工具（`hold_or_take_decision`）只消费窄表 → 框架决定行永不被 `take_approval` 消费；`reconcile_approved_waits` 只看框架 `has_decision(fp)` → 同指纹新挂起 run 被自动唤醒，resume `RESUME HELD CALLS` 第二次重派命中 action ledger `already_succeeded`，模型收到「this call already completed」假结果继续收尾。
   - 修复：① `executor.rs::gc_consumed_decisions`（每次 attempt 收尾、lease 仍有效时）对照会话 events 的 `held_tool_calls` 指纹集合，对不再 held 的框架决定行 `take_approval` 删除（inline 消费后零残留；仍 held 的决定保留给「分先后批准」下一轮 resume）；② `node.rs::reconcile_approved_waits` 窄表对账：挂起轮已投影窄表行（按 `(session_id, run_id=business)`）时要求「至少一行已决」（且框架决定仍在）才唤醒——全未决即未批准，残留决定绝不误唤醒；无窄表行（governed 无窄面 / 窄投影失败）回退框架 `has_decision`（P1 H-2 语义保留）；③ `approve_by_call` 顺序改为「窄表 CAS 原子占位 → 框架 `decide`（失败回滚窄表 claim）→ `wake`」，wake 失败时双决定已落，reconcile 以窄已决 + 框架决定在补唤醒。离线强断言：`native_kernel_p2_approval_test::p2_same_fingerprint_second_confirmation_holds_again_without_auto_wake`（真实 native 节点 + 真 `Runner` + 真 `ask_user` 两 run 同问题同指纹：run1 批准即清框架决定；run2 重新挂起卡未决、反复 reconcile 0 唤醒、模型零多调；二次批准模型收到 `SECOND_ANSWER` 且非 `already_succeeded`；旧代码在此用例失败于「消费后零残留」left=1/right=0）。另 `p2_inline_approve_wake_failure_reconcile_wakes_once_and_consumes_decision` 锁 wake 失败对账幂等。
3. **D-P2-3（Medium）挂起期 cancel 不清卡/迟到 approve 假成功**：`NativeControlPlane::cancel` 在 `request_cancel` 后调 `cleanup_session_approvals`（窄表 `cancel_session_pending`：删会话全部未决/已决行 + 关 ask 通道 + 本地原生收件箱 `adk_pending`/`adk_decisions` 清理与 open 请求 `withdraw`；框架 `delete_session_approvals`：删 `adk_approval_pending`/`adk_approval_decisions`）；`WorkerHooks::on_finish(Cancelled)` 兜底同清理（覆盖 park 落行与 cancel 竞态 M-1 窗口）。之后 `GET /approvals` 立即空、迟到 approve 因窄行/框架行均无 → 4101 幂等回执（非 200/code 0 空操作）。测试：`native_kernel_p2_approval_test::p2_cancel_parked_run_cleans_cards_and_late_approve_is_noop`、`native_approval_route_test::http_native_cancel_parked_run_clears_cards_and_late_approve_is_4101`。
4. **D-P2-4（Low）空文本 POST /run 竞争新建空用户轮 run**：`routes/run.rs` native 空文本分支在 `resume_target` 无在途 run 时再查 `NativeControlPlane::has_pending_approval_resume`（会话 `adk_approval_decisions` 是否有未消费决定——「分先后批准」仍需新一轮 `RESUME HELD CALLS`）：无决定则返回 200 空 SSE 流立即 EOF（不 submit、不落 transcript、不调模型）；有决定仍 submit resume 轮。前端 Composer 拦死空文本（`text.trim().length === 0` 不发；附件-only 发送 `attachments` 非空走正常提交），真人输入不受影响；legacy 分支零改动。测试：`native_approval_route_test::http_native_empty_text_run_after_resume_completed_creates_no_empty_run`（空文本后 run 数/模型调用数不变）。
5. **PLAUSIBLE-1 并发重复 approve 双 200**：`approve_by_call` 以窄表 `decide_by_call` 的 `WHERE decision_json IS NULL` CAS 作原子占位，多节点并发同卡恰一赢家，其余 `Ok(false)` → 4101。测试：`p2_concurrent_duplicate_approve_has_single_winner`。
6. **剩余边界（如实）**：① 框架 `adk_approval_pending`/`decisions` 的行级清理仍按会话/attempt 收尾 best-effort（进程被 kill 的窗口残留由下一次 attempt/approve/reconcile 兜底）；② governed 工具（`requires_confirmation`）的窄表已决行沿用 legacy 语义不删（`inbox_by_session` 只列未决，不可见）；③ 原生收件箱宽视图 `Tables.requests` 为节点内存态（既有边界，P4 清表前跨节点 open 卡仍由窄表兜底展示）；④ reconcile 单轮 256 行上限不变。
7. **离线门禁（修复提交 `78de2c7`，缓存 `E:\worker-targets\native-kernel-p2`）**：`cargo fmt --all --check` 0；`cargo clippy --workspace --all-targets -- -D warnings` 0（仅既有 manifest 未用依赖告警）；cluster 六 crate clippy 0；`cargo test -p agent` 25 套件全 ok（`native_kernel_p2_approval_test` 10 passed，含新 4 例；旧代码 A/B：临时禁用 GC+窄表对账后 `p2_same_fingerprint_second_confirmation_holds_again_without_auto_wake` 失败 left=1/right=0）；`cargo test -p http-api` 23 套件全 ok（`native_approval_route_test` 7 passed，含新 2 例）；`cargo test -p server-core` 14 套件全 ok（含新 1 例）；`cargo test -p tools -p approval` 全 ok；`cargo test -p http-api -p server-core --features cluster` 37 套件全 ok。

### P3 — 跨节点 steer 生产化（替换本机 `AgentService::steer`）（已完成，本批交付，见下方「P3 落地记录」）

> **现状校准（P1/P2 后）**：P1 已落地共享收件箱 `adk_native_steer_inbox` + attempt 内 40ms 桥接（含 30s `dispatched` 超时回收、`SteeringMarker` 去重、`SteerOutcome::Returned` 转下一条 follow-up run、`handle_returned` 幂等键 `steer-returned:<steer_id>`）；HTTP `POST /steer` 原生会话已直连 `control.steer`（无 307 兜底）。P2 未触碰 steer 面。**P3 待办（按现状校准）**：
> 1. **M-P1-4①**：把 stale `dispatched` 回收 + 「无活跃 run 会话的滞留 `pending` 兜底」纳入 `spawn_native_reconcile_loop`（带 limit）；
> 2. **M-P1-4②**：`dispatched_run_id` 记 `durable_run_id:lease_epoch`，回收时核对当前 `lease_epoch` 是否已变（避免崩溃后新 attempt 极快接管时 `dispatched` 行长期滞留）；
> 3. `handle_returned` 入队改走带跨链准入锁的 submit helper；
> 4. 评审 Low C.1（同工具同参数并发调用折叠，框架 `fingerprint` 不含 `call_id`）——独立缺陷单（框架层按 call_id 可寻址或 hold 去重）；
> 5. 评审 Low C.2（批删 `doomed` 快照与提交间竞态窗）——P3 收敛或后台孤儿清理；
> 6. 原列「共享总线轻量 wake 通知 / 缩短轮询」「业务 `client_steer_id`/`delivered_event_id` 去重」仍待做。

- 工作内容：
  1. 本切片 `adk_native_steer_inbox` 桥（`native_kernel.rs:2255` 与 `run_attempt` 内 40ms 拉取桥）已实证可行；生产化增强：
     - steer 请求同时在共享总线发一个轻量 wake 通知（或直接 `pg_notify` / 缩短 40ms 轮询到 30–50ms，或复用现有 `EventBus` 一个内部 topic 提醒执行节点立即拉表），把跨节点 steer 到下一安全点的延迟压到毫秒级（当前 40ms 轮询上界已经很小）；
     - **崩溃/结束窗口不丢消息**：本切片在 `runner.steer` 返回 `no_active_run` 时将行标 `returned`。生产化要让「Returned」语义闭环（框架文档 `runner.rs:2718-2725`：`SteerOutcome::Returned(message)` 应作为下一轮用户消息发出）：
       - 桥接任务对 `Ok(receipt)` 保留 `steer_id`，后台 await `receipt.outcome()`：若得 `SteerOutcome::Returned(content)` 则将行改回 `pending` 并在该 session 下一个非终态 run（或新入队 follow-up run）投递，或直接把 `returned` 行留给下一轮 run 首拍消费；
       - 若拉取 steer 的执行节点在标记 `dispatched` 后、调 `runner.steer` 前崩溃：行停在 `dispatched` 永不被拉——改「`SELECT ... FOR UPDATE SKIP LOCKED` 事务内锁定短事务领取」或加 `dispatched_at` 超时（如 30s 未达 `queued/delivered` 自动回 `pending`）。这是 P3 必做加固项（切片未做租约化领取，如实列入 §9 风险）；
     - 避免同会话多个残留 `dispatched` 重复投：用 `steer_id` 作业务幂等键，在事件落库前核对会话历史是否已存在相同 `SteeringMarker.steer_id`（`SteeringMarker.steer_id` 字段，`adk-core/src/steering.rs:50`——当前 `Runner::steer` 每次生成新 marker steer_id，若要按业务 id 去重，桥接可通过 `SteeringInbox::push`？`push` 生成内部 steer_id；最简方式是在 `adk_native_steer_inbox` 行加 `delivered_event_id` 列或在 session 事件 metadata 记录业务 `client_steer_id`，P3 做幂等核对）。切片已做到「执行节点单一桥接任务顺序拉取 + 原子状态迁移 `pending→dispatched`」，重复风险仅在上述节点崩溃重领场景，P3 按状态机补齐即可。
- 独立验收标准：
  - 跨节点 steer 在慢工具/流式模型下 500ms 内进入下一模型请求，带 `SteeringMarker` 事件落库与 SSE `SteerAccepted` 各恰 1 次；run 结束后到达的 steer 按 `Returned` 转入下一 run 用户 turn，不静默丢也不重复落库；目标 worker 崩溃后新接管 worker 不重复投递已在会话中持久化的 steer。
- 灰度/回退：原生会话 steer 走 `control.steer`；回退时停原生路径并把尚未 `queued` 的 steer 行标记作废返回前端「请重发」（不跨链搬运语义不清的 steer）。
- 人日估算：**3–4 人日**（本切片已实证主链路，剩余为租约化领取、Returned 语义、崩溃重领幂等与 HTTP 接线）。

#### P3 落地记录（本批交付；范围 = steer 生产化收尾 M-P1-4①②③ + QA R2 轮幽灵卡三项一次清）

1. **M-P1-4② `dispatched` 判活按 epoch**：`adk_native_steer_inbox.dispatched_run_id` 领取引用改记 `durable_run_id:lease_epoch`（`stores.rs::take_pending` 由桥传入 `format_dispatched_ref`）；回收判活 `dispatched_ref_alive`（executor.rs）= 该 durable run 当前行 `state='Running' && lease_epoch == 记录 epoch`——崩溃后新 attempt（epoch+1）接管时旧 dispatched 行**立即视为 stale 可回收**，不再因「run 仍是 Running」跳过（QA P1 实测滞留 169.3–207.8s、dispatched→送达 236s 的根因）。旧二进制遗留的裸 run id（无 `:epoch` 后缀）经 `split_dispatched_ref` 兼容解析，回收回退旧口径（只看 state）。`run 引用 NULL`（reconcile 兜底认领后进程崩溃残留）一律不活。测试锚：`native_kernel_p3_steer_test::p3_stale_dispatched_reclaimed_by_epoch_takeover_and_delivered_once`（A/B：判活退回「只看 Running」后该用例失败于行滞留 `dispatched`，payload 永不送达）；`p3_reconcile_marks_already_delivered_steer_without_redelivery` 内含领取引用格式锚（旧代码写裸 run id 必红）。
2. **M-P1-4① 回收与兜底纳入常驻 reconcile**：`spawn_native_reconcile_loop` 每 tick（默认 5s）增跑 `control.reconcile_steer_hygiene()` = ① 超期 `dispatched` 回收（`stale_dispatched` LIMIT 64，与活跃桥 tick 共用同一 `SteerBridge::reclaim_stale_dispatched`——marker 已在会话历史的行收敛为 `delivered` 不重投，其余回 `pending`）；② 无活跃 native run 的会话滞留 `pending` steer 兜底转 follow-up（`pending_sessions` LIMIT 64 去重枚举 → 活跃行探测 → `claim_pending_session` CAS 认领 `pending→dispatched`（run 引用置 NULL，认领后崩溃由回收自愈）→ 与 `handle_returned` 同一 `enqueue_followup_run` 幂等键 `steer-returned:<steer_id>` 转投）。与活跃桥内 tick 的幂等互斥：CAS 认领谁先抢到谁处理 + `SteeringMarker` 去重 + 幂等键防双建 run。测试锚：`p3_pending_steer_without_active_run_converts_to_followup_idempotently`（旧行为滞留 `pending` 必红；含「行回置 pending 重复转投不双建 run」幂等键断言）；`p3_reconcile_marks_already_delivered_steer_without_redelivery`（marker 去重零重投、零新模型调用）。
3. **M-P1-4③ `handle_returned` 走跨链准入锁**：`submit` 的 H-1 临界区主体抽出为 `node.rs::submit_with_cross_chain_lock`（`session:{id}` 准入短锁 fail-fast + 锁内 legacy `attended` 非终态反查 + enqueue），`NativeControlPlane::submit`（gate 复核后）与 `SteerBridge::enqueue_followup_run`（Returned/滞留兜底共用）走同一路径——消除 follow-up 入队与 purge/取消/新 POST 的竞态窗；Conflict（并发键被占/legacy 互斥/锁忙/终态收尾 409）一律回 `pending` 由活跃 run 桥投递或下轮重试，绝不标记已投递防丢消息。
4. **R2-1 宽视图幽灵对账**：审批窄接口（`tools::ApprovalStore`）新增 `reconcile_session_wide_view(session, framework_store)` 与 `wide_view_sessions()`（默认 0/空——替身零改动），`ApprovalGateImpl` 实现判定三闸：① 共享框架 SQL 面仍有该指纹 pending（governed 停靠中）→ 活卡不动；② 业务窄表有该 call 未决行（桥轮询/工具消费在途）→ 活卡不动；③ 其余（框架 pending 已清且窄行已决/已消费/已清；无 call 纯请求形态只看 ①）→ 幽灵/已决残留收口（`withdraw` 关单 + 清宽视图 `adk_pending`/`adk_decisions` 条目），探测失败 fail-open 保守跳过。**调用方预过滤**：`NativeControlPlane::reconcile_session_wide_view` / `reconcile_ghost_approvals` 仅对「本 native 队列确有该会话 run 行」的会话对账——goal/subagent 无人值守轮 governed 停靠同驻宽视图但其框架面是 gate 内存态，不预过滤会误收活卡。接线两面：http `GET /api/sessions/{id}/approvals` 列表前查询时点对账（失败 fail-open 照常返回）+ `spawn_native_reconcile_loop` 常驻兜底（每 tick 最多 64 会话）。测试锚：`native_kernel_p3_ghost_test::p3_cross_node_approve_ghost_card_reconciled_from_executor_wide_view`（双 gate 模拟两节点：跨节点批准后执行节点宽视图幽灵卡复现 → 对账收口 → 三节点视图一致，且收口后恢复轮照常消费完成 run）；`p3_wide_view_reconcile_preserves_live_pending_cards`（挂起未决零收口活卡保护，单会话与全会话两口径）。
5. **R2-2a/R2-2b 幽灵卡 approve/ask 收敛与并发契约**：http `approve`/`ask-answer` 的 native 分支收到 `approve_by_call → Ok(false)`（已决/已消费/CAS 输家/幽灵卡）不再无条件回落 legacy 宽路径——`narrow_undecided_exists`（窄表该 call 仍有未决行）才允许 legacy 双寻址兜底闭环（native 审批面缺席的罕见形态 + 窄投影失败回退保留），其余一律 200 信封 `code=4101` 幂等回执（与 D-P2-3 迟到 approve 契约、B11 权限 403 语义分层不变）。并发 approve 由此收敛为**恰 1×200/code 0 其余 4101**（窄表 CAS 单赢家 + 输家/迟到者全部 4101），副作用仍严格单次。测试锚：`native_approval_route_test::http_native_ghost_card_reconciled_and_late_approve_ask_are_4101`（执行节点宽视图幽灵卡拓扑：正常跨节点批准后幽灵 approve 与 ask-answer 均 4101、GET 幽灵卡消失、零副作用——A/B 旧代码失败于幽灵 approve 返回 `{"code":0}` 假成功，即 QA R2-2a 原象）；`http_native_concurrent_approve_yields_exactly_one_success`（3 路并发恰 1×200 其余 4101 + 工具恰执行 1 次；跨节点 2×200+1×4101 旧象的多节点验证留 WSL 真机复测）。
6. **默认关零副作用**：`native_kernel_enabled=false`/`rollout=0` 不装配 native rt——新分流判据在 native 分支内、新 reconcile 仅随 native rt 循环、`tools` trait 新方法全默认实现，legacy 链路零改动（`approvals_route_test`/`approve_resume_replay_test`/`http_default_off_keeps_legacy_approval_path` 全绿实证）。
7. **剩余边界（如实）**：① 非 native 会话（历史 run 行已被 7 天 GC 清掉）的执行节点宽视图残留不再参与对账（量级有界、GET 幽灵仅限该节点）；② `use_native=false` 且白名单/rollout 已不命中的存量 native 会话在 holder 节点上的幽灵 approve 走 legacy 宽路径的旧语义（GET 时点对账会先行清掉幽灵卡，实际窗口≈0）；③ 并发折叠（评审 Low C.1）、批删 doomed 竞态窗（Low C.2）、wake 通知/`client_steer_id` 去重仍留待办；④ 进程内 abort 经 `SteeringInbox::close` 触发 `Returned→follow-up` 与 epoch 回收正交（前者闭环已在 `p3_pending_steer...` 覆盖）。
8. **离线门禁**（缓存 `E:\worker-targets\native-kernel-p3`，`CARGO_PROFILE_DEV_DEBUG=0`，`-j2`）：见交付报告（fmt 0 / workspace clippy 0 / cluster 六 crate clippy 0 / `-p agent` 全量、`-p http-api` 全量、`-p server-core`、`-p approval`、`-p tools`、workspace 全量兜底）。

### P4 — 退役 307 / sticky / `session_assignments` / `RunRegistry` / `SessionLease` 与 gossip `Discovery` 路由耦合

> **P4 落地记录（本批交付；owner 拍板 P4+P5 连做，本单为 P4，提交 M1/M2/M3 三段）——见下方「P4 落地记录与开关口径声明」。**

#### P4 开关口径声明（owner 2026-12-26 拍板口径的落地表述）

1. **native 是唯一默认执行路径（P5 补记：开关面已整体移除——`[ha] native_kernel_enabled`/`native_kernel_rollout_percent` 配置项与 `ensure_native_kernel_enabled` 硬校验、准入 gate 的 enabled/rollout/白名单机制随 P5-M3 全部删除；native 无开关无灰度，紧急回退 = 回滚部署 P5- 更早版本二进制。下文 P4 口径保留作决策史）**：`[ha] native_kernel_enabled` 默认值翻转为 **true**、
   `native_kernel_rollout_percent` 默认 **100**（白名单机制保留但默认为空不产生收窄；
   hash 桶在 rollout=100 下退化为直通，机制保留作显式流量整形位）。**调低 rollout 的
   语义后果（Low-2）：未命中准入（白名单/比例）的新会话 `POST /run` 将被 submit 准入
   复核拒绝（`Conflict` 4002）——是「拒绝提交」而非「回落 legacy」**（P4 起 legacy 已
   退役；drain-pin 会话不受影响）。
2. **逃生口 = 旧版本二进制回退，而非进程内切换**：P4 物理删除了进程内 legacy attended
   执行面（`AgentService::run/resume_run/steer/cancel`、`AttendedDurable`、本地
   `RunRegistry`、`SessionLease` guard、`attended_recovery.rs` 三回路）——因此
   `native_kernel_enabled=false` 在 P4+ 二进制上**无进程内回退目标**。配置项保留作
   紧急逃生口标记，但语义变更为「回滚部署 P3 及更早版本的二进制」：serve 装配入口
   （`server_core::serve` → `ensure_native_kernel_enabled`）对显式 false **拒绝启动**
   并给出可操作错误文案；`assemble_native_kernel` 对 false 返回 `None` 仅测试形态。
   回滚操作 = 部署 P3- 旧二进制（其配套 `native_kernel_enabled=false` 配置语义随旧
   二进制不变；`session_assignments` 表保留未删，旧二进制可冷重建 sticky 行）。
3. **准入谓词保留项**：drain-pin（native 非终态行钉住）与终态发射窗钉住保留（读链
   一致性：run_status/stream 在窗口期按 native 口径应答）；native 非终态查询失败时
   按「未钉住」继续（P4 起无 legacy 可退，fail-closed 的跨链双跑防护对象已消失，
   submit 自身归属校验/入队以真实存储错误收口）。

#### P4 落地记录（M1 准入放开 → M2 307/sticky/assignment 退役 → M3 legacy 执行面退役）

- **M1（准入放开 + 开关翻转）**：`crates/config/src/lib.rs`（HaSection 默认值 true/100
  + 文档）、`crates/agent/src/native_kernel/mod.rs`（NativeKernelConfig 默认翻转）。
  P2 已放开的三档策略准入核验无收窄残留（`admission.rs` 仅存注释口径更新）。双态装配
  测试：`server-core/tests/native_assembly_test.rs`（默认态零显式配置全量装配 e2e 跑通
  worker；显式 false → `assemble_native_kernel` 返回 None 零连库零迁移）；
  `agent/tests/native_kernel_test.rs::config_defaults_native_full_rollout_and_retain_finished_none`
  反向锚（默认必须 true/100）。
- **M2（307/sticky/assignment 退役）**：
  - `crates/http-api/src/routing.rs`：`sse_routing_mw` 删除 decide/decide_events/307/
    assign 全部分支，仅保留 Bearer 401 → 会话行 404 → `set_audit_scope` 三前置后直接
    本机处理；`ClusterRouter` 收缩为 `ClusterSessionGate{auth, db}`。
  - `crates/cluster/src/router.rs`（SessionRouter/MembershipView impl/TakeoverReport）
    整体删除；`MembershipView` trait 迁入 `discovery.rs`（NodeSync 的 gossip→nodes 表
    同步仍消费，P5 范围）。
  - `crates/server-core/src/cluster_setup.rs`：三后台回路（assignment 心跳/周期
    takeover/负载上报）与 KvHealthProbe 装配删除（probe 唯一消费者是 307 降级判定）。
  - **`session_assignments` 停写**：表保留只读供二进制级回滚；`authn::delete_account`
    与 `authz::TenantTeamService::delete_tenant` 的级联 DELETE 保留清历史行（注释注明
    停写）。零写入断言：`routing_test.rs`（全部用例）+ `native_kernel_route_test.rs`
    （H-1 drain-pin 测试全程 assignments==0）+ `http-api/src/lib.rs::cluster_layer_tests`。
  - 307 消失断言：`http-api/tests/routing_test.rs`（历史 assignment 行存在也绝不 307）、
    `native_kernel_route_test.rs::middleware_execution_paths_pass_through_locally_without_307`
    （准入未命中会话同样绝不 307）。
- **M3（legacy attended 执行面退役）**：
  - 删除（物理删除，git 历史可溯）：`crates/agent/src/runtime.rs`（AgentService/
    SessionTable/SessionRuntime）、`crates/agent/src/durable.rs`（AttendedDurable/
    spawn_heartbeat/hold_until_guard_release/backlog 交接；`restore_run_input` 迁入
    `native_kernel/executor.rs` 供 crash 恢复复用）、`crates/server-core/src/
    attended_recovery.rs`（三后台回路；native 的 reconcile/EXHAUST sweep/GC/对账回路
    在 `native_setup.rs`/`node.rs` **全部保留**）、`crates/http-api` 的 `RunRegistry`/
    `BusSink`/`async_stream_sse` legacy 分支。
  - `crates/agent/src/service.rs` 收缩为 `push_subagent_toolsets`（goal/native executor
    同源消费）；`deps.rs`：`SessionLease` trait/`StoreSessionLease`/`SessionLeaseGuard`/
    `SessionStartCrossGuard` 删除，`AgentDeps.leases/native_cross_guard/lease_ttl/
    attended_runs` 四字段退役 → `lease_store: Option<Arc<dyn LeaseStore>>`（仅供
    `native-tx-write:{id}` 写短锁）。
  - **H-1 跨链准入锁退役**：`submit_with_cross_chain_lock`（`session:{id}` guard 15s
    临界区 + legacy 队列反查）删除——native submit 间由 `concurrency_key` + `OnConflict`
    唯一仲裁；写短锁 `native-tx-write:{id}` 命名空间保留（M-P1-2 语义不变）。
  - run_status/run_stream/cancel/steer/approve/ask-answer 路由：legacy 分支（
    `use_native=false` 臂）删除，native 为唯一路径（`native_kernel=None` 仅测试夹具
    形态，落明确错误）；审批 REST 的 legacy 窄面双寻址兜底**保留**（历史遗留 legacy
    卡的收敛能力——`resolve_pending`/`decide_by_call`/`decide(request_id)` 一行未动）。
  - `CompositeSteerer` attended 臂（`AgentService::steer`）删除——无人值守活跃桥
    （SteerRegistry）是唯一活跃注入面（native attended 轮的子代理 send 语义不变：
    miss → Queued follow-up 兜底，与退役前 native 轮行为一致）。
  - 优雅关停：`cancel_active_sessions`（RunRegistry 活跃广播）删除——在途 native run
    由框架 worker 优雅停机（run_timeout 上界）+ 租约过期接管收敛。
  - 回归红线核验（消费者 grep 逐个确认，退役面不波及）：goal/subagent `tasks` 队列
    （自持 run store，不经 AgentService）；board（工具注入经 `deps.board`，分派经
    `BoardDispatcher`）；scheduler（ScheduleStore CAS）；硬删（`SessionPurgeBridge`
    批删桥直连 NativeControlPlane）；附件（`run_input_to_json` base64 往返 +
    `load_attachments` 归一化，native 链路）；precompact/board drain/七桶 breakdown
    （native executor 同源函数 `context_breakdown::measure_for_attempt`/
    `precompact_if_needed`，parity 套件锁定）。
  - 全类型会话 native 全链测试（本批新增）：`agent/tests/native_kernel_p4_policy_test.rs`
    —— auto_approve（无卡直通）/ always_confirm（挂卡→approve→恢复恰执行 1）/
    ask_when_needed（挂卡→deny→0 执行收尾）三档各一 + 默认准入面锚。
  - 测试清理（legacy 面随退役移除，误导性断言不留）：`run_flow_test.rs`（31 例 legacy
    run/resume/guard e2e）、`session_lease_test.rs`、`approve_resume_replay_test.rs`
    整文件删除；`soft_finish_test.rs` 收缩为 wrapper 单元面（goal 链仍消费
    SoftFinishAgent）；`http_flow_test.rs`/`run_stream_test.rs` 删除 mock-agent legacy
    run 用例（保留鉴权面/审批幂等回执/ownership 过滤）；server-core lib 内 4 个
    AgentService::run 驱动的 resume 全链用例删除（native 对应物 =
    `native_kernel_p2_approval_test` park/approve/deny/consume 全套）。

- 前置条件：P1–P3 全量（或 100% 租户）开启原生内核且连续灰度观察 ≥2 周，旧 `attended` 队列无非终态行（SQL 检查 `SELECT count(*) FROM adk_runs WHERE queue='attended' AND state IN ('queued','running','waiting')` 为 0）。
- 工作内容（退役清单 §3.2 中 P4 项）：
  - `sse_routing_mw`、`ClusterRouter`、`extract_session_id`、307 逻辑（`crates/http-api/src/routing.rs`、`http-api/src/lib.rs:75`）整体下线（去掉 307 路由分支与 audit 注释里针对 307 的特殊处理，`http-api/src/lib.rs:64-65` 的审计层序硬要求测试 `http-api/src/lib.rs:505-612` 同步改写为「原生执行请求本地处理直进 handler、审计行完整且不经 307」）；
  - `RunRegistry`（`run.rs:11-72`）及 `run()`/`run_stream`/`async_stream_sse`/`attended_recovery`/`state.runs` 全部引用清理；
  - `SessionRouter`（`crates/cluster/src/router.rs`）、`session_assignments` 写入与 `cluster_setup.rs:299-365` 三后台回路删除；
  - `AgentService` 旧 `run/resume_run` 与 `AttendedDurable`（`crates/agent/src/durable.rs`）、`attended_recovery.rs` 删除或裁剪为纯 legacy 清理工具（若保留旧代码作冷回退需明确 30 天后删除的截止期，避免死代码长期腐化）；`SessionLease`、`StoreSessionLease`、`NodeScopedSessionLease` 若无其他域消费者（先 `grep SessionLease` 确认 scheduler/goal 不共用此桥——D9 注释已声明 goal 不占会话 guard，`cluster_setup.rs:788-798`），一并删除；
  - `SessionFrameBus` 生产桥替代旧 attended 的 `BusSink` 直挂方式；`NodeSync` 的 `nodes` 表若保留给运维列表展示则改为直接对 PG 写节点心跳（不经过 chitchat `Discovery`），`Discovery` 的 `MembershipView` 实现与 gossip 路由成员查询摘除。
- 独立验收标准：
  - 代码库 `grep` 无 `sse_routing_mw`、`session_assignments` 写查询、`RunRegistry`、`NodeScopedSessionLease`、`spawn_heartbeat` 残留引用；
  - 全量默认与 cluster 三绿（含 cluster feature 命令）；
  - WSL 3 节点集群随机把请求发到任意节点（轮询 DNS/负载均衡随机打后端，无 session affinity 配置），跑流式/工具/审批/steer/取消 200 条会话零 307、零串话。
- 回退方式：此 Phase 属不可逆架构清理（灰度已在 P1–P3 完成），回退只能靠 git revert 回滚二进制到 P3 版本（因为数据库 schema 全是纯增量保留表、业务会话表未动，旧二进制回滚后仍可读历史数据——但旧二进制若依赖 `session_assignments` 需要重新 `assign`，旧表保留未删所以可冷重建）。**因此 `session_assignments` 表本身在 P4 只停写不 DROP**，为二进制级回滚留后手。
- 人日估算：**8–10 人日**（路由/注册表/租约/旧恢复代码清理 3d；测试基线重写与 307 审计测试改写 2d；WSL 无 affinity 压测与长跑观察 2–3d；文档/runbook 更新 1d）。

### P5 — 退役 openraft `consensus` / `raft_routes` 与 chitchat 残留

> **现状校准（P1/P2 后）**：P1/P2 未触碰 `consensus`（openraft）、`raft_routes` 与 chitchat `Discovery`；`cluster_setup.rs` 三后台回路仍依赖 `Discovery`。P5 清单不变，前置（P4）未完成前不可摘。

- 前置条件：P4 已完成；审计/scheduler/goal 等所有域确认无 Leader 选举正确性依赖（当前 `LeaderElectionDrive` 生产 0 任务，`cluster_setup.rs:208`；goal/scheduler 的周期推进走 `ScheduleStore` CAS / `DurableRunStore` 队列原子认领，`crates/consensus/src/drive.rs:7-9` 注释本身也说「Leader 仅省轮询非正确性依赖」）。
- 工作内容：
  - 先迁移/下线 `/internal/cluster/status`、`/internal/cluster/bootstrap`、`/internal/cluster/membership` 三个管理路由（`cluster_setup.rs:544-585`）与 `bins/admin-cli/src/cluster_cmd.rs:64,100,244` 调用：改为读共享 PG 节点表直接返回节点清单与地址，`bootstrap` 子命令在 PG 模式下变成幂等 no-op/兼容回执或正式下线并更新运维文档；
  - 摘除 `raft_routes`（`cluster_setup.rs:367`）与内部 Raft RPC 传输路由，停止 `RaftNode::open`（`cluster_setup.rs:125`）与 `raft.db` 落盘（旧 `raft.db` 文件保留不删，仅供回滚）；
  - `Cargo.toml` workspace / `server-core` 移除 `openraft` 相关依赖链（`cluster`/`consensus` crate 清理或缩为纯节点表辅助模块），chitchat 依赖随 `Discovery` 一并退役。
- 独立验收标准：
  - `cargo tree -p server` 不再包含 `openraft` / `chitchat`（以 P5 实施时实际包名为准核对）；
  - 集群三节点冷启动无需选主、无需 307、无 gossip 端口监听，仅靠共享 PG + Redis pubsub 跑通全部 E2E；admin-cli 集群检查命令有明确替代输出（读 PG `nodes` 心跳）或已正式移除并文档化。
- 回退方式：纯代码依赖退役，数据库/业务表零变更；git revert 回 P4 版本二进制即可重新打开本地 `raft.db`（未删文件）冷组建或重新 bootstrap。人日估算：**4–6 人日**（admin-cli 与内部路由迁移 2d；依赖清理与 CI cluster job 调整 1d；三节点冷启动无 Raft/gossip E2E 验证 1–3d）。

> **P5 落地记录（2026-12-27 交付，M1/M2/M3 三段提交）——「终章」：以下为实施实况，上文清单保留作设计原貌对照。**
>
> - **M1（admin-cli 三命令迁移共享 DB + 内部路由退役）**：
>   - `bins/admin-cli/src/cluster_cmd.rs` 整体重写为直读/直写共享 DB `nodes` 表（数据面函数 `members_view`/`upsert_members`/`leave_member` 与打印面分离，临时库可测）：成员身份=节点 UUID（raft u64 节点号退役，旧 `node_id=addr` 格式解析期快败并给出迁移指引）；`status` 输出成员表状态视图 `{initialized, members:[{node_id,addr,state,alive,heartbeat_age_secs,last_heartbeat_at,joined_at,version}]}`——无 leader 字段（raft 退役后 leader 概念消失，蓝绿期判定锚 J1 一并作废）；`init`(alias `bootstrap`)/`join`=幂等 upsert（与节点自注册同语义，不再经 raft 提案）；`leave`=置 `state=leaving(3)`（行保留审计，join 可拉回）。`--config` 直连共享库，不再依赖目标节点 HTTP。
>   - `server-core` `internal_cluster_routes`（status/bootstrap/membership）整体删除——HTTP 消费方清零（cluster_setup_test 的 bootstrap 断言改经 /api/health + 优雅关停 join）。
> - **M2（openraft consensus + chitchat Discovery 退役）**：
>   - **消费者穷举后整 crate 物理删除**：`consensus::` 消费面仅 admin-cli（M1 已摘）+ cluster_setup（本批摘）+ crate 自身测试；`cluster::Discovery`/`MembershipView`/`GOSSIP_PORT` 消费面仅 cluster_setup + crate 自身测试。`crates/consensus/` 目录删除；`crates/cluster/src/discovery.rs` 删除；workspace `openraft`/`rusqlite` 依赖、`consensus` path 键删除；server-core cluster feature 去除 `dep:consensus`；`util_crypto::internal_endpoint_token`/`tokens_equal`（唯一消费面是内部端点鉴权）与 util-crypto 的 `sha2` 依赖一并移除。
>   - **集群组建/选主语义变化（声明）**：`crates/cluster/src/node_sync.rs` 重写为节点自注册心跳——周期 upsert 本节点行（state=active、addr/心跳刷新）+ 失联清理（心跳超 `HEARTBEAT_STALE_AFTER_SECS=30s` 的 active 行置 gone，事务内两步，任意节点可执行共享 DB 单事实源）；`ADK_BOOTSTRAP_MEMBERS` 组建回路与解析函数删除（自注册取代组建，env 不再被读取）；`[cluster]` 配置段（seeds）从 config 删除（solo 拒绝规则随之作废；旧 toml 未知段被 serde 忽略，兼容存量）；`raft.db` 不再落盘（存量部署旧文件直接废弃，成员以共享 DB 为准）；`ADK_NODE_ID` 语义收缩为「数据目录隔离号」（缺省拒启防多节点同机互踩 node-uuid）；gossip 7946 端口不再监听，节点间只需业务端口互通。
>   - node_sync 测试重写（自注册幂等/换 addr 不换身份/失联清理只动 active 行，临时 SQLite 直验）。
> - **M3（legacy/unused 清零 + 蓝图终章）**：
>   - `crates/config` `HaSection`：`native_kernel_enabled`/`native_kernel_rollout_percent`/`assignment_ttl_secs`（P4 预告的 sticky 残留）三配置项物理删除（validate 下限/上限检查同步删除；`serve` 入口 `ensure_native_kernel_enabled` 硬校验移除——存量 toml 中的这些键被 serde 忽略可留可删）。
>   - `crates/agent` `NativeKernelConfig.enabled/rollout_percent/whitelist` 字段与 `NativeAdmissionGate` 的 enabled/rollout Atomic/白名单状态机删除——`use_native` 收敛为 `drain-pin || 终态发射未沉降（M-P1-1）|| 会话可解析`；`ADK_HA__NATIVE_KERNEL_WHITELIST` env 解析一并删除。
>   - 退役面测试删除/改写：`serve_refuses_explicit_native_kernel_disabled`、`native_kernel_explicit_disabled_assembly_*`、`p2_gc_finished_runs_is_noop_when_native_disabled` 整体删除（前提形态不复存在）；`config_defaults_*`/p1 灰度断言/drain-pin 开关切换断言改写为 P5 口径；route_test「准入未命中」形态改为唯一合法形态（会话行缺失）。
>   - unused 依赖清零：workspace 层 `admin-cli`/`admin-cli-core`/`inventory`/`sandbox-linux`/`sandbox-macos`/`sandbox-windows`/`server`/`time` 八项孤儿键移除；per-crate 层 http-api 的 `cluster`/`kv-redis`（P4 起 routing.rs 零引用）、util-crypto 的 `sha2`（internal_endpoint_token 随内部端点退役）等逐个 grep 核实后移除（不凭警告一刀切）。
>   - 文档终章同步：本节 P4「开关口径声明」P5 补记、§3 退役面表（chitchat/openraft 行）、设计文档 §1.2 crate 树与 §3.1/3.2/D4 退役注记、`docs/local-dev-deploy.md` §9（部署不再需要 7946 端口/raft 目录，bootstrap 流程=自注册）、CLAUDE.md cluster 门禁口径（六 crate → 五 crate）。
> - **回退口径（P5）**：纯代码退役，数据库 schema 零变更；紧急回退 = git revert/回滚部署 P4 版本二进制（旧二进制重开本地 raft.db 冷组建——`raft.db` 文件未删的节点才可；已删节点的成员以共享 DB 为准重新 bootstrap）。

**人日汇总**：P1（8–11d）+ P2（6–8d）+ P3（3–4d）+ P4（8–10d）+ P5（4–6d）= **29–39 人日**（其中 P0 垂直切片与论证已完成，P3 因切片已实证可压到下限）。若 P1 把 steer/approve 一并提前接入以直去全部 307，可在总工期上再重叠节省 2–3 天。

---

## 6. 数据迁移与 schema 安全（owner 现有会话与账号数据零破坏）

1. **业务表零迁移、零回填、零改名**：
   - `sessions`、`session_events`、`transcript` 数据表、`users`、`tenants`、`teams`、`projects` 等全部不动；`DbSessionService` 继续用 `app_name = tenant_id` 写事件。`DurableWorker` 的 `run.app_name` 与 `Runner.app_name` 都等于 `tenant_id` UUID 字符串，与现有身份约定（`crates/agent/src/identity.rs:7-18`）完全一致。
   - `wire` 协议与前端代码零改动，`PROTOCOL_VERSION` 不动（本分支无任何 `wire` 变更）。
2. **框架自有表用框架自带 `migrate()`，不写进 SeaORM 编号迁移链**：
   - 已核实 SeaORM `db-migration` 链**没有创建 `adk_runs` 表**（仅注释提及 `adk_runs`，如 `m20261206_000001_goals.rs:5`），业务审批窄表名是 `approval_pending`（`crates/db-entities/src/approval_pending.rs:15`），与框架 `adk_approval_pending` **表名不同、不冲突**。
   - 框架 `RunStore::migrate()` / `ApprovalStore::migrate()` / `ActionLedger::migrate()` 各自用 `CREATE TABLE IF NOT EXISTS` + 自己的迁移登记表：
     - run store：`_adk_run_migrations`（`adk-session/src/run_store.rs:41`）+ `adk_runs`；
     - approval store：`_adk_approval_migrations`（`adk-session/src/approval.rs:98`）+ `adk_approval_pending` / `adk_approval_decisions` / `adk_approval_requests` / `adk_approval_delegations`；
     - action ledger：`_adk_action_ledger_migrations`（`adk-session/src/sqlite_action_ledger.rs:43`）+ `adk_action_ledger`。
   - 全部是**纯增量建表**，PG 迁移有 advisory lock（`adk-session/src/run_store.rs:873`、`adk-session/src/approval.rs:664-668`），多节点并发启动迁移幂等安全。不要把它们复制成 `db-migration` 里的 SeaORM 迁移去抢建同名表。
3. **唯一自增表 `adk_native_steer_inbox`**（本切片跨节点 steer 用）：
   - DDL：`steer_id TEXT PRIMARY KEY, app_name TEXT NOT NULL, user_id TEXT NOT NULL, session_id TEXT NOT NULL, text TEXT NOT NULL, status TEXT NOT NULL, created_at_us BIGINT NOT NULL` + 索引 `(app_name, user_id, session_id, status)`（`native_kernel.rs` `STEER_DDL` / `STEER_INDEX_DDL`）。纯 `CREATE TABLE IF NOT EXISTS`，无 FK 指向业务表，不阻塞业务表 DDL，不碰已有行。
   - 落库位置与 run store 同库：solo 落现有 `adk-runs.db`（或业务 SQLite 文件若装配选同池），cluster 落共享 PG DSN。`steer` 表后续 P3 加固 `dispatched_at` 列时用 `ALTER TABLE ... ADD COLUMN`（`IF NOT EXISTS`）纯增量加列迁移。
4. **不动本机 `data/` 与任何现有库文件**：本切片全部测试只用 `%TEMP%/adk-native-kernel-<uuid>` 临时目录新建 `biz.db` 与 `native-runs.db` 并在测试后删除，绝不指向 `data/`、`adk-agent.db` 或 8080 实例。

---

## 7. 本切片交付文件与装配指南

### 7.1 文件清单

- `Cargo.toml`（workspace dependencies 增 `adk-server = { version = "3.1.0", default-features = false }`）、`Cargo.lock`（新增 8 个包：`adk-server` 3.1.0、`adk-artifact` 3.1.0、`axum-macros` 0.5.1、`chrono-tz` 0.10.4、`cron` 0.15.0、`phf` 0.12.1、`phf_shared` 0.12.1、`winnow` 0.6.26；`reqwest` 0.13.5 在 HEAD 锁文件已存在被复用）。
- `crates/agent/Cargo.toml`：`native-kernel = ["dep:adk-server"]`（`adk-server` optional + `features=["background"]`，`default-features=false` 继承 workspace）、`postgres = ["adk-session/postgres"]`；dev-deps 增 `adk-model`/`bus`/`kv-core`/`kv-memory`（仅测试用，不进 `agent` 正常依赖图——L2 内核不反向依赖 L3 `bus` crate）；`serde` 提升为常规依赖。
- `crates/agent/src/lib.rs`：`#[cfg(feature = "native-kernel")] pub mod native_kernel;`。
- `crates/agent/src/native_kernel.rs`：完整原生切片（`NativeKernelConfig` / `SessionFrameBus` / `NativeStores` / `SteerInboxStore` / `SliceRunStore` / `AttemptFenceHook` / `FencedSessionService` / `NativeModelProvider` / `ResolverModelProvider` / `NativeExecutor` / `NativeWorkerHooks` / `NativeWorker` / `NativeControlPlane`）。
- `crates/config/src/lib.rs`：`HaSection.native_kernel_enabled`（默认 `false`）。
- 测试：`crates/agent/tests/native_kernel_test.rs`（T1、T2、T3、T4、T9 steer、solo 单进程、默认关配置测试）、`crates/agent/tests/native_kernel_failover_test.rs`（T5a、T5b、T6、T6b、T7、T8）、`crates/agent/tests/native_kernel_harness/mod.rs`（共享离线夹具，非独立 target）。

### 7.2 Cargo 依赖与 feature 差异摘要（核 `cargo tree` 实测）

- 默认构建（不加 `native-kernel`）：`agent` 依赖树**零变化**（`adk-server` 是 optional），唯一变化是 `config` 多了一个 bool 字段。
- 开启 `agent/native-kernel` 后：
  - 直接新增 `adk-server`（`default-features=false, features=["background"]`），`background` 开启 `adk-core/cron`（`adk-server/Cargo.toml:94`）；`adk-core` 同时因 adk-server 声明开启 `auth-bridge`。
  - feature 统一使 `adk-runner` 额外开启 `artifacts`、`plugins`、`skills`（实测 `cargo tree -i adk-runner -e features`：`adk-runner feature "artifacts"` / `"plugins"` / `"skills"` ← `adk-server feature "background"`；`Cargo.lock` 中 `adk-runner` 依赖数组新增 `adk-artifact`、`adk-plugin`、`adk-skill`）。这解释了新增的 `adk-artifact` 包与 `adk-plugin` 依赖边（`adk-plugin` 3.1.0 包本身此前已被 `adk-skill` 拉进树，未新增包版本）。
  - `adk-agent` 开启 `skills` feature（`Cargo.lock` 中 `adk-agent` 依赖数组新增 `"adk-skill"`，纯内部引用边，未新增包版本）；`adk-telemetry` 默认特性 `genai-semconv` 被启用（`adk-telemetry-3.1.0/Cargo.toml` `default = ["genai-semconv"]`）。
  - 新增 `axum/macros`（带来 `axum-macros` 0.5.1）与 cron 调度依赖（`chrono-tz`、`cron`、`phf`/`phf_shared` 0.12、`winnow` 0.6 独立于工作区既有 `winnow` 0.7/0.14 并存）。
  - **所有这些 feature 扩散只在 `native-kernel` 开启时发生**；`cargo clippy --workspace --all-targets` 默认不启用它（CI 默认 job 完全不变），P1 灰度构建若要开启再显式开 `agent/native-kernel`（及 `agent/postgres`）。
  - agent 测试 dev-deps 新增 `adk-model`（同 3.1.0，已在 workspace）、`bus`/`kv-core`/`kv-memory`（path 依赖），不影响非测试二进制链接面。

### 7.3 生产桥接示例（P1 接线时直接用）

```rust,ignore
// 在 server-core（L3，可同时依赖 bus 与 agent）实现：
struct BusFrameBridge(bus::EventBus);
impl agent::native_kernel::SessionFrameBus for BusFrameBridge {
    fn publish_frame<'a>(&'a self, sid: Uuid, ev: wire::SseEvent)
        -> futures::future::BoxFuture<'a, util::AppResult<()>> {
        Box::pin(async move { self.0.publish_session_event(sid, ev).await })
    }
    fn subscribe_session<'a>(&'a self, sid: Uuid)
        -> futures::future::BoxFuture<'a, util::AppResult<tokio::sync::mpsc::Receiver<wire::SseEvent>>> {
        Box::pin(async move { self.0.subscribe_session(sid).await })
    }
}
// stores = NativeStores::connect_postgres(&pg_dsn).await?;  // 或 from_sqlite_pool
// slice = Arc::new(SliceRunStore::new(stores.inner_runs.clone()));
// exec = Arc::new(NativeExecutor::new(kcfg, deps, Arc::new(ResolverModelProvider{...}), stores.clone(), slice, bus_bridge));
// worker = NativeWorker::spawn(&exec);  // 内部 DurableWorker 已挂 with_workflows + with_hooks + retain_finished(None)
```

---

## 8. 测试覆盖与实测结果对照（T1–T8 + 扩展）

| 编号 | 测试函数（文件） | 验证点 | 本切片实测 |
|---|---|---|---|
| T1 | `t1_cross_node_sse_realtime_full_deltas_and_single_terminal`（`native_kernel_test.rs`） | A worker 执行，B 用独立 `EventBus` 实例仅订阅共享 broker；收到 `RunStarted`、多帧 `TextDelta`（拼回完整正文）、唯一终态 `RunFinished`；不直连 A 本机 SSE、无 307 | PASS |
| T2 | `t2_cross_node_run_status_from_store_not_local_registry` | A 工具执行 800ms 窗口内，B（无 RunRegistry）查到 `running:true`、业务 `run_id` 与 durable `run_id` 均正确、`state=Running`；完成后 B 查到 `running:false` | PASS |
| T3 | `t3_cross_node_cancel_via_request_cancel_to_cancelled` | B 控制面无 `local_heartbeat` 加速，纯 `request_cancel` → A 框架 worker 心跳（300ms 周期）读旗标协作停流 → 收口 `Cancelled`、`cancel_requested=true`、租约释放；耗时远小于不取消的 12s；SSE 恰 1 帧 `RunInterrupted`、0 帧 `RunFinished`/`RunError` | PASS |
| T4 | `t4_approval_park_sql_store_decide_on_other_node_wake_no_reexecute` | `Waiting` + `AwaitingApproval` checkpoint、租约释放、`attempt=1`；`SqliteApprovalStore` pending 在册；A worker 关闭后 B `approve`（`ApprovalStore::decide` + `wake`）由全新节点 C worker 认领恢复；`attempt` 仍 1、`Completed` 收尾、`prep_step` 与 `danger_step` 各恰执行 1 次、模型上下文完整 | PASS |
| T5 | `t5a_two_workers_concurrency_key_no_double_execution`、`t5b_crash_worker_takeover_single_user_row_old_epoch_fenced_no_orphan_heartbeat`（`native_kernel_failover_test.rs`） | 双 worker 抢同会话 `concurrency_key` 不双执行、`Reject` 拒重；A 崩溃 abort 后无孤儿心跳、B 过期租约接管 `attempt=2`；旧 epoch 心跳/checkpoint/finish/会话 append 全部 `stale_epoch` 被拒；会话 user 事件与 transcript user 行均恰 1 条；模型见完整上下文 | PASS |
| T6 | `t6_non_retryable_llm_400_single_attempt_failed_terminal_not_overwritten`（附 `t6b_retryable_429_requeues_and_recovers_on_second_attempt` 对照） | LLM 400（`max_attempts=3` 下）`attempt=1` 不重试、终态 `Failed` 不被二次 `finish` 覆盖、`RunError` 唯一、模型只调 1 次；429 对照能重排到 `attempt=2` 成功 | PASS |
| T7 | `t7_retain_finished_none_preserves_other_queue_and_old_finished_rows` | `with_retain_finished(None)` 下，相邻队列完成行和本队列超 24h 的完成行（`updated_at_us` 回拨 2 天）均不被 worker 清除 | PASS |
| T8 | `t8_multi_tenant_app_name_same_queue_no_miss_no_cross_tenant_leak` | 双租户 `app_name=tenant_uuid` 在同队列由两 worker 混领全部 Completed、各 session `app_name` 不变、各模型只见本租户输入（交叉检查无对方 secret prompt）、各会话落各自模型回复 | PASS |
| 扩展 T9 | `t9_cross_node_steer_via_shared_inbox_runner_steer_safe_point` | B 发 steer（B 无本地 Runner）→ A 下一安全点模型请求含 steer 内容、`SteerAccepted` SSE 经共享 bus 到 B、会话恰 1 条 `SteeringMarker` user 事件 | PASS |
| 扩展 solo | `solo_single_process_sqlite_same_kernel_end_to_end` | 单进程单 SQLite 池 worker 与控制面共用同一 `SliceRunStore`/bus 跑通并优雅 shutdown | PASS |
| 扩展开关 | `config_switch_defaults_off_and_retain_finished_none` | `[ha]` 默认 `native_kernel_enabled=false`、默认 queue=`attended-native`、`retain_finished=None`（框架默认为 Some） | PASS |

---

## 9. 未覆盖项与诚实风险清单

1. **真 Redis pubsub / PostgreSQL 跨进程验证未在本机执行（环境纪律限制）**：本机禁起 Redis/Docker/WSL/系统服务，切片用共享 `MemoryPubSub` 模拟 pubsub broker、用多池同一 SQLite 文件模拟多节点共享存储。PG 特有的 `SELECT ... FOR UPDATE SKIP LOCKED` 并发 claim、PG advisory lock 并发 enqueue、PG `DELETE ... RETURNING` 并发消费审批决定、Redis 网络抖动下的重订与丢帧行为，需按 P1 验收在 WSL 3 节点集群真验。SQL `ApprovalStore` 的 SQLite 与 PG 实现来自框架同一宏（`adk-session/src/approval.rs:271-619`）且框架自带 conformance 套件（`adk-core/src/conformance/approval_store.rs`），风险相对可控，但不能把「SQLite 测过」写成「PG 多进程已实测」。
2. **HTTP 路由与 `sse_routing_mw` 未在本切片接线**：控制面方法已实测，但 `http-api` 的 `run_status`/`run_stream`/`run`/`cancel` handler 与 `ClusterRouter` 尚未改（刻意保护现有生产路径与既有测试）。P1 接线的风险点：`http-api` 测试里多处 `AppState::minimal_state` 与 `ClusterRouter` 字面量需同步；`run_stream` 对原生会话的 `runId` 过滤（当前 `async_stream_sse` 不按 `run_id` 过滤总线帧，只转发该 session 全部帧——单会话串行下可接受，若同会话切链混跑旧帧可能串入，靠 §5 灰度按会话钉住避免）。
3. **框架 EXHAUST 静默判死边界**：`claim` 对过期 `Running` 且 `attempt >= max_attempts` 的行做 EXHAUST 置 `Failed` 后跳过（本仓 `attended_recovery.rs:24-30` 已详述该框架行为，`session/run_store.rs:564` `EXHAUST` SQL）。原生 worker 若某 run 反复崩溃烧满 `max_attempts`，被别的 worker 在 `claim` 里 EXHAUST 掉时**不会调我们本次 attempt 的 `on_finish`**（根本没起 attempt）→ 用户可能收不到终态帧（旧代码用 `sweep_exhausted` 补偿）。P1 最小加固：在 `NativeWorker` 旁加一个**轻量只读监听/低峰补偿钩子**（或包装 `SliceRunStore::claim` 拦截 EXHAUST 前状态——更干净的做法是 `SliceRunStore` 装饰器无法直接拦 `claim` 内部 SQL，需周期 `list` Failed 且 `error` 含 EXHAUST 前缀的行补一次幂等终态帧，或直接在生产把 `max_attempts` 配得足够覆盖 crash 次数并用一个幂等 transcript 终态存在检查做补偿 sweep）。这是 P1 上线前必须补齐的已知点（切片默认 `max_attempts=3`，T5 只测 2 attempts 未触发 EXHAUST）。
4. **模型 `LlmAgent` 装配缓存对工具集动态变化的粒度**：切片 `AgentCacheKey` 含 `tenant_id + team_id + model_id + model_name + thinking + tool_name + skill_chars`；若同一团队工具集的**工具清单内容**变了但 `toolset.name()` 和 `skill_prompt_chars` 恰好没变，缓存可能命中旧 `LlmAgent`（`LlmAgent` 内部持 `tools` Toolset 引用——本仓 `ToolRegistry`/`GatedToolset` 若是 `Arc` 不可变快照，旧缓存不会反映新 MCP 工具上线）。P1 生产装配需把 `TeamToolsetSource` 的工具集版本/代数（若 source 有版本号或缓存 epoch，参考 `bus::publish_toolset_invalidation` 工具集失效广播 `crates/bus/src/lib.rs:164`）纳入缓存 key，或监听工具集失效通知清空 `agent_cache`（`DashMap::clear()` 一行即可，不影响正确性因为下次 claim 重建）。
5. **跨节点 steer 的崩溃领取窗口（§5 P3 已列）**：切片桥用 `pending→dispatched` 原子 UPDATE 抢占，单 attempt 单桥接任务下不会重复拉；但若执行节点在标记 `dispatched` 后、调 `Runner::steer` 完成前崩溃，该行会卡在 `dispatched` 不被重投（不会重复执行，但会少投一次）。P3 需加 `dispatched_at` 超时回收 + 会话 `SteeringMarker` 去重核对，或对未投递项以 `SteerOutcome::Returned` 语义显式通知客户端重发。
6. **附件恢复与压缩/board parity 未在切片完全展开**：切片 `run_attempt` 暂未接 `precompact`、七桶 breakdown 测量、board digest drain 与附件归一化（`attachments` 在恢复 JSON 中为空，`durable.rs:527` 既有局限），已在 §5 P1 列为上线必补差并给出 `service.rs` 对应行号，未隐藏差异。测试全部用文本与工具/审批脚本覆盖核心多节点状态机。
7. **审批 REST 卡片桥与前端「回填后如何恢复流」交互未做前端联调**（**P2 已闭环**：见 §5「P2 落地记录」B —— 前端真实链为 `approval_requested` 帧 + `GET /approvals` 窄表卡 → `POST /approve` → 空文本 `POST /run` 挂回，native 已全覆盖且 wire/前端零改动；以下为切片期原文）：本切片 T4 直接测 `control.approve` + bus 订阅跨 park/恢复全过程（订阅者全程不断开 bus，能先后收到 park 的 Held `RunInterrupted` 与恢复后的 `RunFinished`）。而生产前端在收到 Held `RunInterrupted` 后按既有协议关流，审批批准后如何重挂流/发请求必须按 §5 P2 方案核实兼容（不能未经核对就断言前端零改动端到端已通）。wire 协议本身不需要新增变体或 bump 版本。
8. **`WorkerHandle::abort()` 与优雅停机差异**：切片 T4 在 park 后 abort A（park 不占租约故安全）、T5b 用 abort 模拟崩溃。生产中 `NativeWorker::shutdown(self).await` 走框架优雅停机（`worker.rs:2007-2010`：停止认领、等在途 attempt 写完 outcome 再退出），正在执行中的 run 若 `run_timeout` 为 None 会一直跑到自然结束才停机——集群滚动发布 P1 须配 `run_timeout`（例如 5–10 分钟）或发布前先 drain 超时强制取消/放弃租约，否则滚动重启会被超长 run 卡住。本切片 `NativeKernelConfig::worker_config` 未设 `run_timeout`（`DurableWorkerConfig` 默认 `None`，`worker.rs:349`），P1 建议把 `run_timeout` 做成配置项默认 `Some(Duration::from_secs(600))`。

---

## 10. 自建产物域 → 框架 adk_artifact::ArtifactService 适配（item 150，2026-12-27）

**范围红线**：`crates/artifact` 既有出站域 API/行为/测试零变化；`server-core` 装配仅**新增**注入点（`DomainServices.adk_artifacts`，attachments feature 门控）；wire/前端/schema 零改动；无 HTTP 路由暴露框架接口——纯库层适配 + 测试。适配桥委托与既有 `DomainServices.artifacts` **同一** `artifact::ArtifactService` 实例（同库同存储）。

### 10.1 键映射（框架三元组 → 我方存储身份）

| 框架参数 | 我方落点 | 校验 |
|---|---|---|
| `app_name` | `attachments.tenant_id` | 须为 UUID（非法 → InvalidInput `artifact.invalid_identifier`） |
| `user_id` | `attachments.owner_user_id` | 同上 |
| `session_id` | `attachments.session_id` | 须为 UUID；保留段 `"user"` 全量拒绝（`artifact.reserved_session_id`，与框架同码同文案） |
| `file_name` 带 `user:` 前缀 | 用户级作用域 → `session_id = NULL` 行 | 恰好复用出站域「会话归属解除」空档语义 |
| `file_name` | 对象 key `uploads/{tenant}/{user}/{attachmentId}/{名}` 末段 | 框架名校验（空/路径分隔/`..`，同框架规则同码）→ `user:` 后裸名 → `sanitize_filename` → ASCII 小写（与 `storage::normalize_key` 同形） |

逻辑名身份与物理 key 同形 ⇒ `Report.TXT` 与 `report.txt` 在适配层是同一产物的两个版本（我方身份口径的映射收敛；框架按原名分身）。校验序与 `InMemoryArtifactService` 一致：文件名 → 保留会话段 → 三元组 UUID 形（三元组全量校验，`user:` 名亦不豁免会话参数）。

### 10.2 版本语义

每次保存 = 一条新 attachments 行 + 一个新对象（**行即不可变版本**）。版本号 = 同 (tenant, user, 作用域, 逻辑名) 行集按 `(created_at, id)` 升序的 1 基**秩**：

- 不带版本保存 → 追加下一秩；实例内 `save_lock` 互斥使「并发保存各得其一版」契约成立（模块化单体 = 单进程单装配实例；跨进程并发不在契约面——适配桥无路由暴露，不构成该场景）。
- 已存在版本 → `ErrorCategory::Conflict`（`artifact.version_exists`，与框架同码）。
- **已知取舍一（空洞版本）**：带 `v > 行数+1` 的保存 → InvalidInput `artifact.version_gap`；非正版本号（`v <= 0`）同码拒绝（秩从 1 起；参考实现对 `Some(0)` 的物化是未文档化边角，不复刻）。框架参考实现允许跳版物化；共享表无版本元数据列（schema 零改动红线）下秩语义不可表示中间占位。
- **已知取舍二（序号压缩）**：删除中间版本后，剩余行秩重排（原 v3 顶到秩 2）；框架保号（`[3,1]`）vs 适配器 `[2,1]`。内容等价处有测试锁定（`delete_version_semantics_and_rank_compression`）。
- `versions()` 返回**降序**（新→旧）：trait 文档写 ascending，但 InMemory/File 两个参考实现行为均降序——适配层从实现。
- 删不存在版本 → Ok 幂等（与两参考实现一致）。

### 10.3 权限映射（框架 trait 无权限概念——适配层安全核心）

- **读/列/删全部行查询恒以 `(tenant_id = app_name, owner_user_id = user_id)` 双过滤**——行集永不出寻址身份的作用域：跨用户/跨租户访问按 NotFound/空集收敛（与框架 not_found 口径一致，不泄漏存在性）。
- `load` 复用出站域 `read()`：属主校验 + sha256 digest 兜底（防御纵深，行集已过滤故属主校验恒过）。
- `user:` 作用域 = session NULL 行；list 合并「会话行 ∪ 用户级行」并按框架口径以 `user:` 前缀回显。
- 写面身份存在性由 FK 兜底：`owner_user_id` FK→users、`session_id` FK→sessions（不存在的会话 id 落库即败 → Internal）。
- 实例内保存互斥（见 10.2）。

### 10.4 Part 载荷映射与 mime 口径

- `Text` → UTF-8 字节；`InlineData` → 内联字节；`FileData` 与控制面六变体（Thinking/FunctionCall/FunctionResponse/ServerToolCall/ServerToolResponse/EmbeddedResource）→ InvalidInput `artifact.unsupported_part`。归因口径（评审 R1 修正）：与框架 GCS 后端**真正同款**的只是控制面六变体的拒绝（`gcs.rs` plan_upload 同样 invalid_input）；GCS 对 `FileData` 实为**存 URI 引用**（空体 + mime 落对象 metadata，仅空 URI 拒）且载入可重建 FileData/Text 身份——我方无 metadata 列、载入恒重建 InlineData，收 FileData 会产 0 字节哑产物，故 FileData 的拒绝是我方**内容库口径的额外收紧**，非同款照搬（`adk_adapter.rs` 模块文档同句归因随下次触码批次同步——本批 docs-only 红线不改 .rs）。
- 载入重建 `Part::InlineData { mime_type: 行 mime, data }`——字节内容往返保真，Part 变体不保留（框架 file 后端以 JSON 整存 Part、GCS 后端存原始字节，我方取 GCS 形态）。mime 我方 sniff 口径（magic bytes；文本兜底 octet-stream）。
- 20MB 上限适配层前置判定 → InvalidInput `artifact.payload_too_large`（`store()` 自带 ObjectStore 超限出口不被触达）。

### 10.5 共表语义与装配注入

- **共表**：适配器与出站附件共用 attachments 表（schema 零改动）。HTTP 上传行出现在适配层 list/list_user 视图（session NULL 行以 `user:` 前缀投影），适配层落的行对出站域 `/api/files/{id}` 读路径可见——同一用户产物库的两个入口，非隔离命名空间。`delete_user`（主体擦除）按行集全集执行，含出站入口行。
- **装配**：`DomainServices.adk_artifacts: Option<Arc<dyn adk_artifact::ArtifactService>>`（`#[cfg(feature = "attachments")]`），`build_domain_services` 内由同一 artifacts 实例构造 `AdkArtifactAdapter` 注入；结构体 literal 单点（lib.rs:744 段）同步。`server-core` 的 `attachments` feature 增 `dep:adk-artifact`；`crates/artifact` 增 `adk-artifact`/`adk-core`（trait 签名必需）/`async-trait`（均为依赖树既有件，根 `[workspace.dependencies]` 注册 `adk-artifact = "3.1.0"`，锁内同版零新增包）。

### 10.6 测试对照（离线；SQLite 临时文件 + local 对象存储，`adk_adapter_test.rs` 9 例 + server-core 注入点 1 例）

| 测试函数 | 验证点 |
|---|---|
| `save_load_roundtrip_versions_and_conflict_match_inmemory` | save→load 往返（字节保真）、版本号从 1 追加、显式重写 Conflict（类别+码一致）、versions 降序 [2,1]、缺失名/越界版本/缺失 versions not_found——与 InMemory 参照逐步对拍 |
| `list_session_filter_and_user_scope_shared_match_inmemory` | list 会话过滤 ∪ 用户级合并、`user:` 前缀回显、`user:` 跨会话可读、保留会话段拒绝——双侧对拍 |
| `cross_user_and_cross_tenant_isolation` | 跨用户 load/versions not_found、list 空集、delete 幂等零副作用、跨租户 not_found |
| `oversize_and_non_content_parts_rejected` | >20MB / FileData / FunctionCall → InvalidInput，被拒零残留 |
| `explicit_gap_version_rejected_next_appendable` | 空洞版本 `artifact.version_gap` 拒绝、下一秩可追加 |
| `concurrent_saves_get_distinct_versions` | 5 并发保存版本互异连续 {1..5}、versions [5,4,3,2,1] |
| `delete_version_semantics_and_rank_compression` | 删指定版本、序号压缩取舍（适配器 [2,1] vs 参照保号 [3,1] 对照锁定）、幂等删、全删收口 |
| `list_user_delete_user_subject_face` | 主体导出含出站入口行（共表）、排序 (session,name,version)、擦除计数与收口 |
| `health_check_and_invalid_identifiers` | 健康探针、穿越/空名（同码双侧）、非 UUID 三元组 InvalidInput、保留会话段 save |
| `adk_artifact_bridge_injected_and_callable`（server-core lib） | 装配注入点 Some、dyn trait health_check 可调、既有 artifacts 面不受影响；独立 ADK_DATA_DIR 避让 adk-runs.db 双池锁 |

### 10.7 遗留与风险

1. **秩语义两取舍**（10.2）在框架重度依赖跳版/保号的消费方出现前需回看——当前框架生态（ScopedArtifacts）恒 `version: None`，不受影响。
2. **多实例并发**：版本号分配的互斥是实例内的；未来若适配桥被多处装配或暴露为路由，需把版本分配收敛到共享存储层（CAS/唯一索引）。
3. **共表投影**：出站行与适配行无标记位区分（schema 零改动约束）——`list_user`/`delete_user` 的全集语义是特性而非缺陷，但消费方需知晓擦除覆盖出站附件。
4. **versions() 文档/实现分歧**（trait 文档 ascending vs 参考实现降序）已按实现对齐；框架若未来改实现文档化口径，适配层需跟随。
5. **delete 未参与 `save_lock` 的秩错位窄窗口**（评审 R2 备忘）：save 持锁判秩而 `delete`/`delete_user` 不持锁——同产物并发保存+删除交叠时，`SaveResponse` 回报的版本号可能事后与实际秩差一（版本行仍不可变、无数据损坏；出站域入口本就不经该锁）；未来接线生产消费方时 delete 侧同锁，或随第 2 条一并收敛存储层 CAS。
6. **会话 purge 的 `user:` 作用域迁移语义**（评审 R3 备忘）：会话行删除时 `attachments.session_id` 走 FK ON DELETE SET NULL——该会话名下适配器落的行**静默迁入用户级作用域**（list/list_user 视角变为 `user:` 前缀、跨会话可见；owner 过滤不变仍仅属主可见），与出站域「会话删除后附件仍归用户」（设计 §2.2）同源；框架参考实现无此迁移概念（按会话目录隔离），消费方需知悉 purge 后产物归属视角变化。
