//! 存储后端句柄、`SteerInboxStore`（含 PG 建表 advisory lock 与 steer 状态回收）、
//! 以及 `SliceRunStore` 装饰器（M-1 pre-park 心跳刷新 + directive 单次 finish 翻译）。

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::run_store::{RUN_NOT_FOUND_CODE, RUN_STALE_EPOCH_CODE, run_not_found_error};
use adk_core::{
    ActionLedger, ActionOutcome, ActionRecord, ApprovalStore, DurableRunStore, Enqueued, NewRun,
    RunCheckpointRef, RunFilter, RunOutcome, RunRecord, RunState,
};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row as _;
use util::{AppError, AppResult};

use super::{DIRECTIVE_KEY, DynRunStore, adk_to_app};

// ---------------------------------------------------------------------------
// NativeStores：框架原生 SQL run / approval / action-ledger store + 自建 steer/终态标记表
// ---------------------------------------------------------------------------

pub struct NativeStores {
    pub inner_runs: Arc<dyn DurableRunStore>,
    pub approvals: Arc<dyn ApprovalStore>,
    pub action_ledger: Arc<dyn ActionLedger>,
    pub steer: SteerInboxStore,
}

impl fmt::Debug for NativeStores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeStores").finish_non_exhaustive()
    }
}

impl NativeStores {
    pub async fn connect_sqlite(database_url: &str) -> AppResult<Self> {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
        use std::str::FromStr as _;
        let opts = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| AppError::Database(format!("sqlite url 解析失败：{e}")))?
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(30))
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(30))
            .connect_with(opts)
            .await
            .map_err(|e| AppError::Database(format!("sqlite pool 连接失败：{e}")))?;
        Self::from_sqlite_pool(pool).await
    }

    pub async fn from_sqlite_pool(pool: sqlx::SqlitePool) -> AppResult<Self> {
        let runs = adk_session::SqliteRunStore::from_pool(pool.clone());
        runs.migrate().await.map_err(|e| adk_to_app(&e))?;
        let approvals = adk_session::SqliteApprovalStore::from_pool(pool.clone());
        approvals.migrate().await.map_err(|e| adk_to_app(&e))?;
        let ledger = adk_session::SqliteActionLedger::from_pool(pool.clone());
        ledger.migrate().await.map_err(|e| adk_to_app(&e))?;
        let ledger = Arc::new(HeldResumableActionLedger::new(
            Arc::new(ledger),
            LedgerPool::Sqlite(pool.clone()),
        ));
        let steer = SteerInboxStore::Sqlite(pool);
        steer.migrate().await?;
        Ok(Self {
            inner_runs: Arc::new(runs),
            approvals: Arc::new(approvals),
            action_ledger: ledger,
            steer,
        })
    }

    #[cfg(feature = "postgres")]
    pub async fn connect_postgres(dsn: &str) -> AppResult<Self> {
        let pool = sqlx::PgPool::connect(dsn)
            .await
            .map_err(|e| AppError::Database(format!("pg pool 连接失败：{e}")))?;
        Self::from_pg_pool(pool).await
    }

    #[cfg(feature = "postgres")]
    pub async fn from_pg_pool(pool: sqlx::PgPool) -> AppResult<Self> {
        let runs = adk_session::PostgresRunStore::from_pool(pool.clone());
        runs.migrate().await.map_err(|e| adk_to_app(&e))?;
        let approvals = adk_session::PostgresApprovalStore::from_pool(pool.clone());
        approvals.migrate().await.map_err(|e| adk_to_app(&e))?;
        let ledger = adk_session::PostgresActionLedger::from_pool(pool.clone());
        ledger.migrate().await.map_err(|e| adk_to_app(&e))?;
        let ledger = Arc::new(HeldResumableActionLedger::new(
            Arc::new(ledger),
            LedgerPool::Postgres(pool.clone()),
        ));
        let steer = SteerInboxStore::Postgres(pool);
        steer.migrate().await?;
        Ok(Self {
            inner_runs: Arc::new(runs),
            approvals: Arc::new(approvals),
            action_ledger: ledger,
            steer,
        })
    }

    /// F2 重挂重置：清除单条 held-key ledger 记录（任意 outcome——含恢复重入
    /// 返回 pending 响应被框架 completion 误记为 Succeeded 的虚报残迹）。
    /// SQLite/PG 双池（键为内部受控形态，无外部拼接面）。
    pub async fn sweep_held_ledger_record(&self, key: &str) {
        match &self.steer {
            SteerInboxStore::Sqlite(pool) => {
                let _ = sqlx::query("DELETE FROM adk_action_ledger WHERE idempotency_key = ?")
                    .bind(key)
                    .execute(pool)
                    .await;
            }
            #[cfg(feature = "postgres")]
            SteerInboxStore::Postgres(pool) => {
                let _ = sqlx::query("DELETE FROM adk_action_ledger WHERE idempotency_key = $1")
                    .bind(key)
                    .execute(pool)
                    .await;
            }
        }
    }

    /// F2 定点复审收窄：**可辨虚报**回填清除——仅当 transcript 中该 call 的最终
    /// 持久化 function 响应为 confirmation_pending（held 回执，= 该重入从未执行，
    /// 无 stdout/exitCode）时才清除 held-key 行；最终响应为真实执行回执
    /// （stdout/exitCode 已持久化）→ 真执行 Succeeded 行幸存（非原子窗口
    /// complete→append→park 的时序下不可清除——判别读取的是已持久化终态，
    /// 与 QA hasRealStdoutFin 判据同源）；无响应记录（最早窗）→ 保守不清，
    /// 恢复 begin 撞行走重放拒绝（诚实幂等，不虚报成功）。
    /// 返回 true = 已清除（可证虚报）；false = 幸存/未命中（真行保留）。
    pub async fn sweep_held_ledger_record_if_unexecuted(
        &self,
        events: &[adk_core::Event],
        call_id: &str,
        held_key: &str,
    ) -> bool {
        // 判定收窄（定点复审方向一）：仅当 transcript 最终持久化响应=
        // confirmation_pending（该重入从未执行）时清除——真执行行幸存。
        let verdict = classify_held_call_response(events, Some(call_id));
        if verdict != HeldResponseVerdict::PendingHold {
            return false; // 真执行 / 无记录：绝不清除无法证明为虚报的行
        }
        self.sweep_held_ledger_record(held_key).await;
        true
    }
}

/// held 调用响应持久化形态判别（F2 定点复审收窄的判定依据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldResponseVerdict {
    /// 最终持久化响应=真实执行回执（非 confirmation_pending）——真执行已持久化，
    /// 其 ledger Succeeded 行为真执行终态，任何时序下不可清除。
    Executed,
    /// 最终持久化响应=confirmation_pending（held 回执）——该重入从未执行，
    /// 其 ledger Succeeded 行必为「completion 误记 pending 响应」的虚报。
    PendingHold,
    /// 该 call 无任何持久化 function 响应——无法证明为虚报（保守不清）。
    Unrecorded,
}

/// 按 call_id 判别 transcript 中该 call 的最终持久化 function 响应形态
/// （逆序取最后一条 id 精确匹配的 FunctionResponse；响应从未持久化=Unrecorded）。
pub fn classify_held_call_response(
    events: &[adk_core::Event],
    function_call_id: Option<&str>,
) -> HeldResponseVerdict {
    use adk_core::Part;
    let mut verdict = HeldResponseVerdict::Unrecorded;
    for ev in events {
        if ev.llm_response.partial {
            continue;
        }
        let Some(content) = &ev.llm_response.content else {
            continue;
        };
        for part in &content.parts {
            if let Part::FunctionResponse {
                function_response,
                id,
                ..
            } = part
            {
                let matches = match (id.as_deref(), function_call_id) {
                    (Some(resp_id), Some(want)) => resp_id == want,
                    _ => false,
                };
                if matches {
                    verdict = if adk_core::is_confirmation_pending(&function_response.response) {
                        HeldResponseVerdict::PendingHold
                    } else {
                        HeldResponseVerdict::Executed
                    };
                }
            }
        }
    }
    verdict
}

// ---------------------------------------------------------------------------
// HeldResumableActionLedger：护栏判定面豁免装饰器（QA item234 F2 返工定点）
// ---------------------------------------------------------------------------

