//! DF-2 回归（QA P2-D F15）：board 订阅 target 文本域的双方言集成断言。
//!
//! 缺陷：PG 上 `board_subscriptions` / `board_subscription_opt_outs` 的 `target`
//! 列原为 uuid 类型，但频道类目标（target_kind=0）运行时是频道名文本——
//! subscribe 写入即败（`tool.internal: Query Error: column "target" is of type
//! uuid but expression is of type text`），通知查询 `operator does not exist:
//! uuid = text` 使订阅表 0 行 / pending_injections 恒 0 行，F15「drain 恰一次」
//! 在 PG 部署不可达；SQLite 动态类型把单测全瞒过。
//!
//! 本文件在 **SQLite（恒跑）与 PG（ADK_TEST_PG_DSN 门控，未设跳过——CI db-matrix
//! 容器注入）双方言**锁同一行为：建频道（非 UUID 频道名）→ B 订阅频道（target
//! 文本写面）→ A 发帖 → B drain 恰一次且再 drain 为空（notify 文本等值查询）→
//! 线程 root UUID 文本订阅可写可投递 → 退订写 opt_out 文本行后不再投递。
use board::{BoardIdentity, BoardStore, PostDestination, PostIn};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

fn identity() -> BoardIdentity {
    BoardIdentity {
        user_id: Uuid::now_v7(),
        tenant_id: Uuid::now_v7(),
        session_id: Uuid::now_v7(),
    }
}

fn post_in(id: &BoardIdentity, destination: PostDestination, payload: &str, req: &str) -> PostIn {
    PostIn {
        identity: id.clone(),
        destination,
        payload: payload.to_string(),
        request_id: req.to_string(),
        named_targets: Vec::new(),
    }
}

fn must<T>(r: board::BoardResult<T>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what} 失败: {e}"),
    }
}

