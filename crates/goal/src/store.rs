//! GoalStore：goals 五态 CASE 状态机（全部单语句原子 UPDATE）。
//!
//! 全部走 sea-orm 裸 SQL（`Statement` 按后端方言构造）；行直接映射为
//! wire `GoalSnapshot`（camelCase DTO，时间 RFC3339）——goals 表是唯一事实源。
//!
//! CASE 语义（细纲唯一口径，四条全部单语句原子）：
//! ① update：complete 终态冻结（objective/status/token_budget 均不可改，只能由
//!    create 新目标覆盖）；budget_limited 不被 paused/blocked 覆盖（预算优先）；
//!    结果状态为 active 且已超预算时立即回落 budget_limited（预算下调后保持
//!    active 同样触发——预算耗尽不能靠 resume 洗回 active 多跑一轮）；
//!    恢复 active 清空 pause_reason，请求 paused 时保留。
//! ② pause：仅 active 才写（重复触发/已暂停/已终态均 no-op）。
//!    pause_for_approval 的 reason 存触发命令文本——「等人工」的零资源形态，
//!    用户在场恢复重试时审批卡真正可见可批。
//! ③ account：记账与预算切换同条语句原子（并发记账不丢不重，goal_id CAS）。
//! ④ counter：active 且无进展连击 +1；有进展清零；非 active 不动。
//!
//! 方言分支：占位符与 RETURNING 经 [`build_stmt`]/[`GoalStore::exec_update`] 统一
//! 处理——SQLite/PG 用编号占位符（可复用）+ `UPDATE ... RETURNING`；MySQL 无
//! 编号复用（逐出现展开 `?` 重复登记值）且 UPDATE 无 RETURNING（写后按主键读回）。
use chrono::{DateTime, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, QueryResult, Statement, TryGetable, Value,
};
use util::{AppError, AppResult};
use wire::dto::GoalSnapshot;

use crate::status::{AccountingMode, GoalStatus};

/// goal objective 长度上限（按字符数，goals.objective 列宽 4096）。
const MAX_OBJECTIVE_CHARS: usize = 4096;
/// pause_reason 列宽上限（触发命令文本超长时截断落库，不阻塞审批链路）。
const MAX_PAUSE_REASON_CHARS: usize = 2048;

/// SELECT 全列清单（行映射顺序无关，列名读取）。
const COLS: &str = "goal_id, tenant_id, session_id, objective, status, pause_reason, \
     token_budget, tokens_used, run_seq, consecutive_empty_runs, active_seconds, \
     active_since, created_at, updated_at";

/// goal 状态推送出口（依赖倒置：goal 域不依赖 bus，装配层以 bus 实现注入）。
pub trait GoalEventSink: Send + Sync {
    /// goal 快照变更后推送（SSE `GoalUpdated` 单一变体；不落 session_events）。
    fn on_goal_updated(&self, goal: &GoalSnapshot) -> AppResult<()>;
}

/// goals 五态存储（单一事实源读写门面；全裸 SQL，无实体 ORM 路径）。
pub struct GoalStore {
    db: db_core::Database,
}

impl GoalStore {
    /// 绑定数据库门面（写路径全部经写池 `conn()`）。
    pub fn new(db: db_core::Database) -> Self {
        Self { db }
    }

    fn backend(&self) -> DatabaseBackend {
        self.db.backend()
    }

    fn conn(&self) -> &DatabaseConnection {
        self.db.conn()
    }

