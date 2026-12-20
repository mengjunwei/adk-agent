//! BoardStore：board 域全部 SQL（参照实现 mod.rs 平移，sea-orm + 原生语句分派）。
//!
//! 投递 at-most-once 按后端分派（评审必修项）：PG 单语句 SKIP LOCKED RETURNING；
//! SQLite/MySQL 事务内两步（先标后读，单写池/BEGIN 排队保证原子）。失败姿态统一
//! warn + 空 Vec 不 Err——"板是事实源，通知尽力而为"（mod.rs:18-19 同款）。

use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, Statement, TransactionTrait, TryInsertResult,
};
use uuid::Uuid;

use db_entities::{
    board::board_subscription_opt_outs, board::board_subscriptions, board::pending_injections,
};

use crate::error::{BoardError, BoardResult};
use crate::identity::{BoardIdentity, is_valid_channel_name};

/// 分页默认/上限（参照实现 mod.rs:44-47）
pub const DEFAULT_PAGE_LIMIT: u32 = 20;
/// 帖子负载上限 64KiB（应用层校验）
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
/// pending 每轮注入上限
pub const DRAIN_LIMIT_DEFAULT: u32 = 8;

/// 发帖目的地三态（参照实现 PostDestination 同款）。
#[derive(Debug, Clone)]
pub enum PostDestination {
    /// 已存在频道（不存在报 Invalid）
    Channel(String),
    /// 新频道（顺带创建，无描述无通知）
    NewChannel {
        name: String,
        description: Option<String>,
    },
    /// 回复既有线程（root 帖 id，必须存在且为首帖）
    Thread { root_post_id: Uuid },
}

/// 发帖输入。
#[derive(Debug, Clone)]
pub struct PostIn {
    pub identity: BoardIdentity,
    pub destination: PostDestination,
    pub payload: String,
    /// 幂等键（工具层取 function_call_id）
    pub request_id: String,
    /// 点名投递目标（agent session_id 列表，≤256）
    pub named_targets: Vec<Uuid>,
}

/// 发帖结果元数据。
#[derive(Debug, Clone)]
pub struct PostMeta {
    pub seq: i64,
    pub id: Uuid,
    pub channel: String,
    pub root: Uuid,
    pub author: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 指纹命中（同 request 重复发帖，返回原帖）
    pub duplicated_request: bool,
    /// 新根帖/新频道时自动订阅已完成（info 性质）
    pub auto_subscribed: bool,
}

/// 通知目标（经订阅/点名解析后）。
#[derive(Debug, Clone)]
pub struct NotifyTarget {
    pub session_id: Uuid,
}

/// 投递后实时分派钩子（B4-b §9.1 接口反转：三态分派落 server-core——board
/// crate 不依赖 adk-runner/goal，hook 由装配层注入）。语义约束：**enqueue_pending
/// 恒先于本调用**（pending 表是事实源，落板兜底恒在）；hook 实现自身失败不得
/// 影响投递结果（分派是加速器）；逐目标回调（一次投递 N 目标 = N 次调用）。
pub trait PostDispatchHook: Send + Sync {
    fn after_post(
        &self,
        target_session: &str,
        from_session: &str,
        channel: &str,
        preview: &str,
        chain_depth: u8,
    );
}

/// 板存储句柄（db 连接 + 全部 SQL）。
pub struct BoardStore {
    db: db_core::Database,
    /// 投递分派钩子（None = 纯落板——B4-a 兼容形态）。RwLock 支持装配期后置
    /// 注入（server-core serve 段 goal lifecycle 装配完成后 setter——构造顺序：
    /// board store 先于 goal lifecycle，builder 形态无法覆盖该顺序）。
    dispatch_hook: std::sync::RwLock<Option<std::sync::Arc<dyn PostDispatchHook>>>,
}

impl Clone for BoardStore {
    /// 手动 Clone：hook 不随 clone 传递（clone 出的实例从纯落板起步，需要分派
    /// 的实例自行 set——purge 后台任务的独立构造天然 None）。
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            dispatch_hook: std::sync::RwLock::new(None),
        }
    }
}

impl std::fmt::Debug for BoardStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoardStore")
            .field("backend", &self.backend())
            .finish_non_exhaustive()
    }
}

impl BoardStore {
    pub fn new(db: db_core::Database) -> Self {
        Self {
            db,
            dispatch_hook: std::sync::RwLock::new(None),
        }
    }

    /// 注入投递分派钩子（builder 形态——测试直构场景；装配期后置注入用
    /// [`Self::set_dispatch_hook`]）。
    pub fn with_dispatch_hook(mut self, hook: std::sync::Arc<dyn PostDispatchHook>) -> Self {
        *self
            .dispatch_hook
            .get_mut()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
        self
    }

