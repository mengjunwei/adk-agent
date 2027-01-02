//! 子代理 REST 回读路由测试（subagent P3 Task 5）：GET
//! `/api/sessions/{id}/subagents` 快照数组（launches+runs 派生，`subagent_snapshot`
//! 映射契约）/ 空会话空数组（会话存在即空列表非 404）/ 跨租户 404 防探测 /
//! 无 token 401（既有鉴权面回归）。
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use tower::ServiceExt;
use uuid::Uuid;

use adk_core::{
    DurableRunStore, NewRun, OnConflict, SubagentLaunch, SubagentParent, SubagentRecord,
};
use adk_session::SqliteRunStore;
use config::SubagentSection;
use http_api::routes::subagents::SubagentRuntime;
use subagent::{PlatformSubagentHost, SessionSteerer, SteerAttempt, SubagentEventSink};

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
    let issuer = util::crypto::jwt::JwtIssuer::new(&[3u8; 32]);
    let now = chrono::Utc::now().timestamp();
    let claims = util::crypto::jwt::Claims {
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

/// 造会话行（sessions FK：tenant/owner 父行由夹具提供）。
async fn insert_session(conn: &sea_orm::DatabaseConnection, tenant: Uuid, owner: Uuid) -> Uuid {
    insert_session_row(conn, tenant, owner, Uuid::now_v7()).await
}

/// 造指定 id 会话行（子会话 = launch id 同一 UUID——host get-or-create 同键，
/// stats 剥前缀寻址的实体）。会话自组织基座迁移起归属团队——夹具补 teams 父行。
async fn insert_session_row(
    conn: &sea_orm::DatabaseConnection,
    tenant: Uuid,
    owner: Uuid,
    id: Uuid,
) -> Uuid {
    let now = chrono::Utc::now();
    let team = db_entities::fixtures::seed_team(conn, tenant, owner).await;
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("subagent-route-provider".into()),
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
    .unwrap_or_else(|e| panic!("插 provider 失败: {e}"));
    let project = db_entities::fixtures::seed_project(conn, tenant, team, owner).await;
    let row = db_entities::sessions::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("subagent 路由测试会话".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
    };
    row.insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造会话行失败: {e}"));
    id
}

/// steering 假实现：恒 NoActiveRun（路由测试不消费树内通信）。
struct RouteNoSteerer;

#[async_trait::async_trait]
impl SessionSteerer for RouteNoSteerer {
    async fn steer_if_active(
        &self,
        _app_name: &str,
        _user_id: &str,
        _session_id: &str,
        _message: &str,
    ) -> SteerAttempt {
        SteerAttempt::NoActiveRun
    }
}

/// 事件 sink 假实现（REST 回读不消费 SSE 推送）。
struct RouteNoopSink;

impl SubagentEventSink for RouteNoopSink {
    fn on_started(&self, _record: &SubagentRecord) {}
    fn on_running(&self, _record: &SubagentRecord) {}
    fn on_waiting(&self, _record: &SubagentRecord) {}
    fn on_finished(&self, _record: &SubagentRecord) {}
}

/// 独立文件 SqliteRunStore（双池裁决：与业务库物理隔离）。
async fn sqlite_runs() -> Arc<dyn DurableRunStore> {
    let file = std::env::temp_dir().join(format!("sa-route-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let store = SqliteRunStore::new(&url)
        .await
        .unwrap_or_else(|e| panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message));
    store
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("adk_runs 迁移失败：{} {}", e.code, e.message));
    Arc::new(store)
}

/// 带 subagent 运行时的 state（GET 前装配）：真 PlatformSubagentHost + 真
/// LaunchStore（REST 回读走派生全链，不造假 host）。同一 runs 实例随句柄携出
/// （seed 与 host.list 派生同源，双实例互不可见）。
async fn state_with_subagents() -> (
    http_api::state::AppState,
    Uuid,
    Uuid,
    SubagentRuntime,
    Arc<dyn DurableRunStore>,
) {
    let (mut state, tenant, _team) = http_api::test_support::minimal_state().await;
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    let owner = tester.id;
    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("测试存储构造失败: {e}"));
    // TranscriptStore 不可 Clone——sessions 内部实例与 host fork 复制实例独立构造
    let sessions = Arc::new(session::DbSessionService::new(
        state.db.clone(),
        transcript::TranscriptStore::new(state.db.clone(), storage.clone()),
    ));
    let runs = sqlite_runs().await;
    let launches = Arc::new(subagent::LaunchStore::new(state.db.clone()));
    let host = Arc::new(PlatformSubagentHost::new(
        runs.clone(),
        Arc::new(transcript::TranscriptStore::new(state.db.clone(), storage)),
        sessions,
        launches.clone(),
        SubagentSection::default(),
        Arc::new(RouteNoSteerer),
        Arc::new(RouteNoopSink),
        subagent::BlockingConfig::default(),
        Arc::new(subagent::BlockWaitRegistry::new()),
    ));
    let rt = SubagentRuntime {
        host,
        launches: launches.clone(),
        // 快照统计面（批 5）：夹具无子会话事件行——None 降级（三字段缺席）
        transcript: None,
    };
    state.set_subagents(rt.clone());
    (state, tenant, owner, rt, runs)
}

