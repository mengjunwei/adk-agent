//! 两段式幂等记账状态机（Task 7）：`peek` → 写库 → 成功才 `commit`。
//!
//! 基线语义：`committed` 是已落库的跨轮基线，`peeked` 是本轮事件流上报的
//! 最新累计值；轮内净增量 = `peeked - committed`。收尾记账成功后才推进
//! 基线——同 usage 重放时净增量归零，`GoalStore::account_usage` 的零增量
//! 短路使写库天然幂等（重放双计被 commit 基线拦截）。
//!
//! 进展判定：worker pump 对文本/工具调用/响应的判定结果经
//! [`RoundUsage::record_progress`] 暂存，供非终态回调（如审批停靠前）
//! 与终态收尾消费同一份判定。

/// 单轮记账簿（per-run 一份；`on_started` 轮开始时重置）。
#[derive(Debug, Clone, Default)]
pub struct RoundUsage {
    /// 已落库基线（commit 推进；重放拦截的关键位）。
    committed: i64,
    /// 本轮事件流上报的最新累计值（暂存，未落库）。
    peeked: i64,
    /// 本轮进展判定（worker pump 结果暂存）。
    progress: bool,
}

impl RoundUsage {
    /// 新一轮记账簿（基线/累计归零、无进展）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 暂存事件流 usage 累计（`on_usage` 回调入口；只暂存不落库）。
    pub fn record(&mut self, total_tokens: i64) {
        self.peeked = total_tokens;
    }

    /// 暂存本轮进展判定（worker pump 的文本/工具判定结果）。
    pub fn record_progress(&mut self, made_progress: bool) {
        self.progress = made_progress;
    }

    /// 轮内净增量（相对已落库基线）——收尾记账的 delta 数据源。
    pub fn peek(&self) -> i64 {
        self.peeked - self.committed
    }

    /// 已落库基线读取（终态收尾以 `on_finished` usage 参数与基线的差为 delta）。
    pub fn peek_committed(&self) -> i64 {
        self.committed
    }

    /// 基线推进到当前暂存累计（记账写库成功后调用）。
    pub fn commit(&mut self) {
        self.committed = self.peeked;
    }

    /// 基线推进到指定累计值（终态收尾以 `on_finished` 的 usage 参数为准——
    /// 与事件流暂存同源；显式传入保持两段式语义：写库成功才调用）。
    pub fn commit_to(&mut self, total_tokens: i64) {
        self.committed = total_tokens;
    }

    /// 本轮进展判定（有工具调用或非空产出即进展——worker pump 判定结果）。
    pub fn made_progress(&self) -> bool {
        self.progress
    }
}
