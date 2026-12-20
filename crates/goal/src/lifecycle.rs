//! goal 生命周期编排（Task 7）：enqueue 入口 / 单轮预算 / 两段式记账与连击置
//! blocked 的业务分派落点（[`RunOutcomeSink`] 实现），Task 9 server-core 装配门面。
//!
//! 编排链：`start_goal`（建 goal + 预建会话 + 首轮 enqueue）→ worker claim 执行 →
//! sink 回调（`on_usage` 轮内暂存 / `on_progress` 连击计数达阈值置 blocked /
//! `on_approval_held` 审批档位分派（Task 8：pause 默认档置 paused 等人工 /
//! wait 可配档保持 active 控时停靠）/ `on_finished` 两段式收尾记账 + 续跑判定）→
//! 续跑 enqueue（单轮预算取窄随 runLimits 走 + `concurrency_key` 同会话串行）。
//!
//! 续跑判定表（计划 Step 3 口径）：
//!
//! | 轮终态 | goal 状态 | 动作 |
//! |---|---|---|
//! | Completed | active | 记账 + enqueue 下一轮 |
//! | Completed | budget_limited/blocked/paused/complete | 记账 + 停 |
//! | Failed | 任意 | 记账 + 停（retryable 由框架 requeue，attempt 计数判死兜底；不另 enqueue） |
//! | Cancelled | 任意 | 记账 + 停跑 |
//! | StaleAbandoned/Abandoned | —— | 不回调（worker 停笔/关停纪律，Task 6 偏差补录） |
//!
//! **优雅关停记账缺口声明**（§12.2 既判）：abort 路径（关停/租约失守）跳过 pump
//! 收尾与 `on_finished`，该轮暂存用量不补记——goals 累计以 usage 事件为准，缺口
//! 下轮从新基线累计。恢复轮 `on_started` 重置轮簿，记账从恢复轮实际用量重新出发。
//!
//! **L3-1 连击不对称修正**（goal P2 Task 4）：放弃轮的连击计数与记账同为空操作
//! ——worker 侧 `on_progress` 已移至放弃臂之后（worker.rs 分派注释），上表
//! 「StaleAbandoned/Abandoned 不回调」现涵盖全部 sink 记账/熔断回调面。
//!
//! **轮簿终态清扫**（goal P2 Task 4，triage ②-7 收口）：`on_started` 顺带清扫
//! 超 [`BOOK_TTL`] 的终态条目（`finished == true` 蕴含基线已 commit）——TTL 即
//! `on_finished` 重放保护窗口，窗口内拦截语义不变，窗口外迟到重放视为异常路径
//! 不计防护；清扫只在活跃 run 的 on_started 驱动，空闲期零增长零清扫。
//!
//! 会话走 session-store 真实持久路径（Task 6 InMemory 的计划内替换）：
//! `NewRun.app_name` = tenant UUID 字符串、`user_id` = owner UUID 字符串——
//! `DbSessionService` 的身份定位口径（start_goal 的入参即此语义）。
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use adk_core::{DurableRunStore, Enqueued, NewRun, OnConflict, RunBudget, RunFilter, RunState};
use adk_session::{CreateRequest, SessionService};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use util::{AppError, AppResult};
use wire::dto::GoalSnapshot;

use crate::accounting::RoundUsage;
use crate::status::GoalStatus;
use crate::store::GoalEventSink;
use crate::store::GoalStore;
use crate::worker::{GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink, upstream};

/// 确保 adk 会话存在（get-or-create：已存在则复用——审批卡 UI 与 scope 定位
/// 依赖 record.session_id，spike 测试 3 语义回归）。worker 执行侧与 start_goal
/// 入口共用。
pub(crate) async fn ensure_session(
    sessions: &dyn SessionService,
    app_name: &str,
    user_id: &str,
    session_id: &str,
) -> AppResult<()> {
    match sessions
        .create(CreateRequest {
            app_name: app_name.to_string(),
            user_id: user_id.to_string(),
            session_id: Some(session_id.to_string()),
            state: Default::default(),
        })
        .await
    {
        Ok(_) => Ok(()),
        Err(error) if error.code == "session.already_exists" => Ok(()),
        Err(error) => Err(upstream("session create", error)),
    }
}

/// 单轮硬顶换算：`cfg.run_budget` 配置档 → `RunBudget`；goal 剩余预算
/// （`token_budget - tokens_used`，负值钳 0）折算 `max_total_tokens` 与配置档
/// **取窄**（enqueue 侧算好放 runLimits；worker 侧 `narrowed` 兜底只窄不宽——
/// 双端一致）。三字段全无且 goal 无预算 → unlimited（runLimits 键省略）。
#[must_use]
pub fn round_budget(goal: &GoalSnapshot, cfg: &GoalWorkerConfig) -> RunBudget {
    let mut config_budget = RunBudget::new();
    if let Some(calls) = cfg.run_budget.max_model_calls {
        config_budget = config_budget.max_model_calls(calls);
    }
    if let Some(tokens) = cfg.run_budget.max_total_tokens {
        config_budget = config_budget.max_total_tokens(tokens);
    }
    if let Some(secs) = cfg.run_budget.max_wall_time_secs {
        config_budget = config_budget.max_wall_time(Duration::from_secs(secs));
    }
    let Some(token_budget) = goal.token_budget else {
        return config_budget;
    };
    // 剩余预算（钳 0：超用后剩余为负时本轮不再给 token 余额）
    let remaining =
        u64::try_from(token_budget.saturating_sub(goal.tokens_used)).unwrap_or_default();
    let goal_budget = RunBudget::new().max_total_tokens(remaining);
    config_budget.narrowed(&goal_budget)
}

/// 模型显式完成协议前缀（goal 空转根治，追加批 A）：无完成判据的目标（如
/// "测试目标文本"）模型每轮回答"Complete — no action needed"类空转文本，worker
/// 的进展判定（有工具/正文即进展）判不出完成 → 每轮续跑烧 token 到预算耗尽。
/// 协议：continuation_prompt 要求模型在目标已完成或确认无法推进时，以
/// `GOAL_COMPLETE:` 开头收尾；`on_finished` 检测该前缀 → 置
/// [`GoalStatus::Complete`] 停链（模型可宣告完成的单一出口）。
pub const GOAL_COMPLETE_PREFIX: &str = "GOAL_COMPLETE:";

