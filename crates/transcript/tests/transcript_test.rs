//! TranscriptStore 行为测试（SQLite 全量 + local 对象存储；崩溃窗口语义靠
//! 内容寻址 key 保证——①② 阶段顺序见设计 §3.4）。
use db_entities::{session_events, sessions, users};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter};
use transcript::{EventKind, EventRole, NewSessionEvent, TranscriptStore};

async fn setup() -> util::AppResult<(db_core::Database, storage::ObjectStorage)> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-tr-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    Ok((db, store))
}

async fn seed_session(db: &db_core::Database) -> util::AppResult<uuid::Uuid> {
    use sea_orm::Set;
    let tenant = uuid::Uuid::now_v7();
    let user = users::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        username: Set(Some("u1".into())),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("u1".into()),
        is_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    let sid = uuid::Uuid::now_v7();
    sessions::ActiveModel {
        id: Set(sid),
        tenant_id: Set(tenant),
        owner_user_id: Set(user.id),
        title: Set(Some("t".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(chrono::Utc::now()),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    Ok(sid)
}

fn ev(kind: i16, text: &str) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role: Some(EventRole::USER),
        agent_path: String::new(),
        text: Some(text.into()),
        content_ref: None,
        content_digest: None,
        meta: None,
        input_tokens: Some(10),
        output_tokens: None,
    }
}

#[tokio::test]
async fn append_inline_and_read_back() {
    let Ok((db, store)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(sid) = seed_session(&db).await else {
        panic!("种子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut batch = vec![
        ev(EventKind::MESSAGE, "你好"),
        ev(EventKind::THINKING, "思考中"),
    ];
    assert!(ts.append(sid, &mut batch).await.is_ok());
    let all = ts.read(sid, 0, 100).await.unwrap_or_default();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].ordinal, 1, "ordinal 从 1 单调分配");
    assert_eq!(all[1].ordinal, 2);
    assert_eq!(all[0].text.as_deref(), Some("你好"));
}

#[tokio::test]
async fn read_cursor_is_incremental() {
    let Ok((db, store)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(sid) = seed_session(&db).await else {
        panic!("种子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut batch = (0..5)
        .map(|i| ev(EventKind::MESSAGE, &format!("m{i}")))
        .collect();
    ts.append(sid, &mut batch).await.ok();
    // 游标 = 最后已见 ordinal（规范 9：ordinal > :cursor）
    let page = ts.read(sid, 2, 2).await.unwrap_or_default();
    assert_eq!(page.len(), 2, "limit 生效");
    assert_eq!(page[0].ordinal, 3);
    assert_eq!(page[1].ordinal, 4);
    let tail = ts.read(sid, 4, 10).await.unwrap_or_default();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].ordinal, 5);
}

#[tokio::test]
async fn append_large_payload_externalizes_with_digest() {
    let Ok((db, store)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(sid) = seed_session(&db).await else {
        panic!("种子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), store);
    let big = "x".repeat(transcript::INLINE_LIMIT + 1);
    let mut batch = vec![ev(EventKind::MESSAGE, &big)];
    assert!(ts.append(sid, &mut batch).await.is_ok());
    // &mut 回写契约：外置后 text 清空、content_ref/content_digest 就位
    assert!(batch[0].text.is_none(), "大块内联必须清空");
    let cr = batch[0].content_ref.clone().unwrap_or_default();
    assert!(!cr.is_empty(), "content_ref 必须回写");
    assert!(batch[0].content_digest.is_some());
    // DB 行不存内联大块
    let row = session_events::Entity::find()
        .filter(session_events::Column::SessionId.eq(sid))
        .one(db.conn())
        .await
        .ok()
        .flatten();
    assert!(row.is_some());
    if let Some(r) = row {
        assert!(r.text.is_none(), "DB 行不存内联大块");
    }
    // read 读回：blob + digest 校验通过，text 无感还原
    let back = ts.read(sid, 0, 10).await.unwrap_or_default();
    assert_eq!(back.len(), 1);
    assert_eq!(
        back[0].text.as_deref().map(|t| t.len()),
        Some(transcript::INLINE_LIMIT + 1)
    );
}

#[tokio::test]
async fn ordinal_monotonic_across_batches() {
    let Ok((db, store)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(sid) = seed_session(&db).await else {
        panic!("种子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut b1 = vec![ev(EventKind::RUN_STARTED, "")];
    ts.append(sid, &mut b1).await.ok();
    let mut b2 = vec![
        ev(EventKind::MESSAGE, "第二批"),
        ev(EventKind::RUN_FINISHED, ""),
    ];
    if let Err(e) = ts.append(sid, &mut b2).await {
        panic!("第二批 append 失败：{e:?}");
    }
    let all = ts.read(sid, 0, 100).await.unwrap_or_default();
    let ordinals: Vec<i64> = all.iter().map(|e| e.ordinal).collect();
    assert_eq!(
        ordinals,
        vec![1, 2, 3],
        "跨批次 ordinal 连续单调（事务内 MAX+1）"
    );
}

#[tokio::test]
async fn fork_reads_prefix_only() {
    let Ok((db, store)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(sid) = seed_session(&db).await else {
        panic!("种子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), store);
    let mut batch = (0..5)
        .map(|i| ev(EventKind::MESSAGE, &format!("m{i}")))
        .collect();
    ts.append(sid, &mut batch).await.ok();
    // fork 点 = ordinal 3：前缀 [1,3]
    let prefix = ts.fork(sid, 3).await.unwrap_or_default();
    assert_eq!(prefix.len(), 3);
    assert_eq!(prefix.last().map(|e| e.ordinal), Some(3));
    // fork 是零复制只读原语：不写任何新行
    let total = ts.read(sid, 0, 100).await.unwrap_or_default().len();
    assert_eq!(total, 5);
}