async fn list_subagents(
    state: &http_api::state::AppState,
    user: Uuid,
    session: Uuid,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/sessions/{session}/subagents"))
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
// 用例 1：本会话子代理列表（200 数组字段齐）+ 跨租户 404 防探测
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_session_subagents_scoped_by_access() {
    let (state, tenant, owner, rt, runs) = state_with_subagents().await;
    let session = insert_session(state.db.conn(), tenant, owner).await;
    // launch 登记 + 首轮 run 入队（同一 runs 实例——host.list 派生可见）
    let l = SubagentLaunch::new(
        "sa-route-1",
        "tri",
        "root",
        SubagentParent::new(
            tenant.to_string(),
            owner.to_string(),
            session.to_string(),
            "root",
        ),
        "路由面调研任务",
    );
    let row =
        subagent::launch_to_row(&l, tenant).unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
    rt.launches
        .insert(&row)
        .await
        .unwrap_or_else(|e| panic!("launch 入库失败：{e}"));
    let launch_value = serde_json::to_value(&l).unwrap_or_default();
    runs.enqueue(
        NewRun::new(
            "tasks",
            tenant.to_string(),
            owner.to_string(),
            "root",
            serde_json::json!({ "text": "路由面调研任务", "subagent": launch_value }),
        )
        .with_session_id(l.session_id().to_string())
        .with_concurrency_key(l.concurrency_key(), OnConflict::Enqueue),
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("首轮入队失败"));

    let resp = list_subagents(&state, owner, session).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "信封 200：{json}");
    let arr = json["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data 应为数组：{json}"));
    assert_eq!(arr.len(), 1, "本会话应恰 1 子代理：{json}");
    let item = &arr[0];
    assert_eq!(item["id"], "sa-route-1", "id 回读：{json}");
    assert_eq!(item["status"], "queued", "首轮派生态：{json}");
    assert_eq!(item["task"], "路由面调研任务", "task 回读：{json}");
    assert_eq!(item["sessionId"], l.session_id(), "子会话形态：{json}");

    // 跨租户：非属主的外租户用户 token 访问本会话 → 404（防探测口径）。
    // 夹具用户 tester 为 admin（minimal_state）——ensure_access 的 admin 短路会放行，
    // 故降级为普通用户后再断言跨会话不可见。
    state.downgrade_to_normal_user().await;
    let resp = list_subagents(&state, owner, session).await;
    assert_eq!(resp.status(), StatusCode::OK, "降级属主仍可见本会话");
    // 外租户用户行（FK 父行在位——token sub 指向它，tenant 不同即 ensure_access 不命中）
    let foreign_tenant = Uuid::now_v7();
    let foreign_user = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::tenants::ActiveModel {
        created_by: sea_orm::Set(None),
        id: Set(foreign_tenant),
        name: Set("sa-route-foreign".into()),
        brand_ref: Set(None),
        created_at: Set(now),

        status: Set(1),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("造外租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(foreign_user),
        username: Set(Some("sa-route-foreign-user".into())),
        password_hash: Set("test-only".into()),
        display_name: Set("外租户用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("造外租户用户失败: {e}"));
    let resp = list_subagents(&state, foreign_user, session).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "跨租户会话按矩阵无关系 403（spec §4.2：404 只属于会话不存在）"
    );
}

// ---------------------------------------------------------------------------
// 用例 2：无子代理 → 200 空数组（会话存在即空列表，非 404）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn empty_session_returns_empty_array() {
    let (state, tenant, owner, _rt, _runs) = state_with_subagents().await;
    let session = insert_session(state.db.conn(), tenant, owner).await;
    let resp = list_subagents(&state, owner, session).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "信封 200：{json}");
    let arr = json["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data 应为数组：{json}"));
    assert!(arr.is_empty(), "无子代理应回空数组：{json}");
}