    /// 装配期后置注入（server-core serve 段：goal lifecycle 装配完成、分派器
    /// 句柄齐备后调用——此前的投递按纯落板兜底，注入后新投递即走分派）。
    pub fn set_dispatch_hook(&self, hook: std::sync::Arc<dyn PostDispatchHook>) {
        *self
            .dispatch_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 读取当前 hook（投递路径调用点；None = 纯落板）。
    fn dispatch_hook(&self) -> Option<std::sync::Arc<dyn PostDispatchHook>> {
        self.dispatch_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn conn(&self) -> &DatabaseConnection {
        self.db.conn()
    }

    fn backend(&self) -> sea_orm::DatabaseBackend {
        self.db.backend()
    }

    /// 幂等取/建用户板（INSERT ON CONFLICT DO NOTHING + SELECT 读回，参照实现 :593-614）。
    pub async fn ensure_user_board(&self, identity: &BoardIdentity) -> BoardResult<Uuid> {
        let board_id = Uuid::now_v7();
        let model = db_entities::board::boards::ActiveModel {
            board_id: Set(board_id),
            tenant_id: Set(identity.tenant_id),
            user_id: Set(identity.user_id),
            created_at: Set(chrono::Utc::now()),
        };
        let res = db_entities::board::boards::Entity::insert(model)
            .on_conflict_do_nothing_on([db_entities::board::boards::Column::UserId])
            .exec(self.conn())
            .await;
        match res {
            Ok(TryInsertResult::Conflicted) | Ok(TryInsertResult::Empty) => {
                // 已存在：读回
                let found = db_entities::board::boards::Entity::find()
                    .filter(db_entities::board::boards::Column::UserId.eq(identity.user_id))
                    .one(self.conn())
                    .await?
                    .ok_or_else(|| {
                        BoardError::Storage("board existence read-back failed".into())
                    })?;
                Ok(found.board_id)
            }
            Ok(TryInsertResult::Inserted(_)) => Ok(board_id),
            Err(e) => Err(e.into()),
        }
    }

    /// 创建频道（ON CONFLICT DO NOTHING 判存在；subscribe_author=true 时清退订+写订阅）。
    pub async fn create_channel(
        &self,
        identity: &BoardIdentity,
        name: &str,
        description: Option<&str>,
        subscribe_author: bool,
    ) -> BoardResult<(Uuid, bool)> {
        if !is_valid_channel_name(name) {
            return Err(BoardError::Invalid(format!(
                "Invalid channel name (must match [a-z0-9_-]{{1,64}}): {name}"
            )));
        }
        let board_id = self.ensure_user_board(identity).await?;
        let already =
            db_entities::board::board_channels::Entity::find_by_id((board_id, name.to_string()))
                .one(self.conn())
                .await?
                .is_some();
        let model = db_entities::board::board_channels::ActiveModel {
            board_id: Set(board_id),
            name: Set(name.to_string()),
            name_search: Set(name.to_lowercase()),
            description: Set(description.map(Into::into)),
            created_by: Set(identity.agent_id()),
            created_at: Set(chrono::Utc::now()),
        };
        let res = db_entities::board::board_channels::Entity::insert(model)
            .on_conflict_do_nothing_on([
                db_entities::board::board_channels::Column::BoardId,
                db_entities::board::board_channels::Column::Name,
            ])
            .exec(self.conn())
            .await;
        if let Err(e) = res {
            // 已存在（race 或重复）与插入异常同路：already 由前置查询判定，创建不阻断
            tracing::warn!(error = %e, "频道插入冲突（可能已存在）");
        }
        if subscribe_author
            && let Err(e) = self
                .subscribe(identity, board_id, 0, name.to_string())
                .await
        {
            tracing::warn!(error = %e, "作者订阅频道失败（不阻断）");
        }
        Ok((board_id, !already))
    }

    /// 更新频道描述（无订阅无通知；命中 0 行报 Invalid）。
    pub async fn upsert_channel(
        &self,
        identity: &BoardIdentity,
        name: &str,
        description: &str,
    ) -> BoardResult<()> {
        let board_id = self.ensure_user_board(identity).await?;
        let res = db_entities::board::board_channels::Entity::update_many()
            .col_expr(
                db_entities::board::board_channels::Column::Description,
                sea_orm::sea_query::Expr::value(description.to_string()),
            )
            .filter(db_entities::board::board_channels::Column::BoardId.eq(board_id))
            .filter(db_entities::board::board_channels::Column::Name.eq(name))
            .exec(self.conn())
            .await?;
        if res.rows_affected == 0 {
            return Err(BoardError::Invalid(format!(
                "Channel does not exist: {name}"
            )));
        }
        Ok(())
    }

    /// 发帖（指纹幂等；新根帖自动订阅作者到线程）。
    pub async fn post(&self, input: PostIn) -> BoardResult<PostMeta> {
        self.insert_post(input, false).await
    }

    /// 追加（同 post 但指纹带 "append:" 前缀，静默绕过订阅/通知）。
    pub async fn append(&self, input: PostIn) -> BoardResult<PostMeta> {
        self.insert_post(input, true).await
    }

    /// 发帖核心（参照实现 insert_post :1138-1316 平移）。
    async fn insert_post(&self, input: PostIn, is_append: bool) -> BoardResult<PostMeta> {
        if input.payload.len() > MAX_PAYLOAD_BYTES {
            return Err(BoardError::Invalid(format!(
                "Post payload exceeds limit: {} > {MAX_PAYLOAD_BYTES} bytes",
                input.payload.len()
            )));
        }
        if input.request_id.is_empty() || input.request_id.len() > 512 {
            return Err(BoardError::Invalid(
                "request_id must be 1..=512 characters".into(),
            ));
        }
        if input.payload.trim().is_empty() {
            return Err(BoardError::Invalid("Post body must not be empty".into()));
        }
        let board_id = self.ensure_user_board(&input.identity).await?;
        let author = input.identity.agent_id();

        // destination 三态解析 → (channel, root, new_channel_flag)
        let (channel, root, new_channel) = match &input.destination {
            PostDestination::Channel(name) => {
                let exists = db_entities::board::board_channels::Entity::find_by_id((
                    board_id,
                    name.clone(),
                ))
                .one(self.conn())
                .await?
                .is_some();
                if !exists {
                    return Err(BoardError::Invalid(format!(
                        "Channel does not exist: {name}"
                    )));
                }
                (name.clone(), None, false)
            }
            PostDestination::NewChannel { name, description } => {
                if !is_valid_channel_name(name) {
                    return Err(BoardError::Invalid(format!(
                        "Invalid channel name (must match [a-z0-9_-]{{1,64}}): {name}"
                    )));
                }
                self.create_channel(&input.identity, name, description.as_deref(), false)
                    .await?;
                (name.clone(), None, true)
            }
            PostDestination::Thread { root_post_id } => {
                let root_post = db_entities::board::board_posts::Entity::find()
                    .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id))
                    .filter(db_entities::board::board_posts::Column::Id.eq(*root_post_id))
                    .one(self.conn())
                    .await?
                    .ok_or_else(|| {
                        BoardError::Invalid(format!("Target thread does not exist: {root_post_id}"))
                    })?;
                if root_post.id != root_post.root {
                    return Err(BoardError::Invalid(format!(
                        "Target {root_post_id} is not a thread root (root={}); replies must anchor to the first post",
                        root_post.root
                    )));
                }
                (root_post.channel, Some(root_post.root), false)
            }
        };

        // 指纹 JSON（append 加前缀；参照实现 mod.rs:370-379 同字段集）
        let tag = if is_append { "append:" } else { "" };
        let request_json = serde_json::json!({
            "destination": tag.to_string() + &match &input.destination {
                PostDestination::Channel(n) => format!("channel:{n}"),
                PostDestination::NewChannel { name, .. } => format!("channel:{name}"),
                PostDestination::Thread { root_post_id } => format!("thread:{root_post_id}"),
            },
            "text": input.payload,
            "author": author,
            "author_thread": input.identity.session_id.to_string(),
            "agents_to_notify": input.named_targets,
        })
        .to_string();

        // root：新根帖 = 自身 id；Thread 回复 = 目标线程 root
        let post_id = Uuid::now_v7();
        let root = root.unwrap_or(post_id);

        let model = db_entities::board::board_posts::ActiveModel {
            seq: sea_orm::NotSet,
            board_id: Set(board_id),
            id: Set(post_id),
            channel: Set(channel.clone()),
            root: Set(root),
            author: Set(author.clone()),
            author_session: Set(input.identity.session_id),
            payload: Set(input.payload.clone()),
            body_search: Set(input.payload.to_lowercase()),
            request_id: Set(input.request_id.clone()),
            request_json: Set(request_json.clone()),
            created_at: Set(chrono::Utc::now()),
        };
        let inserted = db_entities::board::board_posts::Entity::insert(model)
            .on_conflict_do_nothing_on([
                db_entities::board::board_posts::Column::BoardId,
                db_entities::board::board_posts::Column::RequestId,
                db_entities::board::board_posts::Column::RequestJson,
            ])
            .exec(self.conn())
            .await;
        let fingerprint = (board_id, input.request_id.clone(), request_json.clone());
        let (row, duplicated) = match inserted {
            Ok(TryInsertResult::Inserted(_)) | Ok(TryInsertResult::Empty) => {
                // 读回（拿库生成 seq 与 created_at）
                let row = db_entities::board::board_posts::Entity::find()
                    .filter(db_entities::board::board_posts::Column::BoardId.eq(fingerprint.0))
                    .filter(db_entities::board::board_posts::Column::RequestId.eq(&fingerprint.1))
                    .filter(db_entities::board::board_posts::Column::RequestJson.eq(&fingerprint.2))
                    .one(self.conn())
                    .await?
                    .ok_or_else(|| BoardError::Storage("post-insert read-back failed".into()))?;
                (row, false)
            }
            Ok(TryInsertResult::Conflicted) => {
                // 指纹命中：读回原帖
                let row = db_entities::board::board_posts::Entity::find()
                    .filter(db_entities::board::board_posts::Column::BoardId.eq(fingerprint.0))
                    .filter(db_entities::board::board_posts::Column::RequestId.eq(&fingerprint.1))
                    .filter(db_entities::board::board_posts::Column::RequestJson.eq(&fingerprint.2))
                    .one(self.conn())
                    .await?
                    .ok_or_else(|| {
                        BoardError::Storage("fingerprint-hit read-back failed".into())
                    })?;
                (row, true)
            }
            Err(e) => return Err(e.into()),
        };

        let mut auto_subscribed = false;
        if !duplicated && !is_append {
            // 新根帖 → 作者订阅线程；NewChannel → 作者订阅频道；
            // 走 subscribe_auto：opt_out 在场静默跳过（退订抵消），失败 warn
            let (kind, target) = if new_channel {
                (0i16, channel.clone())
            } else {
                (1i16, root.to_string())
            };
            match self
                .subscribe_auto(&input.identity, board_id, kind, target)
                .await
            {
                Ok(true) => auto_subscribed = true,
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %e, "发帖自动订阅失败（不回滚帖子）"),
            }
        }

