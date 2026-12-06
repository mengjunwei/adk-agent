//! goal 五态状态机与记账状态集合（整数码口径与 goals.status 列 SMALLINT+CHECK 同码：
//! 1=active 2=paused 3=blocked 4=budget_limited 5=complete）。
//!
//! 状态机语义定稿（与 UPDATE CASE SQL 一一对应，见 store.rs）：
//! - 仅 `complete` 是「可被新目标覆盖」的终态（create 的 ON CONFLICT ... WHERE status=5）；
//! - 预算优先于暂停/阻塞：`budget_limited` 不被 paused/blocked 覆盖；
//! - 预算在**单条 UPDATE 内**原子切换（`tokens_used + delta >= token_budget`），
//!   并以 goal_id 做 CAS，并发记账不丢不重。

/// goal 五态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalStatus {
    Active,
    Paused,
    Blocked,
    BudgetLimited,
    Complete,
}

impl GoalStatus {
    /// 整数码（goals.status 列存储口径）。
    pub fn as_code(self) -> i16 {
        match self {
            Self::Active => 1,
            Self::Paused => 2,
            Self::Blocked => 3,
            Self::BudgetLimited => 4,
            Self::Complete => 5,
        }
    }

    /// 整数码解析（行读取 / CASE 结果归一）。
    pub fn from_code(code: i16) -> Option<Self> {
        match code {
            1 => Some(Self::Active),
            2 => Some(Self::Paused),
            3 => Some(Self::Blocked),
            4 => Some(Self::BudgetLimited),
            5 => Some(Self::Complete),
            _ => None,
        }
    }

    /// wire snake_case 状态串（GoalSnapshot.status 口径）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::BudgetLimited => "budget_limited",
            Self::Complete => "complete",
        }
    }

    /// wire snake_case 状态串解析（GoalSnapshot.status / REST 请求口径）。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "blocked" => Some(Self::Blocked),
            "budget_limited" => Some(Self::BudgetLimited),
            "complete" => Some(Self::Complete),
            _ => None,
        }
    }

    /// 是否终态：仅 `complete` 视为「可被新目标替换」。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Complete)
    }
}

/// 记账时参与累加的状态集合（CASE ③ account 的 WHERE 状态过滤口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountingMode {
    /// active + budget_limited（常规轮记账）。
    ActiveOnly,
    /// active + budget_limited + complete（终态前补记）。
    ActiveOrComplete,
    /// active + budget_limited + paused/blocked（终局统一对账）。
    ActiveOrStopped,
}

impl AccountingMode {
    /// 记账 UPDATE 的 WHERE 状态过滤片段（整数码）。
    pub(crate) fn status_filter(self) -> &'static str {
        match self {
            Self::ActiveOnly => "status IN (1, 4)",
            Self::ActiveOrComplete => "status IN (1, 4, 5)",
            Self::ActiveOrStopped => "status IN (1, 2, 3, 4)",
        }
    }

    /// budget_limited 切换臂的状态门槛片段（整数码）：
    /// 仅 ActiveOrStopped 档允许 stopped 行在补记时一并触顶切换；
    /// 其余档仅 active 行可切入 budget_limited。
    pub(crate) fn budget_limit_filter(self) -> &'static str {
        match self {
            Self::ActiveOnly | Self::ActiveOrComplete => "status = 1",
            Self::ActiveOrStopped => "status IN (1, 2, 3, 4)",
        }
    }
}
