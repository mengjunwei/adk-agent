//! agent_path 会话级标注通道测试（subagent P3 Task 3）：标注 → append_event 消费
//! → 行 agent_path 落库；clear 恢复空；会话隔离。约定：Err 一律 panic!（禁
//! unwrap/expect），杜绝假绿。
use adk_core::{Content, Event, EventActions, LlmResponse};
use adk_session::{CreateRequest, SessionService};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

/// 组装 (svc, db, session_id)：seed FK 父行 → create 会话（append 的存在性前提）。
async fn setup_with_session() -> (
    session_store::DbSessionService,
    db_core::Database,
    uuid::Uuid,
) {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let root = std::env::temp_dir().join(format!("adk-ss-ann-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })
    .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);

    // seed FK 父行（tenants/users——sessions 外键依赖）
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        archived_at: Set(None),
        name: Set(format!("tenant-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(now),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("user-{owner}"))),
        deleted_username: Set(None),
        password_hash: Set("test-hash".into()),
        display_name: Set("标注测试用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造用户失败: {e}"));
    // 会话自组织基座迁移起归属团队：create 的 fallback_team 需要租户默认团队行
    let team_id = uuid::Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team_id),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造默认团队失败: {e}"));
    // 供应商行（sessions.provider_id 必选语义：first_team_provider 兜底命中行）
    db_entities::llm_providers::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        team_id: Set(team_id),
        name: Set("annotation-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造供应商失败: {e}"));
    let sess = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("造会话失败: {e}"));
    let session =
        uuid::Uuid::parse_str(sess.id()).unwrap_or_else(|e| panic!("会话 id 非法 UUID: {e}"));
    (svc, db, session)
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

/// 直查 session_events 行的 agent_path 列（标注消费的事实断言面）。
async fn last_agent_path(db: &db_core::Database, session_id: uuid::Uuid) -> String {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let row = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查事件行失败: {e}"));
    row.last().map(|r| r.agent_path.clone()).unwrap_or_default()
}

/// 标注 → append_event：行 agent_path 落标注值（notice run 来源标注的消费语义）。
#[tokio::test]
async fn annotated_event_persists_agent_path() {
    let (svc, db, session) = setup_with_session().await;

    svc.set_event_annotation(session, "subagent:sa-1");
    svc.append_event(&session.to_string(), user_event("标注期事件"))
        .await
        .unwrap_or_else(|e| panic!("append 失败: {e}"));

    let path = last_agent_path(&db, session).await;
    assert_eq!(
        path, "subagent:sa-1",
        "标注期事件的 agent_path 应落标注值，实际 {path:?}"
    );
}

/// clear 后 append：agent_path 恢复空串（一次性标注窗口语义）。
#[tokio::test]
async fn clear_annotation_restores_empty() {
    let (svc, db, session) = setup_with_session().await;

    svc.set_event_annotation(session, "subagent:sa-1");
    svc.clear_event_annotation(session);
    svc.append_event(&session.to_string(), user_event("清除后事件"))
        .await
        .unwrap_or_else(|e| panic!("append 失败: {e}"));

    let path = last_agent_path(&db, session).await;
    assert_eq!(path, "", "clear 后 agent_path 应为空串，实际 {path:?}");
}

/// 会话隔离：A 会话标注不影响 B 会话事件。
#[tokio::test]
async fn annotation_is_session_scoped() {
    let (svc, db, session_a) = setup_with_session().await;
    // B 会话：同 svc 再 create（同租户属主，天然合法）
    let sess_b = svc
        .create(CreateRequest {
            app_name: db_entities::tenants::Entity::find()
                .one(db.conn())
                .await
                .ok()
                .flatten()
                .map(|t| t.id.to_string())
                .unwrap_or_default(),
            user_id: db_entities::users::Entity::find()
                .one(db.conn())
                .await
                .ok()
                .flatten()
                .map(|u| u.id.to_string())
                .unwrap_or_default(),
            session_id: None,
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("造 B 会话失败: {e}"));
    let session_b =
        uuid::Uuid::parse_str(sess_b.id()).unwrap_or_else(|e| panic!("B 会话 id 非法 UUID: {e}"));

    svc.set_event_annotation(session_a, "subagent:sa-a");
    svc.append_event(&session_b.to_string(), user_event("B 会话事件"))
        .await
        .unwrap_or_else(|e| panic!("append 失败: {e}"));

    let path_b = last_agent_path(&db, session_b).await;
    assert_eq!(path_b, "", "A 会话标注不得影响 B 会话，实际 {path_b:?}");
}