        // 投递（非 duplicated 非 append；计划 §4 通知行：订阅者 − opt_out − 作者
        // + named 点名去重）——pending 表是事实源（恒先落），分派钩子随后逐目标
        // 回调（B4-b 三态分派在 server-core 侧）。投递失败 warn 不回滚帖子：
        // 板是协作协议事实源，通知 best-effort（参照实现同款）。
        if !duplicated && !is_append {
            let author_session = input.identity.session_id.to_string();
            let targets = self
                .notify_targets(
                    board_id,
                    &channel,
                    root,
                    &author_session,
                    &input.named_targets,
                )
                .await;
            if !targets.is_empty() {
                let preview = crate::envelope::clip_preview(&input.payload);
                let envelope = crate::envelope::render_channel_post_envelope(
                    &channel,
                    &author_session,
                    &preview,
                );
                for target in &targets {
                    // Uuid 键（返工对照同 drain_pending）：投递目标是会话 UUID 字符串
                    // （订阅 agent 列），非 UUID 形态目标跳过 pending 落行（钩子照常，
                    // 分派面自决）
                    let Ok(target_session) = uuid::Uuid::parse_str(target) else {
                        tracing::warn!(target, "投递目标非会话 UUID（跳过 pending 投递）");
                        continue;
                    };
                    match self
                        .enqueue_pending(target_session, crate::PENDING_KIND_BOARD_POST, &envelope)
                        .await
                    {
                        Ok(()) => {
                            if let Some(hook) = self.dispatch_hook() {
                                // depth=0：唤醒环链路计数只对自动消费链路累加（§9.2）
                                hook.after_post(target, &author_session, &channel, &preview, 0);
                            }
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, target, "投递 pending 失败（跳过该目标）")
                        }
                    }
                }
            }
        }

        Ok(PostMeta {
            seq: row.seq,
            id: row.id,
            channel: row.channel,
            root: row.root,
            author: row.author,
            created_at: row.created_at,
            duplicated_request: duplicated,
            auto_subscribed,
        })
    }

    /// 通知目标解析（计划 §4 通知行）：频道订阅 + 线程订阅（root 帖）− opt_out
    /// − 作者 + named 点名去重。**同用户校验保留**（点名目标经 sessions 表
    /// 验证与作者同 owner——防跨用户点名注入，参照实现 resolve_notify_route 同款
    /// 防线；校验不过静默跳过 + warn）。查询失败降级为空集（投递 best-effort）。
    async fn notify_targets(
        &self,
        board_id: Uuid,
        channel: &str,
        root: Uuid,
        author_session: &str,
        named: &[Uuid],
    ) -> Vec<String> {
        use std::collections::HashSet;
        // 频道订阅与线程订阅两次独立查询（kind/target 二元组合取）
        let mut all_subs = db_entities::board::board_subscriptions::Entity::find()
            .filter(db_entities::board::board_subscriptions::Column::BoardId.eq(board_id))
            .filter(db_entities::board::board_subscriptions::Column::TargetKind.eq(0i16))
            .filter(db_entities::board::board_subscriptions::Column::Target.eq(channel))
            .all(self.conn())
            .await
            .unwrap_or_default();
        let thread_subs = db_entities::board::board_subscriptions::Entity::find()
            .filter(db_entities::board::board_subscriptions::Column::BoardId.eq(board_id))
            .filter(db_entities::board::board_subscriptions::Column::TargetKind.eq(1i16))
            .filter(db_entities::board::board_subscriptions::Column::Target.eq(root.to_string()))
            .all(self.conn())
            .await
            .unwrap_or_default();
        all_subs.extend(thread_subs);

        let outs = db_entities::board::board_subscription_opt_outs::Entity::find()
            .filter(db_entities::board::board_subscription_opt_outs::Column::BoardId.eq(board_id))
            .all(self.conn())
            .await
            .unwrap_or_default();
        let out_keys: HashSet<(i16, String, String)> = outs
            .into_iter()
            .map(|m| (m.target_kind, m.target, m.agent))
            .collect();

        let author = author_session.to_string();
        let mut seen: HashSet<String> = HashSet::new();
        let mut targets = Vec::new();
        for m in all_subs {
            let agent = m.agent;
            if agent == author {
                continue;
            }
            if out_keys.contains(&(m.target_kind, m.target, agent.clone())) {
                continue;
            }
            if seen.insert(agent.clone()) {
                targets.push(agent);
            }
        }
        // named 点名去重 + 同用户校验（跨用户点名静默跳过——防线不中断主流程）
        for n in named {
            let named_session = n.to_string();
            if named_session == author || !seen.insert(named_session.clone()) {
                continue;
            }
            if !self.same_owner_as(board_id, n).await {
                tracing::warn!(named = %named_session, "点名目标跨用户（同用户校验不过），静默跳过");
                continue;
            }
            targets.push(named_session);
        }
        targets
    }

    /// 点名目标同用户校验：目标 session 的 owner 与该板 user 一致（sessions 表
    /// JOIN 语义的 sea-orm 形态——boards.user_id 与 sessions.owner_user_id 比对）。
    async fn same_owner_as(&self, board_id: Uuid, session: &Uuid) -> bool {
        let target_session = *session;
        let board_user = db_entities::board::boards::Entity::find_by_id(board_id)
            .one(self.conn())
            .await
            .ok()
            .flatten()
            .map(|b| b.user_id);
        let Some(board_user) = board_user else {
            return false;
        };
        db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::Id.eq(target_session))
            .filter(db_entities::sessions::Column::OwnerUserId.eq(board_user))
            .one(self.conn())
            .await
            .ok()
            .flatten()
            .is_some()
    }

    // ---- pending 组（消费/投递） ----

    /// at-most-once 取走未消费通知（按后端分派：PG SKIP LOCKED 单语句；SQLite/MySQL
    /// 事务内两步）。失败 warn + 空 Vec 不 Err。session_id 为 Uuid 键（返工对照：
    /// WSL 集成测试发现 #4——pending_injections.session_id 三方言升 uuid 键，
    /// 与 sessions.id 同型，硬删 JOIN 与 PG 写面同时闭合）。
    pub async fn drain_pending(&self, session_id: Uuid, limit: u32) -> Vec<(i16, String)> {
        let backend = self.backend();
        let limit_i64 = i64::from(limit.max(1));
        match backend {
            sea_orm::DatabaseBackend::Postgres => {
                let sql = "UPDATE pending_injections SET consumed_at = NOW() WHERE seq IN (\
                           SELECT seq FROM pending_injections WHERE session_id = $1 \
                           AND consumed_at IS NULL ORDER BY seq LIMIT $2 \
                           FOR UPDATE SKIP LOCKED) RETURNING seq, kind, envelope";
                let stmt = Statement::from_sql_and_values(
                    backend,
                    sql,
                    [session_id.into(), limit_i64.into()],
                );
                match self.conn().query_all_raw(stmt).await {
                    Ok(rows) => {
                        let mut out: Vec<(i64, i16, String)> = rows
                            .iter()
                            .filter_map(|r| {
                                Some((
                                    r.try_get_by_index::<i64>(0).ok()?,
                                    r.try_get_by_index::<i16>(1).ok()?,
                                    r.try_get_by_index::<String>(2).ok()?,
                                ))
                            })
                            .collect();
                        out.sort_by_key(|r| r.0);
                        out.into_iter().map(|r| (r.1, r.2)).collect()
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "drain_pending 失败（返回空集）");
                        Vec::new()
                    }
                }
            }
            _ => {
                // SQLite/MySQL：事务内两步（先读后标）。SQLite 用 BEGIN IMMEDIATE
                // （池饥饿事故复盘）：deferred 下读后升级写锁遇并发提交报
                // SQLITE_BUSY_SNAPSHOT（busy_timeout 不适用）；IMMEDIATE 在 BEGIN
                // 即取写锁，并发 drain/写按 busy_timeout 串行等待
                let txn = match self
                    .conn()
                    .begin_with_options(sea_orm::TransactionOptions {
                        sqlite_transaction_mode: Some(sea_orm::SqliteTransactionMode::Immediate),
                        ..Default::default()
                    })
                    .await
                {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!(error = %e, "drain_pending 开事务失败（返回空集）");
                        return Vec::new();
                    }
                };
                let rows = pending_injections::Entity::find()
                    .filter(pending_injections::Column::SessionId.eq(session_id))
                    .filter(pending_injections::Column::ConsumedAt.is_null())
                    .order_by_asc(pending_injections::Column::Seq)
                    .limit(Some(limit.max(1) as u64))
                    .all(&txn)
                    .await;
                let rows = match rows {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(error = %e, "drain_pending 查询失败（返回空集）");
                        let _ = txn.rollback().await;
                        return Vec::new();
                    }
                };
                let mut out = Vec::with_capacity(rows.len());
                for row in &rows {
                    // 显式全字段：ActiveModel 无 Default；NotSet 列不进 UPDATE
                    let upd = pending_injections::ActiveModel {
                        seq: Set(row.seq),
                        session_id: sea_orm::NotSet,
                        kind: sea_orm::NotSet,
                        envelope: sea_orm::NotSet,
                        created_at: sea_orm::NotSet,
                        consumed_at: Set(Some(chrono::Utc::now())),
                    };
                    if let Err(e) = pending_injections::Entity::update(upd).exec(&txn).await {
                        tracing::warn!(error = %e, seq = row.seq, "标 consumed 失败（跳过该条）");
                        continue;
                    }
                    out.push((row.kind, row.envelope.clone()));
                }
                if let Err(e) = txn.commit().await {
                    tracing::warn!(error = %e, "drain_pending 提交失败（返回空集）");
                    return Vec::new();
                }
                out
            }
        }
    }

    /// 窥视未消费条数（不消费；失败返回 0）。
    pub async fn pending_count(&self, session_id: Uuid) -> u64 {
        pending_injections::Entity::find()
            .filter(pending_injections::Column::SessionId.eq(session_id))
            .filter(pending_injections::Column::ConsumedAt.is_null())
            .count(self.conn())
            .await
            .unwrap_or(0)
    }
    /// 投递一条 pending 通知（enqueue；纯 INSERT）。session_id 为 Uuid 键（返工
    /// 对照同 drain_pending：三方言与 sessions.id 同型）。
    pub async fn enqueue_pending(
        &self,
        session_id: Uuid,
        kind: i16,
        envelope: &str,
    ) -> BoardResult<()> {
        let model = pending_injections::ActiveModel {
            seq: sea_orm::NotSet,
            session_id: Set(session_id),
            kind: Set(kind),
            envelope: Set(envelope.to_string()),
            created_at: Set(chrono::Utc::now()),
            consumed_at: Set(None),
        };
        db_entities::board::pending_injections::Entity::insert(model)
            .exec(self.conn())
            .await
            .map_err(BoardError::from)?;
        Ok(())
    }

    /// 清理已消费通知（cutoff 之前；失败仅 warn 返回 0）。
    pub async fn purge_consumed_pending_before(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> u64 {
        let res = pending_injections::Entity::delete_many()
            .filter(pending_injections::Column::ConsumedAt.is_not_null())
            .filter(pending_injections::Column::ConsumedAt.lt(cutoff))
            .exec(self.conn())
            .await;
        res.map(|r| r.rows_affected).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "purge consumed pending 失败");
            0
        })
    }

    /// 会话删除级联清理 pending（树耦合剥离为单 session 直接 DELETE）。
    pub async fn delete_pending_for_session(&self, session_id: Uuid) -> u64 {
        let res = pending_injections::Entity::delete_many()
            .filter(pending_injections::Column::SessionId.eq(session_id))
            .exec(self.conn())
            .await;
        res.map(|r| r.rows_affected).unwrap_or(0)
    }

    // ---- 订阅组 ----

    /// 订阅（先删 opt_out 再写订阅——语句顺序保证崩溃中间态无害）。目标必须存在。
    /// 显式意愿路径（subscribe 工具）：重新订阅即解除退订。
    pub async fn subscribe(
        &self,
        identity: &BoardIdentity,
        board_id: Uuid,
        target_kind: i16,
        target: String,
    ) -> BoardResult<SubscriptionState> {
        self.validate_target(board_id, target_kind, &target).await?;
        let agent = identity.agent_id();
        // ① 删 opt_out（抵消）
        let opt = board_subscription_opt_outs::ActiveModel {
            board_id: Set(board_id),
            target_kind: Set(target_kind),
            target: Set(target.clone()),
            agent: Set(agent.clone()),
            created_at: Set(chrono::Utc::now()),
        };
        let del = board_subscription_opt_outs::Entity::delete(opt)
            .exec(self.conn())
            .await;
        if let Err(e) = del {
            tracing::warn!(error = %e, "订阅前删退订失败（继续写订阅）");
        }
        self.insert_subscription(board_id, target_kind, &target, &agent)
            .await?;
        // last_message_id = 该目标的当前最大 seq（订阅后增量读起点，codex 一手形态）
        let last_message_id = self.max_seq_of(board_id, target_kind, &target).await;
        Ok(SubscriptionState {
            subscribed: true,
            last_message_id,
        })
    }

    /// 自动订阅（post 新根帖/新频道路径）：opt_out 在场静默跳过（退订抵消），
    /// 绝不清退订记录——否则用户退订后一发帖即被回订，退订形同虚设。
    /// 返回 true = 已订阅，false = 被 opt_out 抵消。
    async fn subscribe_auto(
        &self,
        identity: &BoardIdentity,
        board_id: Uuid,
        target_kind: i16,
        target: String,
    ) -> BoardResult<bool> {
        self.validate_target(board_id, target_kind, &target).await?;
        let agent = identity.agent_id();
        let opted_out = board_subscription_opt_outs::Entity::find()
            .filter(board_subscription_opt_outs::Column::BoardId.eq(board_id))
            .filter(board_subscription_opt_outs::Column::TargetKind.eq(target_kind))
            .filter(board_subscription_opt_outs::Column::Target.eq(&target))
            .filter(board_subscription_opt_outs::Column::Agent.eq(&agent))
            .one(self.conn())
            .await?
            .is_some();
        if opted_out {
            return Ok(false);
        }
        self.insert_subscription(board_id, target_kind, &target, &agent)
            .await?;
        Ok(true)
    }

    /// 写订阅行（同 PK 重复 on-conflict 幂等容错）。
    async fn insert_subscription(
        &self,
        board_id: Uuid,
        target_kind: i16,
        target: &str,
        agent: &str,
    ) -> BoardResult<()> {
        let sub = board_subscriptions::ActiveModel {
            board_id: Set(board_id),
            target_kind: Set(target_kind),
            target: Set(target.to_string()),
            agent: Set(agent.to_string()),
            created_at: Set(chrono::Utc::now()),
        };
        let res = board_subscriptions::Entity::insert(sub)
            .on_conflict_do_nothing_on([
                board_subscriptions::Column::BoardId,
                board_subscriptions::Column::TargetKind,
                board_subscriptions::Column::Target,
                board_subscriptions::Column::Agent,
            ])
            .exec(self.conn())
            .await;
        match res {
            Ok(TryInsertResult::Conflicted) | Ok(TryInsertResult::Empty) => {
                // 已订阅（幂等）
            }
            Ok(TryInsertResult::Inserted(_)) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    /// 退订（先写 opt_out 再删订阅——反序会让自动订阅复活）。
    pub async fn unsubscribe(
        &self,
        identity: &BoardIdentity,
        board_id: Uuid,
        target_kind: i16,
        target: String,
    ) -> BoardResult<SubscriptionState> {
        let agent = identity.agent_id();
        // ① 写 opt_out（先）
        let opt = board_subscription_opt_outs::ActiveModel {
            board_id: Set(board_id),
            target_kind: Set(target_kind),
            target: Set(target.clone()),
            agent: Set(agent.clone()),
            created_at: Set(chrono::Utc::now()),
        };
        board_subscription_opt_outs::Entity::insert(opt)
            .on_conflict_do_nothing_on([
                board_subscription_opt_outs::Column::BoardId,
                board_subscription_opt_outs::Column::TargetKind,
                board_subscription_opt_outs::Column::Target,
                board_subscription_opt_outs::Column::Agent,
            ])
            .exec(self.conn())
            .await
            .map_err(BoardError::from)?;
        // ② 删订阅（后）
        let last_message_id = self.max_seq_of(board_id, target_kind, &target).await;
        let del = board_subscriptions::Entity::delete_many()
            .filter(board_subscriptions::Column::BoardId.eq(board_id))
            .filter(board_subscriptions::Column::TargetKind.eq(target_kind))
            .filter(board_subscriptions::Column::Target.eq(target))
            .filter(board_subscriptions::Column::Agent.eq(agent))
            .exec(self.conn())
            .await?;
        let _ = del;
        Ok(SubscriptionState {
            subscribed: false,
            last_message_id,
        })
    }

    // ---- 检索组（V1 必要集；聚合查询用原生语句 JsonValue 行） ----

    /// 频道列表（最近活动排序：最新帖时间回退创建时间；复合游标 (活动时间, name)）。
    pub async fn list_channels(
        &self,
        user_id: Uuid,
        cursor_before: Option<(chrono::DateTime<chrono::Utc>, String)>,
        limit: u32,
    ) -> BoardResult<Vec<ChannelSummary>> {
        let board_id = self.board_id_of(user_id).await?;
        let limit = i64::from(limit.max(1));
        // 原生聚合：频道 + 最新帖时间（回退频道创建时间）
        let sql = match self.backend() {
            sea_orm::DatabaseBackend::MySql => "SELECT c.name, c.description, \
                        COALESCE(MAX(p.created_at), c.created_at) AS last_activity \
                 FROM board_channels c \
                 LEFT JOIN board_posts p ON p.board_id = c.board_id AND p.channel = c.name \
                 WHERE c.board_id = ? \
                 GROUP BY c.name, c.description, c.created_at \
                 ORDER BY last_activity DESC, c.name DESC LIMIT ?"
                .to_string(),
            _ => "SELECT c.name, c.description, \
                        COALESCE(MAX(p.created_at), c.created_at) AS last_activity \
                 FROM board_channels c \
                 LEFT JOIN board_posts p ON p.board_id = c.board_id AND p.channel = c.name \
                 WHERE c.board_id = $1 \
                 GROUP BY c.name, c.description, c.created_at \
                 ORDER BY last_activity DESC, c.name DESC LIMIT $2"
                .to_string(),
        };
        let stmt = match self.backend() {
            sea_orm::DatabaseBackend::MySql => Statement::from_sql_and_values(
                self.backend(),
                &sql,
                [board_id.into(), limit.into()],
            ),
            _ => Statement::from_sql_and_values(
                self.backend(),
                &sql,
                [board_id.into(), limit.into()],
            ),
        };
        let rows = self
            .conn()
            .query_all_raw(stmt)
            .await
            .map_err(BoardError::from)?;
        let mut out: Vec<ChannelSummary> = rows
            .iter()
            .filter_map(|r| {
                Some(ChannelSummary {
                    name: r.try_get_by_index::<String>(0).ok()?,
                    description: r.try_get_by_index::<String>(1).ok(),
                    last_activity: r
                        .try_get_by_index::<chrono::DateTime<chrono::Utc>>(2)
                        .ok()?,
                })
            })
            .collect();
        if let Some((cb, cn)) = cursor_before {
            out.retain(|c| c.last_activity < cb || (c.last_activity == cb && c.name < cn));
        }
        Ok(out.into_iter().take(limit as usize).collect())
    }

    /// 频道名轻量列表（names_only 变体，codex GetChannelNames——大板省 token）。
    pub async fn list_channel_names(&self, user_id: Uuid) -> BoardResult<Vec<String>> {
        let board_id = self.board_id_of(user_id).await?;
        let rows = db_entities::board::board_channels::Entity::find()
            .filter(db_entities::board::board_channels::Column::BoardId.eq(board_id))
            .order_by_asc(db_entities::board::board_channels::Column::Name)
            .all(self.conn())
            .await?;
        Ok(rows.into_iter().map(|c| c.name).collect())
    }

    /// 线程列表（按 root 聚合：首帖 preview + 回复数 + 活动排序）。
    pub async fn list_threads(&self, user_id: Uuid, limit: u32) -> BoardResult<Vec<ThreadSummary>> {
        let board_id = self.board_id_of(user_id).await?;
        let posts = db_entities::board::board_posts::Entity::find()
            .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id))
            .order_by_asc(db_entities::board::board_posts::Column::Seq)
            .all(self.conn())
            .await?;
        // root 聚合（内存：V1 行数小；聚合字段 = 首帖信息 + 回复数 + 最后活动）
        use std::collections::BTreeMap;
        let mut threads: BTreeMap<Uuid, ThreadSummary> = BTreeMap::new();
        for p in &posts {
            let e = threads.entry(p.root).or_insert_with(|| ThreadSummary {
                root: p.root,
                channel: p.channel.clone(),
                preview: p.payload.chars().take(200).collect(),
                author: p.author.clone(),
                reply_count: 0,
                last_activity: p.created_at,
            });
            if p.id != p.root {
                e.reply_count += 1;
            }
            if p.created_at > e.last_activity {
                e.last_activity = p.created_at;
            }
        }
        let mut out: Vec<ThreadSummary> = threads.into_values().collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
        Ok(out.into_iter().take(limit.max(1) as usize).collect())
    }

    /// 正文检索（body_search LIKE + channel 过滤 + seq 游标分页）。
    pub async fn search_posts(
        &self,
        user_id: Uuid,
        query: &str,
        channel: Option<&str>,
        cursor_seq: Option<i64>,
        limit: u32,
    ) -> BoardResult<Vec<board_posts_row::PostRow>> {
        let board_id = self.board_id_of(user_id).await?;
        let like = format!("%{}%", crate::identity::escape_like(&query.to_lowercase()));
        let mut q = db_entities::board::board_posts::Entity::find()
            .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id))
            .filter(db_entities::board::board_posts::Column::BodySearch.like(&like));
        if let Some(ch) = channel {
            q = q.filter(db_entities::board::board_posts::Column::Channel.eq(ch));
        }
        if let Some(seq) = cursor_seq {
            q = q.filter(db_entities::board::board_posts::Column::Seq.gt(seq));
        }
        let rows = q
            .order_by_asc(db_entities::board::board_posts::Column::Seq)
            .limit(Some(limit.max(1) as u64))
            .all(self.conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|p| board_posts_row::PostRow {
                seq: p.seq,
                id: p.id,
                channel: p.channel,
                root: p.root,
                author: p.author,
                payload: p.payload,
                created_at: p.created_at,
            })
            .collect())
    }

    /// 读线程（root 校验 + seq 升序全量；分页由调用方切片）。
    pub async fn read_thread(
        &self,
        user_id: Uuid,
        root: Uuid,
    ) -> BoardResult<Vec<board_posts_row::PostRow>> {
        let board_id = self.board_id_of(user_id).await?;
        // PK 是 seq（自增），按 id 列查（UNIQUE(board_id,id)）
        let first = db_entities::board::board_posts::Entity::find()
            .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id))
            .filter(db_entities::board::board_posts::Column::Id.eq(root))
            .one(self.conn())
            .await?
            .ok_or_else(|| BoardError::Invalid(format!("Thread does not exist: {root}")))?;
        if first.id != first.root {
            return Err(BoardError::Invalid(format!(
                "{root} is not a thread root (root={})",
                first.root
            )));
        }
        let rows = db_entities::board::board_posts::Entity::find()
            .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id))
            .filter(db_entities::board::board_posts::Column::Root.eq(root))
            .order_by_asc(db_entities::board::board_posts::Column::Seq)
            .all(self.conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|p| board_posts_row::PostRow {
                seq: p.seq,
                id: p.id,
                channel: p.channel,
                root: p.root,
                author: p.author,
                payload: p.payload,
                created_at: p.created_at,
            })
            .collect())
    }

    /// 读单帖（全文按字符分段：offset 起最多 max_chars，返回 next_offset_chars）。
    pub async fn read_post(
        &self,
        user_id: Uuid,
        post_id: Uuid,
        offset_chars: usize,
        max_chars: u32,
    ) -> BoardResult<(String, Option<usize>)> {
        let board_id = self.board_id_of(user_id).await?;
        let post = db_entities::board::board_posts::Entity::find()
            .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id))
            .filter(db_entities::board::board_posts::Column::Id.eq(post_id))
            .one(self.conn())
            .await?
            .ok_or_else(|| BoardError::Invalid(format!("Post does not exist: {post_id}")))?;
        let chars: Vec<char> = post.payload.chars().collect();
        let start = offset_chars.min(chars.len());
        let end = (start + max_chars as usize).min(chars.len());
        let slice: String = chars[start..end].iter().collect();
        let next = (end < chars.len()).then_some(end);
        Ok((slice, next))
    }

    /// 板摘要（≤两行：频道数 + 未读 pending 数；0 频道也注入引导行；失败 None）。
    pub async fn board_digest(&self, user_id: Uuid, session_id: Uuid) -> Option<String> {
        let Ok(board_id) = self.board_id_of(user_id).await else {
            return None;
        };
        let channels = db_entities::board::board_channels::Entity::find()
            .filter(db_entities::board::board_channels::Column::BoardId.eq(board_id))
            .count(self.conn())
            .await
            .unwrap_or(0);
        let unread = self.pending_count(session_id).await;
        if channels == 0 {
            return Some("The message board is ready (no channels yet). Use the post tool to publish messages in a channel for other sessions to subscribe to, or create one with create_channel.".to_string());
        }
        Some(format!(
            "Message board: {channels} channels, {unread} unread notices. Use get_channels/list_threads to browse."
        ))
    }

    /// 用户板 id（ensure 幂等；digest/检索组的收束点）。
    async fn board_id_of(&self, user_id: Uuid) -> BoardResult<Uuid> {
        db_entities::board::boards::Entity::find()
            .filter(db_entities::board::boards::Column::UserId.eq(user_id))
            .one(self.conn())
            .await?
            .map(|b| b.board_id)
            .ok_or_else(|| {
                BoardError::Invalid(
                    "User board not created yet (auto-created on first post)".into(),
                )
            })
    }

    /// 目标的当前最大 seq（订阅增量读起点；空目标返回 0）。
    async fn max_seq_of(&self, board_id: Uuid, target_kind: i16, target: &str) -> i64 {
        let mut q = db_entities::board::board_posts::Entity::find()
            .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id));
        q = match target_kind {
            0 => q.filter(db_entities::board::board_posts::Column::Channel.eq(target)),
            _ => q.filter(db_entities::board::board_posts::Column::Root.eq(target)),
        };
        q.order_by_desc(db_entities::board::board_posts::Column::Seq)
            .one(self.conn())
            .await
            .ok()
            .flatten()
            .map(|p| p.seq)
            .unwrap_or(0)
    }

    /// 目标存在性校验（subscribe 前置：频道须存在 / thread 须为首帖）。
    async fn validate_target(
        &self,
        board_id: Uuid,
        target_kind: i16,
        target: &str,
    ) -> BoardResult<()> {
        match target_kind {
            0 => {
                let exists = db_entities::board::board_channels::Entity::find_by_id((
                    board_id,
                    target.to_string(),
                ))
                .one(self.conn())
                .await?
                .is_some();
                if !exists {
                    return Err(BoardError::Invalid(format!(
                        "Subscribe target channel does not exist: {target}"
                    )));
                }
            }
            1 => {
                let id = Uuid::parse_str(target).map_err(|_| {
                    BoardError::Invalid(format!("Invalid thread root id: {target}"))
                })?;
                let post = db_entities::board::board_posts::Entity::find()
                    .filter(db_entities::board::board_posts::Column::BoardId.eq(board_id))
                    .filter(db_entities::board::board_posts::Column::Id.eq(id))
                    .one(self.conn())
                    .await?;
                let is_root = post.is_some_and(|p| p.id == p.root);
                if !is_root {
                    return Err(BoardError::Invalid(format!(
                        "Subscribe target thread does not exist or is not a thread root: {target}"
                    )));
                }
            }
            other => {
                return Err(BoardError::Invalid(format!(
                    "Invalid target_kind: {other} (0=channel 1=thread)"
                )));
            }
        }
        Ok(())
    }
}

/// 检索行投影（board_posts 的行形态，避免暴露实体）。
pub mod board_posts_row {
    #[derive(Debug, Clone, serde::Serialize)]
    pub struct PostRow {
        pub seq: i64,
        pub id: uuid::Uuid,
        pub channel: String,
        pub root: uuid::Uuid,
        pub author: String,
        pub payload: String,
        pub created_at: chrono::DateTime<chrono::Utc>,
    }
}

/// 订阅/退订返回状态（codex 一手形态：last_message_id 为增量读起点——
/// 订阅后模型从该 seq 之后检索，不必全量重读板历史）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct SubscriptionState {
    pub subscribed: bool,
    pub last_message_id: i64,
}

/// 频道摘要（最近活动排序）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChannelSummary {
    pub name: String,
    pub description: Option<String>,
    pub last_activity: chrono::DateTime<chrono::Utc>,
}

/// 线程摘要（root 聚合）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ThreadSummary {
    pub root: uuid::Uuid,
    pub channel: String,
    pub preview: String,
    pub author: String,
    pub reply_count: usize,
    pub last_activity: chrono::DateTime<chrono::Utc>,
}