// ---------------------------------------------------------------------------
// 用例 3：无 token → 401（既有鉴权面回归）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn route_requires_auth() {
    let (state, tenant, owner, _rt, _runs) = state_with_subagents().await;
    let session = insert_session(state.db.conn(), tenant, owner).await;
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/sessions/{session}/subagents"))
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "无 token 必须 401");
}

// ---------------------------------------------------------------------------
// 子会话工具统计派生（后端联动批 5）：derive_subagent_tool_stats 双形态行口径
// （业务行 + codec 行）/ currentTool 未配对判定 / diffStats 汇总
// ---------------------------------------------------------------------------

#[test]
fn derive_stats_counts_both_row_shapes_and_current_tool() {
    let session = Uuid::now_v7();
    let mk = |ordinal: i64, kind: i16, role: Option<i16>, text: &str, meta: serde_json::Value| {
        transcript::SessionEvent {
            session_id: session,
            ordinal,
            kind,
            role,
            agent_path: String::new(),
            text: Some(text.into()),
            content_ref: None,
            content_digest: None,
            meta: Some(meta),
            input_tokens: None,
            output_tokens: None,
            created_at: chrono::Utc::now(),
        }
    };
    let events = vec![
        // 业务行 tool_call（meta {callId, args}）
        mk(
            1,
            transcript::EventKind::TOOL_CALL,
            Some(transcript::EventRole::TOOL),
            "shell",
            serde_json::json!({ "callId": "c-1", "args": { "command": "cargo test --workspace" } }),
        ),
        // codec 行 tool_call（meta 带 actions + parts FunctionCall——真实 codec
        // 序列化形态：Part::FunctionCall untagged → {name, args, id}）
        mk(
            2,
            transcript::EventKind::TOOL_CALL,
            Some(transcript::EventRole::ASSISTANT),
            "",
            serde_json::json!({ "actions": {}, "parts": [
                { "name": "write_file", "args": { "path": "docs/x.md", "content": "a\nb" }, "id": "c-2" }
            ] }),
        ),
        // 业务行 tool_result（c-1 完成）
        mk(
            3,
            transcript::EventKind::TOOL_RESULT,
            Some(transcript::EventRole::TOOL),
            "shell",
            serde_json::json!({ "callId": "c-1", "response": { "exit": 0 } }),
        ),
        // codec 行 tool_result（c-2 完成——真实 codec 形态：Part::FunctionResponse
        // camelCase 外层键 functionResponse.{name,response} + 同级 id）
        mk(
            4,
            transcript::EventKind::TOOL_RESULT,
            Some(transcript::EventRole::ASSISTANT),
            "",
            serde_json::json!({ "actions": {}, "parts": [
                { "functionResponse": { "name": "write_file", "response": { "path": "docs/x.md", "diff": "+++ a\n+++ b\n+one\n-two\n+three" } }, "id": "c-2" }
            ] }),
        ),
    ];
    let stats = http_api::routes::subagents::derive_subagent_tool_stats(&events);
    // 双形态行计数：业务 1 + codec 1 = 2
    assert_eq!(stats.tool_count, 2, "双形态行计数：{}", stats.tool_count);
    // currentTool：无未配对 call → None（c-1/c-2 都已配对）
    assert!(stats.current_tool.is_none(), "全部配对应无当前工具");
    // diffStats：唯一 path 1、加 2、删 1（'+++' meta 行不计）
    assert_eq!(stats.diff_files, 1, "唯一 path 去重：{}", stats.diff_files);
    assert_eq!(
        stats.diff_additions, 2,
        "加行计数：{}",
        stats.diff_additions
    );
    assert_eq!(
        stats.diff_deletions, 1,
        "删行计数：{}",
        stats.diff_deletions
    );
}

