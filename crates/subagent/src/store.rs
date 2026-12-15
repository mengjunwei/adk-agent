//! LaunchStore：`subagent_launches` 登记表全部 SQL（goal store 同款全裸 SQL 形态）。
//!
//! 身份面唯一职责：launch 登记行（scope 三元组查询入口 + UNIQUE(start_key) start 幂等）。
//! **无状态列、无 result 列、无租约列**（存储裁定红线——状态/结果/预算全由
//! `SubagentRecord::from_runs(launch, runs)` 派生，见 lib.rs 头注）。`fork_src_ordinal`
//! 是登记属性非状态列（同 task/mode 列性质——登记时一次写入后不再变更）：
//! fork 复制点上界（父会话 ordinal 口径），NULL = fresh 或复制前崩溃残条；
//! 子会话 `sessions` 行不写 `fork_session_id`/`fork_ordinal` 引用列（物理拷贝
//! 非前缀引用，写引用列触发 audit 归档 Restrict 联动卡住父会话 purge——fork
//! 溯源改走本列）。
//!
//! 行 ↔ adk `SubagentLaunch` 互转：`launch_to_row`/`row_to_launch`。上游类型
//! `#[non_exhaustive]` 且无 setter——crate 外唯一构造通道是 serde 反序列化，
//! `row_to_launch` 经 JSON 重组（字段名 camelCase，与锁定源码 serde 形态一致）。
//!
//! parent 明细（`SubagentParent` 全字段，含 run_id/target/acting）以 JSON 列无损落库：
//! 锁定源码 `SubagentRecord::from_runs` 以 `launch.parent.clone()` 派生 record，
//! 行面必须能重建完整 parent（计划 DDL 无明细列与契约冲突的最小 diff 对齐，
//! 登记 deviations）。V1 边界：`parent_subagent` 列省略（max_depth=1 禁嵌套，恒 None）。
//!
//! 方言分支：占位符经 `build_stmt` 统一处理（SQLite/PG 编号占位符 + ON CONFLICT；
//! MySQL INSERT IGNORE 吞唯一键冲突——非本计划测试矩阵，注释留痕），
//! 形态照 goal store `backend()` 分支。
use adk_core::subagent::{SubagentLaunch, SubagentMode, SubagentParent};
use chrono::{DateTime, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, QueryResult, Statement, TryGetable, Value,
};
use util::{AppError, AppResult};
use uuid::Uuid;

/// SELECT 全列清单（行映射按列名读取，顺序无关）。
const COLS: &str = "id, tenant_id, parent_session_id, name, target, parent, mode, depth, \
     notify_parent, task, start_key, created_at, fork_src_ordinal";
/// INSERT 列清单与值占位符（两方言共用骨架）。
const INSERT_COLS: &str = "id, tenant_id, parent_session_id, name, target, parent, mode, depth, \
     notify_parent, task, start_key, created_at, fork_src_ordinal";
const INSERT_VALS: &str = "{0}, {1}, {2}, {3}, {4}, {5}, {6}, {7}, {8}, {9}, {10}, {11}, {12}";

/// launch 登记行（字段与 `subagent_launches` DDL 一一对应；parent 为反序列化后的明细）。
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchRow {
    /// 子代理 id（adk `SubagentLaunch.id`；TEXT PK——util-id UUID string 形态）。
    pub id: String,
    /// 租户（业务库多租户键；scope 校验双键之一）。
    pub tenant_id: Uuid,
    /// 父业务会话（scope 查询入口；list_by_parent + host scope 过滤双键之一）。
    pub parent_session_id: Uuid,
    /// 父代理命名。
    pub name: String,
    /// 运行的目标 agent 名。
    pub target: String,
    /// 父明细（`SubagentParent` 全字段 JSON 列的无损形态；from_runs 派生依赖）。
    pub parent: SubagentParent,
    /// 会话启动方式（fresh/fork）。
    pub mode: SubagentMode,
    /// 委派链深度（1 = 顶层父代理直启）。
    pub depth: u32,
    /// 终态是否回报父会话。
    pub notify_parent: bool,
    /// 首轮任务文本。
    pub task: String,
    /// start 幂等键（UNIQUE；None = 无幂等键，不参与冲突路径）。
    pub start_key: Option<String>,
    /// 登记时间（launch_to_row 注入 Utc::now；排序/sweeper 清理窗口依据）。
    pub created_at: DateTime<Utc>,
    /// fork 复制点上界（父会话 ordinal 口径；登记属性非状态列——登记时一次写入
    /// 后不再变更）。None = fresh，或 fork 复制前崩溃残条；`launch_to_row` 产出行
    /// 恒 None，由 host 在 fork 分支构造后置赋值（launch 结构 non_exhaustive 不
    /// 承载平台登记属性，与 created_at 同款注入式）。
    pub fork_src_ordinal: Option<i64>,
}