/// GOAL_COMPLETE 前缀检测 + 摘要提取（Q4 放宽）：剥前导空白与 markdown 加粗
/// 包裹（**GOAL_COMPLETE:** 变体——开闭两侧）后大小写不敏感匹配前缀，返回剥
/// 前缀后的摘要文本；非宣告文本 None。保守方向不变——仍锚定文本开头，不做
/// 全文搜索（前缀是保留字面量，正文提及不触发）。字节层比较的 UTF-8 边界
/// 安全同 [`goal_verdict`]：前缀全 ASCII，逐字节相等时切片恰在字符边界。
#[must_use]
pub fn goal_complete_summary(final_text: &str) -> Option<&str> {
    let head = final_text.trim_start();
    let head = head.strip_prefix("**").map_or(head, str::trim_start);
    let bytes = head.as_bytes();
    let prefix = GOAL_COMPLETE_PREFIX.as_bytes();
    if bytes.len() < prefix.len() || !bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return None;
    }
    let rest = &head[prefix.len()..];
    // 闭合加粗（**GOAL_COMPLETE:** 摘要——前缀后紧跟 **）
    let rest = rest.strip_prefix("**").unwrap_or(rest);
    Some(rest.trim())
}

/// 校验轮判定协议前缀（F1 goal 校验轮）：校验轮（独立判定步骤，非执行轮）的
/// prompt 要求模型复核目标达成与否并以 `GOAL_VERDICT: complete` /
/// `GOAL_VERDICT: incomplete` 开头输出结构化判定。与 GOAL_COMPLETE 显式协议
/// 互补：协议是模型自宣告短路（模型主动说完成），校验轮是判定层（模型没说
/// 完成但目标实际已达成/已不可推进——防"非空输出原地打转"的空转漏网：
/// 连击保护只计零进展轮，非空文本轮判不出完成）。
pub const GOAL_VERDICT_PREFIX: &str = "GOAL_VERDICT:";

/// 校验轮判定解析（F1，鲁棒口径）：final_text 剥 markdown 包裹（``` 代码栅栏/
/// 粗体星号）与首尾空白后大小写不敏感匹配 `GOAL_VERDICT:` 前缀，取后继首个
/// token 判 complete（true）/ incomplete（false）；非校验轮文本 / 前缀缺席 /
/// 判定词不可识别（如 "unknown"）一律 None——调用方保守按未完成续跑（解析
/// 失败不停链，下轮可再校验）。GOAL_VERDICT 之外的判定表达（"是的完成了"）
/// 不识别——协议面收敛单出口，与 GOAL_COMPLETE 检测同风格。
///
/// 与 GOAL_COMPLETE 检测的差异（Q4 登记的保守方向不外扩）：GOAL_COMPLETE 是
/// 已上线协议（检测保持现状不动）；本解析为新增面，直接做大小写/markdown
/// 容错——校验轮是程序发起的判定调用，模型输出形态可控性更高，容错零歧义。
#[must_use]
pub fn goal_verdict(final_text: &str) -> Option<bool> {
    // 剥 markdown 包裹：代码栅栏 ```（前导/尾随）、粗体 **、首尾空白
    let cleaned = final_text
        .trim()
        .trim_matches('`')
        .trim()
        .trim_start_matches("**")
        .trim_end_matches("**")
        .trim();
    // 大小写不敏感剥前缀（字节层面比较——UTF-8 切片边界安全：前缀全 ASCII，
    // 逐字节相等时 head 长度恰在字符边界）
    let bytes = cleaned.as_bytes();
    let head = GOAL_VERDICT_PREFIX.as_bytes();
    if bytes.len() < head.len() || !bytes[..head.len()].eq_ignore_ascii_case(head) {
        return None;
    }
    let rest = &cleaned[head.len()..];
    // 前缀后继首个词（冒号后可带空白/标点）判定
    let verdict = rest
        .trim_start_matches([':', ' ', '\t'])
        .trim()
        .split([' ', '\n', ',', '。', '.', ';'])
        .find(|w| !w.is_empty())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match verdict.as_str() {
        "complete" | "completed" => Some(true),
        "incomplete" | "not_complete" | "not_completed" => Some(false),
        _ => None,
    }
}

/// 校验轮 prompt（纯函数，F1）：objective + 预算态 + 上一轮摘要 → 独立复核
/// 判定指令。校验轮是判定步骤不是执行轮——明确要求模型**不做新任务**、只复核
/// 目标达成与否，输出结构化判定。模型可见文本英文（continuation_prompt 同
/// 口径——fff7bf5 用户拍板）。
///
/// 完成核销铁则（2026-12-20，CC 2.1.350 模式）：属于人的步骤（审批/确认/
/// 凭据）人实际做了才算完成——模型停下等待不算；对外发送类动作（消息/推送/
/// 提交）以实际送达为准——草稿不算。协议面（GOAL_VERDICT 双分支）不动。
#[must_use]
pub fn verification_prompt(goal: &GoalSnapshot, last_result: Option<&str>) -> String {
    let mut prompt = format!(
        "[Unattended verification round] Independently review whether the following \
         objective has been achieved. Do NOT execute any new tasks or tool calls; \
         only inspect the session context and the previous round result.\nObjective: {}\n\
         Progress: {} tokens consumed",
        goal.objective, goal.tokens_used
    );
    if let Some(token_budget) = goal.token_budget {
        let remaining = (token_budget - goal.tokens_used).max(0);
        prompt.push_str(&format!("; {remaining} tokens of budget remaining"));
    }
    if let Some(last) = last_result.filter(|s| !s.is_empty()) {
        prompt.push_str(&format!("\nPrevious round result: {last}"));
    }
    prompt.push_str(
        "\nJudge completion strictly: a step that belongs to a human (approval, \
         confirmation, credentials) counts as done only once that person has \
         actually done it — asking and waiting is not done. An outward action \
         (message, push, submission) counts only when actually delivered; a \
         draft does not.",
    );
    prompt.push_str(
        "\nYou MUST start your final answer with either \"GOAL_VERDICT: complete\" \
         (the objective is achieved, or it is confirmed impossible to advance \
         further with the available tools) or \"GOAL_VERDICT: incomplete\" (the \
         objective is not yet achieved and can still be advanced), followed by a \
         one-sentence justification.",
    );
    prompt
}

