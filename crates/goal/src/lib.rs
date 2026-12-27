//! goal 无人值守域 crate（二期 goal P1）：goals 表唯一事实源的五态 CASE 状态机、
//! worker claim 循环与生命周期编排。
//!
//! - [`status`]：五态整数码（1=active 2=paused 3=blocked 4=budget_limited 5=complete）
//!   与记账状态集合——仅 complete 是「可被新目标覆盖」的终态，预算优先于暂停/阻塞；
//! - [`store`]：GoalStore 全裸 SQL 直连 db-core 写池，行直接产出 wire
//!   `GoalSnapshot`（goals 表唯一事实源，前端重进经 GET 回读）；
//!   GoalEventSink 为状态推送出口 trait（装配层以 bus 实现，goal 域不依赖 bus）；
//! - [`worker`]：claim 循环壳（三态恢复判定/心跳停笔/shutdown 协作），
//!   业务分派经 RunOutcomeSink 注入；无人值守轮事件 SSE 转发经
//!   RunEventForwarder 注入（登记项 5，None = 不转发兼容默认）；
//! - [`accounting`]：两段式幂等记账状态机（peek → 写库 → commit 基线拦截重放）；
//! - [`lifecycle`]：goal 生命周期编排门面（start_goal/resume_goal/enqueue_round
//!   入口 + RunOutcomeSink 业务分派：单轮预算取窄/连击置 blocked/续跑判定）。
//!
//! feature：`postgres = ["adk-session/postgres"]`——postgres run store 由 cluster
//! 链透传开启，默认面零泄漏（solo 依赖图不含 sqlx-postgres）。

pub mod accounting;
pub mod lifecycle;
pub mod run_store_factory;
/// scheduler 触发层（原 scheduler crate，item 160 期 4 并入）：ScheduleStore
/// 驱动循环 due→plan→enqueue——消费侧本就归 goal 域 worker。
pub mod scheduler;
pub mod status;
pub mod store;
pub mod worker;

pub use accounting::RoundUsage;
pub use lifecycle::{GoalLifecycle, continuation_prompt, round_budget};
pub use status::{AccountingMode, GoalStatus};
pub use store::{GoalEventSink, GoalStore};
pub use worker::{
    FactoryRunnerProvider, GoalWorker, GoalWorkerConfig, RunActivityHook, RunContext, RunEnd,
    RunEventForwarder, RunIdentity, RunOutcomeSink, RunnerProvider,
};
