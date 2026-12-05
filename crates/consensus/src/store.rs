//! openraft 0.10 RaftLogStorage + RaftStateMachine 自研实现（设计 §3.2 显式风险项）：
//! Raft log / vote / 状态机 / 快照全部落**节点本地独立 SQLite 文件**（与业务协调库分离），
//! PRAGMA journal_mode=WAL + synchronous=FULL（commit 即落盘）。
//!
//! 【0.10 适配要点】（相对 brief 的 openraft 0.9 形态，逐项核对 0.10.2 源码）：
//! - 存储 trait 错误类型统一为 `std::io::Error`（0.9 的 `StorageError<NID>` 已退出 trait 签名；
//!   openraft 内部经 `IOFlushed` 把 io::Error 包装成带 subject/verb 的 `StorageError<C>`）；
//! - `truncate(log_id)`（含端点）更名为 `truncate_after(Option<LogId>)`（**排他**语义）；
//! - append 回调类型 `LogFlushed`/`log_io_completed` 更名为 `IOFlushed`/`io_completed`
//!   （旧名仍导出但已标 deprecated）；
//! - `SnapshotData` 从 TypeConfig 关联类型移至 `RaftStateMachine`/`RaftSnapshotBuilder` 关联类型；
//! - `apply` 不再返回 `Vec<R>`，改为消费 `Stream<Item = Result<EntryResponder, io::Error>>`，
//!   响应经 `ApplyResponder::send` 发出（无 client 等待时 responder 为 None）；
//! - `install_snapshot` 的快照载荷不再包 `Box`；
//! - `SnapshotMeta` 移除 `snapshot_id` 字段；
//! - 0.9 的 `begin_receiving_snapshot` 在 0.10 trait 中已移除（快照接收目标由传输层准备）。
//!
//! 正确性要点（openraft trait 文档要求）：
//! - 写 IO 必须串行（vote 与 log 互斥）：全部操作经同一把 `std::sync::Mutex<Connection>`；
//! - 锁只在 spawn_blocking 闭包内持有、绝不跨 await（满足 clippy await_holding_lock）；
//! - append 返回前日志必须可读（事务提交后才返回），回调 `IOFlushed::io_completed` 报落盘结果；
//! - truncate/purge 不得留下日志空洞（区间删除，SQLite 单语句原子）。
use std::io;
use std::ops::RangeBounds;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use openraft::storage::{
    EntryResponder, IOFlushed, RaftLogReader, RaftLogStorage, RaftSnapshotBuilder, RaftStateMachine,
};
use openraft::type_config::alias::{
    EntryOf, LogIdOf, SnapshotMetaOf, SnapshotOf, StoredMembershipOf, VoteOf,
};
use openraft::{EntryPayload, LogState, OptionalSend, Snapshot};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use util::{AppError, AppResult};

use crate::types::{ClientRequest, ClientResponse, ClusterMeta, TypeConfig};