/// 校验轮触发判定（F1，编排侧续跑入队前）：`verify_every_rounds = 0` 恒 false
/// （禁用）；否则两条件任一命中——① 轮次：下一轮序号（`run_seq + 1`，bump 前
/// 的快照口径）恰为 N 的倍数；② 预算水位：有 token_budget 且剩余 ≤25%（预算
/// 快耗尽时先校验再续跑——校验轮是轻调用，避免预算烧完仍在打转）。
#[must_use]
pub fn should_verify(goal: &GoalSnapshot, verify_every_rounds: u32) -> bool {
    if verify_every_rounds == 0 {
        return false;
    }
    let n = i64::from(verify_every_rounds);
    let next_seq = goal.run_seq + 1;
    if next_seq % n == 0 {
        return true;
    }
    if let Some(token_budget) = goal.token_budget
        && token_budget > 0
    {
        let remaining = (token_budget - goal.tokens_used).max(0);
        // 剩余 ≤ 预算的 25%（i64 全程无溢出：used ≤ budget 时差值 ≤ budget；
        // used 超预算时 remaining=0 恒命中——预算已尽，校验轮收口合理）
        return remaining * 4 <= token_budget;
    }
    false
}

/// 续跑 prompt（纯函数）：objective + 状态/剩余预算提示 + 上一轮摘要。
/// 首轮与续跑轮同构（无上一轮结果时省略摘要段）。
/// 模型可见文本英文（fff7bf5 用户拍板——终审 I-1：原中文模板违反口径）。
///
/// 被中断回合判定（2026-12-20，CC 2.1.350 模式）：上一轮被中断时逐项判定
/// 已完成部分、在已有工作上续建——勿假设全部丢失。GOAL_COMPLETE 显式协议不动。
#[must_use]
pub fn continuation_prompt(goal: &GoalSnapshot, last_result: Option<&str>) -> String {
    let mut prompt = format!(
        "[Unattended continuation] Continue pursuing the following objective until it is \
         complete or the budget is exhausted; do not invent new tasks.\nObjective: {}\n\
         Progress: {} tokens consumed",
        goal.objective, goal.tokens_used
    );
    if let Some(token_budget) = goal.token_budget {
        let remaining = (token_budget - goal.tokens_used).max(0);
        prompt.push_str(&format!("; {remaining} tokens of budget remaining"));
    }
    if let Some(last) = last_result.filter(|s| !s.is_empty()) {
        prompt.push_str(&format!("\nPrevious round result: {last}"));
    }
    prompt.push_str(
        "\nIf the previous round was interrupted, itemize what it already \
         completed and build on that work — do not assume it was all lost.",
    );
    prompt.push_str(
        "\nIf the objective is already achieved, or you have confirmed it cannot be \
         advanced further with the available tools, you MUST start your final answer \
         with \"GOAL_COMPLETE:\" followed by a one-sentence summary instead of \
         continuing.\nContinue executing.",
    );
    prompt
}

/// per-run 轮簿终态条目停留时长上限（轮簿清扫 TTL，goal P2 Task 4）：同时是
/// `on_finished` 重放保护窗口——窗口内重放被 finished 位拦截（L2-1 语义不变）；
/// 窗口外迟到重放视为异常路径不计防护（框架 requeue 走新 attempt 的 on_started
/// 重置，不经旧条目）。
const BOOK_TTL: Duration = Duration::from_secs(10 * 60);

/// per-run 轮簿：两段式记账状态 + 终态一次性标记（on_finished 重放拦截）。
/// `finished_at` 在置位 `finished` 的同一锁窗口记录——轮簿清扫的时间锚点
///（`finished == true` 蕴含基线已 commit：置位后记账 Err 会回滚 finished 位，
/// 保留 true 的路径必然已走完 `commit_usage`）。
#[derive(Debug, Default)]
struct RunBook {
    usage: RoundUsage,
    finished: bool,
    finished_at: Option<Instant>,
}

