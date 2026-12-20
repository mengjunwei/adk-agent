//! scheduler 管理端点路由测试（P2 触发层生产缺口修复回归锁）：
//! POST /api/schedules 落库的 run 模板必须携带无人值守消费前提——
//! `with_session_id` 会话绑定 + agent 记录位 target（target_session_id 不得
//! 挪作 NewRun 第 4 参）。缺口背景：goal worker `execute_run` ① 对无 session
//! 绑定的 run 直接 reject（finish Failed）；修复前 parse_body 把
//! target_session_id 放在 target 位且不绑 session——定时触发即 Failed。
//! 另锁 GET 回读面（target_session 读 session 绑定，不读 agent 记录位）与
//! store 缺席"未启用"兜底（既有契约）。
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 夹具辅助（goals_route_test 同款形态）
// ---------------------------------------------------------------------------

/// 读响应体 JSON（无效体回退 Value::Null，由调用方断言失败呈现）。
async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let body = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&body).unwrap_or_default()
}

/// 以夹具同 secret（minimal_state 用 [3u8; 32]）签 access token。
fn signed_access_token(user_id: Uuid) -> String {
    let issuer = util_crypto::jwt::JwtIssuer::new(&[3u8; 32]);
    let now = chrono::Utc::now().timestamp();
    let claims = util_crypto::jwt::Claims {
        sub: user_id.to_string(),
        exp: now + 600,
        iat: now - 60,
        jti: Uuid::now_v7().to_string(),
        token_type: "access".into(),
    };
    issuer
        .issue(&claims)
        .unwrap_or_else(|e| panic!("签发测试 token 失败: {e}"))
}

/// 夹具用户（tester，is_admin=true）的 user_id：require_perm 经 GrantsBook
/// 角色链对 admin 短路放行（scheduler:manage 无需单独播种）。
async fn tester_user_id(conn: &DatabaseConnection) -> Uuid {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(conn)
        .await
        .ok()
        .flatten();
    m.unwrap_or_else(|| panic!("夹具用户 tester 应存在")).id
}

/// schedules 挂点已注入的 state（InMemoryScheduleStore——管理面四端点全可用）；
/// 返回 (state, store 事实源句柄, tenant, 操作者 user)。
async fn state_with_schedules() -> (
    http_api::state::AppState,
    Arc<adk_core::schedule::InMemoryScheduleStore>,
    Uuid,
    Uuid,
) {
    let (mut state, tenant, _team) = http_api::test_support::minimal_state().await;
    let store = Arc::new(adk_core::schedule::InMemoryScheduleStore::new());
    http_api::routes::schedules::inject_schedule_store(&mut state, store.clone());
    let user = tester_user_id(state.db.conn()).await;
    (state, store, tenant, user)
}

