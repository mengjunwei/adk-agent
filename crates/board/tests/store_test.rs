//! BoardStore 集成测试（board P4 T2）：幂等/自动订阅与 opt_out 抵消/线程 root 校验/
//! at-most-once 投递/窥视不消费/目标校验词边界/检索与分页/摘要/已消费清理。
//! 夹具沿 approval_test.rs 惯例：临时文件 SQLite DSN（UUID 命名防并行互踩）+ 全表迁移。

use board::{BoardIdentity, BoardStore, PENDING_KIND_BOARD_POST, PostDestination, PostIn};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use uuid::Uuid;

/// 临时文件 SQLite + 全表迁移夹具（approval_test.rs 同款）。
async fn setup() -> (BoardStore, DatabaseConnection) {
    let file = std::env::temp_dir().join(format!("adk-board-{}.db", Uuid::now_v7().simple()));
    // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠并以 sqlite:/// 引导绝对路径
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let conn = db.conn().clone();
    (BoardStore::new(db), conn)
}

/// 身份样本（三 UUID 全随机：user/tenant/session 互不相干）。
fn identity() -> BoardIdentity {
    BoardIdentity {
        user_id: Uuid::now_v7(),
        tenant_id: Uuid::now_v7(),
        session_id: Uuid::now_v7(),
    }
}

/// PostIn 样本（named_targets 空集合；V1 工具层不暴露点名投递）。
fn post_in(id: &BoardIdentity, destination: PostDestination, payload: &str, req: &str) -> PostIn {
    PostIn {
        identity: id.clone(),
        destination,
        payload: payload.to_string(),
        request_id: req.to_string(),
        named_targets: Vec::new(),
    }
}

/// BoardResult 展开辅助（panic! 形态，规避 clippy unwrap_used deny）。
fn must<T>(r: board::BoardResult<T>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what} 失败: {e}"),
    }
}

/// 断言结果为 BoardError::Invalid（参数非法语义）。
fn must_invalid<T>(r: board::BoardResult<T>, what: &str) {
    match r {
        Err(board::BoardError::Invalid(_)) => {}
        Err(e) => panic!("{what} 应报 Invalid，实得: {e}"),
        Ok(_) => panic!("{what} 应报 Invalid，实得成功"),
    }
}

/// 建频道样本（描述可空；subscribe_author=false 由用例自行控制订阅）。
fn new_channel(name: &str) -> PostDestination {
    PostDestination::NewChannel {
        name: name.to_string(),
        description: None,
    }
}

/// 查询某 agent 在板上的订阅集合（kind, target）。
async fn subscriptions_of(
    db: &DatabaseConnection,
    board_id: Uuid,
    agent: &str,
) -> Vec<(i16, String)> {
    db_entities::board::board_subscriptions::Entity::find()
        .filter(db_entities::board::board_subscriptions::Column::BoardId.eq(board_id))
        .filter(db_entities::board::board_subscriptions::Column::Agent.eq(agent))
        .all(db)
        .await
        .unwrap_or_else(|e| panic!("查订阅失败: {e}"))
        .into_iter()
        .map(|m| (m.target_kind, m.target))
        .collect()
}

/// 用例 1：ensure_user_board 幂等——两次同 user 同 board_id；换 session 仍同板
///（boards.user_id UNIQUE，跨会话共享一块板）。
#[tokio::test]
async fn ensure_user_board_idempotent() {
    let (store, _db) = setup().await;
    let id = identity();
    let b1 = must(store.ensure_user_board(&id).await, "首次建板");
    let b2 = must(store.ensure_user_board(&id).await, "重复建板");
    assert_eq!(b1, b2, "同 user 两次 ensure 应返回同一 board_id");

    // 同 user 换 session（跨会话）仍共享同一块板
    let other_session = BoardIdentity {
        session_id: Uuid::now_v7(),
        ..id.clone()
    };
    let b3 = must(store.ensure_user_board(&other_session).await, "换会话建板");
    assert_eq!(b1, b3, "同 user 换 session 应命中同一块板");

    // 换 user 才是新板
    let other_user = BoardIdentity {
        user_id: Uuid::now_v7(),
        ..id.clone()
    };
    let b4 = must(store.ensure_user_board(&other_user).await, "新用户建板");
    assert_ne!(b1, b4, "不同 user 应得到不同板");
}

