//! DbSessionService 行为测试（SQLite + local 对象存储，三库差异由 sea-orm 兼容层吸收）。
//! 约定：前置步骤 Err 一律 panic!（禁 unwrap/expect 红线不禁 panic! 宏），杜绝假绿。
use adk_core::{Content, Event, EventActions, LlmResponse};
use adk_session::{CreateRequest, DeleteRequest, GetRequest, ListRequest, Session, SessionService};
use uuid::Uuid;

async fn setup() -> util::AppResult<(db_core::Database, storage::ObjectStorage)> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-ss-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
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

/// 组装 (db, transcript, svc)：先 seed FK 依赖行再装配服务。
/// sessions.owner_user_id → users.id（fk_sessions_owner）、users.tenant_id → tenants.id
/// 须先行存在——旧测试吞错假绿掩盖了缺 seed 的 insert 失败，显形后补齐。
async fn setup_svc(tenant: uuid::Uuid, owner: uuid::Uuid) -> session_store::DbSessionService {
    let (db, store) = setup()
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    seed_tenant_user(&db, tenant, owner).await;
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    session_store::DbSessionService::new(db, transcript)
}

/// seed 租户与用户行（create 的 sessions 行外键依赖）。
async fn seed_tenant_user(db: &db_core::Database, tenant: uuid::Uuid, owner: uuid::Uuid) {
    use sea_orm::{ActiveModelTrait, Set};
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        archived_at: Set(None),
        name: Set(format!("tenant-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("user-{owner}"))),
        deleted_username: Set(None),
        password_hash: Set("test-hash".into()),
        display_name: Set("测试用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    // 会话自组织基座迁移起归属团队：create 的 fallback_team 需要租户默认团队行
    //（teams.created_by FK→users，置于 users 后）
    let team = uuid::Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败（teams）: {e}"));
    // 供应商行（sessions.provider_id 必选语义：first_team_provider 兜底命中行）
    db_entities::llm_providers::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("service-test-provider".into()),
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
    .unwrap_or_else(|e| panic!("前置步骤失败（providers）: {e}"));
}

fn create_req(tenant: &uuid::Uuid, owner: &uuid::Uuid) -> CreateRequest {
    CreateRequest {
        app_name: tenant.to_string(),
        user_id: owner.to_string(),
        session_id: None,
        state: Default::default(),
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

async fn get(
    svc: &session_store::DbSessionService,
    tenant: &uuid::Uuid,
    owner: &uuid::Uuid,
    sid: &str,
) -> Box<dyn Session> {
    svc.get(GetRequest {
        app_name: tenant.to_string(),
        user_id: owner.to_string(),
        session_id: sid.to_string(),
        num_recent_events: None,
        after: None,
    })
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败: {e}"))
}

#[tokio::test]
async fn create_get_append_read_roundtrip() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;

    let sess = svc
        .create(create_req(&tenant, &owner))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let sid = sess.id().to_string();
    assert!(!sid.is_empty());
    assert_eq!(sess.events().len(), 0);

    svc.append_event(&sid, user_event("第一句"))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    svc.append_event(&sid, user_event("第二句"))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));

    let sess = get(&svc, &tenant, &owner, &sid).await;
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
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    assert_eq!(list.len(), 1);

    // 最近 N 条过滤
    let recent = svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid,
            num_recent_events: Some(1),
            after: None,
        })
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    assert_eq!(recent.events().len(), 1);
}

#[tokio::test]
async fn rewind_by_event_id_truncates_tail() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;
    let sess = svc
        .create(create_req(&tenant, &owner))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let sid = sess.id().to_string();
    for t in ["a", "b", "c"] {
        svc.append_event(&sid, user_event(t))
            .await
            .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    }
    let identity = identity_of(&tenant, &owner, &sid);

    let sess = svc
        .rewind(&identity, &format!("{sid}:2"))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    assert_eq!(sess.events().len(), 2, "截断后仅保留 ordinal ≤ 2");

    // steps 形态：再退 1 条
    let sess = svc
        .rewind_steps(&identity, 1)
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    assert_eq!(sess.events().len(), 1);
}

/// rewind 负例：target 超界必须报 session.event_not_found 且不清空事件（防假成功）。
#[tokio::test]
async fn rewind_to_absent_target_is_event_not_found() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;
    let sess = svc
        .create(create_req(&tenant, &owner))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let sid = sess.id().to_string();
    for t in ["a", "b", "c"] {
        svc.append_event(&sid, user_event(t))
            .await
            .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    }
    let identity = identity_of(&tenant, &owner, &sid);

    let err = svc
        .rewind(&identity, &format!("{sid}:99"))
        .await
        .err()
        .unwrap_or_else(|| panic!("超界 rewind 应报错而非假成功"));
    assert_eq!(err.code, "session.event_not_found", "超界 target 错误码");
    // 报错后事件不得被清空
    let sess = get(&svc, &tenant, &owner, &sid).await;
    assert_eq!(sess.events().len(), 3, "非法截断点不得破坏事件序");
}

