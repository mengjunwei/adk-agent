//! 会话事件存储原语（设计 §1.2 transcript 条目、§2.2 session_events、§3.4）：
//! append-only + ordinal 寻址 + 增量游标 + fork 前缀寻址。
//! 写入路径（§3.4）：① 大块先落 blob（内容寻址 key，digest 命名——先于事务、
//! 不依赖 ordinal 分配）→ ② DB 事务提交引用。①后崩溃=孤儿 blob 由 GC 回收；
//! ②前崩溃=DB 无引用、会话不完整但不损坏。
//! 消费者：agent（运行时事件写入）与 session（回放/级联删除）；
//! fork 语义归 session，本 crate 只提供前缀寻址读取原语。
/// storage 模块（原 storage crate，item 160 期 2 并入）：object_store 封装
/// （local/s3 按 feature 装配、key 规范、两阶段 GC 水位线）——大块外置与事件
/// 原语本就是设计 §3.4 的契约对，收拢后 crate 内直连。
pub mod storage;

use chrono::{DateTime, Utc};
use sea_orm::entity::prelude::*;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, ExprTrait, QueryFilter, QueryOrder, QuerySelect,
    TransactionTrait,
};
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 内联阈值：>64KB 的 text 外置对象存储（规范 8）。
pub const INLINE_LIMIT: usize = 64 * 1024;

/// 事件种类（设计 §2.2 session_events.kind；13 种与 §4.1 SSE 事件一一对应，
/// checkpoint / model_switched 为服务端内部事件不经 SSE 下发）。
pub struct EventKind;
#[allow(dead_code)]
impl EventKind {
    pub const MESSAGE: i16 = 1;
    pub const TOOL_CALL: i16 = 2;
    pub const TOOL_RESULT: i16 = 3;
    pub const THINKING: i16 = 4;
    pub const USAGE: i16 = 5;
    pub const CHECKPOINT: i16 = 6;
    pub const MODEL_SWITCHED: i16 = 7;
    pub const COMPACTED: i16 = 8;
    pub const ARTIFACT: i16 = 9;
    pub const STEER: i16 = 10;
    pub const RUN_STARTED: i16 = 11;
    pub const RUN_FINISHED: i16 = 12;
    pub const RUN_ERROR: i16 = 13;
    pub const RUN_INTERRUPTED: i16 = 14;
    pub const APPROVAL_REQUESTED: i16 = 15;
    /// 审批/ask 等待项终态（后端联动批 6：TTL 超时自动拒绝落库行——回放侧
    /// 交互卡终态同源；meta {functionCallId, tool, outcome}）
    pub const APPROVAL_RESOLVED: i16 = 16;
}

/// 角色（设计 §2.2 session_events.role）。
pub struct EventRole;
#[allow(dead_code)]
impl EventRole {
    pub const USER: i16 = 1;
    pub const ASSISTANT: i16 = 2;
    pub const SYSTEM: i16 = 3;
    pub const TOOL: i16 = 4;
}

/// 新事件（写入 DTO）。append 处理大块后会原地回写 content_ref/content_digest
/// 并清空 text（调用方可读取回写结果）。
#[derive(Debug, Clone)]
pub struct NewSessionEvent {
    pub kind: i16,
    pub role: Option<i16>,
    /// 子代理路径（root=''；二期 multi-agent 预留）
    pub agent_path: String,
    pub text: Option<String>,
    pub content_ref: Option<String>,
    pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>,
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
}

/// 已落库事件（读出 DTO）。
#[derive(Debug, Clone)]
pub struct SessionEventRecord {
    pub session_id: Uuid,
    pub ordinal: i64,
    pub kind: i16,
    pub role: Option<i16>,
    pub agent_path: String,
    pub text: Option<String>,
    pub content_ref: Option<String>,
    pub content_digest: Option<[u8; 32]>,
    pub meta: Option<serde_json::Value>,
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
    pub created_at: DateTime<Utc>,
}

/// read 返回类型的正式别名（接口契约名）。
pub type SessionEvent = SessionEventRecord;

#[derive(Clone)]
pub struct TranscriptStore {
    db: db_core::Database,
    storage: storage::ObjectStorage,
}

fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

impl TranscriptStore {
    pub fn new(db: db_core::Database, storage: storage::ObjectStorage) -> Self {
        Self { db, storage }
    }

    /// 追加一批事件（>64KB 先落 blob 再事务，ordinal 单调）。
    ///
    /// 并发约定：写入方须持会话租约（lease，设计 §2.2 ordinal 注释）——ordinal 的
    /// MAX+1 在写事务内重读，租约保证同会话无并发写入方。
    // ptr_arg 豁免：&mut Vec 是跨计划接口契约的定稿形态（计划 3/4/6 按此签名对接）
    #[allow(clippy::ptr_arg)]
    pub async fn append(
        &self,
        session_id: Uuid,
        events: &mut Vec<NewSessionEvent>,
    ) -> AppResult<()> {
        let _probe = db_core::PoolProbe::new("transcript.append");
        if events.is_empty() {
            return Ok(());
        }
        // 会话租户（tenant_id 冗余列写入随上级实体带入，规范 4）
        let session = db_entities::sessions::Entity::find_by_id(session_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let tenant_id = session.tenant_id;

        // ① 大块先落 blob（内容寻址：key=events/{session_id}/{digest_hex}.bin）
        for ev in events.iter_mut() {
            let len = ev.text.as_deref().map(str::len).unwrap_or(0);
            if len > INLINE_LIMIT {
                let bytes = ev.text.take().unwrap_or_default().into_bytes();
                let digest: [u8; 32] = Sha256::digest(&bytes).into();
                let key = storage::event_key(session_id, &hex::encode(digest));
                self.storage.put(&key, &bytes).await?;
                ev.content_ref = Some(key);
                ev.content_digest = Some(digest);
            }
        }

        // ② DB 事务：MAX(ordinal) 续号 + 逐行插入（时间应用层生成，规范 6）。
        // BEGIN IMMEDIATE（池饥饿事故复盘，2026-12-07）：deferred 事务在 MAX 读与
        // INSERT 之间存在"读改写升级"窗口——并发写事务提交令 WAL 尾前移后，升级
        // 报 SQLITE_BUSY_SNAPSHOT（code 5 database is locked，busy_timeout 不适用）
        // → AppError::Database → run 以 session.backend_error 击落（真机 03:42/03:45
        // 两例实证）。IMMEDIATE 在 BEGIN 即取写锁：并发事务在开始处按 busy_timeout
        // 串行等待，MAX 续号读到的是持锁后的最新值，快照永不过时。
        let txn = self
            .db
            .conn()
            .begin_with_options(sea_orm::TransactionOptions {
                sqlite_transaction_mode: Some(sea_orm::SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await
            .map_err(db_err)?;
        // select_only：仅保留 MAX 表达式列（否则 into_tuple 按列 0 解码会撞上 BLOB 的 session_id）
        let max_ordinal: Option<Option<i64>> = db_entities::session_events::Entity::find()
            .select_only()
            .expr(
                sea_orm::sea_query::Expr::col((
                    db_entities::session_events::Entity,
                    db_entities::session_events::Column::Ordinal,
                ))
                .max(),
            )
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .into_tuple::<Option<i64>>()
            .one(&txn)
            .await
            .map_err(db_err)?;
        let mut ordinal = max_ordinal.flatten().unwrap_or(0);
        for ev in events.iter_mut() {
            ordinal += 1;
            let row = db_entities::session_events::ActiveModel {
                session_id: sea_orm::ActiveValue::Set(session_id),
                tenant_id: sea_orm::ActiveValue::Set(tenant_id),
                ordinal: sea_orm::ActiveValue::Set(ordinal),
                kind: sea_orm::ActiveValue::Set(ev.kind),
                role: sea_orm::ActiveValue::Set(ev.role),
                agent_path: sea_orm::ActiveValue::Set(ev.agent_path.clone()),
                text: sea_orm::ActiveValue::Set(ev.text.clone()),
                content_ref: sea_orm::ActiveValue::Set(ev.content_ref.clone()),
                content_digest: sea_orm::ActiveValue::Set(ev.content_digest.map(|d| d.to_vec())),
                meta: sea_orm::ActiveValue::Set(ev.meta.clone()),
                input_tokens: sea_orm::ActiveValue::Set(ev.input_tokens),
                output_tokens: sea_orm::ActiveValue::Set(ev.output_tokens),
                created_at: sea_orm::ActiveValue::Set(Utc::now()),
            };
            row.insert(&txn).await.map_err(db_err)?;
        }
        txn.commit().await.map_err(db_err)?;
        Ok(())
    }

    /// 增量游标读取（规范 9：`ordinal > after_ordinal` 升序 limit，走读池）。
    /// 外置行自动读回 blob 并按 content_digest 校验（§3.4 Windows 掉电残余兜底，
    /// 不一致报 9102 语义的 ObjectStore 错误）。
    pub async fn read(
        &self,
        session_id: Uuid,
        after_ordinal: i64,
        limit: u64,
    ) -> AppResult<Vec<SessionEvent>> {
        let _probe = db_core::PoolProbe::new("transcript.read");
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .filter(db_entities::session_events::Column::Ordinal.gt(after_ordinal))
            .order_by_asc(db_entities::session_events::Column::Ordinal)
            .limit(limit)
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.hydrate(r).await?);
        }
        Ok(out)
    }

    /// fork 前缀寻址原语（零复制语义）：读 src 会话 [1, at_ordinal] 的事件（ordinal 从 1 起）。
    /// 调用方契约（session 域）：先建好新 session 行（fork_session_id=src、
    /// fork_ordinal=at_ordinal），回放 = 本前缀 + 新会话增量（ordinal 从 1 续）。
    /// 本方法不写任何数据。
    pub async fn fork(&self, src_session: Uuid, at_ordinal: i64) -> AppResult<Vec<SessionEvent>> {
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(src_session))
            .filter(db_entities::session_events::Column::Ordinal.lte(at_ordinal))
            .order_by_asc(db_entities::session_events::Column::Ordinal)
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.hydrate(r).await?);
        }
        Ok(out)
    }

    /// 截断：删除 ordinal > after_ordinal 的全部行，返回删除行数。
    /// rewind 语义（设计 §4.1 回滚）：保留 target 事件本身，删其后缀。
    /// 外置 blob 不在本方法回收（孤儿 GC 由 storage::scan_orphans/purge 兜底，§3.4）。
    pub async fn truncate_after(&self, session_id: Uuid, after_ordinal: i64) -> AppResult<u64> {
        let res = db_entities::session_events::Entity::delete_many()
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .filter(db_entities::session_events::Column::Ordinal.gt(after_ordinal))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(res.rows_affected)
    }

    /// DB 行 → 读出 DTO：外置行读 blob + digest 校验，text 无感还原。
    async fn hydrate(&self, r: db_entities::session_events::Model) -> AppResult<SessionEvent> {
        let digest_bytes: Option<[u8; 32]> =
            r.content_digest.and_then(|d| <[u8; 32]>::try_from(d).ok());
        let text = match (&r.content_ref, digest_bytes) {
            (Some(key), Some(digest)) => {
                let bytes = self.storage.get(key).await?;
                if Sha256::digest(&bytes)[..] != digest[..] {
                    return Err(AppError::ObjectStore(format!(
                        "事件内容摘要校验失败（key={key}）"
                    )));
                }
                Some(
                    String::from_utf8(bytes.to_vec())
                        .map_err(|_| AppError::ObjectStore("事件外置内容非 UTF-8".into()))?,
                )
            }
            (Some(_), None) => {
                // 外置行缺 digest 或 digest 非 32 字节——行已损坏，显式报错而非静默丢弃文本
                return Err(AppError::ObjectStore(
                    "事件外置内容缺 digest 或 digest 畸形（非 32 字节）".into(),
                ));
            }
            (None, _) => r.text,
        };
        Ok(SessionEventRecord {
            session_id: r.session_id,
            ordinal: r.ordinal,
            kind: r.kind,
            role: r.role,
            agent_path: r.agent_path,
            text,
            content_ref: r.content_ref,
            content_digest: digest_bytes,
            meta: r.meta,
            input_tokens: r.input_tokens,
            output_tokens: r.output_tokens,
            created_at: r.created_at,
        })
    }
}
