# scheduler P2 触发层实现计划（ScheduleStore 驱动循环 + 管理面）

> 日期：2026-12-06
> 分工：本会话（触发层先行；消费侧与 goal 同批接 worker——主控 Task 6 产品化后）
> 依据：best-practices §12.3（ScheduleStore 触发层定稿：apalis 否决/CronTrigger 仅限维护任务）+ 主控评审裁定（触发层不依赖 spike；`adk-core` 补 `features=["cron"]` 登记归本层）
> 基线：feat/p0-best-practices 分支 + feat/goal-p1 的 Task 1 产物（adk-session sqlite feature / GoalSection 分区形态对齐）

## 0. 范围

- **做**：ScheduleStore 装配（SqliteScheduleStore，独立文件 `adk-runs.db` 沿用 Task 5 双池裁决）、驱动循环（interval → due → plan_fires → enqueue → advance CAS）、管理面 REST（GET/POST/PATCH/DELETE `/api/schedules` + 权限码）、`SchedulerSection` 配置、solo/cluster 双形态
- **不做（消费侧，goal 同批）**：worker 消费 enqueue 的 run（主控 Task 6 产物复用）；SSE scheduler 触发事件（deviations）；CronTrigger 进程内维护任务（V1 singleton 已有，不合并）

## 1. 零迁移确认

ScheduleStore 持久化 = adk-session 自带 `adk_schedules` 表（schedule.rs:28-37 建表 + due 索引 + `_adk_schedule_migrations` 注册表，构造器 `migrate()` 自理）——**框架表零迁移零实体**（我们的自建面只有驱动循环与管理面）。

## 2. config（SchedulerSection）

对齐 GoalSection 风格（feat/goal-p1 Task 1）：

```rust
pub struct SchedulerSection {
    pub enabled: bool,           // 默认 false（总开关：false 零装配）
    pub queue: String,           // enqueue 队列名（默认 "tasks"——主控裁定中性名，goal/scheduler 共享 worker）
    pub poll_interval_ms: u64,   // 驱动循环空闲轮询（默认 1000）
    pub catch_up_limit: u32,     // MissedFirePolicy::CatchUp 上限（默认 3）
}
```

`adk-core` 根声明补 `features=["cron"]`（主控已裁定归本层范围；不开则 `schedule.cron_unavailable` 运行时报错）。

## 3. 驱动循环（crates/scheduler/src/driver.rs）

```text
loop select shutdown.cancelled() → break
  let due = store.due(now).await                       // 到期且未暂停
  for s in due:
    for fire in plan_fires(&s.spec, s.last_fired_at, now)?  // 错过策略 Skip(grace)/CatchUp(n)/FireOnce
      let run = s.run_for(fire)                        // NewRun 模板：queue/input/idempotency_key=fire key
      runs_store.enqueue(run).await                    // durable 队列 "tasks"（goal worker 通用消费，input 自描述路由）
    store.advance(&s.id, s.revision, now).await        // revision CAS（多副本安全）
  sleep(poll_interval) | shutdown 竞
```

- **单实例 vs 集群**：solo 直接跑；cluster 挂 Raft Leader 位（Leader 仅省轮询——advance 的 revision CAS 使正确性不依赖 Leader，主控裁定沿用）
- **决策点（评审）**：enqueue 队列名——独立 `"scheduler"` 队列（worker 需扩 claim 多队列）vs 复用 goal 队列（worker 通用消费，input 携带类型）。**倾向复用 `"goal"` 队列**（worker 通用、input 自描述，少改 Task 6 产物），请裁定
- 崩溃安全：advance CAS 未过=下一轮重新 due（幂等键防重复 enqueue）；驱动循环崩溃无状态丢失（状态全在 store）

## 4. 管理面 REST（crates/http-api/src/routes/schedules.rs）

- `GET /api/schedules`（列表 + 分页）/ `GET /api/schedules/{id}`
- `POST /api/schedules`（upsert：spec/spec 类型 cron 或 interval/missed_policy/paused/目标会话与文本模板）
- `PATCH /api/schedules/{id}`（改 spec/paused——upsert 语义）
- `DELETE /api/schedules/{id}`
- 权限码：`schedule:manage`（新码，登记迁移种子——perm_items）
- 校验：spec 合法性（cron 表达式/interval 下限防秒级轰炸）、目标会话归属（同用户校验平移惯例）

## 5. 测试计划

| 批 | 用例 |
|---|---|
| T1 装配 | SqliteScheduleStore 构造 + migrate + upsert/due/advance 往返（adk-session trait 冒烟） |
| T2 驱动 | interval 到期触发一次 enqueue（幂等键查重）/ CatchUp 补跑上限 / Skip grace / paused 不触发 / advance CAS 并发（双驱动模拟无重复 enqueue）/ shutdown 即时退出 |
| T3 管理面 | CRUD 四端点 + 权限码门控 + spec 校验拒绝（非法 cron/秒级 interval） |
| T5 集成 | 触发 → enqueue 后 goal worker（主控 Task 6 产物合入后）消费端到端 |

## 6. 预估与依赖

- 触发层：驱动循环约 200-300 行 + 管理面 300 行 + 测试，2 个工作日等效量
- 依赖：feat/goal-p1 Task 1 的 config 形态与 adk-session sqlite feature（已落）；消费侧等主控 Task 6
- **decide wake 钩子挂起说明**：钩子需 `wake(run_id)` 的 run_id 契约（enqueue 的 NewRun.id 是否 = 业务 run_id）——该契约由 goal Task 7（enqueue 编排）定稿；待 Task 6/7 落 feat/goal-p1 后我 rebase 承接（不阻塞 scheduler）

## 7. 评审裁定补记（2026-12-06 主控）

- 队列名裁定：**中性 "tasks"**（goal/scheduler 共享同一 worker——§12.3 既定"执行队列与 goal 共享"；"goal" 名会误导；Task 6 worker claim 队列名主控侧同步对齐为一行常量改动）
- NewRun.id 契约预告（Task 7 定稿）：倾向**独立 durable run id（uuid）**，业务 run_id 映射存 checkpoint/metadata——避免业务重试语义与 durable 恢复语义纠缠；decide wake 钩子按定稿契约接线（本计划范围外）