#[test]
fn derive_stats_current_tool_is_last_unsettled_call() {
    let session = Uuid::now_v7();
    let mk = |ordinal: i64, kind: i16, meta: serde_json::Value| transcript::SessionEvent {
        session_id: session,
        ordinal,
        kind,
        role: Some(transcript::EventRole::TOOL),
        agent_path: String::new(),
        text: Some("shell".into()),
        content_ref: None,
        content_digest: None,
        meta: Some(meta),
        input_tokens: None,
        output_tokens: None,
        created_at: chrono::Utc::now(),
    };
    let events = vec![
        mk(
            1,
            transcript::EventKind::TOOL_CALL,
            serde_json::json!({ "callId": "a", "args": { "command": "first-cmd" } }),
        ),
        mk(
            2,
            transcript::EventKind::TOOL_CALL,
            serde_json::json!({ "callId": "b", "args": { "command": "second-cmd --flag" } }),
        ),
        // 只回填 a——b 是在途（当前工具）
        mk(
            3,
            transcript::EventKind::TOOL_RESULT,
            serde_json::json!({ "callId": "a", "response": {} }),
        ),
    ];
    let stats = http_api::routes::subagents::derive_subagent_tool_stats(&events);
    assert_eq!(stats.tool_count, 2);
    assert_eq!(
        stats.current_tool.as_deref(),
        Some("shell: second-cmd --flag…"),
        "currentTool 取最后未配对 call + command 摘要：{:?}",
        stats.current_tool
    );
}

// ---------------------------------------------------------------------------
// item 282 C-2：DF-5 后仅剩 codec 行（无业务 tool_call/tool_result 行）——
// 统计必须读真实 codec 键位（FunctionCall {name,args,id} / FunctionResponse
// {functionResponse:{name,response},id}），否则 toolCount 少计口、currentTool
// 永不配对、diffStats 恒空。
// ---------------------------------------------------------------------------

fn codec_event(
    session: Uuid,
    ordinal: i64,
    kind: i16,
    parts: serde_json::Value,
) -> transcript::SessionEvent {
    transcript::SessionEvent {
        session_id: session,
        ordinal,
        kind,
        role: Some(if kind == transcript::EventKind::TOOL_CALL {
            transcript::EventRole::ASSISTANT
        } else {
            transcript::EventRole::TOOL
        }),
        agent_path: String::new(),
        text: None,
        content_ref: None,
        content_digest: None,
        meta: Some(serde_json::json!({ "actions": {}, "parts": parts })),
        input_tokens: None,
        output_tokens: None,
        created_at: chrono::Utc::now(),
    }
}

