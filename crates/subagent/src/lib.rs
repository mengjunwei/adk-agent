//! 子代理域（二期 subagent P3）：父代理以后台子代理树委托长任务
//! （best-practices §12.4；D9 拍板独立子会话模型）。
//!
//! ============ 存储裁定（SubagentRecord 不建全量表——from_runs 派生形态） ============
//!
//! | 数据 | 落点 | 依据 |
//! |---|---|---|
//! | 子 run 本体（首轮 + 全部 follow-up） | `adk_runs`（既有 DurableRunStore，共享队列 tasks） | 复用 claim 循环/心跳/三态恢复/审批停靠/预算 narrowed 全套；子会话 `session_id=subagent-{id}` 隔离；锁定源码模块头注（"one or more durable runs … its first run's input carries a SubagentLaunch"） |
//! | launch 身份面 | 业务库新表 `subagent_launches`（Task 1 迁移） | `list(scope)` 需按父会话列子代理——`RunFilter` 只有 queue/states/app/user/session/concurrency（run_store.rs:655-670），无 input 检索；UNIQUE(start_key) 承载 start 幂等（重放返回既有记录） |
//! | SubagentRecord（状态/result/budget/runs 计数） | 不落表——get/list 时 `from_runs(launch, runs)` 现算 | 锁定源码 subagent.rs 唯一构造路径即派生形态；无第二份可漂移状态；runs 经 `RunFilter.session_id("subagent-{id}")` 取（oldest first） |
//!
//! `subagent_launches` 表**无状态列、无 result 列、无租约列**——派生面禁止入库
//! （评审红线）；执行权归 `adk_runs` lease（D9 双租约划界）。
//!
//! ============ 分域边界（与 board / scheduler / goal 的不复制双写） ============
//!
//! | 通道 | 归属 | 本计划约束 |
//! |---|---|---|
//! | 父↔子树内通信（send/notice 回报） | `SubagentHost.send` 二分 + notice 投递器（subagent 域内） | Steered（活跃注册桥）→ Queued（enqueue follow-up）；**禁止**写 board / pending_injections 通道 |
//! | 跨会话用户消息板 | board 域（P4 已交付） | 零改动零调用；D9 拍板"board 严格分域" |
//! | 执行底座 | goal worker claim 循环（共享队列 tasks） | subagent 域**零 worker 新建**；子 run/notice run 与 goal 轮同队列同 worker；goal 域改动收敛为 RunActivityHook 钩子三处（Task 3） |
//! | 定时触发 | scheduler 域（P2 已交付） | 无交集；孤儿 sweeper 是 subagent 域自有装配任务，不挂 scheduler store |
//!
//! 模块布局：store.rs（launches 登记存储，T1）→ host.rs（PlatformSubagentHost
//! 五方法 + Steered 桥 + 事件 sink 口，T2）→ notice.rs（notice 投递链，T3）
//! → fork.rs（父会话前缀物理复制引擎，fork 计划 T2）→ blocking.rs（item 338
//! blocking 派发等待臂 + notice 抑制登记簿）。
pub mod blocking;
pub mod fork;
pub mod host;
pub mod notice;
pub mod store;

pub use blocking::{BlockWaitRegistry, BlockingConfig, WaitOutcome, wait_child_terminal};
pub use fork::{ForkCopyStats, copy_parent_prefix};
pub use host::{
    PlatformSubagentHost, SessionSteerer, SteerAttempt, SteerRegistry, SubagentEventSink,
};
pub use notice::{SubagentActivityHook, SubagentOutcomeSink};
pub use store::{LaunchRow, LaunchStore, launch_to_row, row_to_launch};
