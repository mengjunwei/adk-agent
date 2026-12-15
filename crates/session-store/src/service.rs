//! `adk_session::SessionService` 的三库实现（MySQL/PostgreSQL/SQLite 走同一 sea-orm 代码）。
//!
//! 后端 = db-core TenantScope + transcript；state 读路径 = 创建初始 state（sessions.settings
//! 保留键 "adk:state"）+ 剩余事件 `actions.state_delta` 依次重放（rewind 语义，镜像
//! adk-session/src/service.rs:453-461 注释）。
//!
//! 错误出口：SessionService 方法返回 `adk_core::Result`（AdkError），故本 crate 内
//! AppError → AdkError 用 [`app_err`] 粗映射；反向出口（AdkError → 分段信封）在
//! llm::error（AdkError → ErrorEnvelope，计划 2 定稿），此处不重复。
use std::collections::HashMap;

use adk_core::{AdkError, AdkIdentity, ErrorCategory, ErrorComponent, Event};
use adk_session::{CreateRequest, DeleteRequest, GetRequest, ListRequest, Session, SessionService};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, TransactionTrait,
};
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::codec;
use crate::session::DbSession;
use crate::state::MemState;

/// sessions.settings 的保留键：初始 state（wire::SessionSettings 不暴露该键）。
pub const INITIAL_STATE_KEY: &str = "adk:state";

/// `CreateRequest.state` 的保留键：会话所属团队（UUID 字符串）。adk 线的建会话请求
/// 没有团队形参，团队经初始 state 传入（子代理宿主用它把子会话归到父会话的团队）；
/// 本键落库前摘除，不进会话 state。未携带时见 [`DbSessionService::fallback_team`]。
pub const TEAM_STATE_KEY: &str = "adk:team_id";
/// 会话创建的供应商绑定继承键（批4a-v2 必选语义——host 从父会话携带）。
pub const PROVIDER_STATE_KEY: &str = "adk:provider_id";

/// 子代理 spawn 注入的**父会话指针**（QA-DEF-P2-13① owner 裁定：子代理永远用
/// 父会话**当前**的供应商——解析链执行时按此指针实时读父现绑定，spawn 快照
/// 仅作子会话列填充与 legacy 兜底，不作绑定事实源）。
pub const PARENT_SESSION_STATE_KEY: &str = "parent_session_id";

/// 全量读取事件的 limit 上限。不得用 u64::MAX：SQLite 绑定参数时 u64→i64 转换
/// 失败会 panic（sea-query-sqlx BigUnsigned 分支）；i64::MAX 语义等同"无上限"且三库安全。
const ALL_EVENTS_LIMIT: u64 = i64::MAX as u64;

/// 会话键解析：裸 UUID 直取；`subagent-{uuid}`（adk SubagentLaunch::session_id 的
/// 独立子会话形态，D9 拍板）去前缀取业务库行键——子会话 sessions 行 / transcript
/// 事件以 launch id（UUID）为存储键，adk 线面（runs 行、record、wire）保持
/// `subagent-{id}` 全串（subagent P3 T3 的 RunContext 前缀判别依赖此形态）。
/// 其余形态一律 Invalid（普通用户会话 id 恒为服务端生成的纯 UUID，无前缀碰撞面）。
fn parse_session_key(value: &str) -> AppResult<Uuid> {
    if let Ok(sid) = Uuid::parse_str(value) {
        return Ok(sid);
    }
    if let Some(rest) = value.strip_prefix("subagent-")
        && let Ok(sid) = Uuid::parse_str(rest)
    {
        return Ok(sid);
    }
    Err(AppError::Invalid(format!(
        "session_id 必须是 UUID 或 subagent-{{uuid}} 形态：{value}"
    )))
}

pub struct DbSessionService {
    db: db_core::Database,
    transcript: transcript::TranscriptStore,
    /// 会话级 agent_path 标注（subagent P3 Task 3）：notice run 执行期间由
    /// activity hook set、认领端 clear（一次性窗口语义）——标注期内 append_event
    /// 的行 agent_path 落标注值，供回放按来源过滤。Mutex 锁窗口仅取值/写值，
    /// 无跨 await。
    annotations: std::sync::Mutex<std::collections::HashMap<uuid::Uuid, String>>,
}