#[test]
fn derive_stats_codec_only_rows_real_shape() {
    let session = Uuid::now_v7();
    let events = vec![
        codec_event(
            session,
            1,
            transcript::EventKind::TOOL_CALL,
            serde_json::json!([
                { "name": "write_file", "args": { "path": "docs/x.md", "content": "a\nb" }, "id": "c-2" },
                { "name": "shell", "args": { "command": "cargo test --workspace" }, "id": "c-3" }
            ]),
        ),
        codec_event(
            session,
            2,
            transcript::EventKind::TOOL_RESULT,
            serde_json::json!([
                { "functionResponse": { "name": "write_file", "response": { "path": "docs/x.md", "diff": "+++ a\n+++ b\n+one\n-two\n+three" } }, "id": "c-2" },
                { "functionResponse": { "name": "shell", "response": { "exit": 0 } }, "id": "c-3" }
            ]),
        ),
    ];
    let stats = http_api::routes::subagents::derive_subagent_tool_stats(&events);
    assert_eq!(stats.tool_count, 2, "仅 codec 行计数：{}", stats.tool_count);
    assert!(
        stats.current_tool.is_none(),
        "c-2/c-3 均经 functionResponse.id 配对，不应有在途工具：{:?}",
        stats.current_tool
    );
    assert_eq!(stats.diff_files, 1, "diff 唯一 path：{}", stats.diff_files);
    assert_eq!(stats.diff_additions, 2, "加行：{}", stats.diff_additions);
    assert_eq!(stats.diff_deletions, 1, "删行：{}", stats.diff_deletions);
}

#[test]
fn derive_stats_codec_only_unsettled_call_sets_current_tool() {
    let session = Uuid::now_v7();
    let events = vec![
        codec_event(
            session,
            1,
            transcript::EventKind::TOOL_CALL,
            serde_json::json!([
                { "name": "shell", "args": { "command": "cargo check" }, "id": "c-9" },
                { "name": "write_file", "args": { "path": "docs/y.md", "content": "x" }, "id": "c-10" }
            ]),
        ),
        codec_event(
            session,
            2,
            transcript::EventKind::TOOL_RESULT,
            serde_json::json!([
                { "functionResponse": { "name": "shell", "response": { "exit": 0 } }, "id": "c-9" }
            ]),
        ),
    ];
    let stats = http_api::routes::subagents::derive_subagent_tool_stats(&events);
    assert_eq!(stats.tool_count, 2, "仅 codec 行计数：{}", stats.tool_count);
    assert_eq!(
        stats.current_tool.as_deref(),
        Some("write_file: docs/y.md…"),
        "未配对 call 经 codec args 对象提取 path 摘要：{:?}",
        stats.current_tool
    );
}

#[test]
fn derive_stats_codec_without_id_falls_back_to_tool_name() {
    let session = Uuid::now_v7();
    let events = vec![
        codec_event(
            session,
            1,
            transcript::EventKind::TOOL_CALL,
            serde_json::json!([{ "name": "shell", "args": { "command": "cargo check" } }]),
        ),
        codec_event(
            session,
            2,
            transcript::EventKind::TOOL_RESULT,
            serde_json::json!([
                { "functionResponse": { "name": "shell", "response": { "exit": 0 } } }
            ]),
        ),
    ];
    let stats = http_api::routes::subagents::derive_subagent_tool_stats(&events);
    assert_eq!(stats.tool_count, 1, "仅 codec 行计数：{}", stats.tool_count);
    assert!(
        stats.current_tool.is_none(),
        "无 id 的 Gemini 形态以工具名配对完成：{:?}",
        stats.current_tool
    );
}