/// rewind 边界：target=0 语义为清空全部事件（合法截断点）。
#[tokio::test]
async fn rewind_target_zero_clears_all() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;
    let sess = svc
        .create(create_req(&tenant, &owner))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let sid = sess.id().to_string();
    for t in ["a", "b"] {
        svc.append_event(&sid, user_event(t))
            .await
            .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    }
    let identity = identity_of(&tenant, &owner, &sid);

    let sess = svc
        .rewind(&identity, &format!("{sid}:0"))
        .await
        .unwrap_or_else(|e| panic!("target=0 应合法（清空全部事件）: {e}"));
    assert_eq!(sess.events().len(), 0, "target=0 截断为空");
}

/// rewind_steps 负例：步数超过事件数报镜像码 session.rewind.too_many_steps。
#[tokio::test]
async fn rewind_steps_overflow_is_too_many_steps() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;
    let sess = svc
        .create(create_req(&tenant, &owner))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let sid = sess.id().to_string();
    svc.append_event(&sid, user_event("a"))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let identity = identity_of(&tenant, &owner, &sid);

    let err = svc
        .rewind_steps(&identity, 5)
        .await
        .err()
        .unwrap_or_else(|| panic!("步数超限应报错而非假成功"));
    assert_eq!(err.code, "session.rewind.too_many_steps", "镜像错误码");
}

/// 跨租户 get 负例：tenant A 建会话、tenant B 取同一 id，必须 NotFound（防探测合并）。
#[tokio::test]
async fn get_cross_tenant_is_not_found() {
    let tenant_a = uuid::Uuid::now_v7();
    let tenant_b = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    // 仅 seed tenant_a：tenant_b 只作查询 scope（不落库），无须种子行
    let svc = setup_svc(tenant_a, owner).await;
    let sess = svc
        .create(create_req(&tenant_a, &owner))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let sid = sess.id().to_string();

    let err = svc
        .get(GetRequest {
            app_name: tenant_b.to_string(),
            user_id: owner.to_string(),
            session_id: sid,
            num_recent_events: None,
            after: None,
        })
        .await
        .err()
        .unwrap_or_else(|| panic!("跨租户 get 应报错而非返回会话"));
    assert_eq!(err.category, adk_core::ErrorCategory::NotFound);
}

/// create 冲突负例：同 session_id 二次 create 映射 Conflict "session.already_exists"。
#[tokio::test]
async fn create_conflict_is_already_exists() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let sid = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;
    svc.create(CreateRequest {
        app_name: tenant.to_string(),
        user_id: owner.to_string(),
        session_id: Some(sid.to_string()),
        state: Default::default(),
    })
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));

    let err = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: Some(sid.to_string()),
            state: Default::default(),
        })
        .await
        .err()
        .unwrap_or_else(|| panic!("同 session_id 二次 create 应报冲突"));
    assert_eq!(err.category, adk_core::ErrorCategory::Conflict);
    assert_eq!(err.code, "session.already_exists");
}

#[tokio::test]
async fn delete_and_health_check() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;
    let sess = svc
        .create(create_req(&tenant, &owner))
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    let sid = sess.id().to_string();
    svc.health_check()
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    svc.delete(DeleteRequest {
        app_name: tenant.to_string(),
        user_id: owner.to_string(),
        session_id: sid.clone(),
    })
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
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

/// delete_all_sessions：建 2 会话 → delete_all → list 空（事件一并删除）。
#[tokio::test]
async fn delete_all_sessions_clears_user_scope() {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;
    for t in ["会话一", "会话二"] {
        let sess = svc
            .create(create_req(&tenant, &owner))
            .await
            .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
        let sid = sess.id().to_string();
        svc.append_event(&sid, user_event(t))
            .await
            .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    }

    svc.delete_all_sessions(&tenant.to_string(), &owner.to_string())
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));

    let list = svc
        .list(ListRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            limit: Some(10),
            offset: Some(0),
        })
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败: {e}"));
    assert!(list.is_empty(), "delete_all 后该 user 的会话应清空");

    // 幂等：重复调用成功（镜像约定 repeated call succeeds）
    svc.delete_all_sessions(&tenant.to_string(), &owner.to_string())
        .await
        .unwrap_or_else(|e| panic!("重复 delete_all 应幂等成功: {e}"));
}

/// 子代理子会话不出用户列表（用户反馈：spawn 产生的内部会话泄漏进会话页）：
/// create 对 subagent- 前缀 session_id 注入 settings.ctx_origin 标记（随行持久），
/// list 按 json_extract 过滤——spawn 同款前缀 create 后 list 只返回普通会话。
#[tokio::test]
async fn list_excludes_subagent_child_sessions() {
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let svc = setup_svc(tenant, owner).await;

    // 普通会话 + 子代理子会话（spawn 同款前缀 create——create 内部自动打标）
    let normal = svc
        .create(create_req(&tenant, &owner))
        .await
        .unwrap_or_else(|e| panic!("普通会话创建失败: {e}"));
    let child_uuid = Uuid::now_v7();
    let child_sid = format!("subagent-{child_uuid}");
    svc.create(CreateRequest {
        session_id: Some(child_sid.clone()),
        ..create_req(&tenant, &owner)
    })
    .await
    .unwrap_or_else(|e| panic!("子会话创建失败: {e}"));

    let listed = svc
        .list(ListRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            limit: Some(50),
            offset: Some(0),
        })
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    let ids: Vec<String> = listed.iter().map(|s| s.id().to_string()).collect();
    assert_eq!(listed.len(), 1, "子会话必须被过滤：{ids:?}");
    assert_eq!(ids[0], normal.id().to_string(), "保留的是普通会话");
}