/// 用例 2：post 指纹幂等——同 request_id+同 destination+同 payload 二次 post 返回
/// duplicated_request=true 且 seq 不变；同 request_id 换 payload = 新帖（指纹含内容）。
#[tokio::test]
async fn post_fingerprint_idempotent() {
    let (store, _db) = setup().await;
    let id = identity();
    let dest = new_channel("ch2");
    let meta1 = must(
        store
            .post(post_in(&id, dest.clone(), "正文A", "req-2"))
            .await,
        "首次发帖",
    );
    assert!(!meta1.duplicated_request, "首次发帖不应命中指纹");

    // 同 request + 同内容 + 同目的地：命中指纹，返回原帖
    let meta2 = must(
        store
            .post(post_in(&id, dest.clone(), "正文A", "req-2"))
            .await,
        "重试发帖",
    );
    assert!(meta2.duplicated_request, "重复请求应命中指纹");
    assert_eq!(meta1.seq, meta2.seq, "指纹命中应返回原帖 seq");
    assert_eq!(meta1.id, meta2.id, "指纹命中应返回原帖 id");

    // 同 request 换 payload：request_json 不同 → 新帖
    let meta3 = must(
        store.post(post_in(&id, dest, "正文B", "req-2")).await,
        "异内容发帖",
    );
    assert!(!meta3.duplicated_request, "同 id 异内容应视为新帖");
    assert!(meta3.seq > meta1.seq, "新帖 seq 应递增");
}

/// 用例 3：自动订阅——NewChannel 发帖订阅频道（kind=0）；既有频道新根帖订阅线程
/// （kind=1）；unsubscribe（写 opt_out + 删订阅）后再回复同线程，自动订阅被
/// opt_out 抵消不再回订。
#[tokio::test]
async fn auto_subscribe_and_opt_out_cancellation() {
    let (store, db) = setup().await;
    let id = identity();
    // NewChannel 发帖：订阅频道（kind=0）
    let root_meta = must(
        store
            .post(post_in(&id, new_channel("dev"), "根帖甲", "req-3a"))
            .await,
        "发根帖甲",
    );
    assert!(root_meta.auto_subscribed, "NewChannel 发帖应自动订阅频道");

    let board_id = must(store.ensure_user_board(&id).await, "取板");
    let agent = id.agent_id();
    let subs = subscriptions_of(&db, board_id, &agent).await;
    assert!(
        subs.contains(&(0, "dev".to_string())),
        "NewChannel 发帖应订阅频道 dev，实得 {subs:?}"
    );

    // 既有频道新根帖：订阅线程（kind=1）
    let root2_meta = must(
        store
            .post(post_in(
                &id,
                PostDestination::Channel("dev".into()),
                "根帖乙",
                "req-3b",
            ))
            .await,
        "发根帖乙",
    );
    assert!(root2_meta.auto_subscribed, "既有频道新根帖应自动订阅线程");
    let root2 = root2_meta.root;
    let subs = subscriptions_of(&db, board_id, &agent).await;
    assert!(
        subs.contains(&(1, root2.to_string())),
        "线程订阅应可见 (kind=1, target=root2)，实得 {subs:?}"
    );

    // 退订线程：写 opt_out + 删订阅
    must(
        store.unsubscribe(&id, board_id, 1, root2.to_string()).await,
        "退订线程",
    );
    let subs = subscriptions_of(&db, board_id, &agent).await;
    assert!(!subs.contains(&(1, root2.to_string())), "退订后订阅应删除");

    // 回复同线程：自动订阅被 opt_out 抵消，不再回订
    let reply_meta = must(
        store
            .post(post_in(
                &id,
                PostDestination::Thread {
                    root_post_id: root2,
                },
                "回复",
                "req-3c",
            ))
            .await,
        "回复线程",
    );
    assert!(
        !reply_meta.auto_subscribed,
        "opt_out 在场时自动订阅应被抵消"
    );
    let subs = subscriptions_of(&db, board_id, &agent).await;
    assert!(
        !subs.contains(&(1, root2.to_string())),
        "回复后不得回订已退订线程，实得 {subs:?}"
    );
    // 频道订阅不受线程退订影响
    assert!(
        subs.contains(&(0, "dev".to_string())),
        "线程退订不应波及频道订阅，实得 {subs:?}"
    );
}

