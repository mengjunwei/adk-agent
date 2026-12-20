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
    /// 行内团队归宿（camelCase；None = 无团队上下文的行）
    pub team_id: Option<String>,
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
            // lte 而非 lt：同一时刻多行不漏（重读一行幂等无害，游标语义自洽）
            q = q.filter(db_entities::audit_logs::Column::CreatedAt.lte(t));
        }
        let rows = q.all(self.db.read_conn()).await.map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|m| AuditLogDto {
                id: m.id.to_string(),
                // RFC3339：调用方可将 created_at 直接回传作 before 游标（可往返解析）
                created_at: m.created_at.to_rfc3339(),
                team_id: m.team_id.map(|v| v.to_string()),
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
        // M-7：retention_days 为 i64 极值时 Duration::days 与 DateTime 减法均会
        // panic——try_days + checked_sub_signed 双层饱和（负向溢出取 MAX、正向取 EPOCH）
        let delta = chrono::Duration::try_days(retention_days).unwrap_or(if retention_days < 0 {
            -chrono::Duration::MAX
        } else {
            chrono::Duration::MAX
        });
        let cutoff = now
            .checked_sub_signed(delta)
            .unwrap_or(if retention_days < 0 {
                chrono::DateTime::<chrono::Utc>::MAX_UTC
            } else {
                chrono::DateTime::<chrono::Utc>::UNIX_EPOCH
            });
        // archived_at IS NULL 的活跃会话与 NULL 比较为假，天然排除
        let expired = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::ArchivedAt.lt(cutoff))
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        let ts = transcript::TranscriptStore::new(self.db.clone(), storage.clone());
        let mut count = 0u64;
        for s in expired {
            // I-2：read 失败逐会话跳过——不得吞成空列表后照常 put 空文件+删行
            // （非原子失败重试时空文件会覆盖已有归档）
            let events = match ts.read(s.id, 0, 1_000_000).await {
                Ok(ev) => ev,
                Err(e) => {
                    tracing::warn!(session = %s.id, error = %e, "归档读取事件失败，跳过该会话");
                    continue;
                }
            };
            // I-2：无事件会话跳过 put 与删行（不产生空归档文件、不覆盖已有归档）
            if events.is_empty() {
                tracing::warn!(session = %s.id, "会话无事件可归档，跳过（保留原状）");
                continue;
            }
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
            // I-3：逐会话容错——单会话失败（如 fork_session_id Restrict 引用致删
            // 会话行报 FK 错误）记 warn 后 continue，不中断整批、不卡死定时任务
            let outcome = async {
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
                Ok::<(), AppError>(())
            }
            .await;
            match outcome {
                Ok(()) => count += 1,
                Err(e) => {
                    tracing::warn!(session = %s.id, error = %e, "单会话归档失败，跳过不中断整批");
                }
            }
        }
        Ok(count)
    }

    /// 落库：detail 本体经 Redactor 脱敏后并入 trace_id 写 audit_logs（分区表，
    /// 主键时间取采集打点 e.timestamp——分区键语义与事件时间一致）。trace_id 无
    /// 独立列（Task 3 schema 定稿先于 Task 7 fix 轮协议补充）——按 HEAD 协议注释
    /// "落库与串链"并入 detail JSON 顶部，detail 缺省时也建 {"trace_id": …} 保证恒可串链。
    async fn write(&self, e: AuditEntry) -> AppResult<()> {
        let tenant_id = e.tenant_id.ok_or_else(|| {
            AppError::Validation("审计行缺 tenant_id（audit_logs 租户列 NOT NULL）".into())
        })?;
        // C-1 顺序修正：先对 detail 本体脱敏，再并入 trace_id——生产 trace_id 是
        // 机器生成 32 hex（http-api error_map::new_trace_id = Sha256 hex），无 PII
        // 不进 redact 管道；反序会被 util-redact hexkey 规则 [0-9a-fA-F]{32,} 掩掉
        // （首字符***），与 ErrorEnvelope.trace_id 串链失效。
        let redacted_detail = match e.detail {
            Some(v) => {
                let raw = serde_json::to_string(&v).unwrap_or_default();
                let redacted = self.redactor.redact(&raw);
                serde_json::from_str::<serde_json::Value>(&redacted)
                    .unwrap_or(serde_json::Value::String(redacted))
            }
            None => serde_json::Value::Null,
        };
        // M-5：detail 已含 "trace_id" 键时保留原值不覆盖（仅缺键时补协议值）
        let detail_val = match redacted_detail {
            serde_json::Value::Object(mut map) => {
                map.entry("trace_id".to_string())
                    .or_insert_with(|| serde_json::Value::String(e.trace_id.clone()));
                serde_json::Value::Object(map)
            }
            // 非 object（含缺省 Null）：包一层保证 trace_id 可串链且整体仍是合法 JSON
            other => serde_json::json!({ "trace_id": e.trace_id, "detail": other }),
        };
        db_entities::audit_logs::ActiveModel {
            created_at: Set(e.timestamp),
            id: Set(Uuid::now_v7()),
            tenant_id: Set(tenant_id),
            team_id: Set(e.team_id),
            user_id: Set(e.user_id),
            operation: Set(e.operation),
            resource_type: Set(e.resource_type),
            resource_id: Set(e.resource_id),
            detail: Set(Some(detail_val)),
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

/// 审计检索协议实现（Task 13 ledger ⑤）：server-core 装配以本实现直填
/// `Inner.audit_query`（trait 归 http-api；inventory 注册链已移除——装配直填即直接
/// 链接，天然免疫 gc-sections 丢弃）。
impl http_api::audit::AuditQueryProvider for AuditRecorderImpl {
    fn query(
        &self,
        tenant_id: Uuid,
        filter: http_api::audit::AuditQueryFilter,
    ) -> BoxFuture<'static, util::AppResult<Vec<http_api::audit::AuditLogRow>>> {
        let this = AuditRecorderImpl {
            db: self.db.clone(),
            redactor: util_redact::Redactor::new(),
            storage: None,
        };
        Box::pin(async move {
            let q = AuditQuery {
                user_id: filter.user_id,
                operation: filter.operation,
                before: filter.before,
                limit: filter.limit,
            };
            let rows = this.query(tenant_id, q).await?;
            Ok(rows
                .into_iter()
                .map(|d| http_api::audit::AuditLogRow {
                    id: d.id,
                    created_at: d.created_at,
                    team_id: d.team_id,
                    user_id: d.user_id,
                    operation: d.operation,
                    resource_type: d.resource_type,
                    resource_id: d.resource_id,
                    detail: d.detail,
                    ip: d.ip,
                })
                .collect())
        })
    }
}

// ---------------------------------------------------------------------------
// 治理审计接线（对账裁定项二）：框架 adk_core::audit_log::AuditTrail 的
// AuditRecorder 适配器——RunConfig::audit 挂点事件（工具决定/审批决定/governance
// 冻结）经本适配器映射到我方 audit_logs 表。写路径复用 AuditRecorderImpl（Redactor
// 脱敏 + trace_id 并入逻辑同源），语义映射：
// operation     ← draft.action（框架动作名：工具名 / governance.freeze 等点分式）
// resource_type ← draft.kind（tool_call/approval/governance/...）
// resource_id   ← ext.sessionId（session 维度检索口径）
// detail        ← decision/outcome/policy_ref/args_digest/actor/ext 全量结构化
// tenant_id     ← actor.tenant（app_name=tenant 口径）解析 Uuid → 缺省时
//                 ext.sessionId 反查会话行租户 → 均缺席兜底 nil（A1 无默认租户，
//                 桥不持全局兜底租户；框架 derived principal 不带 tenant 字段）
// user_id       ← actor.on_behalf_of.id 解析 Uuid（我方 subject id 即 user UUID）
// ip            ← "unknown"（框架事件无网络面信息）
// digest        ← "sha256:<hex>"（canonical JSON——serde_json Map 键序确定性）
// ---------------------------------------------------------------------------

/// 框架审计事件到我方 audit 表的适配器（AuditTrail 的后端）。
///
/// server-core 装配一次（与 [`AuditRecorderImpl`] 同 db 句柄），包成
/// `adk_core::AuditTrail` 注入 attended（AgentDeps.audit）与 goal worker
/// （GoalWorkerConfig.audit）两路径的 RunConfig.audit。
pub struct AdkAuditBridge {
    inner: std::sync::Arc<AuditRecorderImpl>,
}

impl AdkAuditBridge {
    /// 以既有审计实现为后端构造（同实例多消费：http 中间件/检索/框架事件共用，
    /// 审查 M-2 口径不破）。租户解析不持全局兜底租户（A1 口径）：actor.tenant
    /// 优先，ext.sessionId 反查会话租户，均缺席落 nil。
    pub fn new(inner: std::sync::Arc<AuditRecorderImpl>) -> Self {
        Self { inner }
    }
}

/// ext.sessionId 反查会话行锚点（治理审计行随会话归属——actor 未携带租户时）。
/// 返回 (租户, 团队)（E 件归属标注 ②：团队随会话行 team_id 一并携出）；会话行
/// 缺席（框架直驱测试桩等）返回 None，由调用方落 nil 兜底。
async fn session_anchor(db: &db_core::Database, session_id: Uuid) -> Option<(Uuid, Option<Uuid>)> {
    db_entities::sessions::Entity::find_by_id(session_id)
        .one(db.conn())
        .await
        .ok()
        .flatten()
        .map(|s| (s.tenant_id, Some(s.team_id)))
}

/// AppError → adk_core::AdkError 映射（AuditTrail 按 failure_mode 处理——Block
/// 拒绝动作 / Warn 放行并告警；错误归 Auth 组件与框架审计错误同面）。
fn adk_audit_error(message: String) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Auth,
        adk_core::ErrorCategory::Internal,
        "audit.bridge.write_failed",
        message,
    )
}