/// POST /api/tenants/{tenant}/schedules（admin token 门控放行）。
async fn post_schedule(
    state: &http_api::state::AppState,
    tenant: uuid::Uuid,
    user: Uuid,
    body: &str,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::post(format!("/api/tenants/{tenant}/schedules"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

/// GET /api/tenants/{tenant}/schedules/{id}（admin token 门控放行）。
async fn get_schedule(
    state: &http_api::state::AppState,
    tenant: uuid::Uuid,
    user: Uuid,
    id: &str,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/tenants/{tenant}/schedules/{id}"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

/// 每 60s 触发一次、指向 `session` 的创建请求体（spec 内键为字面解析键，
/// 不走 body 顶层 camelCase 重命名）。
fn upsert_body(session: &Uuid) -> String {
    format!(
        r#"{{"spec":{{"kind":"every","period_secs":60}},"targetSessionId":"{session}","text":"定时巡检"}}"#
    )
}

/// 真实会话行夹具（归属夹具租户默认团队；返回 (会话 id, 团队 id)）：projects/
/// providers 必选语义 FK 父行查或建（audit 域 insert_session 同构，tester 属主）。
async fn seed_session_row(state: &http_api::state::AppState, tenant: Uuid) -> (Uuid, Uuid) {
    let conn = state.db.conn();
    let team = db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::TenantId.eq(tenant))
        .filter(db_entities::teams::Column::Name.eq("默认团队"))
        .one(conn)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具默认团队应存在"));
    let owner = tester_user_id(conn).await;
    let project_id = match db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team.id))
        .one(conn)
        .await
        .ok()
        .flatten()
    {
        Some(p) => p.id,
        None => {
            let id = Uuid::now_v7();
            db_entities::projects::ActiveModel {
                id: Set(id),
                tenant_id: Set(tenant),
                team_id: Set(team.id),
                name: Set("默认项目".into()),
                description: Set(None),
                created_by: Set(owner),
                archived_at: Set(None),
                created_at: Set(chrono::Utc::now()),
                updated_at: Set(chrono::Utc::now()),
            }
            .insert(conn)
            .await
            .unwrap_or_else(|e| panic!("夹具插入 projects 失败: {e}"));
            id
        }
    };
    let provider_id = match db_entities::llm_providers::Entity::find()
        .filter(db_entities::llm_providers::Column::TeamId.eq(team.id))
        .one(conn)
        .await
        .ok()
        .flatten()
    {
        Some(p) => p.id,
        None => {
            let id = Uuid::now_v7();
            db_entities::llm_providers::ActiveModel {
                id: Set(id),
                tenant_id: Set(tenant),
                team_id: Set(team.id),
                name: Set("sched-provider".into()),
                protocol: Set(1),
                base_url: Set("https://example.invalid/v1".into()),
                api_key_enc: Set(None),
                key_suffix: Set(None),
                enabled: Set(true),
                owner_user_id: Set(owner),
                visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
            }
            .insert(conn)
            .await
            .unwrap_or_else(|e| panic!("夹具插入 providers 失败: {e}"));
            id
        }
    };
    let session = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(session),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team.id),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project_id),
        provider_id: Set(provider_id),
        title: Set(None),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(chrono::Utc::now()),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
        // archived_at 不显式置列（NotSet→NULL 缺省；存活会话行——归属锚定面）
        ..Default::default()
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("夹具插入 sessions 失败: {e}"));
    (session, team.id)
}

/// GET /api/tenants/{tenant}/schedules（admin token 门控放行）。
async fn list_schedules(
    state: &http_api::state::AppState,
    tenant: uuid::Uuid,
    user: Uuid,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/tenants/{tenant}/schedules"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn upsert_run_carries_session_binding_and_agent_target() {
    let (state, store, tenant, user) = state_with_schedules().await;
    let session = Uuid::now_v7();

    let resp = post_schedule(&state, tenant, user, &upsert_body(&session)).await;
    assert_eq!(resp.status(), StatusCode::OK, "创建应 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "成功信封：{json}");

    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "响应应携带 schedule id：{json}");

    // 事实源断言：落库 run 模板形态（无人值守消费前提，goal worker
    // execute_run ① 判定面）
    let schedule = {
        use adk_core::ScheduleStore;
        store
            .get(&id)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("schedule 应落库：{id}"))
    };
    assert_eq!(
        schedule.run.session_id.as_deref(),
        Some(session.to_string().as_str()),
        "run 必须绑定目标会话（修复前 None → worker execute_run ① reject）：{:?}",
        schedule.run
    );
    assert_eq!(
        schedule.run.target,
        http_api::routes::schedules::SCHEDULE_TARGET,
        "target 位应为 agent 记录值常量：{}",
        schedule.run.target
    );
    assert_ne!(
        schedule.run.target,
        session.to_string(),
        "否定断言（修复前形态）：target 位不得挪用 target_session_id"
    );
    assert_eq!(schedule.run.queue, "tasks", "队列统一中性 tasks");
    assert_eq!(
        schedule.run.app_name,
        tenant.to_string(),
        "归属覆盖：app_name = 操作者租户"
    );
    assert_eq!(
        schedule.run.user_id,
        user.to_string(),
        "归属覆盖：user_id = 操作者"
    );
    assert_eq!(
        schedule.run.input["source"], "scheduler",
        "注入判别键 source=scheduler（消费侧容忍判定依据）"
    );
}