/// F2 护栏豁免语义（审批恢复重入的合法化，非放行一切）：
///
/// 框架防重护栏（`begin_ledgered_call`）对「ledger 中已存在 begun-no-outcome
/// 记录」的重放调用一律以 `outcome_unknown` 拒绝。审批恢复链上该判定存在一个
/// 结构性误伤面：**审批单状态机**为 hold（SQL pending 在册 + 窄卡未决）→
/// approve（窄/SQL 决定写入，单次消费）→ **恢复重入（执行）** → 终态；而恢复
/// 重入的 ledger 键恒为 held-family（`…/held/{call_id}/{指纹}`）——此前任何一次
/// 「begin 之后未到终态即被决定面割裂打断」的重入（恢复扫描取空后再停靠、双
/// attempt 竞态等）都会在 held 键下留下 begun-no-outcome 残迹，令**携带批准
/// 决定的合法重入**被护栏当成「可能已生效的重复调用」拒绝 → 批准后永不执行
/// （QA item226/234 F2，4/4 真机复现）。
///
/// 豁免判据（三重限定，非无条件放行）：
/// ① 键必须属 held-family（`…/held/…`——只有走过审批停靠的调用才有该形态键）；
/// ② 残迹必须为 NULL-outcome（begun-no-outcome——**已终态记录不受影响**：
///    Succeeded/Failed 的重放仍被 `already_succeeded`/`already_failed` 拒绝，
///    真重复调用的防重保护完整保留）；
/// ③ 放行后的执行恰一次性仍由窄决定单次消费（`take_decision` CAS）承担。
///
/// 即：审批单 approve 之后，held 键下的 NULL-outcome 残迹 = 「前次恢复被打断
/// 的残迹」而非「已执行证据」，begin 时清除让位给携带批准决定的重入。
#[derive(Debug)]
pub(crate) struct HeldResumableActionLedger {
    inner: Arc<dyn ActionLedger>,
    pool: LedgerPool,
}

#[derive(Debug, Clone)]
pub(crate) enum LedgerPool {
    Sqlite(sqlx::SqlitePool),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::PgPool),
}

impl LedgerPool {
    /// 清除指定 held 键下 NULL-outcome 残迹（已完成记录不受影响）。
    async fn sweep_stale_held_begin(&self, key: &str) -> u64 {
        let sql = "DELETE FROM adk_action_ledger \
             WHERE idempotency_key = PLACEHOLDER AND outcome IS NULL";
        let sql = sql.replace(
            "PLACEHOLDER",
            match self {
                Self::Sqlite(_) => "?",
                #[cfg(feature = "postgres")]
                Self::Postgres(_) => "$1",
            },
        );
        match self {
            Self::Sqlite(pool) => sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .bind(key)
                .execute(pool)
                .await
                .map(|r| r.rows_affected())
                .unwrap_or(0),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .bind(key)
                .execute(pool)
                .await
                .map(|r| r.rows_affected())
                .unwrap_or(0),
        }
    }
}

impl HeldResumableActionLedger {
    pub(crate) fn new(inner: Arc<dyn ActionLedger>, pool: LedgerPool) -> Self {
        Self { inner, pool }
    }
}

#[async_trait::async_trait]
impl ActionLedger for HeldResumableActionLedger {
    async fn begin(&self, record: &ActionRecord) -> adk_core::Result<()> {
        self.inner.begin(record).await
    }

    async fn complete(&self, key: &str, outcome: ActionOutcome) -> adk_core::Result<()> {
        self.inner.complete(key, outcome).await
    }

    async fn get(&self, key: &str) -> adk_core::Result<Option<ActionRecord>> {
        // 护栏判定面豁免（F2）在判定读取处生效：held 键 + NULL-outcome 残迹
        // （前次恢复被决定面割裂打断的残迹，从未执行）先清再读——重放判定由
        // 「无记录」转为放行 begin，携带批准决定的恢复重入得以真执行。已终态
        // 记录（Succeeded/Failed）不受影响，真重复调用的防重保护完整保留。
        if key.contains("/held/") {
            self.pool.sweep_stale_held_begin(key).await;
        }
        self.inner.get(key).await
    }
}

// ---------------------------------------------------------------------------
// SteerInboxStore：跨节点 steer 共享收件箱 + 终态原子标记表（同池、同事务迁移）
// ---------------------------------------------------------------------------

/// PG 固定 advisory lock key（M-4③）：多节点冷启动并发 migrate 串行化，防并发建表撞系统目录。
#[cfg(feature = "postgres")]
const STEER_PG_MIGRATION_LOCK: i64 = 729_417_365_001;

const STEER_DDL: &str = "\
CREATE TABLE IF NOT EXISTS adk_native_steer_inbox (\
    steer_id TEXT PRIMARY KEY, \
    app_name TEXT NOT NULL, \
    user_id TEXT NOT NULL, \
    session_id TEXT NOT NULL, \
    text TEXT NOT NULL, \
    payload TEXT, \
    status TEXT NOT NULL, \
    created_at_us BIGINT NOT NULL, \
    dispatched_at_us BIGINT, \
    dispatched_run_id TEXT, \
    marker_steer_id TEXT)";

const STEER_INDEX_DDL: &str = "\
CREATE INDEX IF NOT EXISTS adk_native_steer_session \
    ON adk_native_steer_inbox (app_name, user_id, session_id, status)";

/// `pending_sessions` 语句常量（H-1 修法：`GROUP BY + MIN AS first_us + ORDER BY
/// first_us`——SQLite/PG 双方言合法、保持会话 FIFO 公平；**不得回退**为
/// `SELECT DISTINCT ... ORDER BY created_at_us`：PG 强制 DISTINCT 的 ORDER BY
/// 表达式在 select 列表（SQLSTATE 42P10）运行期必错。模块级常量供防回归锚静态
/// 校验（stores.rs 文件尾 tests：断言无 DISTINCT、排序目标在 select 列表，并在
/// 真实 SQLite 库上可执行且语义 = 去重 + 按首条 pending 行 FIFO）。
pub(crate) const STEER_PENDING_SESSIONS_SQL: &str = "\
    SELECT app_name, user_id, session_id, MIN(created_at_us) AS first_us \
    FROM adk_native_steer_inbox \
    WHERE status = 'pending' \
    GROUP BY app_name, user_id, session_id \
    ORDER BY first_us \
    LIMIT 64";

const MARKER_DDL: &str = "\
CREATE TABLE IF NOT EXISTS adk_native_terminal_marks (\
    marker_key TEXT PRIMARY KEY, \
    created_at_us BIGINT NOT NULL)";

const MARKER_SESSION_INDEX_DDL: &str = "\
CREATE INDEX IF NOT EXISTS adk_native_terminal_marks_session \
    ON adk_native_terminal_marks (session_id, completed_at_us)";

const MARKER_CREATED_INDEX_DDL: &str = "\
CREATE INDEX IF NOT EXISTS adk_native_terminal_marks_created \
    ON adk_native_terminal_marks (created_at_us)";

const EXTRA_STEER_COLUMN_NAMES: [&str; 4] = [
    "dispatched_at_us",
    "dispatched_run_id",
    "marker_steer_id",
    "payload",
];
const SQLITE_ADD_COLUMN_SQL: [&str; 4] = [
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN dispatched_at_us BIGINT",
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN dispatched_run_id TEXT",
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN marker_steer_id TEXT",
    // 期B B3 steer 多模态：附件载荷（JSON，含 base64 字节——与 durable run input
    // 同形态，跨节点/崩溃恢复不丢图）。存量库经补列机制无损演进。
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN payload TEXT",
];
#[cfg(feature = "postgres")]
const PG_ADD_COLUMN_SQL: [&str; 4] = [
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN IF NOT EXISTS dispatched_at_us BIGINT",
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN IF NOT EXISTS dispatched_run_id TEXT",
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN IF NOT EXISTS marker_steer_id TEXT",
    "ALTER TABLE adk_native_steer_inbox ADD COLUMN IF NOT EXISTS payload TEXT",
];

/// 终态标记表增量列（M-P1-1 `session_id` 定位 + `completed_at_us` 区分「抢占中」与「行/帧均已完成」）。
const EXTRA_MARKER_COLUMN_NAMES: [&str; 2] = ["session_id", "completed_at_us"];
const SQLITE_MARKER_ADD_SQL: [&str; 2] = [
    "ALTER TABLE adk_native_terminal_marks ADD COLUMN session_id TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE adk_native_terminal_marks ADD COLUMN completed_at_us BIGINT",
];
#[cfg(feature = "postgres")]
const PG_MARKER_ADD_SQL: [&str; 2] = [
    "ALTER TABLE adk_native_terminal_marks ADD COLUMN IF NOT EXISTS session_id TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE adk_native_terminal_marks ADD COLUMN IF NOT EXISTS completed_at_us BIGINT",
];

#[derive(Clone)]
pub enum SteerInboxStore {
    Sqlite(sqlx::SqlitePool),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::PgPool),
}