/// 值的 canonical 形：对象键递归排序后重建（数组保序——列表语义有序）。
/// 不依赖 serde_json Map 的内部实现：依赖图里任一 crate（如 thirtyfour）开
/// `preserve_order` 会让 Map 变保序 IndexMap，键序敏感的 to_string 即破坏
/// 「同值同摘要」口径（feature unification 是 workspace 级的，本 crate 无法
/// 关闭）——排序在自家实现里做死。
fn canonicalize(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
            let out: serde_json::Map<String, serde_json::Value> = entries
                .into_iter()
                .map(|(k, v)| (k.clone(), canonicalize(v)))
                .collect();
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize).collect())
        }
        other => other.clone(),
    }
}

#[async_trait::async_trait]
impl adk_core::audit_log::AuditRecorder for AdkAuditBridge {
    fn digest(&self, value: &serde_json::Value) -> String {
        use sha2::{Digest as _, Sha256};
        use std::fmt::Write as _;
        // canonical 形先排序对象键（键序无关口径，见 canonicalize）再紧凑序列化；
        // 序列化失败退化 sha256("")（空串哈希）原语义保留，warn 留痕不再静默
        // （可观测性登记：退化本身无害——不同失败值同摘要的碰撞面仅审计检索侧）
        let canonical = match serde_json::to_string(&canonicalize(value)) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "audit digest 序列化失败，退化 sha256(\"\")");
                String::new()
            }
        };
        let mut out = String::with_capacity(7 + 64);
        out.push_str("sha256:");
        for byte in Sha256::digest(canonical.as_bytes()) {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    async fn record(&self, draft: adk_core::audit_log::AuditRecordDraft) -> adk_core::Result<()> {
        // tenant 解析序（A1 无默认租户——桥不持全局兜底租户）：
        // ① actor.tenant（app_name=tenant 口径，ctx 显式携带）解析 Uuid；
        // ② 缺省时 ext.sessionId 反查会话行租户（治理 path 事件行随会话归属）；
        // ③ 均缺席兜底 nil（audit_logs 租户列 NOT NULL，nil 仅无归属信息的极端事件）
        let mut tenant = draft
            .actor
            .tenant
            .as_deref()
            .and_then(|t| Uuid::parse_str(t).ok());
        // 团队归宿：仅会话锚点可解析（ext.sessionId 反查会话行 team_id）；actor.tenant
        // 直落路径无团队解析面 → None（E 件归属标注 ②）
        let mut team = None;
        if tenant.is_none() {
            let session_id = draft
                .ext
                .get("sessionId")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok());
            if let Some(sid) = session_id
                && let Some((t, team_id)) = session_anchor(&self.inner.db, sid).await
            {
                tenant = Some(t);
                team = team_id;
            }
        }
        let tenant = tenant.unwrap_or_else(Uuid::nil);
        // user：subject id 即我方 user UUID；非 UUID subject（外部身份系统）不落
        let user = draft
            .actor
            .on_behalf_of
            .as_ref()
            .and_then(|s| Uuid::parse_str(&s.id).ok());
        // session：框架 gate 对每条记录追加 ext.sessionId；取不到不落 resource_id
        let session = draft
            .ext
            .get("sessionId")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        // detail 全量结构化（decision/outcome/policy_ref 治理三要素 + actor 溯源 +
        // ext 原样透传）；Redactor 脱敏在 write 内统一做（ext.command 等明文经此收敛）。
        // actor_json 对齐框架 AuditActor 全字段（adk-core audit_log.rs：agent/tenant/
        // instance/on_behalf_of/delegation_chain/invocation_id）——instance（部署/副本）
        // 与 delegationChain（委派链，最外层在前）两字段补齐，子代理链路审计可溯
        let actor_json = serde_json::json!({
            "agent": draft.actor.agent.as_ref().map(|a| a.as_str()),
            "tenant": draft.actor.tenant,
            "instance": draft.actor.instance,
            "onBehalfOf": draft.actor.on_behalf_of.as_ref().map(|s| (s.kind, s.id.clone())),
            "delegationChain": draft
                .actor
                .delegation_chain
                .iter()
                .map(|s| (s.kind, s.id.clone()))
                .collect::<Vec<_>>(),
            "invocationId": draft.actor.invocation_id,
        });
        let detail = serde_json::json!({
            "kind": draft.kind.as_str(),
            "decision": draft.decision.as_ref().map(serde_json::to_value).transpose().unwrap_or(None),
            "outcome": draft.outcome.as_ref().map(serde_json::to_value).transpose().unwrap_or(None),
            "policy_ref": draft.policy_ref,
            "args_digest": draft.args_digest,
            "payload_ref": draft.payload_ref,
            "actor": actor_json,
            "ext": draft.ext,
        });
        let entry = http_api::audit::AuditEntry {
            tenant_id: Some(tenant),
            team_id: team,
            user_id: user,
            operation: draft.action,
            resource_type: draft.kind.as_str().to_string(),
            resource_id: session,
            detail: Some(detail),
            ip: "unknown".to_string(),
            trace_id: http_api::error_map::new_trace_id(),
            timestamp: chrono::Utc::now(),
        };
        self.inner
            .write(entry)
            .await
            .map_err(|e| adk_audit_error(e.to_string()))
    }
}