/// goal 生命周期编排门面：goal 域读写 + durable run 入队 + worker 业务分派。
pub struct GoalLifecycle {
    store: std::sync::Arc<GoalStore>,
    runs: std::sync::Arc<dyn DurableRunStore>,
    sessions: std::sync::Arc<session_store::DbSessionService>,
    sink: std::sync::Arc<dyn GoalEventSink>,
    cfg: GoalWorkerConfig,
    /// per-run 轮簿（on_started 重置 + 终态条目清扫 / on_usage 暂存 /
    /// on_finished 与 on_approval_held 消费；Mutex 串行化多 worker 回调）。
    books: Mutex<HashMap<String, RunBook>>,
    /// 轮簿时钟源（清扫时刻判定；生产恒 [`Instant::now`]——`new` 默认，测试
    /// 经 [`GoalLifecycle::with_book_clock`] 注入可拨动形态）。
    book_clock: std::sync::Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl GoalLifecycle {
    /// 装配编排门面（Task 9 server-core 调用；测试直构）。
    pub fn new(
        store: std::sync::Arc<GoalStore>,
        runs: std::sync::Arc<dyn DurableRunStore>,
        sessions: std::sync::Arc<session_store::DbSessionService>,
        sink: std::sync::Arc<dyn GoalEventSink>,
        cfg: GoalWorkerConfig,
    ) -> Self {
        Self {
            store,
            runs,
            sessions,
            sink,
            cfg,
            books: Mutex::new(HashMap::new()),
            book_clock: std::sync::Arc::new(Instant::now),
        }
    }

    /// 覆写轮簿时钟源（测试拨针替代真实等待 [`BOOK_TTL`]；生产路径用 `new`
    /// 默认的 [`Instant::now`]，单调性由 Instant 保证）。
    #[must_use]
    pub fn with_book_clock(
        mut self,
        clock: std::sync::Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        self.book_clock = clock;
        self
    }

    /// 建目标并启动首轮无人值守轮：get-or-create 会话 → `GoalStore::create`
    /// → 推送 active 快照 → 首轮 enqueue（prompt 由 [`continuation_prompt`]
    /// 产出）。enqueue 失败透传——goal 已 active 但无排队轮（恢复入口挂
    /// Task 9 装配：resume 对 active 补 enqueue 或 force 语义，当前版本需人工介入）。
    ///
    /// # Errors
    ///
    /// 会话定位失败 / 会话已有未完成 goal（`Conflict`）/ enqueue 失败。
    pub async fn start_goal(
        &self,
        tenant_id: uuid::Uuid,
        user_id: &str,
        session_id: uuid::Uuid,
        objective: &str,
        token_budget: Option<i64>,
    ) -> AppResult<GoalSnapshot> {
        // enqueue 前确保会话存在（单会话单 goal 的定位锚点）
        ensure_session(
            self.sessions.as_ref(),
            &tenant_id.to_string(),
            user_id,
            &session_id.to_string(),
        )
        .await?;
        let snapshot = self
            .store
            .create(tenant_id, session_id, objective, token_budget)
            .await?;
        self.emit(&snapshot);
        let prompt = continuation_prompt(&snapshot, None);
        self.enqueue_round(&snapshot, prompt).await?;
        Ok(snapshot)
    }

    /// 恢复目标续跑：`update(status=active)` 成功且此前为 paused/blocked/
    /// budget_limited 解除场景 → enqueue 下一轮。预算仍在时由 update CASE 先
    /// 回落判定兜底（快照回落 budget_limited 则不 enqueue）；complete 终态不动
    /// （均原样返回）。
    ///
    /// **active 分支是死链恢复入口**（Task 9 落实 Task 7 登记的 force 语义）：
    /// goal active 但队列无任何未完结 run（`on_finished` 续跑入队失败 / 停靠轮
    /// wake 后被外部 finish 等残局）→ 补 enqueue 一轮；仍有在途 run
    /// （Queued/Running/Waiting）→ 原样返回不双发（幂等键 `goal:{id}:{seq}`
    /// 兜底残余竞态）。resolve 失败透传（判定不可得时保守不 enqueue，防误发）。
    ///
    /// # Errors
    ///
    /// goal 行不存在返回 `Ok(None)`；解除成功但续跑入队失败透传（恢复已生效，
    /// 调用方感知续跑未成）。
    pub async fn resume_goal(&self, goal_id: uuid::Uuid) -> AppResult<Option<GoalSnapshot>> {
        let Some(current) = self.store.get(goal_id).await? else {
            return Ok(None);
        };
        let status = GoalStatus::parse(&current.status).ok_or_else(|| {
            AppError::Database(format!("goal {} 状态非法：{}", goal_id, current.status))
        })?;
        // complete 终态冻结（仅 create 新目标可覆盖）
        if status == GoalStatus::Complete {
            return Ok(Some(current));
        }
        if status == GoalStatus::Active {
            // active 仍有在途 run：无需恢复，原样返回不双发
            if self.session_has_in_flight_run(&current.session_id).await? {
                return Ok(Some(current));
            }
            // active 死链：无在途 run → 补 enqueue（run_seq 幂等键成分防重）
            tracing::info!(
                goal_id = %goal_id,
                "active goal 无在途 run（死链），resume 补 enqueue 续跑轮"
            );
            let prompt = continuation_prompt(&current, None);
            self.enqueue_round(&current, prompt).await?;
            return Ok(Some(current));
        }
        // paused/blocked/budget_limited 解除路径
        let Some(resumed) = self
            .store
            .update(goal_id, None, Some(GoalStatus::Active), None, None)
            .await?
        else {
            return Ok(None);
        };
        self.emit(&resumed);
        // CASE ① 回落兜底：预算仍在时请求 active 会立即回落 budget_limited——停链
        if GoalStatus::parse(&resumed.status) == Some(GoalStatus::Active) {
            let prompt = continuation_prompt(&resumed, None);
            self.enqueue_round(&resumed, prompt).await?;
        }
        Ok(Some(resumed))
    }

    /// 清除目标（后端联动批 3，GoalBar 清除按钮后端）：goal 行删除（含 complete
    /// 终态——清除是显式销毁动作）+ 该会话在途轮取消 + 清除后停推（goals 行已
    /// 消亡，无快照可推——前端以 DELETE 回包/GET 归空承载收敛）。
    ///
    /// 在途轮清理语义（目标与产出清理）：Queued/Running/Waiting 三态逐个
    /// `request_cancel`——Running 经心跳感知取消（worker 心跳 Ok(true) →
    /// run_cancel → finish(Cancelled) 记账停链）；Queued 由 store claim 侧
    /// cancel_requested 短路；Waiting 停靠轮取消后不再被 wake 恢复。单轮取消
    /// 失败（并发收尾 RUN_NOT_FOUND）不中断其余轮——goal 行已删，续跑链天然
    /// 停止（`on_finished` 的续跑判定要求 active，行消亡即停链），取消只是
    /// 加速器（等待其自然跑完的残轮以 finish(Cancelled) 收尾记账，不丢账）。
    ///
    /// 行不存在返回 Ok(None)（幂等——重复清除/未设置目标同为已清除语义）。
    ///
    /// # Errors
    ///
    /// goal 行删除 / 在途轮列举失败透传。
    pub async fn clear_goal(
        &self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> AppResult<Option<GoalSnapshot>> {
        // 先取消在途轮再删行（先删后取消的窗口内续跑 enqueue 可能以新 run_seq
        // 挂上孤儿轮——update CASE ① 的续跑判定要求行存在，行先删则 enqueue_round
        // 在 ownership 解析处 Conflict 短路；但先取消更收敛）
        let filter = RunFilter::default()
            .queue(self.cfg.queue.clone())
            .concurrency_key(format!("session:{session_id}"))
            .states(vec![RunState::Queued, RunState::Running, RunState::Waiting]);
        let in_flight = self
            .runs
            .list(filter)
            .await
            .map_err(|error| upstream("list", error))?;
        for record in in_flight {
            if let Err(error) = self.runs.request_cancel(&record.run_id).await {
                tracing::warn!(
                    run_id = %record.run_id,
                    code = error.code,
                    "清除目标：在途轮取消失败（可能已被并发收尾），跳过"
                );
            }
        }
        let deleted = self.store.delete_for_session(tenant_id, session_id).await?;
        if let Some(snap) = &deleted {
            tracing::info!(
                goal_id = %snap.goal_id,
                session = %session_id,
                status = %snap.status,
                "goal 已清除（含在途轮取消）"
            );
        }
        Ok(deleted)
    }

    /// 死链判定：该会话在本 goal 队列上是否仍有未完结 run
    /// （Queued/Running/Waiting；`concurrency_key = session:{id}` 是 enqueue
    /// 侧写入的同会话串行键，恰好覆盖该会话全部 goal 轮）。store 失败透传——
    /// 判定不可得时保守按"有在途"处理，不补 enqueue（防误发重轮）。
    async fn session_has_in_flight_run(&self, session_id: &str) -> AppResult<bool> {
        let filter = RunFilter::default()
            .queue(self.cfg.queue.clone())
            .concurrency_key(format!("session:{session_id}"))
            .states(vec![RunState::Queued, RunState::Running, RunState::Waiting]);
        let in_flight = self
            .runs
            .list(filter)
            .await
            .map_err(|error| upstream("list", error))?;
        Ok(!in_flight.is_empty())
    }

    /// 审批决定回填后的停靠轮唤醒钩子（前置任务节点：http-api routes/run.rs
    /// approve/ask-answer decide 成功补 wake；lifecycle.rs:461 wait 档注释预留）。
    /// 按会话并发键列出 Waiting 停靠轮逐个 wake：
    /// - pause 默认档停靠轮 `not_before=NULL` 只能被 wake 唤醒（worker.rs:719 停靠
    ///   语义）——本钩子是该档审批决定后的唯一自动恢复入口；
    /// - wait 可配档提前于 `not_before` 自然到期恢复。
    ///
    /// 只 wake Waiting：Queued 本就待认领；Running 由桥轮询通道消费决定（无需
    /// wake_pending 信号）；终态 wake 在 store 侧为 no-op 但不值得一次往返。
    /// 单轮 wake 失败（并发取消/清理的 `RUN_NOT_FOUND`）不中断其余轮——审批写回
    /// 已成功，wake 仅是加速器；返回成功 wake 的轮数（无停靠轮 = 0，交互域
    /// 会话/未启用 goal 场景天然为 0，调用方 no-op 即可）。
    ///
    /// # Errors
    ///
    /// 列表查询失败透传（唤醒规模不可知时保守报错，调用方 log 不阻断回执）。
    pub async fn wake_session_parked(&self, session_id: &str) -> AppResult<usize> {
        let filter = RunFilter::default()
            .queue(self.cfg.queue.clone())
            .concurrency_key(format!("session:{session_id}"))
            .states(vec![RunState::Waiting]);
        let parked = self
            .runs
            .list(filter)
            .await
            .map_err(|error| upstream("list", error))?;
        let mut woken = 0;
        for record in parked {
            if self.runs.wake(&record.run_id).await.is_ok() {
                woken += 1;
            } else {
                tracing::warn!(run_id = %record.run_id, "停靠轮 wake 失败（可能已被并发收尾），跳过");
            }
        }
        Ok(woken)
    }

    /// 审批停靠 wait 参数（档位→wait 参数；pause 默认档=None / wait 可配档=
    /// Some(now+expires)）。与 worker 停靠分支同源消费
    /// [`crate::worker::approval_expiry`] 单一换算点；测试与装配侧断言用。
    #[must_use]
    pub fn approval_until(&self) -> Option<DateTime<Utc>> {
        crate::worker::approval_expiry(self.cfg.wait_until_secs)
    }

    /// 入队一轮常规续跑 run（校验标记恒 false——F1 校验轮经
    /// [`Self::enqueue_round_with`] 显式换装）。返回 run_id。
    ///
    /// # Errors
    ///
    /// goal 非 active（`Conflict`）/ 行已被新目标覆盖（`Conflict`）/ store 写失败。
    pub async fn enqueue_round(&self, goal: &GoalSnapshot, prompt: String) -> AppResult<String> {
        self.enqueue_round_with(goal, prompt, false).await
    }

    /// 入队一轮续跑 run（带校验标记，F1）：`verify=true` 时 input 携带
    /// `verify` 布尔——worker pump 终态经 finish result 回传，on_finished 据此
    /// 判定校验轮分支（verdict 分派）。run_seq 递增（幂等键成分，仅 active 可
    /// bump）→ 单轮预算取窄 → `NewRun`（input 携带 snake_case `goal_id`/
    /// `tenant_id`/`text` 与 runLimits；`concurrency_key` 同会话串行）。
    /// 校验轮同受单轮预算取窄与 goal 累计记账约束（消耗计入 goal 预算——
    /// 校验轮是普通 run，非旁路调用）。
    ///
    /// # Errors
    ///
    /// goal 非 active（`Conflict`）/ 行已被新目标覆盖（`Conflict`）/ store 写失败。
    pub async fn enqueue_round_with(
        &self,
        goal: &GoalSnapshot,
        prompt: String,
        verify: bool,
    ) -> AppResult<String> {
        let goal_uid = parse_uuid(&goal.goal_id, "goal_id")?;
        // 归属解析（GoalSnapshot 不携带 tenant/owner 列——goals JOIN sessions）
        let Some((tenant_id, owner_id)) = self.store.ownership(goal_uid).await? else {
            return Err(AppError::Conflict(format!(
                "goal {} 行不存在（可能已被新目标覆盖），无法入队续跑轮",
                goal.goal_id
            )));
        };
        let Some(run_seq) = self.store.bump_run_seq(goal_uid).await? else {
            return Err(AppError::Conflict(format!(
                "goal {} 非 active，不能入队续跑轮",
                goal.goal_id
            )));
        };
        let mut input = json!({
            "text": prompt,
            "goal_id": goal.goal_id,
            "tenant_id": tenant_id.to_string(),
            "verify": verify,
        });
        // 单轮硬顶随 runLimits 走（RunBudget serde camelCase——RunLimits::of_input
        // 的读取口径）；unlimited 时省略键
        let budget = round_budget(goal, &self.cfg);
        if !budget.is_unlimited() {
            input["runLimits"] = json!({ "budget": budget });
        }
        let run = NewRun::new(
            self.cfg.queue.clone(),
            tenant_id.to_string(),
            owner_id.to_string(),
            self.cfg.target.clone(),
            input,
        )
        .with_session_id(goal.session_id.clone())
        .with_idempotency_key(format!("goal:{}:{}", goal.goal_id, run_seq))
        // 同会话轮串行：前序 run 未完结时后续排队（store 侧串行化）
        .with_concurrency_key(format!("session:{}", goal.session_id), OnConflict::Enqueue)
        .with_max_attempts(self.cfg.max_attempts);
        match self
            .runs
            .enqueue(run)
            .await
            .map_err(|error| upstream("enqueue", error))?
        {
            Enqueued::Created(record) | Enqueued::Existing(record) => Ok(record.run_id),
            Enqueued::Rejected { blocking_run_id } => Err(AppError::Conflict(format!(
                "同会话 run {blocking_run_id} 未完成且并发策略拒绝，续跑轮未入队"
            ))),
        }
    }
}

/// 解析 UUID 入参（`AppError::Invalid` 出口）。
fn parse_uuid(value: &str, field: &str) -> AppResult<uuid::Uuid> {
    uuid::Uuid::parse_str(value).map_err(|e| AppError::Invalid(format!("{field} 非法 UUID：{e}")))
}

impl GoalLifecycle {
    /// 轮内净增量读取（on_usage 暂存相对已落库基线；停靠前记账用）。
    fn peek_delta(&self, run_id: &str) -> i64 {
        self.books
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .map(|book| book.usage.peek())
            .unwrap_or_default()
    }

    /// 已落库基线读取（on_finished 的 delta 计算用）。
    fn peek_committed(&self, run_id: &str) -> i64 {
        self.books
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .map(|book| book.usage.peek_committed())
            .unwrap_or_default()
    }

    /// 轮簿基线推进（两段式第二段：记账写库成功后调用；终态收尾以
    /// `on_finished` 的 usage 参数为准）。
    fn commit_usage(&self, run_id: &str, committed: i64) {
        if let Some(book) = self
            .books
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(run_id)
        {
            book.usage.commit_to(committed);
        }
    }

    /// 停靠前记账的基线推进（推进到当前暂存累计——`RoundUsage::commit` 语义）。
    fn commit_peeked(&self, run_id: &str) {
        if let Some(book) = self
            .books
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(run_id)
        {
            book.usage.commit();
        }
    }

    /// 推送 goal 快照（失败 warn 不中断编排——推送是旁路）。
    fn emit(&self, goal: &GoalSnapshot) {
        if let Err(error) = self.sink.on_goal_updated(goal) {
            tracing::warn!(error = %error, "GoalEventSink 推送失败（旁路）");
        }
    }

    /// 置 complete 三分（评审 I-3 语义收口，GOAL_COMPLETE 显式协议与 F1 校验轮
    /// 判定共用单一实现）：成功 emit 停链返回 true；CAS 未命中（行已被覆盖/
    /// 已非 active）停链返回 true——旧 snap 续跑会错发轮次；store Err 不停链
    /// 返回 false——调用方 fall through 到续跑判定（下轮可重试置 complete），
    /// 与「下轮续跑判定照常」语义对齐，store 瞬时故障不产生 active 无排队轮死链。
    async fn try_complete_goal(
        &self,
        goal_uid: uuid::Uuid,
        goal_id: &str,
        origin: &str,
        summary: &str,
    ) -> AppResult<bool> {
        match self
            .store
            .update(
                goal_uid,
                None,
                Some(GoalStatus::Complete),
                None,
                Some(goal_id),
            )
            .await
        {
            Ok(Some(completed)) => {
                tracing::info!(goal_id, summary, "{origin}：goal 置 complete 停链");
                self.emit(&completed);
                Ok(true)
            }
            Ok(None) => {
                tracing::warn!(
                    goal_id,
                    "{origin}：置 complete 未命中（行已被覆盖/CAS 失配）：停链不续跑"
                );
                Ok(true)
            }
            Err(error) => {
                tracing::warn!(
                    goal_id,
                    error = %error,
                    "{origin}：置 complete 失败：本轮按未完成续跑入队（下轮重试置 complete）"
                );
                Ok(false)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// RunOutcomeSink 业务分派（worker 流终回调落点）
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl RunOutcomeSink for GoalLifecycle {
    /// 轮开始：轮簿终态条目清扫（超 [`BOOK_TTL`] 的旧条目移除，增长有界化）+
    /// 重置 per-run 轮簿（恢复轮 attempt>1 时同 run 再次进入——崩溃轮的暂存
    /// 用量不结转，恢复轮从实际用量重新出发，缺口声明见模块注释）。
    ///
    /// 清扫语义（goal P2 Task 4）：只移除「终态已收尾」（`finished == true`，
    /// 蕴含基线已 commit——置位后记账 Err 会回滚该位）且停留超 TTL 的条目；
    /// TTL 即重放保护窗口，窗口内重放拦截语义不变，窗口外迟到重放视为异常路径
    /// 不计防护。清扫只在活跃 run 的 `on_started` 驱动（同锁窗口内完成）——
    /// 空闲期零增长零清扫；停靠轮（`finished == false`）不在此列，恢复时由
    /// 本方法重置。
    async fn on_started(&self, goal_ctx: &RunContext) -> AppResult<()> {
        let mut books = self.books.lock().unwrap_or_else(|e| e.into_inner());
        let now = (self.book_clock)();
        let before = books.len();
        books.retain(|run_id, book| {
            let expired = book.finished
                && book
                    .finished_at
                    .is_some_and(|t| now.saturating_duration_since(t) >= BOOK_TTL);
            if expired {
                tracing::debug!(run_id = %run_id, "轮簿终态条目超 TTL，清扫移除");
            }
            !expired
        });
        if books.len() != before {
            tracing::debug!(
                swept = before - books.len(),
                remaining = books.len(),
                "轮簿清扫完成"
            );
        }
        books.insert(goal_ctx.run_id.clone(), RunBook::default());
        Ok(())
    }

    /// 轮内 usage 累计暂存（RoundUsage；收尾/停靠回调消费，不落库）。
    async fn on_usage(&self, goal_ctx: &RunContext, total_tokens: i64) -> AppResult<()> {
        self.books
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(goal_ctx.run_id.clone())
            .or_default()
            .usage
            .record(total_tokens);
        Ok(())
    }

    /// 连击计数：`record_run_outcome`（CASE ④ 单语句）→ 达
    /// `empty_run_blocked_threshold` 且仍 active → update(Blocked) + 推送
    /// （**连击置 blocked**；判定后重读快照再置，幂等收敛——Task 4 审查备查②）。
    async fn on_progress(&self, goal_ctx: &RunContext, made_progress: bool) -> AppResult<()> {
        let Some(goal_id) = goal_ctx.goal_id.as_deref() else {
            return Ok(());
        };
        let goal_uid = parse_uuid(goal_id, "goal_id")?;
        let Some(snap) = self
            .store
            .record_run_outcome(goal_uid, made_progress)
            .await?
        else {
            return Ok(());
        };
        if GoalStatus::parse(&snap.status) != Some(GoalStatus::Active) {
            return Ok(()); // 非 active 行计数不动（CASE ④），不判 blocked
        }
        // threshold ≥1 由 from_section 校验；直构 0 视为「首轮即 blocked」语义边界
        let used = i32::from(snap.consecutive_empty_runs);
        let threshold = i32::try_from(self.cfg.empty_run_blocked_threshold).unwrap_or(i32::MAX);
        if used < threshold {
            return Ok(());
        }
        if let Some(blocked) = self
            .store
            .update(goal_uid, None, Some(GoalStatus::Blocked), None, None)
            .await?
        {
            tracing::warn!(
                goal_id,
                consecutive_empty_runs = used,
                "连击达阈值，goal 置 blocked 停链"
            );
            self.emit(&blocked);
        }
        Ok(())
    }

    /// 审批 hold 停靠回调（Task 8 档位分派）：框架侧共用同一停靠原语
    /// （set_checkpoint(AwaitingApproval) + wait 由 worker 完成——差异仅在
    /// 平台记录，即 goals 表）。停靠前先记账（on_usage 暂存消费点：停靠轮不发
    /// `on_finished`，恢复轮从 commit 基线续计不重不漏）——两档一致。
    ///
    /// - **pause 默认档**（`wait_until_secs=None`）：`pause_for_approval`
    ///   （reason = 触发命令文本，取目标描述保证审批卡可读）+ 推送 paused——
    ///   「等人工」零资源形态，用户在场恢复重试时审批卡真正可见可批；
    /// - **wait 可配档**（`Some(secs)`）：goals 保持 active 不 pause，只推当前
    ///   快照——到期 `not_before` 自然恢复（框架语义）；decide 后 wake 提前
    ///   唤醒（前置任务节点：http-api 路由层 decide 成功补 wake，合入前测试以
    ///   decide+wake 等价路径先行，合入后 Task 10 端到端走真路由）。
    async fn on_approval_held(
        &self,
        goal_ctx: &RunContext,
        _fingerprints: Vec<String>,
    ) -> AppResult<()> {
        let Some(goal_id) = goal_ctx.goal_id.as_deref() else {
            return Ok(());
        };
        let goal_uid = parse_uuid(goal_id, "goal_id")?;
        // 停靠前记账（两段式：写库成功才 commit 基线；零增量不写）
        let delta = self.peek_delta(goal_ctx.run_id.as_str());
        if delta > 0 {
            let (_, changed) = self
                .store
                .account_usage(
                    goal_uid,
                    delta,
                    crate::status::AccountingMode::ActiveOrStopped,
                    Some(goal_id),
                )
                .await?;
            if changed {
                self.commit_peeked(goal_ctx.run_id.as_str());
            }
        }
        // wait 可配档：不改 goals 状态，只推当前快照（审批卡照常经既有事件
        // 泵可见——ApprovalRequested SSE 入 session 通道）
        if self.cfg.wait_until_secs.is_some() {
            if let Some(active) = self.store.get(goal_uid).await? {
                tracing::info!(goal_id, "审批 hold：wait 档保持 active 控时停靠");
                self.emit(&active);
            }
            return Ok(());
        }
        // pause 默认档：仅 active 才写（CASE ② b：重复触发/已暂停/已终态 no-op 返回 None）
        let Some(goal) = self.store.get(goal_uid).await? else {
            return Ok(());
        };
        if let Some(paused) = self
            .store
            .pause_for_approval(goal_uid, &format!("无人值守轮等待审批：{}", goal.objective))
            .await?
        {
            tracing::info!(goal_id, "审批 hold：goal 置 paused 等人工（pause 默认档）");
            self.emit(&paused);
        }
        Ok(())
    }

    /// 终态收尾：两段式记账（`AccountingMode::ActiveOrStopped` 覆盖
    /// active/budget_limited/paused/blocked 行收尾——连击置 blocked 先于本回调
    /// 发生，blocked 行记账仍命中；complete 冻结行不补记）→ 续跑判定 → 推送。
    /// 每 run 恰处理一次（重放被 finished 位拦截：不双计、不重复续跑）。
    async fn on_finished(&self, goal_ctx: &RunContext, end: &RunEnd, usage: i64) -> AppResult<()> {
        let Some(goal_id) = goal_ctx.goal_id.as_deref() else {
            return Ok(()); // 非 goal run（Task 6 裸 enqueue 场景）：无业务分派
        };
        let goal_uid = parse_uuid(goal_id, "goal_id")?;
        // 每 run 终态一次性（同 usage 重放在此拦截——记账与续跑均不重复）；
        // 置位同时记清扫时间锚点（finished_at 与 finished 同一锁窗口写入）
        {
            let mut books = self.books.lock().unwrap_or_else(|e| e.into_inner());
            let book = books.entry(goal_ctx.run_id.clone()).or_default();
            if book.finished {
                tracing::warn!(
                    run_id = %goal_ctx.run_id,
                    "on_finished 重放拦截（已收尾），记账与续跑不重复"
                );
                return Ok(());
            }
            book.finished = true;
            book.finished_at = Some((self.book_clock)());
        }
        // 两段式记账：delta = 终态 usage − 已落库基线；恢复轮 usage 重新从零
        // 累计可能出现负 delta（缺口声明——store 钳 0 短路，不回退已落库值）。
        // Err 出口回滚 finished 位：commit 基线未推进，重试/重放（框架 requeue
        // 同 run 或收尾补偿调用）不被置位拦截重新记账——本轮 usage 增量不丢；
        // 置位在记账 await 期间仍成立（并发重放等待窗口不变）。
        let delta = usage - self.peek_committed(goal_ctx.run_id.as_str());
        let accounting = self
            .store
            .account_usage(
                goal_uid,
                delta,
                crate::status::AccountingMode::ActiveOrStopped,
                Some(goal_id),
            )
            .await;
        let (snap, _) = match accounting {
            Ok(result) => result,
            Err(error) => {
                if let Some(book) = self
                    .books
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(goal_ctx.run_id.as_str())
                {
                    book.finished = false;
                    book.finished_at = None;
                }
                tracing::warn!(
                    run_id = %goal_ctx.run_id,
                    error = %error,
                    "收尾记账失败，已回滚 finished 位等待重试/重放（基线未推进，增量不丢）"
                );
                return Err(error);
            }
        };
        // 写库成功才推进基线（重放时 delta 归零，零增量短路天然幂等）
        self.commit_usage(goal_ctx.run_id.as_str(), usage);
        let Some(snap) = snap else {
            return Ok(()); // goal 行已被新目标覆盖（create 覆盖 complete）：停链
        };
        // 续跑判定：Completed 且 active → enqueue 下一轮；其余终态停。
        // 优先级：显式完成协议（追加批 A，模型自宣告）> 校验轮判定（F1，独立
        // 复核）> 常规续跑。两完成通道 CAS 都以 goal_id 锚定（并发覆盖防线）。
        let final_text = match end {
            RunEnd::Completed(result) => result.get("text").and_then(Value::as_str),
            _ => None,
        };
        let is_active = GoalStatus::parse(&snap.status) == Some(GoalStatus::Active);
        // a. 显式完成协议：模型以 GOAL_COMPLETE: 开头宣告完成（无完成判据目标的
        //    空转循环根治）→ 置 complete 停链并推送，不再 enqueue。
        //    检测放宽（Q4）：大小写变体/markdown 加粗包裹（**GOAL_COMPLETE:**）
        //    同口径识别——保守方向不变（仍锚定文本开头，不做全文搜索）。
        if is_active && let Some(summary) = final_text.and_then(goal_complete_summary) {
            let summary = summary.to_string();
            if self
                .try_complete_goal(
                    goal_uid,
                    goal_id,
                    "模型宣告完成（GOAL_COMPLETE 协议）",
                    &summary,
                )
                .await?
            {
                return Ok(());
            }
        }
        // b. 校验轮判定（F1）：verify 标记轮（enqueue 侧 should_verify 插入的
        //    独立复核轮，标记经 worker finish result 回传）→ 结构化 verdict 分派：
        //    complete → 置 complete 停链；incomplete/解析失败 → 保守续跑（失败
        //    不停链，下轮按触发判定可再校验——判定层单轮误判零死锁）。
        if is_active
            && let RunEnd::Completed(result) = end
            && result
                .get("verify")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            let summary = final_text
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect::<String>();
            match final_text.and_then(goal_verdict) {
                Some(true) => {
                    if self
                        .try_complete_goal(
                            goal_uid,
                            goal_id,
                            "校验轮判定完成（goal 校验轮）",
                            &summary,
                        )
                        .await?
                    {
                        return Ok(());
                    }
                }
                Some(false) => {
                    tracing::info!(goal_id, "校验轮判定未完成：按常规续跑（summary: {summary})");
                }
                None => {
                    tracing::warn!(
                        goal_id,
                        "校验轮判定解析失败（GOAL_VERDICT 前缀/判定词未命中，保守按未完成续跑）"
                    );
                }
            }
        }
        // c. 常规续跑判定：Completed 且 active → enqueue 下一轮；should_verify
        //    命中（每 N 轮/预算水位）插入校验轮（prompt 与 verify 标记换装）。
        if let RunEnd::Completed(result) = end
            && GoalStatus::parse(&snap.status) == Some(GoalStatus::Active)
        {
            let last = result.get("text").and_then(Value::as_str);
            let verify = should_verify(&snap, self.cfg.verify_every_rounds);
            let prompt = if verify {
                tracing::info!(
                    goal_id,
                    next_seq = snap.run_seq + 1,
                    "校验轮触发：下一轮插独立校验轮（每 N 轮/预算水位）"
                );
                verification_prompt(&snap, last)
            } else {
                continuation_prompt(&snap, last)
            };
            match self.enqueue_round_with(&snap, prompt, verify).await {
                Ok(run_id) => {
                    tracing::info!(goal_id, run_id, verify, "完成轮续跑：下一轮已入队");
                }
                Err(error) => {
                    // 记账已落库；续跑失败留 active goal 无排队轮（恢复入口挂
                    // Task 9 装配：resume 对 active 补 enqueue 或 force 语义，
                    // 当前版本需人工介入）
                    tracing::warn!(goal_id, error = %error, "续跑入队失败（goal 保持 active）");
                }
            }
        }
        self.emit(&snap);
        Ok(())
    }
}