/// 用例 4：Thread 回复 root 校验——以非首帖为锚报 Invalid；首帖锚合法；幽灵锚 Invalid。
#[tokio::test]
async fn thread_reply_root_validation() {
    let (store, _db) = setup().await;
    let id = identity();
    let root_meta = must(
        store
            .post(post_in(&id, new_channel("t4"), "根帖", "req-4a"))
            .await,
        "发根帖",
    );
    let root = root_meta.root;
    let reply_meta = must(
        store
            .post(post_in(
                &id,
                PostDestination::Thread { root_post_id: root },
                "合法回复",
                "req-4b",
            ))
            .await,
        "首帖锚回复",
    );
    assert_eq!(reply_meta.root, root, "回复帖 root 应指向首帖");

    // 以回复帖为锚（非首帖）→ Invalid
    must_invalid(
        store
            .post(post_in(
                &id,
                PostDestination::Thread {
                    root_post_id: reply_meta.id,
                },
                "非法回复",
                "req-4c",
            ))
            .await,
        "非首帖锚回复",
    );

    // 不存在的 root 也报 Invalid
    must_invalid(
        store
            .post(post_in(
                &id,
                PostDestination::Thread {
                    root_post_id: Uuid::now_v7(),
                },
                "幽灵回复",
                "req-4d",
            ))
            .await,
        "不存在线程锚回复",
    );
}

/// 用例 5：drain_pending at-most-once——enqueue 3 条，drain(8) 全出且已消费；再 drain 空。
#[tokio::test]
async fn drain_pending_at_most_once() {
    let (store, _db) = setup().await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    for i in 0..3 {
        must(
            store
                .enqueue_pending(&session, PENDING_KIND_BOARD_POST, &format!("信封{i}"))
                .await,
            "enqueue",
        );
    }
    assert_eq!(
        store.pending_count(&session).await,
        3,
        "入队后应 3 条未消费"
    );

    let drained = store.drain_pending(&session, 8).await;
    assert_eq!(drained.len(), 3, "drain(8) 应一次取走全部 3 条");
    assert_eq!(drained[0].1, "信封0", "应按 seq 保序");
    assert_eq!(drained[2].1, "信封2");
    for (kind, _) in &drained {
        assert_eq!(*kind, PENDING_KIND_BOARD_POST, "kind 应为 board_post");
    }

    assert_eq!(
        store.pending_count(&session).await,
        0,
        "drain 后应全部已消费"
    );
    let again = store.drain_pending(&session, 8).await;
    assert!(again.is_empty(), "再 drain 应为空（at-most-once）");

    // 限流：enqueue 3 条 drain(2) 只取 2 条，余 1 条留下一轮
    let session2 = format!("sess-{}", Uuid::now_v7().simple());
    for i in 0..3 {
        must(
            store
                .enqueue_pending(&session2, PENDING_KIND_BOARD_POST, &format!("限流{i}"))
                .await,
            "enqueue",
        );
    }
    let limited = store.drain_pending(&session2, 2).await;
    assert_eq!(limited.len(), 2, "drain(2) 应只取 2 条");
    assert_eq!(store.pending_count(&session2).await, 1, "应余 1 条");
}

