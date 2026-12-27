//! scheduler 触发层（二期 P2，best-practices §12.3）：ScheduleStore 驱动循环。
//!
//! 每轮：`due(now)` 取到期未暂停的 schedule → `plan_fires`（错过策略 Skip/FireOnce/
//! CatchUp(n)）→ 逐 fire 经 `Schedule::run_for(fire)` 构造 NewRun（幂等键
//! `schedule:{id}:{RFC3339}` 防重复）→ `DurableRunStore::enqueue`（队列名中性
//! "tasks"，goal worker 通用消费，input 自描述路由）→ `advance(revision CAS)`
//! 推进 next_fire_at（多副本安全，正确性不依赖 Leader——Leader 仅省轮询）。
//!
//! 崩溃安全：状态全在 store（advance 未过=下一轮重新 due，幂等键防重复 enqueue）；
//! 驱动循环自身无状态，崩溃重启零丢失。
//!
//! 消费侧归 goal 域 worker（主控 Task 6 产物）：worker claim "tasks" 队列通用消费。
pub mod driver;

pub use driver::{SchedulerDriver, SchedulerDriverConfig};