impl fmt::Debug for SteerInboxStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteerInboxStore").finish()
    }
}

pub(crate) struct PendingSteer {
    pub steer_id: String,
    pub text: String,
    pub marker_steer_id: Option<String>,
    /// steer 多模态附件（期B B3）：`payload` 列 JSON 的反序列化产物；存量行/纯
    /// 文本 steer 为空——桥投递时据此拼 Content 的图片 part 与 follow-up 的
    /// RunInput.attachments。
    pub attachments: Vec<attachments::AttachmentInput>,
}

/// steer 附件载荷编码（期B B3）：`[{id, filename, mime_type, bytes_b64}]` JSON——
/// 与 durable run input 的附件形态逐字段一致（`run_input_to_json` 同构），崩溃
/// 恢复/跨节点投递不丢图。空集返回 None（列存 NULL）。
pub(crate) fn steer_attachments_payload(atts: &[attachments::AttachmentInput]) -> Option<String> {
    if atts.is_empty() {
        return None;
    }
    use base64::Engine as _;
    let arr: Vec<serde_json::Value> = atts
        .iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id,
                "filename": a.filename,
                "mime_type": a.mime_type,
                "bytes_b64": base64::engine::general_purpose::STANDARD.encode(&a.bytes),
            })
        })
        .collect();
    Some(serde_json::Value::Array(arr).to_string())
}

/// steer 附件载荷解码（容忍畸形条目：跳过解析失败的元素，不致命——文本仍投递）。
pub(crate) fn steer_attachments_from_payload(
    payload: &str,
) -> Option<Vec<attachments::AttachmentInput>> {
    let arr = serde_json::from_str::<serde_json::Value>(payload)
        .ok()?
        .as_array()?
        .to_vec();
    use base64::Engine as _;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = item
            .get("id")
            .and_then(|v| v.as_str())
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let filename = item
            .get("filename")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let mime_type = item
            .get("mime_type")
            .and_then(|v| v.as_str())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = item
            .get("bytes_b64")
            .and_then(|v| v.as_str())
            .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
            .unwrap_or_default();
        out.push(attachments::AttachmentInput {
            id,
            filename,
            mime_type,
            bytes,
        });
    }
    Some(out)
}

pub(crate) struct StaleSteer {
    pub steer_id: String,
    /// P3 M-P1-4②：领取引用 = `durable_run_id:lease_epoch`（旧二进制遗留行为裸
    /// durable_run_id，无 epoch 后缀——`split_dispatched_ref` 兼容解析）。
    pub dispatched_run_id: Option<String>,
    pub marker_steer_id: Option<String>,
    /// 回收判活/兜底转投所需的身份三元组（常驻 reconcile 无活跃 attempt 上下文，
    /// 直接取行自带身份构造 `AdkIdentity` 查会话 marker）。
    pub app_name: String,
    pub user_id: String,
    pub session_id: String,
}

/// P3 M-P1-4②：`dispatched_run_id` 列的领取引用形态 = `durable_run_id:lease_epoch`。
pub(crate) fn format_dispatched_ref(durable_run_id: &str, epoch: u64) -> String {
    format!("{durable_run_id}:{epoch}")
}

/// 解析领取引用 → (durable_run_id, Option<epoch>)：带合法数字后缀按
/// `durable:epoch` 拆（durable run id 为 UUID 形态不含 `:`）；裸 run id（旧二进制
/// 遗留行）epoch 返回 None，回收判活回退旧口径（只看 state == Running）。
pub(crate) fn split_dispatched_ref(rec: &str) -> (&str, Option<u64>) {
    match rec.rsplit_once(':') {
        Some((durable, epoch))
            if !epoch.is_empty()
                && epoch.bytes().all(|b| b.is_ascii_digit())
                && !durable.is_empty() =>
        {
            let e = epoch.parse::<u64>().ok();
            match e {
                Some(e) => (durable, Some(e)),
                // 超出 u64 的数字串：保守按无 epoch（旧口径）处理
                None => (rec, None),
            }
        }
        _ => (rec, None),
    }
}

impl SteerInboxStore {
    pub fn sqlite_pool(&self) -> Option<&sqlx::SqlitePool> {
        match self {
            Self::Sqlite(pool) => Some(pool),
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => None,
        }
    }

    /// 迁移：PG 包事务级 `pg_advisory_xact_lock` 且所有 DDL 在同事务执行；SQLite 用
    /// 显式 `BEGIN IMMEDIATE` 写事务串行化多进程冷启动建表/补列（M-4③）。仅在 server
    /// 启动装配阶段执行一次，worker 运行期不并发裸跑 DDL。
    pub async fn migrate(&self) -> AppResult<()> {
        match self {
            Self::Sqlite(pool) => self.migrate_sqlite(pool).await,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => self.migrate_pg(pool).await,
        }
    }