/// 用例 6：pending_count 窥视不消费——count 前后未消费数不变，drain 仍全量取走。
#[tokio::test]
async fn pending_count_peek_only() {
    let (store, _db) = setup().await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    must(
        store
            .enqueue_pending(&session, PENDING_KIND_BOARD_POST, "窥视甲")
            .await,
        "enqueue",
    );
    must(
        store
            .enqueue_pending(&session, PENDING_KIND_BOARD_POST, "窥视乙")
            .await,
        "enqueue",
    );
    let c1 = store.pending_count(&session).await;
    let c2 = store.pending_count(&session).await;
    assert_eq!((c1, c2), (2, 2), "连续窥视不应消费任何条目");
    let drained = store.drain_pending(&session, 8).await;
    assert_eq!(drained.len(), 2, "窥视不消费：drain 仍应全量取走");
}

/// 用例 7：subscribe 词边界——频道不存在报 Invalid；thread 非首帖报 Invalid；首帖合法；
/// target_kind 越界报 Invalid。
#[tokio::test]
async fn subscribe_target_validation() {
    let (store, _db) = setup().await;
    let id = identity();
    let board_id = must(store.ensure_user_board(&id).await, "建板");

    // 频道不存在 → Invalid
    must_invalid(
        store
            .subscribe(&id, board_id, 0, "ghost-channel".into())
            .await,
        "订阅不存在频道",
    );

    // thread 非首帖 → Invalid；首帖 → Ok
    let root_meta = must(
        store
            .post(post_in(&id, new_channel("t7"), "根帖", "req-7a"))
            .await,
        "发根帖",
    );
    let reply_meta = must(
        store
            .post(post_in(
                &id,
                PostDestination::Thread {
                    root_post_id: root_meta.root,
                },
                "回复",
                "req-7b",
            ))
            .await,
        "回复",
    );
    must_invalid(
        store
            .subscribe(&id, board_id, 1, reply_meta.id.to_string())
            .await,
        "订阅非首帖",
    );
    must(
        store
            .subscribe(&id, board_id, 1, root_meta.root.to_string())
            .await,
        "订阅首帖",
    );
    // target_kind 越界 → Invalid
    must_invalid(
        store.subscribe(&id, board_id, 2, "x".into()).await,
        "target_kind 越界",
    );
}