/// launch 登记存储（业务库写池门面；全裸 SQL，无实体 ORM 路径）。
pub struct LaunchStore {
    db: db_core::Database,
}

impl LaunchStore {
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

    /// 插入登记行；`start_key` 冲突不落新行、按键回读**既有行 id** 返回
    /// （start 幂等数据面——crash replay 重放 start 返回既有登记，配合 host 侧
    /// get 派生返回同一 SubagentRecord）。无 start_key 的行不参与冲突路径。
    pub async fn insert(&self, row: &LaunchRow) -> AppResult<String> {
        let parent_json = serde_json::to_string(&row.parent)
            .map_err(|e| AppError::Database(format!("launch parent 序列化失败：{e}")))?;
        let params = [
            Value::String(Some(row.id.clone())),
            Value::Uuid(Some(row.tenant_id)),
            Value::Uuid(Some(row.parent_session_id)),
            Value::String(Some(row.name.clone())),
            Value::String(Some(row.target.clone())),
            Value::String(Some(parent_json)),
            Value::String(Some(row.mode.as_str().to_string())),
            Value::BigInt(Some(i64::from(row.depth))),
            Value::Bool(Some(row.notify_parent)),
            Value::String(Some(row.task.clone())),
            Value::String(row.start_key.clone()),
            Value::ChronoDateTimeUtc(Some(row.created_at)),
            Value::BigInt(row.fork_src_ordinal),
        ];
        let tpl = match self.backend() {
            // MySQL：INSERT IGNORE 吞唯一键冲突（start_key UNIQUE；其余唯一键同被吞——
            // MySQL 非本计划测试矩阵，注释留痕）
            DatabaseBackend::MySql => format!(
                "INSERT IGNORE INTO subagent_launches ({INSERT_COLS}) VALUES ({INSERT_VALS})"
            ),
            // SQLite/PG：只吞 start_key 唯一键冲突（NULL 不参与冲突——无幂等键各行独立）
            _ => format!(
                "INSERT INTO subagent_launches ({INSERT_COLS}) VALUES ({INSERT_VALS}) \
                 ON CONFLICT (start_key) DO NOTHING"
            ),
        };
        let res = self
            .conn()
            .execute_raw(build_stmt(self.backend(), &tpl, &params))
            .await
            .map_err(sql_err)?;
        if res.rows_affected() >= 1 {
            return Ok(row.id.clone());
        }
        // 冲突：按 start_key 回读既有行 id
        let Some(start_key) = &row.start_key else {
            return Err(AppError::Database(
                "launch insert 冲突但行无 start_key，无法回读既有登记".into(),
            ));
        };
        match self.by_start_key(start_key).await? {
            Some(existing) => Ok(existing.id),
            None => Err(AppError::Database(format!(
                "launch start_key 冲突回读落空：{start_key}"
            ))),
        }
    }

    /// 按 id 读登记行。
    pub async fn get(&self, id: &str) -> AppResult<Option<LaunchRow>> {
        self.select_one(
            format!("SELECT {COLS} FROM subagent_launches WHERE id = {{0}} LIMIT 1"),
            &[Value::String(Some(id.to_string()))],
        )
        .await
    }

    /// 按父会话列登记行（created_at 升序，同刻以 id 稳定序）——host `list(scope)`
    /// 的 scope 隔离入口（跨父会话行不可见）。
    pub async fn list_by_parent(&self, parent_session_id: Uuid) -> AppResult<Vec<LaunchRow>> {
        let rows = self
            .conn()
            .query_all_raw(build_stmt(
                self.backend(),
                &format!(
                    "SELECT {COLS} FROM subagent_launches \
                     WHERE parent_session_id = {{0}} ORDER BY created_at ASC, id ASC"
                ),
                &[Value::Uuid(Some(parent_session_id))],
            ))
            .await
            .map_err(sql_err)?;
        rows.iter().map(row_from_query).collect()
    }