/// 双方言共享场景（BoardStore 全链，含 target 文本写面与 notify 等值查询面）。
async fn assert_target_text_flow(db: db_core::Database) {
    let conn = db.conn().clone();
    let store = BoardStore::new(db);
    let author = identity();
    let subscriber = identity();
    // 非 UUID 频道名（修复前 PG 写订阅/退订表必类型错）
    let chan = format!("df2-ch-{}", Uuid::now_v7().simple());

    // ① A 建频道并首发：自动订阅作者到频道（kind=0，target=频道名文本）
    let root_meta = must(
        store
            .post(post_in(
                &author,
                PostDestination::NewChannel {
                    name: chan.clone(),
                    description: None,
                },
                "DF-2 首帖",
                "req-df2-1",
            ))
            .await,
        "建频道首发",
    );
    assert!(root_meta.auto_subscribed, "NewChannel 发帖应自动订阅频道");
    let board_id = must(store.ensure_user_board(&author).await, "取作者板");

    // ② B 订阅频道（kind=0，target=频道名文本）：修复前 PG 在此报
    //    column "target" is of type uuid but expression is of type text
    let state = must(
        store
            .subscribe(&subscriber, board_id, 0, chan.clone())
            .await,
        "B 订阅频道",
    );
    assert!(state.subscribed, "订阅状态应为 subscribed");
    let sub_rows = db_entities::board::board_subscriptions::Entity::find()
        .filter(db_entities::board::board_subscriptions::Column::BoardId.eq(board_id))
        .filter(db_entities::board::board_subscriptions::Column::Agent.eq(subscriber.agent_id()))
        .all(&conn)
        .await
        .unwrap_or_else(|e| panic!("查订阅表失败: {e}"));
    assert!(
        sub_rows
            .iter()
            .any(|m| m.target_kind == 0 && m.target == chan),
        "订阅表须落 (kind=0, target=频道名文本)，实际 {sub_rows:?}"
    );

    // ③ A 在频道再发一帖：notify_targets 按文本等值命中 B 的频道订阅 →
    //    B drain 恰一次（F15「drain 恰一次」PG 可达性）
    must(
        store
            .post(post_in(
                &author,
                PostDestination::Channel(chan.clone()),
                "DF-2 第二帖",
                "req-df2-2",
            ))
            .await,
        "频道第二帖",
    );
    let drained = store.drain_pending(subscriber.session_id, 8).await;
    assert_eq!(drained.len(), 1, "订阅者应恰收 1 条通知（drain 恰一次）");
    assert!(
        store
            .drain_pending(subscriber.session_id, 8)
            .await
            .is_empty(),
        "再 drain 须为空（at-most-once）"
    );

    // ④ 线程订阅（kind=1，target=root 帖 UUID 文本形态）：A 回复线程 → B 收通知
    let root_id = root_meta.root;
    must(
        store
            .subscribe(&subscriber, board_id, 1, root_id.to_string())
            .await,
        "B 订阅线程 root",
    );
    let sub_rows = db_entities::board::board_subscriptions::Entity::find()
        .filter(db_entities::board::board_subscriptions::Column::BoardId.eq(board_id))
        .filter(db_entities::board::board_subscriptions::Column::TargetKind.eq(1i16))
        .filter(db_entities::board::board_subscriptions::Column::Target.eq(root_id.to_string()))
        .all(&conn)
        .await
        .unwrap_or_else(|e| panic!("查线程订阅失败: {e}"));
    assert_eq!(sub_rows.len(), 1, "线程订阅须按 UUID 文本形态落库 1 行");
    must(
        store
            .post(post_in(
                &author,
                PostDestination::Thread {
                    root_post_id: root_id,
                },
                "DF-2 线程回复",
                "req-df2-3",
            ))
            .await,
        "回复线程",
    );
    let thread_drained = store.drain_pending(subscriber.session_id, 8).await;
    assert_eq!(
        thread_drained.len(),
        1,
        "线程订阅者应恰收 1 条通知（频道+线程双订阅去重后仍 1 条）"
    );

    // ⑤ 退订频道（写 opt_out 文本行——修复前 PG 退订表写入同病）
    must(
        store
            .unsubscribe(&subscriber, board_id, 0, chan.clone())
            .await,
        "B 退订频道",
    );
    let opt_rows = db_entities::board::board_subscription_opt_outs::Entity::find()
        .filter(db_entities::board::board_subscription_opt_outs::Column::BoardId.eq(board_id))
        .filter(
            db_entities::board::board_subscription_opt_outs::Column::Agent
                .eq(subscriber.agent_id()),
        )
        .all(&conn)
        .await
        .unwrap_or_else(|e| panic!("查退订表失败: {e}"));
    assert!(
        opt_rows
            .iter()
            .any(|m| m.target_kind == 0 && m.target == chan),
        "退订表须落 (kind=0, target=频道名文本)，实际 {opt_rows:?}"
    );
    // 退订后 A 再发新帖：B 频道订阅已删、线程订阅不匹配新 root → 零通知
    must(
        store
            .post(post_in(
                &author,
                PostDestination::Channel(chan.clone()),
                "DF-2 退订后帖",
                "req-df2-4",
            ))
            .await,
        "退订后频道帖",
    );
    assert_eq!(
        store.pending_count(subscriber.session_id).await,
        0,
        "退订后订阅者不得再收通知"
    );
}

/// 临时文件 SQLite 夹具（store_test.rs 同款）。
async fn setup_sqlite() -> db_core::Database {
    let file = std::env::temp_dir().join(format!("adk-board-df2-{}.db", Uuid::now_v7().simple()));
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
    db
}

/// SQLite 恒跑面。
#[tokio::test]
async fn target_text_flow_sqlite() {
    let db = setup_sqlite().await;
    assert_target_text_flow(db).await;
}

/// PG 面（ADK_TEST_PG_DSN 门控，未设跳过）：修复前本场景 subscribe/notify 必败
/// （QA P2-D F15 主缺陷证据）。
#[tokio::test]
async fn target_text_flow_postgres() {
    let Ok(dsn) = std::env::var("ADK_TEST_PG_DSN") else {
        return;
    };
    if dsn.is_empty() {
        return;
    }
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "postgres".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("PG 连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("PG 迁移失败: {e}"));
    assert_target_text_flow(db).await;
}
