//! 审计域：AuditRecorder 实现（写 audit_logs 分区表）+ 检索 + 会话级 TTL 归档。
//! 依赖 http-api 属设计钦定例外（trait 定义在 http-api，§1.2 audit 条目）；
//! 本 crate 不含任何 axum 代码。
use futures::future::BoxFuture;
use http_api::audit::{AuditEntry, AuditRecorder};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use util::{AppError, AppResult};
use uuid::Uuid;

/// DbErr → AppError 统一映射（transcript 域同款；util 不提供 From<DbErr>）。
fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

pub struct AuditRecorderImpl {
    db: db_core::Database,
    redactor: util_redact::Redactor,
    storage: Option<storage::ObjectStorage>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub user_id: Option<Uuid>,
    pub operation: Option<String>,
    /// created_at RFC3339 时间串，增量翻页游标（只取早于该时刻的行）
    pub before: Option<String>,
    pub limit: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogDto {
    pub id: String,
    pub created_at: String,
    pub user_id: Option<String>,
    pub operation: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub detail: Option<serde_json::Value>,
    pub ip: String,
}

impl AuditRecorderImpl {
    pub fn new(db: db_core::Database) -> Self {
        Self {
            db,
            redactor: util_redact::Redactor::new(),
            storage: None,
        }
    }

    /// 带对象存储的构造（TTL 归档需要）。
    pub fn with_storage(db: db_core::Database, storage: storage::ObjectStorage) -> Self {
        Self {
            db,
            redactor: util_redact::Redactor::new(),
            storage: Some(storage),
        }
    }