    async fn migrate_sqlite(&self, pool: &sqlx::SqlitePool) -> AppResult<()> {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|e| AppError::Database(format!("steer 迁移取连接失败：{e}")))?;
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *conn)
            .await
            .map_err(|e| AppError::Database(format!("steer BEGIN IMMEDIATE 失败：{e}")))?;
        let result =
            async {
                for sql in [STEER_DDL, STEER_INDEX_DDL, MARKER_DDL] {
                    sqlx::query(sql)
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| AppError::Database(format!("steer/标记表 DDL 失败：{e}")))?;
                }
                let existing: Vec<String> =
                    sqlx::query("SELECT name FROM pragma_table_info('adk_native_steer_inbox')")
                        .fetch_all(&mut *conn)
                        .await
                        .map_err(|e| AppError::Database(format!("steer 列探测失败：{e}")))?
                        .into_iter()
                        .map(|r| r.get::<String, _>(0))
                        .collect();
                for (col, ddl) in EXTRA_STEER_COLUMN_NAMES
                    .iter()
                    .zip(SQLITE_ADD_COLUMN_SQL.iter())
                {
                    if !existing.iter().any(|c| c == col) {
                        sqlx::query(*ddl).execute(&mut *conn).await.map_err(|e| {
                            AppError::Database(format!("steer 补列 {col} 失败：{e}"))
                        })?;
                    }
                }
                let existing_marks: Vec<String> =
                    sqlx::query("SELECT name FROM pragma_table_info('adk_native_terminal_marks')")
                        .fetch_all(&mut *conn)
                        .await
                        .map_err(|e| AppError::Database(format!("标记表列探测失败：{e}")))?
                        .into_iter()
                        .map(|r| r.get::<String, _>(0))
                        .collect();
                for (col, ddl) in EXTRA_MARKER_COLUMN_NAMES
                    .iter()
                    .zip(SQLITE_MARKER_ADD_SQL.iter())
                {
                    if !existing_marks.iter().any(|c| c == col) {
                        sqlx::query(*ddl).execute(&mut *conn).await.map_err(|e| {
                            AppError::Database(format!("标记表补列 {col} 失败：{e}"))
                        })?;
                    }
                }
                for sql in [MARKER_SESSION_INDEX_DDL, MARKER_CREATED_INDEX_DDL] {
                    sqlx::query(sql)
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| AppError::Database(format!("标记表索引 DDL 失败：{e}")))?;
                }
                Ok(())
            }
            .await;
        match result {
            Ok(()) => {
                sqlx::query("COMMIT")
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| AppError::Database(format!("steer COMMIT 失败：{e}")))?;
                Ok(())
            }
            Err(e) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(e)
            }
        }
    }

    #[cfg(feature = "postgres")]
    async fn migrate_pg(&self, pool: &sqlx::PgPool) -> AppResult<()> {
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| AppError::Database(format!("steer 迁移事务开启失败：{e}")))?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(STEER_PG_MIGRATION_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(format!("pg_advisory_xact_lock 失败：{e}")))?;
        for sql in [STEER_DDL, STEER_INDEX_DDL, MARKER_DDL] {
            sqlx::query(sql)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(format!("PG steer/标记表 DDL 失败：{e}")))?;
        }
        for ddl in PG_ADD_COLUMN_SQL {
            sqlx::query(ddl)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(format!("PG steer 补列失败：{e}")))?;
        }
        for ddl in PG_MARKER_ADD_SQL {
            sqlx::query(ddl)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(format!("PG 标记表补列失败：{e}")))?;
        }
        for sql in [MARKER_SESSION_INDEX_DDL, MARKER_CREATED_INDEX_DDL] {
            sqlx::query(sql)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(format!("PG 标记表索引 DDL 失败：{e}")))?;
        }
        tx.commit()
            .await
            .map_err(|e| AppError::Database(format!("steer 迁移提交失败：{e}")))?;
        Ok(())
    }

    pub(crate) async fn enqueue(
        &self,
        tenant_id: uuid::Uuid,
        user_id: uuid::Uuid,
        session_id: uuid::Uuid,
        text: &str,
        payload: Option<&str>,
    ) -> AppResult<String> {
        let steer_id = uuid::Uuid::now_v7().to_string();
        let now_us = Utc::now().timestamp_micros();
        let app = tenant_id.to_string();
        let user = user_id.to_string();
        let sid = session_id.to_string();
        const SQL: &str = "INSERT INTO adk_native_steer_inbox \
             (steer_id, app_name, user_id, session_id, text, payload, status, created_at_us) \
             VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7)";
        match self {
            Self::Sqlite(pool) => {
                sqlx::query(SQL)
                    .bind(&steer_id)
                    .bind(&app)
                    .bind(&user)
                    .bind(&sid)
                    .bind(text)
                    .bind(payload)
                    .bind(now_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 入箱失败：{e}")))?;
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                sqlx::query(SQL)
                    .bind(&steer_id)
                    .bind(&app)
                    .bind(&user)
                    .bind(&sid)
                    .bind(text)
                    .bind(payload)
                    .bind(now_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 入箱失败：{e}")))?;
            }
        }
        Ok(steer_id)
    }

    /// 拉取并原子领取该会话的 `pending` steer（`pending → dispatched` CAS，单领互斥）。
    /// `dispatched_run_ref` 记入 `dispatched_run_id` 列——P3 起为
    /// `durable_run_id:lease_epoch`（[`format_dispatched_ref`]），崩溃接管后回收判活
    /// 按 epoch 核对（M-P1-4②）。
    pub(crate) async fn take_pending(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: &str,
        dispatched_run_ref: &str,
    ) -> AppResult<Vec<PendingSteer>> {
        const SELECT_SQL: &str = "\
            SELECT steer_id, text, marker_steer_id, payload FROM adk_native_steer_inbox \
            WHERE app_name = $1 AND user_id = $2 AND session_id = $3 AND status = 'pending' \
            ORDER BY created_at_us LIMIT 16";
        let rows: Vec<(String, String, Option<String>, Option<String>)> = match self {
            Self::Sqlite(pool) => sqlx::query_as(SELECT_SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(session_id)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 读取失败：{e}")))?,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_as(SELECT_SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(session_id)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 读取失败：{e}")))?,
        };
        let now_us = Utc::now().timestamp_micros();
        const CLAIM_SQL: &str = "UPDATE adk_native_steer_inbox \
             SET status = 'dispatched', dispatched_at_us = $1, dispatched_run_id = $2 \
             WHERE steer_id = $3 AND status = 'pending'";
        let mut out = Vec::with_capacity(rows.len());
        for (steer_id, text, marker_steer_id, payload) in rows {
            let n = match self {
                Self::Sqlite(pool) => sqlx::query(CLAIM_SQL)
                    .bind(now_us)
                    .bind(dispatched_run_ref)
                    .bind(&steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 领取失败：{e}")))?
                    .rows_affected(),
                #[cfg(feature = "postgres")]
                Self::Postgres(pool) => sqlx::query(CLAIM_SQL)
                    .bind(now_us)
                    .bind(dispatched_run_ref)
                    .bind(&steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 领取失败：{e}")))?
                    .rows_affected(),
            };
            if n > 0 {
                out.push(PendingSteer {
                    steer_id,
                    text,
                    marker_steer_id,
                    attachments: payload
                        .as_deref()
                        .and_then(steer_attachments_from_payload)
                        .unwrap_or_default(),
                });
            }
        }
        Ok(out)
    }

    /// 超期 `dispatched` 行（`dispatched_at_us < cutoff`，分批 LIMIT 64）。带身份三元组，
    /// 供常驻 reconcile 在无活跃 attempt 上下文时做 marker 去重与回收（M-P1-4①）。
    pub(crate) async fn stale_dispatched(&self, cutoff_us: i64) -> AppResult<Vec<StaleSteer>> {
        type SteerRefRow = (
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            String,
        );
        const SQL: &str = "\
            SELECT steer_id, dispatched_run_id, marker_steer_id, app_name, user_id, session_id \
            FROM adk_native_steer_inbox \
            WHERE status = 'dispatched' AND dispatched_at_us IS NOT NULL AND dispatched_at_us < $1 \
            ORDER BY created_at_us LIMIT 64";
        let rows: Vec<SteerRefRow> = match self {
            Self::Sqlite(pool) => sqlx::query_as(SQL)
                .bind(cutoff_us)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer stale 查询失败：{e}")))?,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_as(SQL)
                .bind(cutoff_us)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG steer stale 查询失败：{e}")))?,
        };
        Ok(rows
            .into_iter()
            .map(
                |(steer_id, dispatched_run_id, marker_steer_id, app_name, user_id, session_id)| {
                    StaleSteer {
                        steer_id,
                        dispatched_run_id,
                        marker_steer_id,
                        app_name,
                        user_id,
                        session_id,
                    }
                },
            )
            .collect())
    }

    /// P3 M-P1-4①兜底面：仍有 `pending` steer 的会话（身份三元组去重，按会话首条
    /// pending 行时间 FIFO 升序，分批 LIMIT 64）。常驻 reconcile 据此对「无活跃 run
    /// 的会话」把滞留 pending 兜底转 follow-up。
    ///
    /// H-1（P3 评审，PG 方言）：不得写 `SELECT DISTINCT ... ORDER BY created_at_us`
    /// ——PostgreSQL 强制 DISTINCT 的 ORDER BY 表达式在 select 列表（SQLSTATE 42P10，
    /// 运行期必错且消费方静默吞错=整条兜底面失效）。改用 `GROUP BY + MIN(created_at_us)
    /// AS first_us + ORDER BY first_us`——SQLite/PG 双方言合法且保持 FIFO 公平；
    /// 语句抽为模块常量供防回归锚静态校验（见文件尾 tests）。
    pub(crate) async fn pending_sessions(&self) -> AppResult<Vec<(String, String, String)>> {
        let rows: Vec<(String, String, String)> = match self {
            Self::Sqlite(pool) => sqlx::query_as(STEER_PENDING_SESSIONS_SQL)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer pending 会话列举失败：{e}")))?,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_as(STEER_PENDING_SESSIONS_SQL)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG steer pending 会话列举失败：{e}")))?,
        };
        Ok(rows)
    }

    /// P3 M-P1-4①兜底面：CAS 认领该会话全部 `pending` steer（`→ dispatched`，run 引用
    /// 置 NULL——认领后由调用方立即转 follow-up；若认领与转换间进程崩溃，行按
    /// `steer_reclaim_after` 超期被回收重扫，自愈不丢）。认领失败的行（桥 tick 已抢走）
    /// 不返回——「谁先抢到谁处理」。
    pub(crate) async fn claim_pending_session(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: &str,
    ) -> AppResult<Vec<PendingSteer>> {
        const SELECT_SQL: &str = "\
            SELECT steer_id, text, marker_steer_id, payload FROM adk_native_steer_inbox \
            WHERE app_name = $1 AND user_id = $2 AND session_id = $3 AND status = 'pending' \
            ORDER BY created_at_us LIMIT 16";
        let rows: Vec<(String, String, Option<String>, Option<String>)> = match self {
            Self::Sqlite(pool) => sqlx::query_as(SELECT_SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(session_id)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("steer 读取失败：{e}")))?,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_as(SELECT_SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(session_id)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG steer 读取失败：{e}")))?,
        };
        let now_us = Utc::now().timestamp_micros();
        const CLAIM_SQL: &str = "UPDATE adk_native_steer_inbox \
             SET status = 'dispatched', dispatched_at_us = $1, dispatched_run_id = NULL \
             WHERE steer_id = $2 AND status = 'pending'";
        let mut out = Vec::with_capacity(rows.len());
        for (steer_id, text, marker_steer_id, payload) in rows {
            let n = match self {
                Self::Sqlite(pool) => sqlx::query(CLAIM_SQL)
                    .bind(now_us)
                    .bind(&steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 兜底认领失败：{e}")))?
                    .rows_affected(),
                #[cfg(feature = "postgres")]
                Self::Postgres(pool) => sqlx::query(CLAIM_SQL)
                    .bind(now_us)
                    .bind(&steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("PG steer 兜底认领失败：{e}")))?
                    .rows_affected(),
            };
            if n > 0 {
                out.push(PendingSteer {
                    steer_id,
                    text,
                    marker_steer_id,
                    attachments: payload
                        .as_deref()
                        .and_then(steer_attachments_from_payload)
                        .unwrap_or_default(),
                });
            }
        }
        Ok(out)
    }

    pub(crate) async fn set_status(&self, steer_id: &str, status: &str) -> AppResult<()> {
        const SQL: &str = "\
            UPDATE adk_native_steer_inbox SET status = $1 \
            WHERE steer_id = $2 AND status IN ('pending', 'dispatched')";
        match self {
            Self::Sqlite(pool) => {
                sqlx::query(SQL)
                    .bind(status)
                    .bind(steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 状态更新失败：{e}")))?;
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                sqlx::query(SQL)
                    .bind(status)
                    .bind(steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer 状态更新失败：{e}")))?;
            }
        }
        Ok(())
    }

    pub(crate) async fn requeue(&self, steer_id: &str) -> AppResult<()> {
        self.set_status(steer_id, "pending").await
    }

    pub(crate) async fn record_marker(
        &self,
        steer_id: &str,
        marker_steer_id: &str,
    ) -> AppResult<()> {
        const SQL: &str =
            "UPDATE adk_native_steer_inbox SET marker_steer_id = $1 WHERE steer_id = $2";
        match self {
            Self::Sqlite(pool) => {
                sqlx::query(SQL)
                    .bind(marker_steer_id)
                    .bind(steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer marker 记录失败：{e}")))?;
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                sqlx::query(SQL)
                    .bind(marker_steer_id)
                    .bind(steer_id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer marker 记录失败：{e}")))?;
            }
        }
        Ok(())
    }

    pub async fn release_terminal_marker(&self, marker_key: &str) -> AppResult<()> {
        const SQL: &str = "DELETE FROM adk_native_terminal_marks WHERE marker_key = $1";
        match self {
            Self::Sqlite(pool) => {
                sqlx::query(SQL)
                    .bind(marker_key)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("终态标记回滚失败：{e}")))?;
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                sqlx::query(SQL)
                    .bind(marker_key)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("PG 终态标记回滚失败：{e}")))?;
            }
        }
        Ok(())
    }

    /// 只读探测标记是否已存在（不抢写）：供 `emit_terminal_once` 短路——已存在标记时
    /// 零 DB 写，杜绝已删会话 EXHAUST sweep 每轮反复 INSERT/DELETE 放大。
    pub async fn has_terminal_marker(&self, marker_key: &str) -> AppResult<bool> {
        const SQL: &str =
            "SELECT marker_key FROM adk_native_terminal_marks WHERE marker_key = $1 LIMIT 1";
        match self {
            Self::Sqlite(pool) => sqlx::query(SQL)
                .bind(marker_key)
                .fetch_optional(pool)
                .await
                .map(|r| r.is_some())
                .map_err(|e| AppError::Database(format!("终态标记查询失败：{e}"))),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query(SQL)
                .bind(marker_key)
                .fetch_optional(pool)
                .await
                .map(|r| r.is_some())
                .map_err(|e| AppError::Database(format!("PG 终态标记查询失败：{e}"))),
        }
    }

    pub async fn claim_terminal_marker_for_session(
        &self,
        marker_key: &str,
        session_id: uuid::Uuid,
    ) -> AppResult<bool> {
        const SQL: &str = "\
            INSERT INTO adk_native_terminal_marks (marker_key, session_id, created_at_us) \
            VALUES ($1, $2, $3) ON CONFLICT (marker_key) DO NOTHING";
        let sid = session_id.to_string();
        let now_us = Utc::now().timestamp_micros();
        let n = match self {
            Self::Sqlite(pool) => sqlx::query(SQL)
                .bind(marker_key)
                .bind(&sid)
                .bind(now_us)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("终态标记写入失败：{e}")))?
                .rows_affected(),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query(SQL)
                .bind(marker_key)
                .bind(&sid)
                .bind(now_us)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG 终态标记写入失败：{e}")))?
                .rows_affected(),
        };
        Ok(n > 0)
    }

    /// High-1：会话已不存在时的「永不投递」终态占位标记（`completed_at_us` 同步置完成，
    /// 后续 sweep/`emit_terminal_once` 只读 `has_terminal_marker` 命中即短路，零重复写循环）。
    pub async fn mark_terminal_skipped(
        &self,
        marker_key: &str,
        session_id: uuid::Uuid,
    ) -> AppResult<bool> {
        const SQL: &str = "\
            INSERT INTO adk_native_terminal_marks \
                (marker_key, session_id, created_at_us, completed_at_us) \
            VALUES ($1, $2, $3, $3) ON CONFLICT (marker_key) DO NOTHING";
        let sid = session_id.to_string();
        let now_us = Utc::now().timestamp_micros();
        let n = match self {
            Self::Sqlite(pool) => sqlx::query(SQL)
                .bind(marker_key)
                .bind(&sid)
                .bind(now_us)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("跳过终态标记写入失败：{e}")))?
                .rows_affected(),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query(SQL)
                .bind(marker_key)
                .bind(&sid)
                .bind(now_us)
                .execute(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG 跳过终态标记写入失败：{e}")))?
                .rows_affected(),
        };
        Ok(n > 0)
    }

    /// M-P1-1：终态 transcript 行已落库且终态 bus 帧已发布后才调用——写 `completed_at_us`
    /// 释放「终态发射中」过渡判定（`run_status`/`use_native`/`submit` 在此之前仍视会话未空闲）。
    pub async fn complete_terminal_marker(&self, marker_key: &str) -> AppResult<()> {
        const SQL: &str =
            "UPDATE adk_native_terminal_marks SET completed_at_us = $2 WHERE marker_key = $1";
        let now_us = Utc::now().timestamp_micros();
        match self {
            Self::Sqlite(pool) => {
                sqlx::query(SQL)
                    .bind(marker_key)
                    .bind(now_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("完成终态标记更新失败：{e}")))?;
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                sqlx::query(SQL)
                    .bind(marker_key)
                    .bind(now_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("PG 完成终态标记更新失败：{e}")))?;
            }
        }
        Ok(())
    }

    /// M-P1-1：返回该会话仍处于「终态发射未完结」窗口的 `biz_run_id`（若有）：
    /// - 分支 A：已抢占但 `completed_at_us IS NULL` 且标记仍新鲜（<120s，防崩溃节点永久卡会话）的标记；
    /// - 分支 B：`adk_runs` 最近 3s 内刚翻终态但尚未写入任何标记的行（覆盖 `finish` SQL 提交与
    ///   `on_finish`/`cancel` 抢占标记之间的亚毫秒窗口，跨节点查询同样成立）。
    pub async fn session_pending_terminal_biz(
        &self,
        queue: &str,
        session_id: uuid::Uuid,
    ) -> AppResult<Option<String>> {
        let now_us = Utc::now().timestamp_micros();
        let stale_cutoff = now_us - 120 * 1_000_000;
        let recent_cutoff = now_us - 3 * 1_000_000;
        let sid = session_id.to_string();

        const OPEN_MARK_SQL: &str = "\
            SELECT marker_key FROM adk_native_terminal_marks \
            WHERE session_id = $1 AND completed_at_us IS NULL AND created_at_us >= $2 \
            ORDER BY created_at_us LIMIT 1";
        let open_mark: Option<String> = match self {
            Self::Sqlite(pool) => sqlx::query_scalar(OPEN_MARK_SQL)
                .bind(&sid)
                .bind(stale_cutoff)
                .fetch_optional(pool)
                .await
                .map_err(|e| AppError::Database(format!("未完结终态标记查询失败：{e}")))?,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_scalar(OPEN_MARK_SQL)
                .bind(&sid)
                .bind(stale_cutoff)
                .fetch_optional(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG 未完结终态标记查询失败：{e}")))?,
        };
        let prefix = format!("native-terminal:{queue}:");
        if let Some(key) = open_mark {
            let biz = key.strip_prefix(&prefix).unwrap_or(&key).to_string();
            return Ok(Some(biz));
        }

        const RECENT_TERM_SQL: &str = "\
            SELECT run_id, input FROM adk_runs \
            WHERE queue = $1 AND session_id = $2 \
              AND state IN ('completed', 'failed', 'cancelled') AND updated_at_us >= $3 \
            ORDER BY updated_at_us DESC LIMIT 16";
        let rows: Vec<(String, String)> = match self {
            Self::Sqlite(pool) => sqlx::query_as(RECENT_TERM_SQL)
                .bind(queue)
                .bind(&sid)
                .bind(recent_cutoff)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("最近终态 run 查询失败：{e}")))?,
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_as(RECENT_TERM_SQL)
                .bind(queue)
                .bind(&sid)
                .bind(recent_cutoff)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG 最近终态 run 查询失败：{e}")))?,
        };
        for (run_id, input_raw) in rows {
            let biz = serde_json::from_str::<Value>(&input_raw)
                .ok()
                .and_then(|v| v.get("run_id").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| run_id.clone());
            let key = format!("{prefix}{biz}");
            if !self.has_terminal_marker(&key).await? {
                return Ok(Some(biz));
            }
        }
        Ok(None)
    }

    async fn exec_sid_sql(&self, sql: &'static str, session_id: &str) -> AppResult<()> {
        match self {
            Self::Sqlite(pool) => sqlx::query(sql)
                .bind(session_id)
                .execute(pool)
                .await
                .map(|_| ())
                .map_err(|e| AppError::Database(format!("会话派生行清理失败：{e}"))),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query(sql)
                .bind(session_id)
                .execute(pool)
                .await
                .map(|_| ())
                .map_err(|e| AppError::Database(format!("PG 会话派生行清理失败：{e}"))),
        }
    }

    /// High-1：清理该会话在 native 侧的派生表残留（共享 steer 收件箱 + 框架 SQL
    /// `adk_approval_pending` 未消费 pending + `adk_approval_decisions` 决定行）。
    /// 只按 `session_id` 精确删（UUID 全局唯一；三表列均为 TEXT，SQLite/PG 占位 `$1` 兼容），
    /// 不触碰业务窄表 `approval_pending`（由 `session::SessionService::purge` 自身事务删）。
    pub async fn delete_session_derived(&self, session_id: uuid::Uuid) -> AppResult<()> {
        let sid = session_id.to_string();
        self.exec_sid_sql(
            "DELETE FROM adk_native_steer_inbox WHERE session_id = $1",
            &sid,
        )
        .await?;
        self.delete_approval_pending(session_id).await?;
        self.exec_sid_sql(
            "DELETE FROM adk_approval_decisions WHERE session_id = $1",
            &sid,
        )
        .await?;
        Ok(())
    }

    /// High-1 / M-5 防呆：`confirmation_leak` 收口前清理框架 `adk_approval_pending`
    /// 已被 `record_held_call` 写入但永不消费的 pending 行。
    pub async fn delete_approval_pending(&self, session_id: uuid::Uuid) -> AppResult<()> {
        self.exec_sid_sql(
            "DELETE FROM adk_approval_pending WHERE session_id = $1",
            &session_id.to_string(),
        )
        .await
    }

    /// P2 D-P2-3 取消清场：删除该会话框架 `adk_approval_pending` 与 `adk_approval_decisions`
    /// 派生行（不动 steer 收件箱——取消不等于硬删）。三表 `session_id` 列为 TEXT，
    /// SQLite/PG 占位 `$1` 兼容。
    pub async fn delete_session_approvals(&self, session_id: uuid::Uuid) -> AppResult<()> {
        self.delete_approval_pending(session_id).await?;
        self.exec_sid_sql(
            "DELETE FROM adk_approval_decisions WHERE session_id = $1",
            &session_id.to_string(),
        )
        .await
    }

    /// P2 D-P2-4：该会话框架 `adk_approval_decisions` 是否有未消费决定——空文本
    /// `POST /run` 在无在途 run 时据此判定「仍有挂起调用待 resume 轮消费」（分先后
    /// 批准形态）还是「本轮已收尾」（返回空流，绝不新建空用户轮 run）。
    pub async fn count_session_decisions(&self, session_id: uuid::Uuid) -> AppResult<i64> {
        const SQL: &str = "SELECT COUNT(*) FROM adk_approval_decisions WHERE session_id = $1";
        let sid = session_id.to_string();
        match self {
            Self::Sqlite(pool) => sqlx::query_scalar::<_, i64>(SQL)
                .bind(&sid)
                .fetch_one(pool)
                .await
                .map_err(|e| AppError::Database(format!("框架审批决定行计数失败：{e}"))),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_scalar::<_, i64>(SQL)
                .bind(&sid)
                .fetch_one(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG 框架审批决定行计数失败：{e}"))),
        }
    }

    /// P2 D-P2-2 残留清理：列出该会话框架 `adk_approval_decisions` 全部指纹（由调用方
    /// 对照会话仍 held 的调用指纹集合，删除已消费/失效的残留决定行）。
    pub async fn list_session_decision_fingerprints(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: uuid::Uuid,
    ) -> AppResult<Vec<String>> {
        const SQL: &str = "\
            SELECT fingerprint FROM adk_approval_decisions \
            WHERE app_name = $1 AND user_id = $2 AND session_id = $3";
        let sid = session_id.to_string();
        match self {
            Self::Sqlite(pool) => sqlx::query_scalar::<_, String>(SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(&sid)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("框架审批决定行列举失败：{e}"))),
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => sqlx::query_scalar::<_, String>(SQL)
                .bind(app_name)
                .bind(user_id)
                .bind(&sid)
                .fetch_all(pool)
                .await
                .map_err(|e| AppError::Database(format!("PG 框架审批决定行列举失败：{e}"))),
        }
    }

    /// A3：`adk_runs` 终态行**按 queue 显式过滤**分批 GC。
    ///
    /// **严禁调用框架 `.prune()`**：其 SQL 无 queue/app_name 过滤（`adk-session/src/
    /// run_store.rs` PRUNE），会把 legacy `attended` 与 goal/subagent `tasks` 队列的行
    /// 一并误删（蓝图 §2.3 R-2 已坐实）。本方法只删 `queue = $1`（调用方传 native 队列名）
    /// 且 `state IN ('completed','failed','cancelled')` 且 `updated_at_us < $2`
    /// （终态更新时间早于保留期）的行；主键子查询 + 每批 `LIMIT 500` 循环到删完或达
    /// `max_rounds` 单轮上限（单轮封顶防长时间占连接，余量留待下轮 reconcile）。
    /// PG/SQLite 同一 SQL 形态（`$1`/`$2` 占位、`seq` 为主键列）。返回本轮删除行数。
    pub async fn gc_finished_runs(
        &self,
        queue: &str,
        cutoff_us: i64,
        max_rounds: usize,
    ) -> AppResult<u64> {
        const BATCH: u64 = 500;
        const SQL: &str = "\
            DELETE FROM adk_runs WHERE seq IN (\
                SELECT seq FROM adk_runs \
                WHERE queue = $1 AND state IN ('completed', 'failed', 'cancelled') \
                  AND updated_at_us < $2 LIMIT 500)";
        let mut total = 0u64;
        for _ in 0..max_rounds.max(1) {
            let affected = match self {
                Self::Sqlite(pool) => sqlx::query(SQL)
                    .bind(queue)
                    .bind(cutoff_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("adk_runs 终态 GC 失败：{e}")))?
                    .rows_affected(),
                #[cfg(feature = "postgres")]
                Self::Postgres(pool) => sqlx::query(SQL)
                    .bind(queue)
                    .bind(cutoff_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("PG adk_runs 终态 GC 失败：{e}")))?
                    .rows_affected(),
            };
            total += affected;
            // 不足一批 = 已删完；满批才继续下一轮。
            if affected < BATCH {
                break;
            }
        }
        Ok(total)
    }

    /// M-P1-3 轻量 GC（按 7 天保留期）：删过期终态标记与已终态（非 pending/dispatched）steer 行。
    /// 防重安全：正常会话仍有 `terminal_lifecycle_row_exists` transcript 预查兜底；已删会话
    /// 由 `emit_terminal_once` 的会话存在性检查拦截（只会补 1 次 skipped 占位标记，绝不写业务行/帧）。
    pub async fn gc_expired_marks_and_steer(&self, cutoff_us: i64) -> AppResult<u64> {
        const MARK_SQL: &str = "DELETE FROM adk_native_terminal_marks WHERE created_at_us < $1";
        const STEER_SQL: &str = "\
            DELETE FROM adk_native_steer_inbox WHERE steer_id IN (\
                SELECT steer_id FROM adk_native_steer_inbox \
                WHERE status NOT IN ('pending', 'dispatched') AND created_at_us < $1 LIMIT 500)";
        let mut total = 0u64;
        match self {
            Self::Sqlite(pool) => {
                let r1 = sqlx::query(MARK_SQL)
                    .bind(cutoff_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("终态标记 GC 失败：{e}")))?;
                let r2 = sqlx::query(STEER_SQL)
                    .bind(cutoff_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("steer GC 失败：{e}")))?;
                total += r1.rows_affected() + r2.rows_affected();
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(pool) => {
                let r1 = sqlx::query(MARK_SQL)
                    .bind(cutoff_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("PG 终态标记 GC 失败：{e}")))?;
                let r2 = sqlx::query(STEER_SQL)
                    .bind(cutoff_us)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::Database(format!("PG steer GC 失败：{e}")))?;
                total += r1.rows_affected() + r2.rows_affected();
            }
        }
        Ok(total)
    }
}