    /// 业务会话的团队归属（子会话继承父会话团队的读取面；跨租户 id 与不存在同义，
    /// 返回 None）。只读查询，走写池连接与同文件其余读路径一致。
    pub async fn session_team(&self, tenant: Uuid, session: Uuid) -> AppResult<Option<Uuid>> {
        let row = self
            .conn()
            .query_one_raw(build_stmt(
                self.backend(),
                "SELECT team_id FROM sessions WHERE id = {0} AND tenant_id = {1} LIMIT 1",
                &[Value::Uuid(Some(session)), Value::Uuid(Some(tenant))],
            ))
            .await
            .map_err(sql_err)?;
        row.map(|r| r.try_get::<Uuid>("", "team_id"))
            .transpose()
            .map_err(sql_err)
    }

    /// 父会话 settings.providerId 读取（QA-DEF-P2-13① 供应商继承事实源：wire
    /// settings JSON 与业务列同值——列 NOT NULL 恒有值；悬空历史引用原样返回，
    /// 子会话同悬空由解析链显式报错兜底）。
    pub async fn session_provider(&self, tenant: Uuid, session: Uuid) -> AppResult<Option<Uuid>> {
        let row = self
            .conn()
            .query_one_raw(build_stmt(
                self.backend(),
                "SELECT provider_id FROM sessions WHERE id = {0} AND tenant_id = {1} LIMIT 1",
                &[Value::Uuid(Some(session)), Value::Uuid(Some(tenant))],
            ))
            .await
            .map_err(sql_err)?;
        row.map(|r| r.try_get::<Uuid>("", "provider_id"))
            .transpose()
            .map_err(sql_err)
    }

    /// 列 created_at 早于 cutoff 的登记行（Task 5 孤儿 sweeper 清理窗口查询——
    /// SQL 侧时间过滤替代全表遍历，登记行无界增长下避免拉全量；删前仍逐行 runs
    /// 复核，runs 非空的行保留）。
    pub async fn list_older_than(&self, cutoff: DateTime<Utc>) -> AppResult<Vec<LaunchRow>> {
        let rows = self
            .conn()
            .query_all_raw(build_stmt(
                self.backend(),
                &format!(
                    "SELECT {COLS} FROM subagent_launches WHERE created_at < {{0}} \
                     ORDER BY created_at ASC, id ASC"
                ),
                &[Value::ChronoDateTimeUtc(Some(cutoff))],
            ))
            .await
            .map_err(sql_err)?;
        rows.iter().map(row_from_query).collect()
    }

    /// 删除登记行（Task 5 孤儿 sweeper 清理半途残条、释放幂等键）。
    pub async fn delete(&self, id: &str) -> AppResult<()> {
        self.conn()
            .execute_raw(build_stmt(
                self.backend(),
                "DELETE FROM subagent_launches WHERE id = {0}",
                &[Value::String(Some(id.to_string()))],
            ))
            .await
            .map_err(sql_err)
            .map(|_| ())
    }

    /// 按 start_key 读登记行（host start 幂等预检路径 + insert 冲突回读内部路径——
    /// 预检在 carve/子会话副作用之前短路 crash replay 重放）。
    pub async fn by_start_key(&self, start_key: &str) -> AppResult<Option<LaunchRow>> {
        self.select_one(
            format!("SELECT {COLS} FROM subagent_launches WHERE start_key = {{0}} LIMIT 1"),
            &[Value::String(Some(start_key.to_string()))],
        )
        .await
    }

    /// 单行 SELECT（QueryResult → LaunchRow）。
    async fn select_one(&self, sql: String, params: &[Value]) -> AppResult<Option<LaunchRow>> {
        let row = self
            .conn()
            .query_one_raw(build_stmt(self.backend(), &sql, params))
            .await
            .map_err(sql_err)?;
        row.map(|r| row_from_query(&r)).transpose()
    }
}

// ---------- 行 ↔ adk SubagentLaunch 互转 ----------