    /// 建目标（单会话单 goal）：占位行为 `complete` 时可整体覆盖（新目标重置
    /// 全部业务字段），否则 `AppError::Conflict`。
    pub async fn create(
        &self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
        objective: &str,
        token_budget: Option<i64>,
    ) -> AppResult<GoalSnapshot> {
        let objective = validate_objective(objective)?;
        // 零/负预算 goal 的剩余预算恒 0（round_budget 折算 max_total_tokens=0），
        // 首轮即触顶 budget_limited 死链——入口直接拒绝（L3-2）
        if let Some(budget) = token_budget
            && budget <= 0
        {
            return Err(AppError::Invalid(format!(
                "goal token_budget 必须为正整数，实际 {budget}"
            )));
        }
        let goal_id = util_id::new_id();
        let now = Utc::now();
        let params = [
            Value::Uuid(Some(goal_id)),
            Value::Uuid(Some(tenant_id)),
            Value::Uuid(Some(session_id)),
            Value::String(Some(objective)),
            Value::BigInt(token_budget),
            Value::ChronoDateTimeUtc(Some(now)),
        ];
        // INSERT 骨架（两方言共用）；active_since = now——新目标活跃段开跑（追加批 2
        // 活跃时长计量：进入 active 即起段）；覆盖时重置全部业务字段——tokens_used/
        // run_seq/连击计数/active_seconds 归零、pause_reason 清空、活跃段重新起段
        let insert = "INSERT INTO goals (goal_id, tenant_id, session_id, objective, status, \
             pause_reason, token_budget, active_seconds, active_since, created_at, updated_at) \
             VALUES ({0}, {1}, {2}, {3}, 1, NULL, {4}, 0, {5}, {5}, {5})";
        match self.backend() {
            // MySQL 无条件 upsert 语法：先查未完成 goal（唯一键保证至多一行），
            // 未完成则 Conflict；否则无条件覆盖（竞态窗口接受，MySQL 非本计划测试矩阵）
            DatabaseBackend::MySql => {
                if let Some(existing) = self.get_for_session(tenant_id, session_id).await?
                    && GoalStatus::parse(&existing.status).is_some_and(|s| !s.is_terminal())
                {
                    return Err(AppError::Conflict("该会话已有未完成 goal".into()));
                }
                let tpl = format!(
                    "{insert} ON DUPLICATE KEY UPDATE \
                     goal_id = VALUES(goal_id), tenant_id = VALUES(tenant_id), \
                     objective = VALUES(objective), status = VALUES(status), \
                     pause_reason = NULL, token_budget = VALUES(token_budget), \
                     tokens_used = 0, run_seq = 0, consecutive_empty_runs = 0, \
                     active_seconds = 0, active_since = VALUES(active_since), \
                     created_at = VALUES(created_at), updated_at = VALUES(updated_at)"
                );
                self.conn()
                    .execute_raw(build_stmt(self.backend(), &tpl, &params))
                    .await
                    .map_err(sql_err)
                    .map(|_| ())?;
                self.get(goal_id)
                    .await?
                    .ok_or_else(|| AppError::Database("MySQL upsert 后目标行缺失".into()))
            }
            // SQLite/PG：条件 upsert——仅占位行为 complete 时覆盖（EXCLUDED 引用
            // 本次插入值），否则无行返回 → Conflict
            _ => {
                let tpl = format!(
                    "{insert} ON CONFLICT (tenant_id, session_id) DO UPDATE SET \
                     goal_id = EXCLUDED.goal_id, objective = EXCLUDED.objective, \
                     status = EXCLUDED.status, pause_reason = NULL, \
                     token_budget = EXCLUDED.token_budget, tokens_used = 0, run_seq = 0, \
                     consecutive_empty_runs = 0, active_seconds = 0, \
                     active_since = EXCLUDED.active_since, \
                     created_at = EXCLUDED.created_at, \
                     updated_at = EXCLUDED.updated_at \
                     WHERE goals.status = 5 RETURNING {COLS}"
                );
                let row = self
                    .conn()
                    .query_one_raw(build_stmt(self.backend(), &tpl, &params))
                    .await
                    .map_err(sql_err)?;
                match row {
                    Some(row) => row_to_snapshot(&row),
                    None => Err(AppError::Conflict("该会话已有未完成 goal".into())),
                }
            }
        }
    }

