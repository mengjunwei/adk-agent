//! run 工作区钩子（item229 P1 worktree 基座）：native run_attempt 装配段/收尾段的
//! worktree acquire/finish 接线契约。
//!
//! 实现方在 server-core（workspace glue：acquire 三态 + finish 七步 + 在飞计数，
//! 全部 git IO 经 spawn_blocking）；agent 内核只定义契约——workspace crate 是 L2.5
//! 域，依赖只能向下，agent（L2）不直接依赖它。恒启用无开关（设计 §8.1）：钩子
//! 缺席（None）= 测试形态/未装配直通（零行为，工具面回落固定根）。
//!
//! 挂点序（设计 §2.2/§2.4）：
//! - acquire 在 run 真正开始执行前（start_with_config 之前）——成功后本会话
//!   worktree 就绪，工具面 per-call 根解析（RootResolver）可达；
//! - finish 在终态事件写入**之前**（先于终态写；abort（run 未实际执行）/审批
//!   停靠/可重试失败不调——现场留 worktree 下轮接着干）；
//! - release 在 attempt 退出恒调（RAII——run_attempt 内 Drop guard 承担，含
//!   panic/取消安全退出路径）。

/// 无人值守/attended 两链共用的 run 工作区钩子。
#[async_trait::async_trait]
pub trait RunWorkspace: Send + Sync {
    /// run 装配段 acquire 三态（判定与决策同 state 锁原子，设计 §2.2）：
    /// 建新（惰性主仓 init + worktree add + excluded 种子复制）/ 复用（锁内只判
    /// pending-writeback 标记，锁外补收尾重放）/ 拒绝（同会话在飞且未全取消——
    /// 「上一轮尚未结束」）。`cancel` 供「在飞已全取消」的有界等待重评估。
    /// 失败 = 本次启动被拒（调用方按不可重试收口）。
    async fn acquire(
        &self,
        session_id: &str,
        cancel: tokio_util::sync::CancellationToken,
    ) -> util::AppResult<()>;

    /// run 收尾段 finish 七步（成功/用户停止/终态失败调用，先于终态事件写入；
    /// 失败 crate 内 warn 收——收尾失败不改变 run 终态：commit 失败现场保留，
    /// 回写/推进失败标记保留下轮重放）。
    async fn finish(&self, session_id: &str, run_label: &str);

    /// attempt 退出释放在飞计数（同步内存操作——Drop guard 可直接调，幂等）。
    fn release(&self, session_id: &str);
}
