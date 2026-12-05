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

pub struct DbSessionService {
    db: db_core::Database,
    transcript: transcript::TranscriptStore,
}

/// AppError → AdkError 服务面粗映射（Session 组件；NotFound 优先于 Forbidden，
/// 与镜像"backend failure 不得报成 not-found"的约束一致：仅 AppError::NotFound 归 NotFound）。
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
    AdkError::new(ErrorComponent::Session, category, code, e.to_string())
}

impl DbSessionService {
    pub fn new(db: db_core::Database, transcript: transcript::TranscriptStore) -> Self {
        Self { db, transcript }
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
        let sid = Uuid::parse_str(session_id)
            .map_err(|_| AppError::Invalid("session_id 必须是 UUID 字符串".into()))?;
        Ok((tenant, owner, sid))
    }

    /// sessions 行 + transcript 事件 → Box<dyn Session>（state 重放）。
    async fn load(&self, tenant: Uuid, owner: Uuid, sid: Uuid) -> AppResult<Box<dyn Session>> {
        let row = db_entities::sessions::Entity::find_by_id(sid)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        if row.tenant_id != tenant || row.owner_user_id != owner {
            // 跨租户/跨用户命中同一 id：一律"不存在"（防探测合并，设计 §2.5）
            return Err(AppError::NotFound);
        }
        let rows = self.transcript.read(sid, 0, u64::MAX).await?;
        let mut events: Vec<Event> = Vec::with_capacity(rows.len());
        for r in &rows {
            events.push(codec::row_to_event(r)?);
        }
        // 初始 state（settings 保留键）+ 事件 state_delta 重放
        let mut map: HashMap<String, serde_json::Value> = row
            .settings
            .as_ref()
            .and_then(|s| s.get(INITIAL_STATE_KEY).cloned())
            .and_then(|v| serde_json::from_value(v).ok())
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

#[async_trait::async_trait]
impl SessionService for DbSessionService {
    async fn create(&self, req: CreateRequest) -> adk_core::Result<Box<dyn Session>> {
        let tenant = Uuid::parse_str(&req.app_name)
            .map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let owner =
            Uuid::parse_str(&req.user_id).map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let sid = match &req.session_id {
            Some(s) => Uuid::parse_str(s).map_err(|e| app_err(AppError::Invalid(e.to_string())))?,
            None => Uuid::now_v7(),
        };
        let settings = serde_json::json!({ INITIAL_STATE_KEY: req.state });
        db_entities::sessions::ActiveModel {
            id: sea_orm::ActiveValue::Set(sid),
            tenant_id: sea_orm::ActiveValue::Set(tenant),
            owner_user_id: sea_orm::ActiveValue::Set(owner),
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
        .map_err(|e| app_err(AppError::Database(e.to_string())))?;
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

    async fn append_event(&self, session_id: &str, event: Event) -> adk_core::Result<()> {
        let sid =
            Uuid::parse_str(session_id).map_err(|e| app_err(AppError::Invalid(e.to_string())))?;
        let row = codec::event_to_row(&event, "");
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
        let rows = self
            .transcript
            .read(sid, 0, u64::MAX)
            .await
            .map_err(app_err)?;
        if steps > rows.len() {
            return Err(app_err(AppError::Invalid("rewind 步数超过事件数".into())));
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