#[tokio::test]
async fn get_reads_back_target_session_from_binding() {
    // 回读面锁定：schedule_json 的 target_session 必须读 session 绑定——
    // 修复前读 run.target（侥幸一致），修复后若不改读会漂移为 agent 记录值
    let (state, _store, tenant, user) = state_with_schedules().await;
    let session = Uuid::now_v7();

    let resp = post_schedule(&state, tenant, user, &upsert_body(&session)).await;
    assert_eq!(resp.status(), StatusCode::OK, "创建应 200");
    let created = body_json(resp).await;
    let id = created["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!id.is_empty(), "响应应携带 schedule id：{created}");

    let resp = get_schedule(&state, tenant, user, &id).await;
    assert_eq!(resp.status(), StatusCode::OK, "回读应 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "成功信封：{json}");
    assert_eq!(
        json["data"]["targetSession"],
        session.to_string(),
        "targetSession 回读 = 会话绑定（不得漂移为 agent 记录值；camelCase 对齐 wire 全域约定）：{json}"
    );
    assert_eq!(
        json["data"]["text"], "定时巡检",
        "text 注入文本回读：{json}"
    );
}

#[tokio::test]
async fn store_absent_falls_back_to_not_enabled() {
    // 既有契约锁：store 缺席（cfg.scheduler.enabled=false 同构）→ 统一"未启用"
    let (state, tenant, _team) = http_api::test_support::minimal_state().await;
    let user = tester_user_id(state.db.conn()).await;
    let session = Uuid::now_v7();

    let resp = post_schedule(&state, tenant, user, &upsert_body(&session)).await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "未启用兜底为 Invalid（400）"
    );
    let json = body_json(resp).await;
    let message = json["message"].as_str().unwrap_or_default().to_string();
    assert!(
        message.contains("未启用"),
        "错误信封应携带未启用语义：{json}"
    );
}

/// E 件归属标注 ①：定时任务列表行内归宿——teamId 经 targetSession join
/// sessions.team_id 派生（schedule 存储行无团队列）；幽灵 target（无会话行）
/// teamId 落 null。只加展示字段：过滤与可见性面不涉及（列表权限码照旧）。
#[tokio::test]
async fn list_rows_carry_team_attribution() {
    let (state, _store, tenant, user) = state_with_schedules().await;
    let (session, team) = seed_session_row(&state, tenant).await;
    let ghost = Uuid::now_v7();

    for target in [&session, &ghost] {
        let resp = post_schedule(&state, tenant, user, &upsert_body(target)).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "创建应 200（target={target}）"
        );
    }

    let resp = list_schedules(&state, tenant, user).await;
    assert_eq!(resp.status(), StatusCode::OK, "列表应 200");
    let json = body_json(resp).await;
    let items = json["data"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("列表应数组：{json}"));
    assert_eq!(items.len(), 2, "两条 schedule 全返回：{json}");
    let anchored = items
        .iter()
        .find(|r| r["targetSession"] == session.to_string())
        .unwrap_or_else(|| panic!("锚定行缺席：{json}"));
    assert_eq!(
        anchored["teamId"],
        team.to_string(),
        "teamId = 目标会话归属团队（join 面）：{anchored}"
    );
    let loose = items
        .iter()
        .find(|r| r["targetSession"] == ghost.to_string())
        .unwrap_or_else(|| panic!("幽灵行缺席：{json}"));
    assert!(
        loose["teamId"].is_null(),
        "无会话行 → teamId null（前端无归属展示）：{loose}"
    );
}