// ---------------------------------------------------------------------------
// 超窗全量统计（评审 I-2）：read 头部取窗（after=0, limit=1000）下，事件总数超窗
// 后截断在头部——尾部在途 call 不可见 → currentTool 恒 None、toolCount 低计（500）。
// 游标循环拉全后尾部证据必达（501 + tail-cmd）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn subagent_tool_stats_covers_events_beyond_first_window() {
    let (state, tenant, _team) = http_api::test_support::minimal_state().await;
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("测试存储构造失败: {e}"));
    let transcript = transcript::TranscriptStore::new(state.db.clone(), storage);
    // 子会话行 = launch id 同一 UUID（生产 host get-or-create 同键——stats 剥
    // `subagent-` 前缀寻址的实体）
    let launch_uuid = Uuid::now_v7();
    let child = insert_session_row(state.db.conn(), tenant, tester.id, launch_uuid).await;
    // 造数：恰 1000 行已配对事件（500 组 call/result——单页窗边界形态）+ 尾部 1 条
    // 在途 call（固定 1000 窗截断在外——currentTool 判定的证据行）
    let mut events: Vec<transcript::NewSessionEvent> = Vec::with_capacity(1001);
    for i in 0..500 {
        for (kind, meta) in [
            (
                transcript::EventKind::TOOL_CALL,
                serde_json::json!({
                    "callId": format!("c-{i}"), "args": { "command": format!("cmd-{i}") }
                }),
            ),
            (
                transcript::EventKind::TOOL_RESULT,
                serde_json::json!({ "callId": format!("c-{i}"), "response": {} }),
            ),
        ] {
            events.push(transcript::NewSessionEvent {
                kind,
                role: Some(transcript::EventRole::TOOL),
                agent_path: String::new(),
                text: Some("shell".into()),
                content_ref: None,
                content_digest: None,
                meta: Some(meta),
                input_tokens: None,
                output_tokens: None,
            });
        }
    }
    events.push(transcript::NewSessionEvent {
        kind: transcript::EventKind::TOOL_CALL,
        role: Some(transcript::EventRole::TOOL),
        agent_path: String::new(),
        text: Some("shell".into()),
        content_ref: None,
        content_digest: None,
        meta: Some(serde_json::json!({
            "callId": "inflight", "args": { "command": "tail-cmd --flag" }
        })),
        input_tokens: None,
        output_tokens: None,
    });
    transcript
        .append(child, &mut events)
        .await
        .unwrap_or_else(|e| panic!("子会话事件造数失败: {e}"));

    // record 派生（launch id 与子会话行同一 UUID——stats 剥前缀寻址同键）；
    // child.runs 派生与生产 host 同源
    let runs = sqlite_runs().await;
    let launch_id = launch_uuid.to_string();
    let launch = SubagentLaunch::new(
        &launch_id,
        "tri",
        "root",
        SubagentParent::new(
            tenant.to_string(),
            tester.id.to_string(),
            child.to_string(),
            "root",
        ),
        "超窗统计任务",
    );
    runs.enqueue(
        NewRun::new(
            "tasks",
            tenant.to_string(),
            tester.id.to_string(),
            "root",
            serde_json::json!({ "text": "超窗统计任务" }),
        )
        .with_session_id(launch.session_id().to_string()),
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("子 run 入队失败"));
    let child_runs = runs
        .list(adk_core::RunFilter::default().session_id(launch.session_id()))
        .await
        .unwrap_or_default();
    let record =
        SubagentRecord::from_runs(&launch, &child_runs).unwrap_or_else(|| panic!("record 应派生"));

    let stats = http_api::routes::subagents::subagent_tool_stats(&transcript, &record)
        .await
        .unwrap_or_else(|| panic!("统计应可得"));
    assert_eq!(
        stats.tool_count, 501,
        "全量计数：单页窗内 500 + 窗外尾部在途 1"
    );
    assert_eq!(
        stats.current_tool.as_deref(),
        Some("shell: tail-cmd --flag…"),
        "currentTool 取窗外尾部在途 call（头部 1000 窗下必为 None）：{:?}",
        stats.current_tool
    );
}

// ---------------------------------------------------------------------------
// 单代理取消路由（形态重构批）：POST `/api/sessions/{id}/subagents/{launch_id}/
// cancel` —— queued run 直接终态（回包 cancelled 快照）/ 未知 launch_id 上游
// 错误面（502）/ 跨租户 404 防探测 / 域未装配 404
// ---------------------------------------------------------------------------