/// 本 crate 统一存储结果别名（0.10 存储层错误类型为 `std::io::Error`）。
pub type StorageResult<T> = Result<T, std::io::Error>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS log (idx INTEGER PRIMARY KEY, data BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS state_machine (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    last_applied BLOB,
    last_membership BLOB NOT NULL,
    cluster_meta BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS snapshot (id INTEGER PRIMARY KEY CHECK (id = 0), meta BLOB NOT NULL, data BLOB NOT NULL);
";

fn sql_err(context: &str, e: rusqlite::Error) -> io::Error {
    io::Error::other(format!("Raft SQLite {context}：{e}"))
}

fn serde_err(context: &str, e: serde_json::Error) -> io::Error {
    io::Error::other(format!("Raft 存储 serde {context}：{e}"))
}

fn poisoned() -> io::Error {
    io::Error::other("Raft 存储互斥锁中毒")
}

/// 共享 SQLite 句柄：log store 与 state machine 指向同一连接（写 IO 天然串行）。
pub struct RaftDb {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl RaftDb {
    /// 打开（或创建）独立 Raft 存储文件并施加持久化 PRAGMA。
    pub fn open(path: &Path) -> StorageResult<Self> {
        let conn = rusqlite::Connection::open(path).map_err(|e| sql_err("打开存储文件", e))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| sql_err("设置 journal_mode=WAL", e))?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(|e| sql_err("设置 synchronous=FULL", e))?;
        conn.pragma_update(None, "busy_timeout", 5000)
            .map_err(|e| sql_err("设置 busy_timeout", e))?;
        conn.execute_batch(SCHEMA).map_err(|e| sql_err("建表", e))?;
        // state_machine 初始行：以真实默认值的序列化形态插入（0.10 StoredMembership 的 serde
        // 有必填字段，不能用 '{}' 字面量占位——否则重启反序列化会失败）
        let membership_blob = serde_json::to_vec(&StoredMembershipOf::<TypeConfig>::default())
            .map_err(|e| serde_err("初始 membership 序列化", e))?;
        let meta_blob = serde_json::to_vec(&ClusterMeta::default())
            .map_err(|e| serde_err("初始 ClusterMeta 序列化", e))?;
        conn.execute(
            "INSERT OR IGNORE INTO state_machine (id, last_applied, last_membership, cluster_meta) VALUES (0, NULL, ?1, ?2)",
            rusqlite::params![membership_blob, meta_blob],
        )
        .map_err(|e| sql_err("初始化 state_machine 行", e))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// 在阻塞线程上执行一段同步 SQLite 操作（锁在闭包内获取，绝不跨 await）。
    async fn blocking<T, F>(conn: &Arc<Mutex<rusqlite::Connection>>, f: F) -> StorageResult<T>
    where
        F: FnOnce(&mut rusqlite::Connection) -> StorageResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let conn = Arc::clone(conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| poisoned())?;
            f(&mut guard)
        })
        .await
        .map_err(|e| io::Error::other(format!("Raft 存储阻塞任务失败：{e}")))?
    }

    fn get_meta(c: &rusqlite::Connection, key: &str) -> StorageResult<Option<Vec<u8>>> {
        use rusqlite::OptionalExtension;
        c.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            rusqlite::params![key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| sql_err("读取 meta 键值", e))
    }

    fn put_meta(c: &rusqlite::Connection, key: &str, value: &[u8]) -> StorageResult<()> {
        c.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )
        .map(|_| ())
        .map_err(|e| sql_err("写入 meta 键值", e))
    }
}

/// Raft 日志存储（trait：RaftLogStorage 0.10 + RaftLogReader）。
#[derive(Clone)]
pub struct RaftLogStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl RaftLogStore {
    pub fn new(db: &RaftDb) -> Self {
        Self {
            conn: Arc::clone(&db.conn),
        }
    }
}

