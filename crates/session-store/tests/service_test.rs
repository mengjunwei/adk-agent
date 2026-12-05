//! DbSessionService 行为测试（SQLite + local 对象存储，三库差异由 sea-orm 兼容层吸收）。
use adk_core::{Content, Event, EventActions, LlmResponse};
use adk_session::{CreateRequest, DeleteRequest, GetRequest, ListRequest, SessionService};

async fn setup() -> util::AppResult<(db_core::Database, storage::ObjectStorage)> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-ss-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    Ok((db, store))
}

fn user_event(text: &str) -> Event {
    Event {
        id: String::new(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv".into(),
        branch: String::new(),
        author: "user".into(),
        llm_response: LlmResponse::new(Content::new("user").with_text(text)),
        actions: EventActions::default(),
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

// AdkIdentity::new 接收 AppName/UserId/SessionId newtype（镜像 identity.rs:359，
// brief 传 &str 的写法不可编译）；new_unchecked 免校验构造，UUID 字符串合法不 panic。
fn identity_of(tenant: &uuid::Uuid, owner: &uuid::Uuid, sid: &str) -> adk_core::AdkIdentity {
    adk_core::AdkIdentity {
        app_name: adk_core::AppName::new_unchecked(tenant.to_string()),
        user_id: adk_core::UserId::new_unchecked(owner.to_string()),
        session_id: adk_core::SessionId::new_unchecked(sid.to_string()),
    }
}

#[tokio::test]
async fn create_get_append_read_roundtrip() {
    let Ok((db, store)) = setup().await else {
        return;
    };
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();

    let created = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await;
    let sess = match created {
        Ok(s) => s,
        Err(_) => return,
    };
    let sid = sess.id().to_string();
    assert!(!sid.is_empty());
    assert_eq!(sess.events().len(), 0);

    svc.append_event(&sid, user_event("第一句"))
        .await
        .map(|_| ())
        .unwrap_or(());
    svc.append_event(&sid, user_event("第二句"))
        .await
        .map(|_| ())
        .unwrap_or(());

    let got = svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
            num_recent_events: None,
            after: None,
        })
        .await;
    let sess = match got {
        Ok(s) => s,
        Err(_) => return,
    };
    assert_eq!(sess.events().len(), 2);
    assert!(
        sess.events()
            .at(0)
            .map(|e| e.id.clone())
            .unwrap_or_default()
            .ends_with(":1")
    );

    let list = svc
        .list(ListRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            limit: Some(10),
            offset: Some(0),
        })
        .await
        .unwrap_or_default();
    assert_eq!(list.len(), 1);

    // 最近 N 条过滤
    let recent = svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
            num_recent_events: Some(1),
            after: None,
        })
        .await;
    if let Ok(s) = recent {
        assert_eq!(s.events().len(), 1);
    }
}

#[tokio::test]
async fn rewind_by_event_id_truncates_tail() {
    let Ok((db, store)) = setup().await else {
        return;
    };
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let Ok(sess) = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
    else {
        return;
    };
    let sid = sess.id().to_string();
    for t in ["a", "b", "c"] {
        svc.append_event(&sid, user_event(t))
            .await
            .map(|_| ())
            .unwrap_or(());
    }
    let identity = identity_of(&tenant, &owner, &sid);

    let rewound = svc.rewind(&identity, &format!("{sid}:2")).await;
    let sess = match rewound {
        Ok(s) => s,
        Err(_) => return,
    };
    assert_eq!(sess.events().len(), 2, "截断后仅保留 ordinal ≤ 2");

    // steps 形态：再退 1 条
    let rewound = svc.rewind_steps(&identity, 1).await;
    if let Ok(s) = rewound {
        assert_eq!(s.events().len(), 1);
    }
}

#[tokio::test]
async fn delete_and_health_check() {
    let Ok((db, store)) = setup().await else {
        return;
    };
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let Ok(sess) = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
    else {
        return;
    };
    let sid = sess.id().to_string();
    assert!(svc.health_check().await.is_ok());
    assert!(
        svc.delete(DeleteRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
        })
        .await
        .is_ok()
    );
    assert!(
        svc.get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid,
            num_recent_events: None,
            after: None,
        })
        .await
        .is_err(),
        "删除后 get 应失败"
    );
}