// ---------------------------------------------------------------------------
// SliceRunStore：epoch/心跳跟踪 + directive 终态单次翻译（M-1 pre-park 心跳）
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct LeaseTrackInner {
    pub(crate) epoch: u64,
    pub(crate) valid_until: tokio::time::Instant,
    pub(crate) lost: bool,
}

impl LeaseTrackInner {
    pub(crate) fn is_valid(&self) -> bool {
        !self.lost && tokio::time::Instant::now() < self.valid_until
    }
}

pub(crate) fn lock_track(m: &Mutex<LeaseTrackInner>) -> std::sync::MutexGuard<'_, LeaseTrackInner> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct SliceRunStore {
    inner: DynRunStore,
    tracks: DashMap<String, Arc<Mutex<LeaseTrackInner>>>,
    lease_ttl: std::sync::atomic::AtomicU64,
}

impl fmt::Debug for SliceRunStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SliceRunStore")
            .field("lease_ttl", &self.current_lease_ttl())
            .finish_non_exhaustive()
    }
}

impl SliceRunStore {
    pub fn new(inner: DynRunStore) -> Self {
        Self {
            inner,
            tracks: DashMap::new(),
            lease_ttl: std::sync::atomic::AtomicU64::new(30_000),
        }
    }

    pub fn with_lease_ttl(self, ttl: Duration) -> Self {
        self.set_lease_ttl(ttl);
        self
    }