impl RaftLogStorage<TypeConfig> for RaftLogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> StorageResult<LogState<TypeConfig>> {
        let (last_log_id, last_purged_log_id) = RaftDb::blocking(&self.conn, |c| {
            use rusqlite::OptionalExtension;
            let last_entry: Option<Vec<u8>> = c
                .query_row("SELECT data FROM log ORDER BY idx DESC LIMIT 1", [], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(|e| sql_err("读取末尾日志", e))?;
            let last_log_id = match last_entry {
                Some(blob) => {
                    let entry: EntryOf<TypeConfig> = serde_json::from_slice(&blob)
                        .map_err(|e| serde_err("日志条目反序列化", e))?;
                    Some(entry.log_id)
                }
                None => None,
            };
            let purged = match RaftDb::get_meta(c, "last_purged")? {
                Some(b) => {
                    let lid: LogIdOf<TypeConfig> = serde_json::from_slice(&b)
                        .map_err(|e| serde_err("last_purged 反序列化", e))?;
                    Some(lid)
                }
                None => None,
            };
            Ok((last_log_id, purged))
        })
        .await?;
        // openraft LogState 语义：无条目时 last_log_id 回落为 last_purged_log_id
        Ok(LogState {
            last_purged_log_id,
            last_log_id: last_log_id.or(last_purged_log_id),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> StorageResult<()> {
        let blob = serde_json::to_vec(vote).map_err(|e| serde_err("vote 序列化", e))?;
        RaftDb::blocking(&self.conn, move |c| RaftDb::put_meta(c, "vote", &blob)).await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> StorageResult<()>
    where
        I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let rows: Vec<(i64, Vec<u8>)> = match entries
            .into_iter()
            .map(|e| {
                let idx = e.log_id.index as i64;
                serde_json::to_vec(&e)
                    .map(|data| (idx, data))
                    .map_err(|e| serde_err("日志条目序列化", e))
            })
            .collect::<StorageResult<_>>()
        {
            Ok(rows) => rows,
            Err(e) => {
                // 契约：append 无论成败必须回调 io_completed——序列化失败也要通知
                // openraft（共享 watch 上的 waiter 否则可能悬挂至下一次 IO 回调）
                callback.io_completed(Err(io::Error::other(e.to_string())));
                return Err(e);
            }
        };
        let res = RaftDb::blocking(&self.conn, move |c| {
            let tx = c.transaction().map_err(|e| sql_err("开启事务", e))?;
            for (idx, data) in &rows {
                tx.execute(
                    "INSERT OR REPLACE INTO log (idx, data) VALUES (?1, ?2)",
                    rusqlite::params![idx, data],
                )
                .map(|_| ())
                .map_err(|e| sql_err("append 落库", e))?;
            }
            tx.commit().map_err(|e| sql_err("append 事务提交", e))
        })
        .await;
        // 事务已提交（synchronous=FULL 下 commit 即落盘）——按落盘结果回调 openraft
        callback.io_completed(match &res {
            Ok(()) => Ok(()),
            Err(e) => Err(io::Error::other(e.to_string())),
        });
        res
    }

    async fn truncate_after(
        &mut self,
        last_log_id: Option<LogIdOf<TypeConfig>>,
    ) -> StorageResult<()> {
        // 0.10 排他语义：保留 <= last_log_id.index，删除其后的全部日志；None 表示清空日志
        let after = last_log_id.map(|lid| lid.index as i64);
        RaftDb::blocking(&self.conn, move |c| match after {
            Some(upto) => c
                .execute("DELETE FROM log WHERE idx > ?1", rusqlite::params![upto])
                .map(|_| ())
                .map_err(|e| sql_err("truncate_after 删除", e)),
            None => c
                .execute("DELETE FROM log", [])
                .map(|_| ())
                .map_err(|e| sql_err("truncate_after 清空", e)),
        })
        .await
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> StorageResult<()> {
        let blob = serde_json::to_vec(&log_id).map_err(|e| serde_err("last_purged 序列化", e))?;
        let upto = log_id.index as i64;
        RaftDb::blocking(&self.conn, move |c| {
            // 先持久化 last_purged 再删日志（openraft 容忍多删不容忍空洞）
            RaftDb::put_meta(c, "last_purged", &blob)?;
            c.execute("DELETE FROM log WHERE idx <= ?1", rusqlite::params![upto])
                .map(|_| ())
                .map_err(|e| sql_err("purge 删除", e))
        })
        .await
    }
}

impl RaftLogReader<TypeConfig> for RaftLogStore {
    async fn try_get_log_entries<RB>(
        &mut self,
        range: RB,
    ) -> StorageResult<Vec<EntryOf<TypeConfig>>>
    where
        RB: RangeBounds<u64> + Clone + std::fmt::Debug + OptionalSend,
    {
        // RangeBounds → SQL 区间（start 含 / end 不含语义保持）
        let lo = match range.start_bound() {
            std::ops::Bound::Included(v) => *v as i64,
            std::ops::Bound::Excluded(v) => *v as i64 + 1,
            std::ops::Bound::Unbounded => 0,
        };
        let hi = match range.end_bound() {
            std::ops::Bound::Included(v) => *v as i64 + 1,
            std::ops::Bound::Excluded(v) => *v as i64,
            std::ops::Bound::Unbounded => i64::MAX,
        };
        RaftDb::blocking(&self.conn, move |c| {
            let mut stmt = c
                .prepare("SELECT data FROM log WHERE idx >= ?1 AND idx < ?2 ORDER BY idx")
                .map_err(|e| sql_err("prepare 日志查询", e))?;
            let rows = stmt
                .query_map(rusqlite::params![lo, hi], |r| r.get::<_, Vec<u8>>(0))
                .map_err(|e| sql_err("查询日志", e))?;
            let mut out = Vec::new();
            for row in rows {
                let blob = row.map_err(|e| sql_err("读取日志行", e))?;
                out.push(
                    serde_json::from_slice(&blob).map_err(|e| serde_err("日志条目反序列化", e))?,
                );
            }
            Ok(out)
        })
        .await
    }

    async fn read_vote(&mut self) -> StorageResult<Option<VoteOf<TypeConfig>>> {
        RaftDb::blocking(&self.conn, |c| match RaftDb::get_meta(c, "vote")? {
            Some(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|e| serde_err("vote 反序列化", e)),
            None => Ok(None),
        })
        .await
    }
}

/// 元数据状态机存储（trait：RaftStateMachine 0.10 + RaftSnapshotBuilder）。
/// 持久化状态机实现：apply 事务内落盘（last_applied/last_membership/cluster_meta）。
#[derive(Clone)]
pub struct RaftStateMachineStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

/// 快照载荷（内部 serde 结构：状态机完整状态）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SmSnapshotData {
    last_applied: Option<LogIdOf<TypeConfig>>,
    last_membership: StoredMembershipOf<TypeConfig>,
    cluster_meta: ClusterMeta,
}

impl RaftStateMachineStore {
    pub fn new(db: &RaftDb) -> Self {
        Self {
            conn: Arc::clone(&db.conn),
        }
    }

    /// 外部只读快照：当前 ClusterMeta（RaftNode::read_meta 与管理面端点用）。
    pub async fn read_meta(&self) -> AppResult<ClusterMeta> {
        let conn = Arc::clone(&self.conn);
        let blob = tokio::task::spawn_blocking(move || -> StorageResult<Vec<u8>> {
            use rusqlite::OptionalExtension;
            let guard = conn.lock().map_err(|_| poisoned())?;
            let row: Option<Vec<u8>> = guard
                .query_row(
                    "SELECT cluster_meta FROM state_machine WHERE id = 0",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| sql_err("读取 ClusterMeta", e))?;
            row.ok_or_else(|| io::Error::other("state_machine 初始行缺失"))
        })
        .await
        .map_err(|e| AppError::Internal(format!("读取 ClusterMeta 失败：{e}")))?
        .map_err(|e| AppError::Internal(format!("读取 ClusterMeta 失败：{e}")))?;
        serde_json::from_slice(&blob)
            .map_err(|e| AppError::Internal(format!("ClusterMeta 反序列化失败：{e}")))
    }

    fn load_sm(c: &rusqlite::Connection) -> StorageResult<SmSnapshotData> {
        use rusqlite::OptionalExtension;
        // state_machine 表行（last_applied / last_membership / cluster_meta 的 BLOB 列）
        type SmRow = (Option<Vec<u8>>, Vec<u8>, Vec<u8>);
        let row: Option<SmRow> = c
            .query_row(
                "SELECT last_applied, last_membership, cluster_meta FROM state_machine WHERE id = 0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| sql_err("读取状态机", e))?;
        match row {
            Some((applied, membership, meta)) => Ok(SmSnapshotData {
                last_applied: applied
                    .map(|b| {
                        serde_json::from_slice(&b)
                            .map_err(|e| serde_err("last_applied 反序列化", e))
                    })
                    .transpose()?,
                last_membership: serde_json::from_slice(&membership)
                    .map_err(|e| serde_err("last_membership 反序列化", e))?,
                cluster_meta: serde_json::from_slice(&meta)
                    .map_err(|e| serde_err("ClusterMeta 反序列化", e))?,
            }),
            None => Ok(SmSnapshotData::default()),
        }
    }

    fn write_sm(c: &rusqlite::Connection, sm: &SmSnapshotData) -> StorageResult<()> {
        let applied = serde_json::to_vec(&sm.last_applied)
            .map_err(|e| serde_err("last_applied 序列化", e))?;
        let membership = serde_json::to_vec(&sm.last_membership)
            .map_err(|e| serde_err("last_membership 序列化", e))?;
        let meta =
            serde_json::to_vec(&sm.cluster_meta).map_err(|e| serde_err("ClusterMeta 序列化", e))?;
        c.execute(
            "UPDATE state_machine SET last_applied = ?1, last_membership = ?2, cluster_meta = ?3 WHERE id = 0",
            rusqlite::params![applied, membership, meta],
        )
        .map(|_| ())
        .map_err(|e| sql_err("写状态机", e))
    }
}

impl RaftStateMachine<TypeConfig> for RaftStateMachineStore {
    /// 0.10：SnapshotData 是状态机 trait 的关联类型（不再在 TypeConfig 上声明）；
    /// 内存快照载荷用 `Cursor<Vec<u8>>` 承载。
    type SnapshotData = Cursor<Vec<u8>>;

    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> StorageResult<(Option<LogIdOf<TypeConfig>>, StoredMembershipOf<TypeConfig>)> {
        RaftDb::blocking(&self.conn, |c| {
            let sm = RaftStateMachineStore::load_sm(c)?;
            Ok((sm.last_applied, sm.last_membership))
        })
        .await
    }

    /// 0.10 apply 形态：消费 `Stream<Item = Result<EntryResponder>>`，逐条处理后经
    /// `ApplyResponder::send` 回发响应（无 client 等待时为 None）。整批一个事务：
    /// 全部落盘成功后才发送响应（满足"事务发布不晚于 client 确认"的正确性要求）。
    async fn apply<Strm>(&mut self, entries: Strm) -> StorageResult<()>
    where
        Strm: futures::Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>>
            + Unpin
            + OptionalSend,
    {
        // 先在锁外收集整批（stream 逐项 await 不持锁），再进阻塞事务
        let mut entries = entries;
        let mut batch = Vec::new();
        while let Some(item) = entries.next().await {
            batch.push(item?);
        }
        let outcomes = RaftDb::blocking(&self.conn, move |c| {
            let tx = c.transaction().map_err(|e| sql_err("开启事务", e))?;
            let mut sm = RaftStateMachineStore::load_sm(&tx)?;
            let mut outcomes = Vec::new();
            for (entry, responder) in batch {
                let log_id = entry.log_id;
                match entry.payload {
                    EntryPayload::Blank => {}
                    EntryPayload::Normal(req) => {
                        // V1 仅单变体（SetMembers）；后续新增变体时需在此分发响应类型
                        let ClientRequest::SetMembers { members } = req;
                        sm.cluster_meta = ClusterMeta { members };
                    }
                    // membership 配置日志：状态机只需记录（openraft 从状态机读回配置）
                    EntryPayload::Membership(m) => {
                        sm.last_membership = StoredMembershipOf::<TypeConfig>::new(Some(log_id), m);
                    }
                }
                sm.last_applied = Some(log_id);
                // 0.10 契约（RaftStateMachine::apply 文档）：每个条目的 responder 都必须
                // send，否则等待方（如 change_membership 的配置日志）永不返回——
                // Blank/Membership 日志同样可能有等待者，响应值统一取提交 index
                outcomes.push((
                    responder,
                    ClientResponse {
                        log_index: log_id.index,
                    },
                ));
            }
            RaftStateMachineStore::write_sm(&tx, &sm)?;
            tx.commit().map_err(|e| sql_err("apply 事务提交", e))?;
            Ok(outcomes)
        })
        .await?;
        // 事务已提交（数据可见）后再发送响应
        for (responder, response) in outcomes {
            if let Some(r) = responder {
                r.send(response);
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<TypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> StorageResult<()> {
        let data: Vec<u8> = snapshot.into_inner();
        let meta_blob = serde_json::to_vec(meta).map_err(|e| serde_err("快照元数据序列化", e))?;
        let meta_owned = meta.clone();
        RaftDb::blocking(&self.conn, move |c| {
            let mut sm: SmSnapshotData =
                serde_json::from_slice(&data).map_err(|e| serde_err("快照数据反序列化", e))?;
            // 快照元数据优先（发送方视角的 last_log_id / membership）
            sm.last_applied = meta_owned.last_log_id;
            sm.last_membership = meta_owned.last_membership;
            let tx = c.transaction().map_err(|e| sql_err("开启事务", e))?;
            RaftStateMachineStore::write_sm(&tx, &sm)?;
            tx.execute(
                "INSERT INTO snapshot (id, meta, data) VALUES (0, ?1, ?2) ON CONFLICT(id) DO UPDATE SET meta = excluded.meta, data = excluded.data",
                rusqlite::params![&meta_blob, &data],
            )
            .map(|_| ())
            .map_err(|e| sql_err("快照落库", e))?;
            tx.commit().map_err(|e| sql_err("install_snapshot 事务提交", e))
        })
        .await
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> StorageResult<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>> {
        RaftDb::blocking(&self.conn, |c| {
            use rusqlite::OptionalExtension;
            let row: Option<(Vec<u8>, Vec<u8>)> = c
                .query_row("SELECT meta, data FROM snapshot WHERE id = 0", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()
                .map_err(|e| sql_err("读取快照", e))?;
            match row {
                Some((meta_blob, data)) => {
                    let meta: SnapshotMetaOf<TypeConfig> = serde_json::from_slice(&meta_blob)
                        .map_err(|e| serde_err("快照元数据反序列化", e))?;
                    Ok(Some(Snapshot {
                        meta,
                        snapshot: Cursor::new(data),
                    }))
                }
                None => Ok(None),
            }
        })
        .await
    }
}

impl RaftSnapshotBuilder<TypeConfig> for RaftStateMachineStore {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn build_snapshot(
        &mut self,
    ) -> StorageResult<SnapshotOf<TypeConfig, Self::SnapshotData>> {
        RaftDb::blocking(&self.conn, |c| {
            let sm = RaftStateMachineStore::load_sm(c)?;
            // 0.10 SnapshotMeta 已移除 snapshot_id 字段（last_log_id + last_membership 即身份）
            let meta = SnapshotMetaOf::<TypeConfig> {
                last_log_id: sm.last_applied,
                last_membership: sm.last_membership.clone(),
            };
            let data = serde_json::to_vec(&sm).map_err(|e| serde_err("快照序列化", e))?;
            let meta_blob = serde_json::to_vec(&meta).map_err(|e| serde_err("快照元数据序列化", e))?;
            c.execute(
                "INSERT INTO snapshot (id, meta, data) VALUES (0, ?1, ?2) ON CONFLICT(id) DO UPDATE SET meta = excluded.meta, data = excluded.data",
                rusqlite::params![&meta_blob, &data],
            )
            .map(|_| ())
            .map_err(|e| sql_err("快照落库", e))?;
            Ok(Snapshot { meta, snapshot: Cursor::new(data) })
        })
        .await
    }
}