/// 初始 state 里的团队键取值：UUID 字符串。
fn team_from_state(value: &serde_json::Value) -> AppResult<Uuid> {
    value
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| AppError::Invalid(format!("state.{TEAM_STATE_KEY} 须为团队 UUID")))
}

fn provider_from_state(value: &serde_json::Value) -> AppResult<Uuid> {
    value
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| AppError::Invalid(format!("state.{PROVIDER_STATE_KEY} 须为供应商 UUID")))
}

/// 摘除团队键后的初始 state（团队不是会话 state 的一部分）。
fn without_team(state: &HashMap<String, serde_json::Value>) -> HashMap<String, serde_json::Value> {
    state
        .iter()
        .filter(|(k, _)| k.as_str() != TEAM_STATE_KEY)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// AppError → AdkError 服务面粗映射（Session 组件；NotFound 优先于 Forbidden，
/// 与镜像"backend failure 不得报成 not-found"的约束一致：仅 AppError::NotFound 归 NotFound）。
///
/// 细节可观测（池饥饿事故复盘）：message 保持 `e.to_string()`（Database 类 Display
/// 脱敏为"数据库错误"，用户面不变），完整错误经 `with_source` 挂 source 链——
/// Debug 形态（日志/内部排障）可读出 PoolTimedOut/SQLITE_BUSY 等真实细节。
fn app_err(e: AppError) -> AdkError {
    let (category, code) = match &e {
        AppError::NotFound => (ErrorCategory::NotFound, "session.not_found"),
        AppError::Invalid(_) | AppError::Validation(_) => {
            (ErrorCategory::InvalidInput, "session.invalid_identifier")
        }
        AppError::Conflict(_) => (ErrorCategory::Conflict, "session.conflict"),
        AppError::Forbidden => (ErrorCategory::Forbidden, "session.forbidden"),
        _ => (ErrorCategory::Internal, "session.backend_error"),
    };
    AdkError::new(ErrorComponent::Session, category, code, e.to_string()).with_source(e)
}

impl DbSessionService {
    pub fn new(db: db_core::Database, transcript: transcript::TranscriptStore) -> Self {
        Self {
            db,
            transcript,
            annotations: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// 设置会话级 agent_path 标注（subagent notice run 认领窗口——activity hook
    /// on_run_active 调用；已有标注被覆盖）。
    pub fn set_event_annotation(&self, session_id: uuid::Uuid, value: &str) {
        self.annotations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id, value.to_string());
    }

    /// 清除会话级标注（notice run 收尾——on_run_inactive 调用；此后 append_event
    /// 的 agent_path 恢复空串）。
    pub fn clear_event_annotation(&self, session_id: uuid::Uuid) {
        self.annotations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session_id);
    }

    /// 读取当前标注（append_event 消费点；None → 空串——agent_path 列既有口径）。
    fn annotation_for(&self, session_id: &uuid::Uuid) -> String {
        self.annotations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    fn split_identity<'a>(
        &self,
        app_name: &'a str,
        user_id: &'a str,
        session_id: &'a str,
    ) -> AppResult<(Uuid, Uuid, Uuid)> {
        let tenant = Uuid::parse_str(app_name)
            .map_err(|_| AppError::Invalid("app_name 必须是 tenant_id 的 UUID 字符串".into()))?;
        let owner = Uuid::parse_str(user_id)
            .map_err(|_| AppError::Invalid("user_id 必须是 owner_user_id 的 UUID 字符串".into()))?;
        let sid = parse_session_key(session_id)
            .map_err(|_| AppError::Invalid("session_id 必须是 UUID 或 subagent-{{uuid}}".into()))?;
        Ok((tenant, owner, sid))
    }

    /// 框架线未携带团队时的归属：属主在该租户最早加入的团队；属主不在任何团队时
    /// 取租户最早的未归档团队。用户会话由 http-api 建会话路径显式给团队，不走这里；
    /// 本规则只服务没有团队上下文的框架侧建会话（goal 的 get-or-create 等）。
    async fn fallback_team(&self, tenant: Uuid, owner: Uuid) -> AppResult<Uuid> {
        let teams = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant))
            .filter(db_entities::teams::Column::ArchivedAt.is_null())
            .order_by_asc(db_entities::teams::Column::CreatedAt)
            .order_by_asc(db_entities::teams::Column::Id)
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        let as_member = db_entities::team_members::Entity::find()
            .filter(db_entities::team_members::Column::UserId.eq(owner))
            .filter(
                db_entities::team_members::Column::TeamId
                    .is_in(teams.iter().map(|t| t.id).collect::<Vec<_>>()),
            )
            .order_by_asc(db_entities::team_members::Column::CreatedAt)
            .order_by_asc(db_entities::team_members::Column::TeamId)
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        if let Some(m) = as_member {
            return Ok(m.team_id);
        }
        teams
            .first()
            .map(|t| t.id)
            .ok_or_else(|| AppError::Invalid("租户下没有可用团队，无法建会话".into()))
    }

    /// 团队的默认项目（必选语义的挂点兜底）。迁移与 authz `insert_team` 均已播种；
    /// 本方法带**缺行自愈**（查→建→冲突重查）：夹具/旧库缺行时原地补齐，语义与
    /// authz 侧播种同源（「默认项目」字面量三处一致；session-store 不依赖 authz——
    /// L1/L2 分层）。
    /// 团队首启用供应商（providerId 必选的内部链兜底——goal 无人值守链等无父
    /// 上下文的会话自动绑定；团队零供应商 → 1001 引导配置）。
    async fn first_team_provider(&self, team_id: Uuid) -> AppResult<Uuid> {
        let row = db_entities::llm_providers::Entity::find()
            .filter(db_entities::llm_providers::Column::TeamId.eq(team_id))
            .filter(db_entities::llm_providers::Column::Enabled.eq(true))
            .order_by_asc(db_entities::llm_providers::Column::Id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        row.map(|p| p.id).ok_or_else(|| {
            AppError::Invalid("团队未配置模型供应商（必选语义），请先在供应商管理页配置".into())
        })
    }

    async fn fallback_project(&self, tenant: Uuid, team_id: Uuid, owner: Uuid) -> AppResult<Uuid> {
        let by_team_project = || {
            db_entities::projects::Entity::find()
                .filter(db_entities::projects::Column::TeamId.eq(team_id))
                .filter(db_entities::projects::Column::Name.eq("默认项目"))
                .one(self.db.conn())
        };
        if let Some(p) = by_team_project().await.map_err(db_err)? {
            return Ok(p.id);
        }
        let now = chrono::Utc::now();
        let inserted = db_entities::projects::ActiveModel {
            id: sea_orm::ActiveValue::Set(Uuid::now_v7()),
            tenant_id: sea_orm::ActiveValue::Set(tenant),
            team_id: sea_orm::ActiveValue::Set(team_id),
            name: sea_orm::ActiveValue::Set("默认项目".into()),
            description: sea_orm::ActiveValue::Set(None),
            created_by: sea_orm::ActiveValue::Set(owner),
            archived_at: sea_orm::ActiveValue::Set(None),
            created_at: sea_orm::ActiveValue::Set(now),
            updated_at: sea_orm::ActiveValue::Set(now),
        }
        .insert(self.db.conn())
        .await;
        match inserted {
            Ok(p) => Ok(p.id),
            // 并发另一请求已建：以库内为准
            Err(_) => by_team_project()
                .await
                .map_err(db_err)?
                .map(|p| p.id)
                .ok_or_else(|| {
                    AppError::Invalid(format!(
                        "团队 {team_id} 缺默认项目且自愈播种失败，无法建会话"
                    ))
                }),
        }
    }

    /// sessions 行 + transcript 事件 → Box<dyn Session>（state 重放）。
    async fn load(&self, tenant: Uuid, owner: Uuid, sid: Uuid) -> AppResult<Box<dyn Session>> {
        let _probe = db_core::PoolProbe::new("session-store.load");
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        if row.tenant_id != tenant || row.owner_user_id != owner {
            // 跨租户/跨用户命中同一 id：一律"不存在"（防探测合并，设计 §2.5）
            return Err(AppError::NotFound);
        }
        let rows = self.transcript.read(sid, 0, ALL_EVENTS_LIMIT).await?;
        let mut events: Vec<Event> = Vec::with_capacity(rows.len());
        for r in &rows {
            // 业务行（agent 翻译层落库，meta 非 RowMeta 形态）跳过：历史投影只由
            // codec 行重建，防 author="" 的事件被 Runner 当 other-agent 上下文回灌（审查 C1）
            if let Some(ev) = codec::row_to_event(r)? {
                events.push(ev);
            }
        }
        // 初始 state（settings 保留键）+ 事件 state_delta 重放
        let mut map: HashMap<String, serde_json::Value> = row
            .settings
            .as_ref()
            .and_then(|s| s.get(INITIAL_STATE_KEY).cloned())
            .and_then(|v| match serde_json::from_value(v) {
                Ok(m) => Some(m),
                Err(e) => {
                    tracing::debug!("初始 state 解析失败，按空 map 处理：{e}");
                    None
                }
            })
            .unwrap_or_default();
        for ev in &events {
            for (k, v) in &ev.actions.state_delta {
                map.insert(k.clone(), v.clone());
            }
        }
        Ok(Box::new(DbSession::new(
            sid.to_string(),
            tenant.to_string(),
            owner.to_string(),
            MemState::from_map(map),
            events,
            row.updated_at,
        )))
    }
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// 唯一约束冲突识别（三库方言，按 `db_core::Database::backend()` 分派 + 错误文本匹配）：
/// SQLite "UNIQUE constraint failed"、PostgreSQL SQLSTATE 23505（"duplicate key value
/// violates unique constraint"）、MySQL 错误码 1062（"duplicate entry"；1586 为同族
/// 唯一索引冲突）。统一小写后匹配 sqlx 经 sea_orm 透出的错误文本。
fn is_unique_violation(backend: sea_orm::DatabaseBackend, msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    match backend {
        sea_orm::DatabaseBackend::Sqlite => m.contains("unique constraint failed"),
        sea_orm::DatabaseBackend::Postgres => {
            m.contains("duplicate key value violates unique constraint") || m.contains("23505")
        }
        sea_orm::DatabaseBackend::MySql => m.contains("duplicate entry") || m.contains("1062"),
        // DatabaseBackend 标记 non_exhaustive：未知方言不识别为冲突，落回 Internal
        _ => false,
    }
}

#[async_trait::async_trait]
impl SessionService for DbSessionService {
    async fn create(&self, req: CreateRequest) -> adk_core::Result<Box<dyn Session>> {
        let tenant = Uuid::parse_str(&req.app_name)
            .map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let owner =
            Uuid::parse_str(&req.user_id).map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let sid = match &req.session_id {
            Some(s) => parse_session_key(s).map_err(app_err)?,
            None => Uuid::now_v7(),
        };
        // 子代理子会话标记（列表过滤键，随行持久稳态）：spawn 产生的内部会话
        // （session_id 带 subagent- 前缀）不进用户会话列表——origin 写进 settings
        // （json_extract 过滤，零 migration）
        let team_id = match req.state.get(TEAM_STATE_KEY) {
            // 显式指定（子会话继承父会话的团队）：非法值直接拒绝，不静默兜底
            Some(v) => team_from_state(v).map_err(app_err)?,
            None => self.fallback_team(tenant, owner).await.map_err(app_err)?,
        };
        let mut settings = serde_json::json!({ INITIAL_STATE_KEY: without_team(&req.state) });
        if req
            .session_id
            .as_deref()
            .is_some_and(|s| s.starts_with("subagent-"))
        {
            settings["ctx_origin"] = serde_json::json!("subagent");
        }
        // 供应商绑定（批4a-v2 必选）：state.PROVIDER_STATE_KEY 显式继承（子代理链
        // 由 host 从父会话携带）；缺失 → 团队首启用供应商（goal 无人值守链等无父
        // 上下文的内部链自动绑定）；团队零供应商 → 1001 引导配置
        let provider_id = match req.state.get(PROVIDER_STATE_KEY) {
            Some(v) => provider_from_state(v).map_err(app_err)?,
            None => self.first_team_provider(team_id).await.map_err(app_err)?,
        };
        db_entities::sessions::ActiveModel {
            id: sea_orm::ActiveValue::Set(sid),
            tenant_id: sea_orm::ActiveValue::Set(tenant),
            owner_user_id: sea_orm::ActiveValue::Set(owner),
            team_id: sea_orm::ActiveValue::Set(team_id),
            // 框架线建的会话一律私有（可见性只由 http-api 建会话路径显式给出）
            visibility: sea_orm::ActiveValue::Set(db_entities::sessions::VISIBILITY_PRIVATE),
            project_id: sea_orm::ActiveValue::Set(
                self.fallback_project(tenant, team_id, owner)
                    .await
                    .map_err(app_err)?,
            ),
            provider_id: sea_orm::ActiveValue::Set(provider_id),
            title: sea_orm::ActiveValue::Set(None),
            model_id: sea_orm::ActiveValue::Set(None),
            settings: sea_orm::ActiveValue::Set(Some(settings)),
            source: sea_orm::ActiveValue::Set(3), // 3 api
            fork_session_id: sea_orm::ActiveValue::Set(None),
            fork_ordinal: sea_orm::ActiveValue::Set(None),
            last_active_at: sea_orm::ActiveValue::Set(chrono::Utc::now()),
            created_at: sea_orm::ActiveValue::Set(chrono::Utc::now()),
            updated_at: sea_orm::ActiveValue::Set(chrono::Utc::now()),
            archived_at: sea_orm::ActiveValue::Set(None),
        }
        .insert(self.db.conn())
        .await
        .map_err(|e| {
            // 唯一约束冲突（session_id 已存在）→ Conflict "session.already_exists"
            //（镜像码，adk-session service.rs session_already_exists）；其余 DB 错误保持 Internal
            if is_unique_violation(self.db.backend(), &e.to_string()) {
                AdkError::new(
                    ErrorComponent::Session,
                    ErrorCategory::Conflict,
                    "session.already_exists",
                    format!("session '{sid}' 已存在；省略 session_id 自动生成或换一个 ID"),
                )
            } else {
                app_err(AppError::Database(e.to_string()))
            }
        })?;
        self.load(tenant, owner, sid).await.map_err(app_err)
    }

    async fn get(&self, req: GetRequest) -> adk_core::Result<Box<dyn Session>> {
        let (tenant, owner, sid) = self
            .split_identity(&req.app_name, &req.user_id, &req.session_id)
            .map_err(app_err)?;
        let sess = self.load(tenant, owner, sid).await.map_err(app_err)?;
        // num_recent_events / after 过滤（只影响返回视图，不落库）
        let mut evs = sess.events().all();
        if let Some(after) = req.after {
            evs.retain(|e| e.timestamp > after);
        }
        if let Some(n) = req.num_recent_events {
            let keep = evs.len().saturating_sub(n);
            evs.drain(..keep);
        }
        let events = evs;
        let sess = DbSession::new(
            sid.to_string(),
            tenant.to_string(),
            owner.to_string(),
            MemState::from_map(sess.state().all()),
            events,
            sess.last_update_time(),
        );
        Ok(Box::new(sess))
    }

    async fn list(&self, req: ListRequest) -> adk_core::Result<Vec<Box<dyn Session>>> {
        let tenant = Uuid::parse_str(&req.app_name)
            .map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let owner =
            Uuid::parse_str(&req.user_id).map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let mut q = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::TenantId.eq(tenant))
            .filter(db_entities::sessions::Column::OwnerUserId.eq(owner))
            .filter(db_entities::sessions::Column::ArchivedAt.is_null())
            // 子代理子会话不出用户列表（spawn 产生的内部会话泄漏进会话页——
            // 用户反馈）：create 时对 subagent- 前缀 session_id 注入 settings
            // .ctx_origin 标记（随行持久稳态），此处 json_extract 过滤。
            // 唯一消费方是 http-api 会话列表（goal/子代理按 id 直取不走 list）。
            // 存量行（标记引入前创建）由一次性运维 UPDATE 补标。
            .filter(Expr::cust(
                "COALESCE(json_extract(settings, '$.ctx_origin'), '') != 'subagent'",
            ))
            .order_by_desc(db_entities::sessions::Column::LastActiveAt);
        if let Some(o) = req.offset {
            q = q.offset(o as u64);
        }
        if let Some(l) = req.limit {
            q = q.limit(l as u64);
        }
        let rows = q
            .all(self.db.read_conn())
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.load(tenant, owner, r.id).await.map_err(app_err)?);
        }
        Ok(out)
    }

    async fn delete(&self, req: DeleteRequest) -> adk_core::Result<()> {
        let (tenant, owner, sid) = self
            .split_identity(&req.app_name, &req.user_id, &req.session_id)
            .map_err(app_err)?;
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.conn())
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?
            .ok_or_else(|| app_err(AppError::NotFound))?;
        if row.tenant_id != tenant || row.owner_user_id != owner {
            return Err(app_err(AppError::NotFound));
        }
        let txn = self
            .db
            .conn()
            .begin()
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        db_entities::session_events::Entity::delete_many()
            .filter(db_entities::session_events::Column::SessionId.eq(sid))
            .exec(&txn)
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        db_entities::sessions::Entity::delete_by_id(sid)
            .exec(&txn)
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        txn.commit()
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        Ok(())
    }

    /// 删除该 user 在该 app 名下的全部会话及其事件（镜像签名 delete_all_sessions）。
    ///
    /// 身份映射（计划 Task 3 全层约定）：app_name = tenant_id、user_id = owner_user_id 的
    /// UUID 字符串。镜像语义为"every session with its events, and the user's `user:` state
    /// tier"——本项目 state 内嵌于 sessions.settings（初始态）+ 事件 state_delta 重放，
    /// 无独立 `user:` tier，随 sessions 行删除一并消失。含已归档会话；重复调用幂等成功
    /// （镜像约定 "a repeated call succeeds"）。单事务删除 sessions+session_events，
    /// 外置 blob 交由孤儿 GC（§3.4）。
    async fn delete_all_sessions(&self, app_name: &str, user_id: &str) -> adk_core::Result<()> {
        let tenant =
            Uuid::parse_str(app_name).map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let owner =
            Uuid::parse_str(user_id).map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let rows = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::TenantId.eq(tenant))
            .filter(db_entities::sessions::Column::OwnerUserId.eq(owner))
            .all(self.db.conn())
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        if rows.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let txn = self
            .db
            .conn()
            .begin()
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        db_entities::session_events::Entity::delete_many()
            .filter(db_entities::session_events::Column::SessionId.is_in(ids.clone()))
            .exec(&txn)
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        db_entities::sessions::Entity::delete_many()
            .filter(db_entities::sessions::Column::Id.is_in(ids))
            .exec(&txn)
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        txn.commit()
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        Ok(())
    }

    async fn append_event(&self, session_id: &str, event: Event) -> adk_core::Result<()> {
        let _probe = db_core::PoolProbe::new("session-store.append_event");
        let sid = parse_session_key(session_id).map_err(app_err)?;
        let row = codec::event_to_row(&event, &self.annotation_for(&sid));
        self.transcript
            .append(sid, &mut vec![row])
            .await
            .map_err(app_err)?;
        Ok(())
    }

    /// rewind：target_event_id = "{session_id}:{ordinal}"，删除其后缀并重建 state。
    async fn rewind(
        &self,
        identity: &AdkIdentity,
        target_event_id: &str,
    ) -> adk_core::Result<Box<dyn Session>> {
        let (tenant, owner, sid) = self
            .split_identity(
                identity.app_name.as_str(),
                identity.user_id.as_str(),
                identity.session_id.as_str(),
            )
            .map_err(app_err)?;
        let (parsed_sid, ordinal) = codec::parse_event_id(target_event_id).map_err(app_err)?;
        if parsed_sid != sid {
            return Err(app_err(AppError::Invalid("event_id 与会话不匹配".into())));
        }
        // 会话存在性与归属校验（镜像：session 不存在报 session.not_found；本项目租户模型下
        // 跨租户/跨用户命中同一 id 一律 NotFound——防跨租户截断他租户事件，设计 §2.5）
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.read_conn())
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?
            .ok_or_else(|| app_err(AppError::NotFound))?;
        if row.tenant_id != tenant || row.owner_user_id != owner {
            return Err(app_err(AppError::NotFound));
        }
        // 截断点合法性（镜像 rewind：target 必须是该会话持有的事件，否则
        // session.event_not_found——防静默清空/假成功）。ordinal 从 1 起：target ≥ 1 时
        // 要求 ordinal == target 的事件行存在（超界/负数一律非法）；target == 0 合法，
        // 语义为清空全部事件（与 rewind_steps 步数 == 事件数一致）。一次 read(target-1, 1)
        // 同时覆盖 target < max（返回 target 之后首行）与 target == max（返回 target 本身）。
        let valid = if ordinal == 0 {
            true
        } else if ordinal < 0 {
            // 负数 target 一律非法（ordinal 从 1 起）；先短路避免 ordinal - 1 在 i64::MIN 溢出
            false
        } else {
            self.transcript
                .read(sid, ordinal - 1, 1)
                .await
                .map_err(app_err)?
                .first()
                .is_some_and(|r| r.ordinal == ordinal)
        };
        if !valid {
            return Err(AdkError::new(
                ErrorComponent::Session,
                ErrorCategory::NotFound,
                "session.event_not_found",
                format!("rewind 目标 {target_event_id} 不是该会话持有的事件"),
            ));
        }
        self.transcript
            .truncate_after(sid, ordinal)
            .await
            .map_err(app_err)?;
        self.load(tenant, owner, sid).await.map_err(app_err)
    }

    async fn rewind_steps(
        &self,
        identity: &AdkIdentity,
        steps: usize,
    ) -> adk_core::Result<Box<dyn Session>> {
        let (tenant, owner, sid) = self
            .split_identity(
                identity.app_name.as_str(),
                identity.user_id.as_str(),
                identity.session_id.as_str(),
            )
            .map_err(app_err)?;
        // 会话存在性与归属校验（同 rewind：防跨租户截断他租户事件，设计 §2.5）
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.read_conn())
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?
            .ok_or_else(|| app_err(AppError::NotFound))?;
        if row.tenant_id != tenant || row.owner_user_id != owner {
            return Err(app_err(AppError::NotFound));
        }
        let rows = self
            .transcript
            .read(sid, 0, ALL_EVENTS_LIMIT)
            .await
            .map_err(app_err)?;
        if steps > rows.len() {
            // 镜像码 session.rewind.too_many_steps（InvalidInput）
            return Err(AdkError::new(
                ErrorComponent::Session,
                ErrorCategory::InvalidInput,
                "session.rewind.too_many_steps",
                format!("无法回退 {steps} 步：会话仅持有 {} 条事件", rows.len()),
            ));
        }
        let keep = rows.len() - steps;
        let at = if keep == 0 { 0 } else { rows[keep - 1].ordinal };
        self.transcript
            .truncate_after(sid, at)
            .await
            .map_err(app_err)?;
        self.load(tenant, owner, sid).await.map_err(app_err)
    }

    async fn health_check(&self) -> adk_core::Result<()> {
        self.db
            .conn()
            .execute_unprepared("SELECT 1")
            .await
            .map_err(|e| app_err(AppError::Database(e.to_string())))?;
        Ok(())
    }
}