    pub fn set_lease_ttl(&self, ttl: Duration) {
        self.lease_ttl.store(
            ttl.as_millis().min(u128::from(u64::MAX)) as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    fn current_lease_ttl(&self) -> Duration {
        Duration::from_millis(
            self.lease_ttl
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(50),
        )
    }

    pub fn inner(&self) -> &DynRunStore {
        &self.inner
    }

    pub(crate) fn track_for(
        &self,
        run_id: &str,
        epoch: u64,
    ) -> Option<Arc<Mutex<LeaseTrackInner>>> {
        let track = self
            .tracks
            .get(run_id)
            .map(|entry| Arc::clone(entry.value()))?;
        if lock_track(&track).epoch == epoch {
            Some(track)
        } else {
            None
        }
    }

    pub fn detached_track(&self, epoch: u64, ttl: Duration) -> Arc<Mutex<LeaseTrackInner>> {
        Arc::new(Mutex::new(LeaseTrackInner {
            epoch,
            valid_until: tokio::time::Instant::now() + ttl,
            lost: false,
        }))
    }
}

#[derive(Deserialize)]
struct Directive {
    kind: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    retryable: bool,
    #[serde(default)]
    backoff_ms: Option<u64>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    invocation_id: Option<String>,
    #[serde(default)]
    fingerprints: Option<Vec<String>>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
}

/// P2-B1/B2 回队指令载荷构造（供单测/内部驱动 `SliceRunStore` requeue 分支）：
/// `wait` 围栏写已由 executor 在装配段完成（`Running→Waiting`、释放租约、
/// `not_before=回队时刻+poll_interval` 一拍后可认领），finish 面只读回当前行原样返回。
pub fn requeue_directive_payload() -> Value {
    directive_value(json!({ "kind": "requeue" }))
}

/// 读指令 kind（测试/观测面；`DIRECTIVE_KEY` 载荷外壳的受控读取出口）。
pub fn native_directive_kind(value: &Value) -> Option<String> {
    value
        .get(DIRECTIVE_KEY)?
        .get("kind")?
        .as_str()
        .map(str::to_string)
}

fn directive_of(outcome: &RunOutcome) -> Option<Directive> {
    let RunOutcome::Completed(value) = outcome else {
        return None;
    };
    let raw = value.get(DIRECTIVE_KEY)?.clone();
    serde_json::from_value(raw).ok()
}

/// 构造原生审批 park 指令载荷（供单测/内部 store 测试驱动 `SliceRunStore` park 分支）。
pub fn park_directive_payload(session_id: impl Into<String>, fingerprints: Vec<String>) -> Value {
    directive_value(json!({
        "kind": "park",
        "session_id": session_id.into(),
        "fingerprints": fingerprints,
        "expires_at": null,
    }))
}

pub(crate) fn directive_value(payload: Value) -> Value {
    json!({ DIRECTIVE_KEY: payload })
}

/// 构造带 `invocation_id` 的审批 park 指令（P2：恢复轮按 checkpoint 的 invocation
/// 精确对上 user 行/挂起调用，`user_turn_already_persisted` 判据同源）。
pub fn park_directive_payload_with_invocation(
    session_id: impl Into<String>,
    invocation_id: Option<String>,
    fingerprints: Vec<String>,
) -> Value {
    directive_value(json!({
        "kind": "park",
        "session_id": session_id.into(),
        "invocation_id": invocation_id,
        "fingerprints": fingerprints,
        "expires_at": null,
    }))
}

#[async_trait::async_trait]
impl DurableRunStore for SliceRunStore {
    async fn enqueue(&self, run: NewRun) -> adk_core::Result<Enqueued> {
        self.inner.enqueue(run).await
    }

    async fn claim(
        &self,
        queue: &str,
        worker: &str,
        ttl: Duration,
    ) -> adk_core::Result<Option<adk_core::ClaimedRun>> {
        let claimed = self.inner.claim(queue, worker, ttl).await?;
        if let Some(c) = &claimed {
            self.tracks.insert(
                c.record.run_id.clone(),
                Arc::new(Mutex::new(LeaseTrackInner {
                    epoch: c.epoch,
                    valid_until: tokio::time::Instant::now() + ttl,
                    lost: false,
                })),
            );
        }
        Ok(claimed)
    }

    async fn heartbeat(&self, run_id: &str, epoch: u64, ttl: Duration) -> adk_core::Result<bool> {
        let sent = tokio::time::Instant::now();
        match self.inner.heartbeat(run_id, epoch, ttl).await {
            Ok(cancel) => {
                if let Some(track) = self.track_for(run_id, epoch) {
                    let mut g = lock_track(&track);
                    g.valid_until = sent + ttl;
                    g.lost = false;
                }
                Ok(cancel)
            }
            Err(e) => {
                if (e.code == RUN_STALE_EPOCH_CODE || e.code == RUN_NOT_FOUND_CODE)
                    && let Some(track) = self.track_for(run_id, epoch)
                {
                    lock_track(&track).lost = true;
                }
                Err(e)
            }
        }
    }

    async fn set_checkpoint(
        &self,
        run_id: &str,
        epoch: u64,
        checkpoint: RunCheckpointRef,
    ) -> adk_core::Result<()> {
        self.inner.set_checkpoint(run_id, epoch, checkpoint).await
    }

    async fn wait(
        &self,
        run_id: &str,
        epoch: u64,
        until: Option<DateTime<Utc>>,
    ) -> adk_core::Result<()> {
        let r = self.inner.wait(run_id, epoch, until).await;
        if r.is_ok() {
            self.tracks.remove(run_id);
        }
        r
    }

    async fn wake(&self, run_id: &str) -> adk_core::Result<()> {
        self.inner.wake(run_id).await
    }

    async fn finish(
        &self,
        run_id: &str,
        epoch: u64,
        outcome: RunOutcome,
    ) -> adk_core::Result<RunRecord> {
        let res = match directive_of(&outcome) {
            Some(d) if d.kind == "cancelled" => {
                self.inner
                    .finish(run_id, epoch, RunOutcome::Cancelled)
                    .await
            }
            Some(d) if d.kind == "failed" => {
                self.inner
                    .finish(
                        run_id,
                        epoch,
                        RunOutcome::Failed {
                            error: d.error.unwrap_or_else(|| "attempt failed".to_string()),
                            retryable: d.retryable,
                            backoff: d.backoff_ms.map(Duration::from_millis),
                        },
                    )
                    .await
            }
            Some(d) if d.kind == "park" => {
                // M-1：对齐 worker.rs:1096-1108 pre-park cancel 刷新——先 heartbeat 刷新
                // 租约并读 `cancel_requested`（WAIT SQL 本身不查 cancel_requested）。
                match self
                    .inner
                    .heartbeat(run_id, epoch, self.current_lease_ttl())
                    .await
                {
                    Ok(true) => {
                        // 取消已落库：转单次 finish(Cancelled)，绝不进 Waiting。
                        self.tracks.remove(run_id);
                        self.inner
                            .finish(run_id, epoch, RunOutcome::Cancelled)
                            .await
                    }
                    Ok(false) => {
                        let session_id = d.session_id.unwrap_or_default();
                        let fingerprints = d.fingerprints.unwrap_or_default();
                        self.inner
                            .set_checkpoint(
                                run_id,
                                epoch,
                                RunCheckpointRef::AwaitingApproval {
                                    session_id,
                                    invocation_id: d.invocation_id,
                                    fingerprints,
                                    expires_at: d.expires_at,
                                },
                            )
                            .await?;
                        self.inner.wait(run_id, epoch, d.expires_at).await?;
                        self.tracks.remove(run_id);
                        match self.inner.get(run_id).await? {
                            Some(r) if r.state == RunState::Waiting && r.cancel_requested => {
                                // 心跳与 wait 微窗口内又到达的 cancel：Waiting 行 request_cancel
                                // 直接转 Cancelled 终态（REQUEST_CANCEL SQL 非 Running 即终态）。
                                self.inner.request_cancel(run_id).await?;
                                match self.inner.get(run_id).await? {
                                    Some(rec) => Ok(rec),
                                    None => Err(run_not_found_error(run_id)),
                                }
                            }
                            Some(rec) => Ok(rec), // 真正进入 Waiting（或已被外部并发改变状态）
                            None => Err(run_not_found_error(run_id)),
                        }
                    }
                    Err(e) => {
                        if e.code == RUN_STALE_EPOCH_CODE || e.code == RUN_NOT_FOUND_CODE {
                            self.tracks.remove(run_id);
                        }
                        Err(e) // stale/存储错：不写 park，外层也不触发 on_finish
                    }
                }
            }
            Some(d) if d.kind == "requeue" => {
                // P2-B1/B2 回队（claim 后回队，设计 §2.1②/§2.2③）：`wait` 围栏写已由
                // executor 在装配段以本 epoch 完成（Running→Waiting、release_lease、
                // not_before=回队时刻+poll_interval）——本分支**只读回当前行原样返回，绝不再写**
                // （state 已非 Running，任何写必撞 check_fence 成 LeaseLost 噪声）。
                // 下一次 claim 走 claim_step 的 Waiting→`started=0` 分支
                //（durable_transitions.rs:49-52）——**不烧 attempt**，与 EXHAUST 判死
                // 边界解耦（蓝图 §9.3）；可认领性一拍后恢复，由本 worker 或 replica
                // 认领（框架 hand_back_unbuilt worker.rs:1231-1256 同形先例）。
                self.tracks.remove(run_id);
                match self.inner.get(run_id).await? {
                    // F4 残余窗（pre-wait heartbeat 与 wait 之间到达的取消）：与
                    // park 分支同款补收口——Waiting 行 request_cancel 直转 Cancelled
                    // 终态（REQUEST_CANCEL SQL 非 Running 即终态）。
                    Some(rec) if rec.state == RunState::Waiting && rec.cancel_requested => {
                        self.inner.request_cancel(run_id).await?;
                        match self.inner.get(run_id).await? {
                            Some(rec) => Ok(rec),
                            None => Err(run_not_found_error(run_id)),
                        }
                    }
                    Some(rec) => Ok(rec),
                    None => Err(run_not_found_error(run_id)),
                }
            }
            _ => self.inner.finish(run_id, epoch, outcome).await,
        };
        if let Ok(rec) = &res
            && rec.state != RunState::Running
        {
            self.tracks.remove(run_id);
        }
        res
    }

    async fn request_cancel(&self, run_id: &str) -> adk_core::Result<()> {
        self.inner.request_cancel(run_id).await
    }

    async fn get(&self, run_id: &str) -> adk_core::Result<Option<RunRecord>> {
        self.inner.get(run_id).await
    }

    async fn list(&self, filter: RunFilter) -> adk_core::Result<Vec<RunRecord>> {
        self.inner.list(filter).await
    }

    async fn prune(&self, finished_before: DateTime<Utc>) -> adk_core::Result<u64> {
        self.inner.prune(finished_before).await
    }
}

// ---------------------------------------------------------------------------
// 防回归锚（H-1，P3 评审）：`pending_sessions` 的 PG 方言守卫
// ---------------------------------------------------------------------------

#[cfg(test)]
mod steer_pending_sessions_sql_tests {
    use super::{STEER_PENDING_SESSIONS_SQL, SteerInboxStore};

    /// 静态方言守卫：语句不得回退为 `SELECT DISTINCT ... ORDER BY`（PostgreSQL 42P10
    /// ——DISTINCT 的 ORDER BY 表达式必须在 select 列表，运行期必错；唯一消费方
    /// `followup_pending_without_active_run` 静默吞错会使整条兜底面失效），且必须
    /// 保持「GROUP BY 三元组 + MIN(created_at_us) AS first_us（排序目标在 select
    /// 列表）+ ORDER BY first_us」的双方言合法 FIFO 形式。
    #[test]
    fn steer_pending_sessions_sql_is_dual_dialect_legal() {
        assert!(
            !STEER_PENDING_SESSIONS_SQL
                .to_uppercase()
                .contains("DISTINCT"),
            "pending_sessions SQL 不得使用 SELECT DISTINCT（PG 42P10）：{STEER_PENDING_SESSIONS_SQL}"
        );
        assert!(
            STEER_PENDING_SESSIONS_SQL.contains("MIN(created_at_us) AS first_us"),
            "排序别名必须在 select 列表：{STEER_PENDING_SESSIONS_SQL}"
        );
        assert!(
            STEER_PENDING_SESSIONS_SQL.contains("GROUP BY app_name, user_id, session_id"),
            "必须按身份三元组 GROUP BY：{STEER_PENDING_SESSIONS_SQL}"
        );
        assert!(
            STEER_PENDING_SESSIONS_SQL.contains("ORDER BY first_us"),
            "必须按 select 列表别名排序（FIFO 公平）：{STEER_PENDING_SESSIONS_SQL}"
        );
    }

    /// 语义 + 可执行性守卫（真实 SQLite 库跑同一语句文本）：同会话多行去重为一条、
    /// 按会话首条 pending 行时间 FIFO 升序、非 pending 状态不计入。
    #[tokio::test]
    async fn steer_pending_sessions_sql_executes_fifo_dedup_on_sqlite() {
        use sqlx::Row as _;
        use std::str::FromStr as _;
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap_or_else(|e| panic!("memory sqlite url: {e}")),
            )
            .await
            .unwrap_or_else(|e| panic!("memory sqlite connect: {e}"));
        let store = SteerInboxStore::Sqlite(pool.clone());
        store
            .migrate()
            .await
            .unwrap_or_else(|e| panic!("migrate: {e}"));
        let insert = |app: &'static str,
                      user: &'static str,
                      sid: &'static str,
                      at: i64,
                      status: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT INTO adk_native_steer_inbox \
                     (steer_id, app_name, user_id, session_id, text, status, created_at_us) \
                     VALUES ($1, $2, $3, $4, 't', $5, $6)",
                )
                .bind(format!("steer-{app}-{sid}-{at}"))
                .bind(app)
                .bind(user)
                .bind(sid)
                .bind(status)
                .bind(at)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("insert: {e}"));
            }
        };
        insert("app-a", "u", "sess-a", 300, "pending").await;
        insert("app-a", "u", "sess-a", 200, "pending").await;
        insert("app-b", "u", "sess-b", 100, "pending").await;
        insert("app-c", "u", "sess-c", 50, "delivered").await;

        let rows = store
            .pending_sessions()
            .await
            .unwrap_or_else(|e| panic!("pending_sessions: {e}"));
        assert_eq!(
            rows,
            vec![
                ("app-b".to_string(), "u".to_string(), "sess-b".to_string()),
                ("app-a".to_string(), "u".to_string(), "sess-a".to_string()),
            ],
            "同会话去重为一条、按首条 pending 行 FIFO（B=100 先于 A=200）、delivered 不计入"
        );
        // 同一语句文本在本库直接可执行（防「语法/绑定形态漂移导致运行期错」）。
        let exec = sqlx::query(STEER_PENDING_SESSIONS_SQL)
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|e| panic!("常量语句在 SQLite 执行失败：{e}"));
        assert_eq!(exec.len(), 2, "常量语句可执行且行数一致");
        let first_us: Vec<i64> = exec.iter().map(|r| r.get::<i64, _>("first_us")).collect();
        assert_eq!(first_us, vec![100, 200], "first_us 聚合列在结果集中");
    }
}