/// 用例 8：search_posts LIKE 检索（大小写折叠 + channel 过滤 + 游标分页）+
/// read_thread root 校验 + read_post 字符分段（offset_chars/next）。
#[tokio::test]
async fn search_read_thread_read_post() {
    let (store, _db) = setup().await;
    let id = identity();
    let ch = must(
        store
            .create_channel(&id, "dev", Some("开发频道"), false)
            .await,
        "建频道",
    );
    let _ = ch;
    let root_meta = must(
        store
            .post(post_in(
                &id,
                PostDestination::Channel("dev".into()),
                "Hello World",
                "req-8a",
            ))
            .await,
        "发帖甲",
    );
    must(
        store
            .post(post_in(
                &id,
                PostDestination::Channel("dev".into()),
                "Rust code",
                "req-8b",
            ))
            .await,
        "发帖乙",
    );
    let root = root_meta.root;
    let board = must(store.ensure_user_board(&id).await, "取板");

    // LIKE 大小写折叠（body_search 为小写副本）
    let hits = must(
        store
            .search_posts(id.user_id, "hello", None, None, 20)
            .await,
        "检索 hello",
    );
    assert_eq!(hits.len(), 1, "hello 应命中 1 条（大小写折叠）");
    assert_eq!(hits[0].root, root);
    assert_eq!(hits[0].channel, "dev");

    // channel 过滤：另一频道的帖子不混入
    must(
        store.create_channel(&id, "misc", None, false).await,
        "建第二频道",
    );
    must(
        store
            .post(post_in(
                &id,
                PostDestination::Channel("misc".into()),
                "hello misc",
                "req-8c",
            ))
            .await,
        "发帖丙",
    );
    let in_dev = must(
        store
            .search_posts(id.user_id, "hello", Some("dev"), None, 20)
            .await,
        "检索 dev 频道",
    );
    assert_eq!(in_dev.len(), 1, "频道过滤后 dev 只剩 1 条 hello");
    let all = must(
        store
            .search_posts(id.user_id, "hello", None, None, 20)
            .await,
        "检索全部频道",
    );
    assert_eq!(all.len(), 2, "不过滤频道应命中 2 条");

    // 游标分页：cursor_seq 起向后翻页
    let mut sorted = all.clone();
    sorted.sort_by_key(|p| p.seq);
    let tail = must(
        store
            .search_posts(id.user_id, "hello", None, Some(sorted[0].seq), 20)
            .await,
        "游标翻页",
    );
    assert_eq!(tail.len(), 1, "cursor 之后只剩第二帖");
    assert_eq!(tail[0].seq, sorted[1].seq);

    // 无命中
    let none = must(
        store
            .search_posts(id.user_id, "nothingxyz", None, None, 20)
            .await,
        "检索无命中",
    );
    assert!(none.is_empty());
    let _ = board;

    // read_thread：root 升序全量
    let reply_meta = must(
        store
            .post(post_in(
                &id,
                PostDestination::Thread { root_post_id: root },
                "线程回复",
                "req-8d",
            ))
            .await,
        "回复线程",
    );
    let thread = must(store.read_thread(id.user_id, root).await, "读线程");
    assert_eq!(thread.len(), 2, "线程应含首帖+回复");
    assert!(thread[0].seq < thread[1].seq, "线程应按 seq 升序");
    assert_eq!(thread[1].id, reply_meta.id);

    // read_thread 非首帖 → Invalid
    must_invalid(
        store.read_thread(id.user_id, reply_meta.id).await,
        "读线程非首帖",
    );

    // read_post 分页：20 字符正文按 max_chars=8 切三段
    let long = "abcdefghijklmnopqrst";
    let long_meta = must(
        store
            .post(post_in(
                &id,
                PostDestination::Channel("dev".into()),
                long,
                "req-8e",
            ))
            .await,
        "发长帖",
    );
    let (s1, n1) = must(
        store.read_post(id.user_id, long_meta.id, 0, 8).await,
        "读长帖第 1 段",
    );
    assert_eq!((s1.as_str(), n1), ("abcdefgh", Some(8)));
    let (s2, n2) = must(
        store.read_post(id.user_id, long_meta.id, 8, 8).await,
        "读长帖第 2 段",
    );
    assert_eq!((s2.as_str(), n2), ("ijklmnop", Some(16)));
    let (s3, n3) = must(
        store.read_post(id.user_id, long_meta.id, 16, 8).await,
        "读长帖第 3 段",
    );
    assert_eq!((s3.as_str(), n3), ("qrst", None), "末段无 next");

    // offset 越界钳制：返回空且无 next
    let (s4, n4) = must(
        store.read_post(id.user_id, long_meta.id, 999, 8).await,
        "offset 越界",
    );
    assert_eq!((s4.as_str(), n4), ("", None));
}

/// 用例 9：board_digest——0 频道返回引导行；建频道后返回频道数+未读数摘要。
#[tokio::test]
async fn board_digest() {
    let (store, _db) = setup().await;
    let id = identity();
    let session = format!("sess-{}", Uuid::now_v7().simple());

    // 0 频道：引导行
    must(store.ensure_user_board(&id).await, "建板");
    let guide = store.board_digest(id.user_id, &session).await;
    let guide = guide.unwrap_or_else(|| panic!("0 频道应返回引导行"));
    assert!(
        guide.contains("no channels yet"),
        "引导行应提示尚无频道：{guide}"
    );

    // 建频道后：频道数 + 未读数
    must(
        store.create_channel(&id, "main", None, false).await,
        "建频道",
    );
    let digest = store
        .board_digest(id.user_id, &session)
        .await
        .unwrap_or_else(|| panic!("有频道应返回摘要"));
    assert!(digest.contains("1 channel"), "摘要应含频道数：{digest}");
    assert!(digest.contains("0 unread"), "摘要应含未读数：{digest}");

    // 未读 pending 计入摘要
    must(
        store
            .enqueue_pending(&session, PENDING_KIND_BOARD_POST, "摘要信封")
            .await,
        "enqueue",
    );
    let digest2 = store
        .board_digest(id.user_id, &session)
        .await
        .unwrap_or_else(|| panic!("有频道应返回摘要"));
    assert!(digest2.contains("1 unread"), "未读应计数：{digest2}");

    // 无板用户 → None（失败姿态，不注入）
    let stranger = identity();
    assert!(
        store
            .board_digest(stranger.user_id, &session)
            .await
            .is_none(),
        "无板用户 digest 应为 None"
    );
}