/// adk launch → 登记行（created_at = 当前时刻；parent.session_id 须为业务库
/// 会话 UUID 形态——平台侧 adk 会话 id 即 UUID string，非法即 Invalid）。
pub fn launch_to_row(launch: &SubagentLaunch, tenant_id: Uuid) -> AppResult<LaunchRow> {
    let parent_session_id = Uuid::parse_str(&launch.parent.session_id).map_err(|_| {
        AppError::Invalid(format!(
            "launch.parent.session_id 非法 UUID：{}",
            launch.parent.session_id
        ))
    })?;
    Ok(LaunchRow {
        id: launch.id.clone(),
        tenant_id,
        parent_session_id,
        name: launch.name.clone(),
        target: launch.target.clone(),
        parent: launch.parent.clone(),
        mode: launch.mode,
        depth: launch.depth,
        notify_parent: launch.notify_parent,
        task: launch.task.clone(),
        start_key: launch.start_key.clone(),
        created_at: Utc::now(),
        // 恒 None：launch 结构 non_exhaustive 不承载平台登记属性——fork 分支由
        // host 在本函数返回后置赋值（与 created_at 同款注入式，签名不变）
        fork_src_ordinal: None,
    })
}

/// 登记行 → adk launch（`SubagentLaunch` non_exhaustive——经 serde JSON 重组，
/// 字段 camelCase 与锁定源码 serde 形态一致；parent 明细列原样内嵌）。
pub fn row_to_launch(row: &LaunchRow) -> AppResult<SubagentLaunch> {
    let parent = serde_json::to_value(&row.parent)
        .map_err(|e| AppError::Database(format!("launch parent 序列化失败：{e}")))?;
    let value = serde_json::json!({
        "id": row.id,
        "name": row.name,
        "target": row.target,
        "parent": parent,
        "mode": row.mode.as_str(),
        "depth": row.depth,
        "notifyParent": row.notify_parent,
        "task": row.task,
        "startKey": row.start_key,
    });
    serde_json::from_value(value)
        .map_err(|e| AppError::Database(format!("launch JSON 反序列化失败：{e}")))
}

// ---------- 方言适配与行映射 ----------

/// 逻辑占位符语句构造：模板中 `{N}`（N 从 0 起）替换为后端方言占位符。
/// - SQLite：`?N`（编号可复用，同编号只登记一次值）；
/// - PG：`$N`（同上）；
/// - MySQL：无编号复用，每次出现展开 `?` 并重复登记值。
///
/// （goal store 同款——唯一出处注释见 goal/src/store.rs build_stmt。）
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
    AppError::Database(format!("subagent_launches SQL 执行失败：{e}"))
}

/// QueryResult → LaunchRow（列名读取；parent JSON/mode/depth 解析失败归 Database 错误）。
fn row_from_query(row: &QueryResult) -> AppResult<LaunchRow> {
    fn col<T: TryGetable>(row: &QueryResult, name: &'static str) -> AppResult<T> {
        row.try_get("", name)
            .map_err(|e| AppError::Database(format!("subagent_launches 行读取失败（{name}）：{e}")))
    }
    let parent_json: String = col(row, "parent")?;
    let parent: SubagentParent = serde_json::from_str(&parent_json).map_err(|e| {
        AppError::Database(format!("subagent_launches parent JSON 反序列化失败：{e}"))
    })?;
    let mode_text: String = col(row, "mode")?;
    let depth_i64: i64 = col(row, "depth")?;
    Ok(LaunchRow {
        id: col(row, "id")?,
        tenant_id: col(row, "tenant_id")?,
        parent_session_id: col(row, "parent_session_id")?,
        name: col(row, "name")?,
        target: col(row, "target")?,
        parent,
        mode: parse_mode(&mode_text)?,
        depth: u32::try_from(depth_i64)
            .map_err(|_| AppError::Database(format!("launch depth 超出 u32：{depth_i64}")))?,
        notify_parent: col(row, "notify_parent")?,
        task: col(row, "task")?,
        start_key: col(row, "start_key")?,
        created_at: col(row, "created_at")?,
        fork_src_ordinal: col(row, "fork_src_ordinal")?,
    })
}

/// mode 线格式解析（`SubagentMode::as_str` 的逆映射；非法值归 Database 错误——
/// 库内常量只由本 crate 写入，出现非法值即数据面损坏）。
fn parse_mode(text: &str) -> AppResult<SubagentMode> {
    match text {
        "fresh" => Ok(SubagentMode::Fresh),
        "fork" => Ok(SubagentMode::Fork),
        other => Err(AppError::Database(format!("launch mode 非法：{other}"))),
    }
}
