//! goal 无人值守域 crate（二期 goal P1）：goals 表唯一事实源的五态 CASE 状态机、
//! 后续任务承接的 worker 循环与生命周期编排挂点。
//!
//! - [`status`]：五态整数码（1=active 2=paused 3=blocked 4=budget_limited 5=complete）
//!   与记账状态集合——仅 complete 是「可被新目标覆盖」的终态，预算优先于暂停/阻塞；
//! - [`store`]：GoalStore 全裸 SQL 直连 db-core 写池，行直接产出 wire
//!   `GoalSnapshot`（goals 表唯一事实源，前端重进经 GET 回读）；
//!   GoalEventSink 为状态推送出口 trait（装配层以 bus 实现，goal 域不依赖 bus）。
//!
//! feature：`postgres = ["adk-session/postgres"]`——postgres run store 由 cluster
//! 链透传开启，默认面零泄漏（solo 依赖图不含 sqlx-postgres）。

pub mod run_store_factory;
pub mod status;
pub mod store;
pub mod worker;

pub use status::{AccountingMode, GoalStatus};
pub use store::{GoalEventSink, GoalStore};
pub use worker::{GoalWorker, GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink};