    /// 按 goal_id 读目标快照。
    pub async fn get(&self, goal_id: uuid::Uuid) -> AppResult<Option<GoalSnapshot>> {
        self.select_one(
            format!("SELECT {COLS} FROM goals WHERE goal_id = {{0}} LIMIT 1"),
            &[Value::Uuid(Some(goal_id))],
        )
        .await
    }

    /// 按租户 + 会话读目标快照（单会话单 goal，至多一行）。
    pub async fn get_for_session(
        &self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> AppResult<Option<GoalSnapshot>> {
        self.select_one(
            format!(
                "SELECT {COLS} FROM goals WHERE tenant_id = {{0}} AND session_id = {{1}} LIMIT 1"
            ),
            &[Value::Uuid(Some(tenant_id)), Value::Uuid(Some(session_id))],
        )
        .await
    }

    /// 清除目标（后端联动批 3，GoalBar 清除按钮落点）：删除单会话 goal 行，
    /// 返回被删快照（None = 本会话无 goal）。**complete 冻结不豁免**——清除是
    /// 用户显式销毁动作（区别于字段更新的 CASE ① 冻结语义），终态行同样可删。
    /// 归属（tenant+session）过滤进 DELETE WHERE——跨租户/跨会话不可删。
    /// 在途轮的取消由编排层（[`crate::lifecycle::GoalLifecycle::clear_goal`]）
    /// 承担（store 只管 goals 行面）。
    pub async fn delete_for_session(
        &self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> AppResult<Option<GoalSnapshot>> {
        let tpl = format!(
            "DELETE FROM goals WHERE tenant_id = {{0}} AND session_id = {{1}} RETURNING {COLS}"
        );
        match self.backend() {
            DatabaseBackend::MySql => {
                // MySQL DELETE 无 RETURNING：先读后删（两步窗口内并发覆盖的残差
                // 接受——goal 低频写面，覆盖即新目标行，删除语义不受影响）
                let Some(snap) = self.get_for_session(tenant_id, session_id).await? else {
                    return Ok(None);
                };
                let res = self
                    .conn()
                    .execute_raw(build_stmt(
                        self.backend(),
                        "DELETE FROM goals WHERE tenant_id = {0} AND session_id = {1}",
                        &[Value::Uuid(Some(tenant_id)), Value::Uuid(Some(session_id))],
                    ))
                    .await
                    .map_err(sql_err)?;
                Ok((res.rows_affected() > 0).then_some(snap))
            }
            _ => {
                let row = self
                    .conn()
                    .query_one_raw(build_stmt(
                        self.backend(),
                        &tpl,
                        &[Value::Uuid(Some(tenant_id)), Value::Uuid(Some(session_id))],
                    ))
                    .await
                    .map_err(sql_err)?;
                row.map(|r| row_to_snapshot(&r)).transpose()
            }
        }
    }

    /// goal 归属解析（`tenant_id` 直取 + `owner_user_id` 经 sessions JOIN）——
    /// 续跑 enqueue 的 `NewRun.user_id` 与 `input.tenant_id` 数据源（GoalSnapshot
    /// 不携带归属列；行不存在返回 None）。
    pub async fn ownership(
        &self,
        goal_id: uuid::Uuid,
    ) -> AppResult<Option<(uuid::Uuid, uuid::Uuid)>> {
        let row = self
            .conn()
            .query_one_raw(build_stmt(
                self.backend(),
                "SELECT g.tenant_id AS tenant_id, s.owner_user_id AS owner_user_id \
                 FROM goals g JOIN sessions s ON s.id = g.session_id \
                 WHERE g.goal_id = {0} LIMIT 1",
                &[Value::Uuid(Some(goal_id))],
            ))
            .await
            .map_err(sql_err)?;
        match row {
            Some(row) => {
                fn col(row: &QueryResult, name: &'static str) -> AppResult<uuid::Uuid> {
                    row.try_get("", name).map_err(|e| {
                        AppError::Database(format!("goals 归属读取失败（{name}）：{e}"))
                    })
                }
                Ok(Some((col(&row, "tenant_id")?, col(&row, "owner_user_id")?)))
            }
            None => Ok(None),
        }
    }

    /// 更新目标字段（外部 API / 生命周期编排共用）。
    ///
    /// - `objective = None` 表示保留原目标描述；
    /// - `status = None` 表示保留原状态；
    /// - `token_budget = None` 表示保留原预算（不提供清除入口）；
    /// - `expected_goal_id` 非空时做 CAS（防并发误改）。
    ///
    /// CASE ① 语义见模块注释；行不存在时返回 `None`（complete 终态冻结返回原快照）。
    ///
    /// 活跃段结账（追加批 2）：写前读活跃段守卫 → 业务 UPDATE → 跨 active 边界
    /// 结账（[`Self::settle_active_time`]）→ 返回结账后的最终快照。
    pub async fn update(
        &self,
        goal_id: uuid::Uuid,
        objective: Option<&str>,
        status: Option<GoalStatus>,
        token_budget: Option<i64>,
        expected_goal_id: Option<&str>,
    ) -> AppResult<Option<GoalSnapshot>> {
        if let Some(objective) = objective {
            validate_objective(objective)?;
        }
        let guard = self.active_guard(goal_id).await?;
        let cas = parse_cas(expected_goal_id)?;
        let params = [
            Value::Uuid(Some(goal_id)),
            Value::String(objective.map(|s| s.trim().to_owned())),
            Value::SmallInt(status.map(GoalStatus::as_code)),
            Value::BigInt(token_budget),
            Value::ChronoDateTimeUtc(Some(Utc::now())),
            Value::Uuid(cas),
        ];
        // CASE ①（整数码）：终态全字段冻结；budget_limited 不被 paused/blocked 覆盖；
        // 结果状态 active 且超预算立即回落；恢复 active 清空 pause_reason
        let tpl = "UPDATE goals SET \
             objective = CASE WHEN status = 5 THEN objective ELSE COALESCE({1}, objective) END, \
             token_budget = CASE WHEN status = 5 THEN token_budget ELSE COALESCE({3}, token_budget) END, \
             status = CASE \
                 WHEN status = 5 THEN status \
                 WHEN status = 4 AND {2} IN (2, 3) THEN status \
                 WHEN COALESCE({2}, status) = 1 \
                      AND COALESCE({3}, token_budget) IS NOT NULL \
                      AND tokens_used >= COALESCE({3}, token_budget) THEN 4 \
                 ELSE COALESCE({2}, status) END, \
             pause_reason = CASE \
                 WHEN COALESCE({2}, status) = 2 THEN pause_reason \
                 ELSE NULL END, \
             updated_at = {4} \
             WHERE goal_id = {0} AND ({5} IS NULL OR goal_id = {5})";
        match self.exec_update(tpl, &params).await? {
            // settle None = 无跨段结账（冻结行 no-op 等）——沿用业务 UPDATE 快照
            Some(snap) => Ok(self
                .settle_active_time(goal_id, guard, &snap)
                .await?
                .or(Some(snap))),
            None => Ok(None),
        }
    }

    /// 用户停止 = 暂停目标：仅 `active` 才写（CASE ② a），不覆盖
    /// complete/paused/blocked/budget_limited；无匹配行返回 `None`。
    /// 活跃段结账同 [`Self::update`]（active → paused 离开段结账）。
    pub async fn pause_if_active(&self, goal_id: uuid::Uuid) -> AppResult<Option<GoalSnapshot>> {
        let guard = self.active_guard(goal_id).await?;
        let tpl = "UPDATE goals SET status = 2, updated_at = {1} \
             WHERE goal_id = {0} AND status = 1";
        match self
            .exec_update(
                tpl,
                &[
                    Value::Uuid(Some(goal_id)),
                    Value::ChronoDateTimeUtc(Some(Utc::now())),
                ],
            )
            .await?
        {
            Some(snap) => Ok(self
                .settle_active_time(goal_id, guard, &snap)
                .await?
                .or(Some(snap))),
            None => Ok(None),
        }
    }

    /// 无人值守轮遇需审批命令：置 paused 并记录原因（命令文本，CASE ② b）。
    ///
    /// 仅 `active` 才写（重复触发/已暂停/已终态均为 no-op）；恢复时 `update`
    /// 的 CASE 清空原因。超长 reason 截断至列宽（不阻塞审批链路）。
    /// 活跃段结账同 [`Self::update`]（active → paused 离开段结账）。
    pub async fn pause_for_approval(
        &self,
        goal_id: uuid::Uuid,
        reason: &str,
    ) -> AppResult<Option<GoalSnapshot>> {
        let reason: String = reason.chars().take(MAX_PAUSE_REASON_CHARS).collect();
        let guard = self.active_guard(goal_id).await?;
        let tpl = "UPDATE goals SET status = 2, pause_reason = {2}, updated_at = {1} \
             WHERE goal_id = {0} AND status = 1";
        match self
            .exec_update(
                tpl,
                &[
                    Value::Uuid(Some(goal_id)),
                    Value::ChronoDateTimeUtc(Some(Utc::now())),
                    Value::String(Some(reason)),
                ],
            )
            .await?
        {
            Some(snap) => Ok(self
                .settle_active_time(goal_id, guard, &snap)
                .await?
                .or(Some(snap))),
            None => Ok(None),
        }
    }

    /// 记账：累加 tokens_used，并在**单条 UPDATE 内**原子切换 `budget_limited`
    /// （CASE ③）。返回 `(快照, 本次是否有写入)`；无匹配行（状态过滤不中 /
    /// CAS 失败）返回当前快照与 `false`。
    ///
    /// token 口径：`total_token_count` 净增量（框架 usage 已含输入+输出，计总量
    /// 不做缓存扣减）；负增量钳制为 0（只增不减），零增量不写。
    /// 活跃段结账同 [`Self::update`]（记账触顶 active → budget_limited 离开段结账）。
    pub async fn account_usage(
        &self,
        goal_id: uuid::Uuid,
        token_delta: i64,
        mode: AccountingMode,
        expected_goal_id: Option<&str>,
    ) -> AppResult<(Option<GoalSnapshot>, bool)> {
        let delta = token_delta.max(0);
        if delta == 0 {
            return Ok((self.get(goal_id).await?, false));
        }
        let guard = self.active_guard(goal_id).await?;
        let cas = parse_cas(expected_goal_id)?;
        let params = [
            Value::Uuid(Some(goal_id)),
            Value::BigInt(Some(delta)),
            Value::ChronoDateTimeUtc(Some(Utc::now())),
            Value::Uuid(cas),
        ];
        // CASE ③：记账与预算切换同条语句原子；WHERE 携带状态过滤与 CAS
        let tpl = format!(
            "UPDATE goals SET \
             tokens_used = tokens_used + {{1}}, \
             status = CASE WHEN {} AND token_budget IS NOT NULL \
                  AND tokens_used + {{1}} >= token_budget THEN 4 ELSE status END, \
             updated_at = {{2}} \
             WHERE goal_id = {{0}} AND {} AND ({{3}} IS NULL OR goal_id = {{3}})",
            mode.budget_limit_filter(),
            mode.status_filter(),
        );
        match self.exec_update(&tpl, &params).await? {
            Some(snap) => {
                let settled = self.settle_active_time(goal_id, guard, &snap).await?;
                Ok((settled.or(Some(snap)), true))
            }
            None => Ok((self.get(goal_id).await?, false)),
        }
    }

    /// 续跑轮收尾计数（CASE ④，单条 UPDATE）：active 且无进展连击 +1；
    /// 有进展清零；非 active 不动（保持原计数）。
    pub async fn record_run_outcome(
        &self,
        goal_id: uuid::Uuid,
        made_progress: bool,
    ) -> AppResult<Option<GoalSnapshot>> {
        let tpl = "UPDATE goals SET \
             consecutive_empty_runs = CASE \
                 WHEN status = 1 AND NOT {1} THEN consecutive_empty_runs + 1 \
                 WHEN status = 1 THEN 0 \
                 ELSE consecutive_empty_runs END, \
             updated_at = {2} \
             WHERE goal_id = {0}";
        self.exec_update(
            tpl,
            &[
                Value::Uuid(Some(goal_id)),
                Value::Bool(Some(made_progress)),
                Value::ChronoDateTimeUtc(Some(Utc::now())),
            ],
        )
        .await
    }

    /// 续跑轮序号递增（enqueue 幂等键成分）：仅 `active`（返回新值）；
    /// 非 active/不存在返回 `None`（run_seq 不动；非租约语义，D9）。
    pub async fn bump_run_seq(&self, goal_id: uuid::Uuid) -> AppResult<Option<i64>> {
        let tpl = "UPDATE goals SET run_seq = run_seq + 1, updated_at = {1} \
             WHERE goal_id = {0} AND status = 1";
        Ok(self
            .exec_update(
                tpl,
                &[
                    Value::Uuid(Some(goal_id)),
                    Value::ChronoDateTimeUtc(Some(Utc::now())),
                ],
            )
            .await?
            .map(|snap| snap.run_seq))
    }

    // ---------- 内部：统一语句执行与行映射 ----------

    /// 活跃段守卫（结账判定的读旧面）：status 是否 active + 在途活跃段起点。
    /// 行不存在返回 None（结账按 no-op 处理——无行可结）。
    async fn active_guard(
        &self,
        goal_id: uuid::Uuid,
    ) -> AppResult<Option<(bool, Option<DateTime<Utc>>)>> {
        let row = self
            .conn()
            .query_one_raw(build_stmt(
                self.backend(),
                "SELECT status, active_since FROM goals WHERE goal_id = {0} LIMIT 1",
                &[Value::Uuid(Some(goal_id))],
            ))
            .await
            .map_err(sql_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        fn col<T: TryGetable>(row: &QueryResult, name: &'static str) -> AppResult<T> {
            row.try_get("", name)
                .map_err(|e| AppError::Database(format!("goals 守卫读取失败（{name}）：{e}")))
        }
        let status: i16 = col(&row, "status")?;
        Ok(Some((
            status == GoalStatus::Active.as_code(),
            col(&row, "active_since")?,
        )))
    }

    /// 活跃段结账（追加批 2，GoalBar 已用时长精确计量）：业务 UPDATE 的后置
    /// 旁路写——跨 active 边界时维护 `active_seconds`（累计段）与 `active_since`
    /// （在途段起点）。
    /// - 旧 active → 新非 active（pause/blocked/budget_limited/complete）：结账
    ///   `active_seconds += now - active_since`、清 `active_since`；
    /// - 旧非 active → 新 active（resume 解除）：起段 `active_since = now`；
    /// - 同侧（active→active 连续段 / 非活跃→非活跃）：no-op 不写库。
    ///
    /// 秒差在 Rust 侧计算（整数参数进 SQL——免三方言日期差表达式分支）；竞态
    /// 窗口（守卫读与结账写之间行被并发改）由 WHERE 的 `active_since IS [NOT]
    /// NULL` 条件守门——miss 即 no-op（goal 低频写面 + 同会话 worker 串行，
    /// 展示计量非计费口径，短暂误差无害）。结账写成功返回重读后的最终快照
    /// （快照的 time_used_seconds 含结账结果）；no-op 返回 None（调用方沿用
    /// 业务 UPDATE 快照）。
    async fn settle_active_time(
        &self,
        goal_id: uuid::Uuid,
        guard: Option<(bool, Option<DateTime<Utc>>)>,
        next: &GoalSnapshot,
    ) -> AppResult<Option<GoalSnapshot>> {
        let Some((was_active, active_since)) = guard else {
            return Ok(None); // 行不存在：业务 UPDATE 已 no-op，无账可结
        };
        let now_active = GoalStatus::parse(&next.status).is_some_and(|s| s == GoalStatus::Active);
        let now = Utc::now();
        let touched = if was_active && !now_active {
            // 离开 active：结账在途段（起点缺失按 0 秒结——防御异常行）
            let delta = active_since
                .map(|since| (now - since).num_seconds().max(0))
                .unwrap_or(0);
            let res = self
                .conn()
                .execute_raw(build_stmt(
                    self.backend(),
                    "UPDATE goals SET active_seconds = active_seconds + {1}, \
                     active_since = NULL, updated_at = {2} \
                     WHERE goal_id = {0} AND active_since IS NOT NULL",
                    &[
                        Value::Uuid(Some(goal_id)),
                        Value::BigInt(Some(delta)),
                        Value::ChronoDateTimeUtc(Some(now)),
                    ],
                ))
                .await
                .map_err(sql_err)?;
            res.rows_affected() > 0
        } else if !was_active && now_active {
            // 进入 active：起段（活跃段已在途则不动——连续段语义）
            let res = self
                .conn()
                .execute_raw(build_stmt(
                    self.backend(),
                    "UPDATE goals SET active_since = {1}, updated_at = {1} \
                     WHERE goal_id = {0} AND active_since IS NULL",
                    &[
                        Value::Uuid(Some(goal_id)),
                        Value::ChronoDateTimeUtc(Some(now)),
                    ],
                ))
                .await
                .map_err(sql_err)?;
            res.rows_affected() > 0
        } else {
            false
        };
        if touched {
            // 结账/起段已落库——重读快照对齐派生口径（time_used_seconds 含结账
            // 结果；在途段随清段归零、随起段从 0 起算）
            Ok(self.get(goal_id).await?)
        } else {
            Ok(None)
        }
    }

    /// 单行 SELECT（QueryResult → GoalSnapshot）。
    async fn select_one(&self, sql: String, params: &[Value]) -> AppResult<Option<GoalSnapshot>> {
        let row = self
            .conn()
            .query_one_raw(build_stmt(self.backend(), &sql, params))
            .await
            .map_err(sql_err)?;
        row.map(|r| row_to_snapshot(&r)).transpose()
    }

    /// 执行 UPDATE 模板并返回更新后快照：首参恒为 goal_id（结构性约定）。
    /// SQLite/PG 追加 `RETURNING {COLS}`；MySQL UPDATE 无 RETURNING——
    /// 按影响行数判断命中后按主键读回。
    async fn exec_update(
        &self,
        template: &str,
        params: &[Value],
    ) -> AppResult<Option<GoalSnapshot>> {
        match self.backend() {
            DatabaseBackend::MySql => {
                let res = self
                    .conn()
                    .execute_raw(build_stmt(self.backend(), template, params))
                    .await
                    .map_err(sql_err)?;
                if res.rows_affected() == 0 {
                    return Ok(None);
                }
                self.select_one(
                    format!("SELECT {COLS} FROM goals WHERE goal_id = {{0}} LIMIT 1"),
                    &[params[0].clone()],
                )
                .await
            }
            _ => {
                let sql = format!("{template} RETURNING {COLS}");
                let row = self
                    .conn()
                    .query_one_raw(build_stmt(self.backend(), &sql, params))
                    .await
                    .map_err(sql_err)?;
                row.map(|r| row_to_snapshot(&r)).transpose()
            }
        }
    }
}

// ---------- 方言适配 ----------

/// 逻辑占位符语句构造：模板中 `{N}`（N 从 0 起）替换为后端方言占位符。
/// - SQLite：`?N`（编号可复用，同编号只登记一次值）；
/// - PG：`$N`（同上）；
/// - MySQL：无编号复用，每次出现展开 `?` 并重复登记值。
fn build_stmt(backend: DatabaseBackend, template: &str, params: &[Value]) -> Statement {
    let mut sql = template.to_string();
    let mut values = Vec::with_capacity(params.len());
    for (i, v) in params.iter().enumerate() {
        let marker = format!("{{{i}}}");
        match backend {
            DatabaseBackend::Postgres => {
                sql = sql.replace(&marker, &format!("${}", i + 1));
                values.push(v.clone());
            }
            DatabaseBackend::Sqlite => {
                sql = sql.replace(&marker, &format!("?{}", i + 1));
                values.push(v.clone());
            }
            // MySQL（及未来后端兜底）：无编号复用，每次出现展开 `?` 并重复登记值
            _ => {
                while sql.contains(&marker) {
                    sql = sql.replacen(&marker, "?", 1);
                    values.push(v.clone());
                }
            }
        }
    }
    Statement::from_sql_and_values(backend, sql, values)
}

/// SQL 执行错误归一（`AppError::Database` 出口）。
fn sql_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(format!("goals SQL 执行失败：{e}"))
}

// ---------- 校验与行映射 ----------

/// 目标描述校验：trim 后非空且 ≤ [`MAX_OBJECTIVE_CHARS`] 字符；返回 trim 后文本。
fn validate_objective(value: &str) -> AppResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AppError::Invalid("goal objective 不得为空".into()));
    }
    if trimmed.chars().count() > MAX_OBJECTIVE_CHARS {
        return Err(AppError::Invalid(format!(
            "goal objective 长度不得超过 {MAX_OBJECTIVE_CHARS} 字符"
        )));
    }
    Ok(trimmed.to_string())
}