    /// 检索（三组覆盖索引口径：租户/用户/操作 + created_at 倒序，迁移索引
    /// idx_audit_logs_tenant/tenant_user/tenant_op）。走读池（只读路径分层惯例）。
    pub async fn query(&self, tenant_id: Uuid, filter: AuditQuery) -> AppResult<Vec<AuditLogDto>> {
        let mut q = db_entities::audit_logs::Entity::find()
            .filter(db_entities::audit_logs::Column::TenantId.eq(tenant_id))
            .order_by_desc(db_entities::audit_logs::Column::CreatedAt)
            .limit(filter.limit.clamp(1, 200));
        if let Some(u) = filter.user_id {
            q = q.filter(db_entities::audit_logs::Column::UserId.eq(u));
        }
        if let Some(op) = &filter.operation {
            q = q.filter(db_entities::audit_logs::Column::Operation.eq(op.as_str()));
        }
        if let Some(before) = &filter.before {
            let t: sea_orm::prelude::DateTimeUtc = before
                .parse()
                .map_err(|e| AppError::Invalid(format!("before 时间格式非法：{e}")))?;
            q = q.filter(db_entities::audit_logs::Column::CreatedAt.lt(t));
        }
        let rows = q.all(self.db.read_conn()).await.map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|m| AuditLogDto {
                id: m.id.to_string(),
                // RFC3339：调用方可将 created_at 直接回传作 before 游标（可往返解析）
                created_at: m.created_at.to_rfc3339(),
                user_id: m.user_id.map(|v| v.to_string()),
                operation: m.operation,
                resource_type: m.resource_type,
                resource_id: m.resource_id.map(|v| v.to_string()),
                detail: m.detail,
                ip: m.ip.unwrap_or_default(), // 列 nullable（历史形态兼容）
            })
            .collect())
    }

    /// 会话级 TTL 归档（§2.1 规范 10）：对 archived_at 早于 (now - retention_days) 的会话，
    /// 事件全量导出 NDJSON 至对象存储后删除。返回归档会话数。
    /// V1 调用入口：Raft Leader 的 tokio interval 任务（调度接线在第 6 份计划）。
    pub async fn archive_session_events(
        &self,
        now_utc: String,
        retention_days: i64,
    ) -> AppResult<u64> {
        let Some(storage) = &self.storage else {
            return Err(AppError::Internal(
                "归档需要对象存储（with_storage 构造）".into(),
            ));
        };
        let now: sea_orm::prelude::DateTimeUtc = now_utc
            .parse()
            .map_err(|e| AppError::Invalid(format!("时间格式非法：{e}")))?;
        let cutoff = now - chrono::Duration::days(retention_days);
        // archived_at IS NULL 的活跃会话与 NULL 比较为假，天然排除
        let expired = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::ArchivedAt.lt(cutoff))
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        let ts = transcript::TranscriptStore::new(self.db.clone(), storage.clone());
        let mut count = 0u64;
        for s in expired {
            let events = ts.read(s.id, 0, 1_000_000).await.unwrap_or_default();
            let mut ndjson = String::new();
            for ev in &events {
                let line = serde_json::json!({
                    "ordinal": ev.ordinal, "kind": ev.kind, "role": ev.role,
                    "text": ev.text, "meta": ev.meta, "created_at": ev.created_at,
                });
                ndjson.push_str(&line.to_string());
                ndjson.push('\n');
            }
            let key = format!("archive/sessions/{}/{}.ndjson", s.tenant_id, s.id);
            storage.put(&key, ndjson.as_bytes()).await?;
            // phase2 权威 transcript 无 delete_session——事件行删除走 db_entities
            // （孤儿 blob 由 GC 回收）；先删子行后删会话行
            db_entities::session_events::Entity::delete_many()
                .filter(db_entities::session_events::Column::SessionId.eq(s.id))
                .exec(self.db.conn())
                .await
                .map_err(db_err)?;
            db_entities::sessions::Entity::delete_by_id(s.id)
                .exec(self.db.conn())
                .await
                .map_err(db_err)?;
            count += 1;
        }
        Ok(count)
    }

    /// 落库：detail 经 Redactor 脱敏后写 audit_logs（分区表，主键时间取采集打点
    /// e.timestamp——分区键语义与事件时间一致）。trace_id 无独立列（Task 3 schema
    /// 定稿先于 Task 7 fix 轮协议补充）——按 HEAD 协议注释"落库与串链"并入 detail
    /// JSON 顶部，detail 缺省时也建 {"trace_id": …} 保证恒可串链。
    async fn write(&self, e: AuditEntry) -> AppResult<()> {
        let tenant_id = e.tenant_id.ok_or_else(|| {
            AppError::Validation("审计行缺 tenant_id（audit_logs 租户列 NOT NULL）".into())
        })?;
        let mut detail_val = e.detail.unwrap_or(serde_json::Value::Null);
        if let serde_json::Value::Object(map) = &mut detail_val {
            map.insert(
                "trace_id".into(),
                serde_json::Value::String(e.trace_id.clone()),
            );
        } else {
            // 非 object（含缺省）：包一层保证 trace_id 可串链且整体仍是合法 JSON
            detail_val = serde_json::json!({ "trace_id": e.trace_id, "detail": detail_val });
        }
        let raw = serde_json::to_string(&detail_val).unwrap_or_default();
        let redacted = self.redactor.redact(&raw);
        let detail = serde_json::from_str::<serde_json::Value>(&redacted)
            .unwrap_or(serde_json::Value::String(redacted));
        db_entities::audit_logs::ActiveModel {
            created_at: Set(e.timestamp),
            id: Set(Uuid::now_v7()),
            tenant_id: Set(tenant_id),
            user_id: Set(e.user_id),
            operation: Set(e.operation),
            resource_type: Set(e.resource_type),
            resource_id: Set(e.resource_id),
            detail: Set(Some(detail)),
            ip: Set(Some(e.ip)), // 列 nullable，协议侧 ip 恒有值
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}

impl AuditRecorder for AuditRecorderImpl {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>> {
        let this = AuditRecorderImpl {
            db: self.db.clone(),
            redactor: util_redact::Redactor::new(),
            storage: None, // 审计写路径不需要对象存储
        };
        Box::pin(async move { this.write(entry).await.map_err(util::ErrorEnvelope::from) })
    }
}

// inventory 注册：http-api 审计 tower layer 的实现方（audit crate 未链接进最终
// 二进制时 collect_recorder 无注册者 → NoopRecorder 自动 no-op，设计 §1.3）。
inventory::submit! {
    http_api::audit::AuditRecorderDef {
        make: |state| Some(std::sync::Arc::new(AuditRecorderImpl::new(state.db.clone()))),
    }
}