/// 用例 10：purge_consumed_pending_before 只删已消费，未消费保留。
#[tokio::test]
async fn purge_consumed_only() {
    let (store, _db) = setup().await;
    let session = format!("sess-{}", Uuid::now_v7().simple());
    for i in 0..2 {
        must(
            store
                .enqueue_pending(&session, PENDING_KIND_BOARD_POST, &format!("清理{i}"))
                .await,
            "enqueue",
        );
    }
    // drain(1)：消费 1 条，留 1 条未消费
    let drained = store.drain_pending(&session, 1).await;
    assert_eq!(drained.len(), 1);

    let cutoff = chrono::Utc::now() + chrono::Duration::seconds(1);
    let purged = store.purge_consumed_pending_before(cutoff).await;
    assert_eq!(purged, 1, "只应删除 1 条已消费");
    assert_eq!(store.pending_count(&session).await, 1, "未消费条目必须保留");

    // 再 purge：无新增已消费，删 0
    let purged2 = store.purge_consumed_pending_before(cutoff).await;
    assert_eq!(purged2, 0, "无新增已消费应删 0");
    assert_eq!(store.pending_count(&session).await, 1);

    // drain 后再 purge：剩余条目被清理
    let drained2 = store.drain_pending(&session, 8).await;
    assert_eq!(drained2.len(), 1);
    let purged3 = store.purge_consumed_pending_before(cutoff).await;
    assert_eq!(purged3, 1, "新消费条目应被清理");
    assert_eq!(store.pending_count(&session).await, 0);
}

// ---------------------------------------------------------------------------
// 投递路径（B4-b）：post 落板后扫描订阅者 − opt_out − 作者 → enqueue_pending
// per 目标 → 分派钩子逐目标回调；append 静默绕过订阅与通知（计划 §4 通知行）。
// ---------------------------------------------------------------------------

/// 分派钩子调用记录（target, from, channel, preview, depth）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct HookCall {
    target: String,
    from: String,
    channel: String,
    preview: String,
    depth: u8,
}

/// 测试钩子：记录全部调用（分派器在 server-core 侧，此处验证 board 侧回调契约）。
#[derive(Default)]
struct FakeHook {
    calls: std::sync::Mutex<Vec<HookCall>>,
}

impl board::PostDispatchHook for FakeHook {
    fn after_post(
        &self,
        target_session: &str,
        from_session: &str,
        channel: &str,
        preview: &str,
        chain_depth: u8,
    ) {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(HookCall {
                target: target_session.to_string(),
                from: from_session.to_string(),
                channel: channel.to_string(),
                preview: preview.to_string(),
                depth: chain_depth,
            });
    }
}

/// 带 hook 的 store 夹具（post/append 投递路径测试专用）。
async fn setup_with_hook() -> (BoardStore, std::sync::Arc<FakeHook>, DatabaseConnection) {
    let (store, conn) = setup().await;
    let hook = std::sync::Arc::new(FakeHook::default());
    let hooked =
        store.with_dispatch_hook(hook.clone() as std::sync::Arc<dyn board::PostDispatchHook>);
    (hooked, hook, conn)
}

/// A 建频道（自动订阅）+ B 订阅同频道（返回 A/B 身份与频道名）。
async fn author_and_subscriber(store: &BoardStore) -> (BoardIdentity, BoardIdentity, String) {
    let author = identity();
    let subscriber = identity();
    let name = format!("chan-{}", Uuid::now_v7().simple());
    must(
        store
            .post(post_in(&author, new_channel(&name), "首帖", "req-chan"))
            .await,
        "建频道首帖",
    );
    let board_id = must(store.ensure_user_board(&author).await, "作者板");
    must(
        store
            .subscribe(&subscriber, board_id, 0, name.clone())
            .await,
        "B 订阅频道",
    );
    (author, subscriber, name)
}