/// CAS 参数解析：None/空串 = 无 CAS；非空必须为合法 UUID。
fn parse_cas(expected_goal_id: Option<&str>) -> AppResult<Option<uuid::Uuid>> {
    match expected_goal_id {
        None | Some("") => Ok(None),
        Some(s) => uuid::Uuid::parse_str(s)
            .map(Some)
            .map_err(|e| AppError::Invalid(format!("expected_goal_id 非法 UUID：{e}"))),
    }
}

/// QueryResult → wire `GoalSnapshot`（时间 RFC3339；非法状态码归 Database 错误）。
fn row_to_snapshot(row: &QueryResult) -> AppResult<GoalSnapshot> {
    fn col<T: TryGetable>(row: &QueryResult, name: &'static str) -> AppResult<T> {
        row.try_get("", name)
            .map_err(|e| AppError::Database(format!("goals 行读取失败（{name}）：{e}")))
    }
    let status_code: i16 = col(row, "status")?;
    let status = GoalStatus::from_code(status_code)
        .ok_or_else(|| AppError::Database(format!("非法 goal status 码：{status_code}")))?;
    let created_at: DateTime<Utc> = col(row, "created_at")?;
    let updated_at: DateTime<Utc> = col(row, "updated_at")?;
    let goal_id: uuid::Uuid = col(row, "goal_id")?;
    let session_id: uuid::Uuid = col(row, "session_id")?;
    // 活跃时长派生（追加批 2）：累计段 + 在途段（active_since 非空时加算
    // now - 起点，钳 0 防时钟回拨负数）——GoalBar 精确计量数据源
    let active_seconds: i64 = col(row, "active_seconds")?;
    let active_since: Option<DateTime<Utc>> = col(row, "active_since")?;
    let time_used_seconds = match active_since {
        Some(since) => active_seconds.saturating_add((Utc::now() - since).num_seconds().max(0)),
        None => active_seconds,
    };
    Ok(GoalSnapshot {
        goal_id: goal_id.to_string(),
        session_id: session_id.to_string(),
        objective: col(row, "objective")?,
        status: status.as_str().to_string(),
        pause_reason: col(row, "pause_reason")?,
        token_budget: col(row, "token_budget")?,
        tokens_used: col(row, "tokens_used")?,
        run_seq: col(row, "run_seq")?,
        consecutive_empty_runs: col(row, "consecutive_empty_runs")?,
        time_used_seconds,
        created_at: created_at.to_rfc3339(),
        updated_at: updated_at.to_rfc3339(),
    })
}