/// POST cancel 请求辅助（空 body——取消无载荷）。
async fn cancel_subagent(
    state: &http_api::state::AppState,
    user: Uuid,
    session: Uuid,
    launch_id: &str,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::post(format!(
        "/api/sessions/{session}/subagents/{launch_id}/cancel"
    ))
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

/// launch 登记 + queued 首轮入队（取消用例的活跃夹具——host.cancel 可达形态）。
async fn seed_active_subagent(
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    rt: &SubagentRuntime,
    runs: &Arc<dyn DurableRunStore>,
    launch_id: &str,
) {
    let l = SubagentLaunch::new(
        launch_id,
        "tri",
        "root",
        SubagentParent::new(
            tenant.to_string(),
            owner.to_string(),
            session.to_string(),
            "root",
        ),
        "取消面任务",
    );
    let row =
        subagent::launch_to_row(&l, tenant).unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
    rt.launches
        .insert(&row)
        .await
        .unwrap_or_else(|e| panic!("launch 入库失败：{e}"));
    let launch_value = serde_json::to_value(&l).unwrap_or_default();
    runs.enqueue(
        NewRun::new(
            "tasks",
            tenant.to_string(),
            owner.to_string(),
            "root",
            serde_json::json!({ "text": "取消面任务", "subagent": launch_value }),
        )
        .with_session_id(l.session_id().to_string())
        .with_concurrency_key(l.concurrency_key(), OnConflict::Enqueue),
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("首轮入队失败"));
}

#[tokio::test]
async fn cancel_subagent_returns_cancelled_snapshot() {
    let (state, tenant, owner, rt, runs) = state_with_subagents().await;
    let session = insert_session(state.db.conn(), tenant, owner).await;
    seed_active_subagent(tenant, owner, session, &rt, &runs, "sa-cancel-1").await;
    // queued run 取消：request_cancel 直接终态——回包快照 status 翻 cancelled
    let resp = cancel_subagent(&state, owner, session, "sa-cancel-1").await;
    assert_eq!(resp.status(), StatusCode::OK, "取消命中应 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "信封 200：{json}");
    assert_eq!(json["data"]["id"], "sa-cancel-1", "回包 id 寻址：{json}");
    assert_eq!(
        json["data"]["status"], "cancelled",
        "queued 直接终态：{json}"
    );
    // 取消后回读列表：同 status（事实源现算一致——无第二份可漂移状态）
    let resp = list_subagents(&state, owner, session).await;
    let json = body_json(resp).await;
    assert_eq!(
        json["data"][0]["status"], "cancelled",
        "GET 回读与 cancel 回包同源：{json}"
    );
}

#[tokio::test]
async fn cancel_unknown_launch_maps_upstream_error() {
    let (state, tenant, owner, _rt, _runs) = state_with_subagents().await;
    let session = insert_session(state.db.conn(), tenant, owner).await;
    // 未知 launch_id：host.cancel 落 subagent.not_found——经 upstream 同款映射
    // 收敛（AppError::Upstream → 6001 → HTTP 502），与 list 失败面同口径
    let resp = cancel_subagent(&state, owner, session, "sa-ghost").await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY, "未知 id 上游错误面");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 6001, "上游错误码：{json}");
}

#[tokio::test]
async fn cancel_subagent_scoped_by_access() {
    let (state, tenant, owner, rt, runs) = state_with_subagents().await;
    let session = insert_session(state.db.conn(), tenant, owner).await;
    seed_active_subagent(tenant, owner, session, &rt, &runs, "sa-cancel-3").await;
    // 外租户用户 token：ensure_access 不命中 → 404 防探测（资源不可见口径与
    // list 同源——不暴露会话存在性）
    let foreign_tenant = Uuid::now_v7();
    let foreign_user = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::tenants::ActiveModel {
        created_by: sea_orm::Set(None),
        id: Set(foreign_tenant),
        name: Set("sa-cancel-foreign".into()),
        brand_ref: Set(None),
        created_at: Set(now),

        status: Set(1),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("造外租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(foreign_user),
        username: Set(Some("sa-cancel-foreign-user".into())),
        password_hash: Set("test-only".into()),
        display_name: Set("外租户用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("造外租户用户失败: {e}"));
    let resp = cancel_subagent(&state, foreign_user, session, "sa-cancel-3").await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "跨租户按矩阵无关系 403"
    );
}

#[tokio::test]
async fn cancel_route_requires_subagents_runtime() {
    // 域未装配（test_support 夹具恒 None——不 set_subagents）：端点兜底 404
    let (state, tenant, _team) = http_api::test_support::minimal_state().await;
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    let session = insert_session(state.db.conn(), tenant, tester.id).await;
    let resp = cancel_subagent(&state, tester.id, session, "sa-any").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "域未装配兜底 404");
}