/// 用例 N1：post 投递——订阅者 B 收 1 条 pending；作者 A 不自投；钩子逐目标回调。
#[tokio::test]
async fn post_delivers_pending_to_subscribers_excluding_author() {
    let (store, hook, _conn) = setup_with_hook().await;
    let (author, subscriber, chan) = author_and_subscriber(&store).await;

    // A 在频道再发一帖 → 唯一订阅者 B 应收 1 条（A 是作者被排除）
    must(
        store
            .post(post_in(
                &author,
                PostDestination::Channel(chan.clone()),
                "第二帖",
                "req-2",
            ))
            .await,
        "第二帖",
    );

    let author_pending = store.pending_count(&author.session_id.to_string()).await;
    assert_eq!(author_pending, 0, "作者不得自投（作者排除）");
    let sub_pending = store
        .drain_pending(&subscriber.session_id.to_string(), 8)
        .await;
    assert_eq!(sub_pending.len(), 1, "订阅者应收恰 1 条通知");
    assert_eq!(sub_pending[0].0, PENDING_KIND_BOARD_POST);
    assert!(
        sub_pending[0].1.contains("第二帖") || sub_pending[0].1.contains(&chan),
        "envelope 应携带频道/预览信息，实际 {}",
        sub_pending[0].1
    );

    // 钩子回调：恰 1 次、目标=B、来源=A
    let calls = hook.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(calls.len(), 1, "钩子应逐目标回调恰 1 次，实际 {:?}", calls);
    assert_eq!(calls[0].target, subscriber.session_id.to_string());
    assert_eq!(calls[0].from, author.session_id.to_string());
    assert_eq!(calls[0].channel, chan);
    assert_eq!(
        calls[0].depth, 0,
        "订阅投递 depth=0（唤醒环计数只对自动消费链路累加）"
    );
}

/// 用例 N2：opt_out 抵消——B 订阅后退订（opt_out 在场），post 后 B 无 pending、
/// 钩子零回调。
#[tokio::test]
async fn opt_out_subscriber_receives_no_pending() {
    let (store, hook, _conn) = setup_with_hook().await;
    let (author, subscriber, chan) = author_and_subscriber(&store).await;
    let board_id = must(store.ensure_user_board(&author).await, "作者板");

    // B 退订（先写 opt_out 再删订阅——崩溃中间态无害）
    must(
        store
            .unsubscribe(&subscriber, board_id, 0, chan.clone())
            .await,
        "B 退订",
    );

    must(
        store
            .post(post_in(
                &author,
                PostDestination::Channel(chan.clone()),
                "退订后帖",
                "req-3",
            ))
            .await,
        "退订后帖",
    );
    let sub_pending = store
        .pending_count(&subscriber.session_id.to_string())
        .await;
    assert_eq!(sub_pending, 0, "opt_out 订阅者不得收到通知");
    let calls = hook.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert!(calls.is_empty(), "无有效目标时钩子零回调，实际 {:?}", calls);
}

/// 用例 N3：append 静默——落板但不扫描订阅者（无 pending、无钩子回调）。
#[tokio::test]
async fn append_is_silent_no_pending_no_hook() {
    let (store, hook, _conn) = setup_with_hook().await;
    let (author, subscriber, chan) = author_and_subscriber(&store).await;

    // 线程回复走 append（静默）：root=首帖 id
    let first = must(
        store
            .search_posts(author.user_id, "首帖", Some(&chan), None, 20)
            .await,
        "检索首帖",
    );
    let root_id = first[0].id;
    must(
        store
            .append(post_in(
                &author,
                PostDestination::Thread {
                    root_post_id: root_id,
                },
                "静默追加",
                "req-append",
            ))
            .await,
        "append",
    );

    let sub_pending = store
        .pending_count(&subscriber.session_id.to_string())
        .await;
    assert_eq!(sub_pending, 0, "append 静默绕过通知");
    let calls = hook.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert!(calls.is_empty(), "append 不触发钩子，实际 {:?}", calls);
}
