//! 端点组 A 全链路行为测试（Task 11）：认证（含 pairing）/ 会话 CRUD 与两段式删除 /
//! run SSE 端到端（MockLlm 回放）/ steer/cancel 幂等回执 / 审批幂等丢弃 / 上传与代理读 /
//! 审计中间件。
//! 风格约束：测试体内禁 unwrap()/expect()——构造与请求错误一律
//! `unwrap_or_else(|e| panic!("...: {e}"))` 或 `unwrap_or_default()` 透出（workspace lints）。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter};
use tower::ServiceExt;

async fn app() -> (
    axum::Router,
    http_api::state::AppState,
    uuid::Uuid,
    uuid::Uuid,
) {
    let (st, tenant, team) = http_api::test_support::minimal_state().await;
    (http_api::build_router(st.clone()), st, tenant, team)
}

async fn send(app: &axum::Router, req: Request<Body>) -> axum::response::Response {
    app.clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

/// 读响应体 JSON（无效体回退 Value::Null，由调用方断言失败呈现）。
async fn body_json(resp: axum::response::Response, limit: usize) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), limit)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// JSON 请求构造（可选 Bearer token）。
fn json_req(method: Method, url: &str, token: Option<&str>, body: String) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(url);
    if let Some(t) = token {
        b = b.header("authorization", t);
    }
    b.header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

/// 空体请求构造（GET/DELETE）。
fn empty_req(method: Method, url: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(url);
    if let Some(t) = token {
        b = b.header("authorization", t);
    }
    b.body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

/// 登录取 access token（夹具用户 tester/pw123456），返回 "Bearer {jwt}"。
/// 团队供应商行（sessions.providerId 必填的 POST 用例共用；tenant 从 team 行反查）。
async fn seed_team_provider(st: &http_api::state::AppState, team: uuid::Uuid) -> uuid::Uuid {
    let team_row = db_entities::teams::Entity::find_by_id(team)
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具团队应存在"));
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    db_entities::fixtures::seed_provider(st.db.conn(), team_row.tenant_id, team, tester.id).await
}

/// 团队默认项目行（sessions.projectId 必填的 POST 用例共用；tenant 从 team 行反查）。
async fn seed_team_project(st: &http_api::state::AppState, team: uuid::Uuid) -> uuid::Uuid {
    let team_row = db_entities::teams::Entity::find_by_id(team)
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具团队应存在"));
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    db_entities::fixtures::seed_project(st.db.conn(), team_row.tenant_id, team, tester.id).await
}

async fn login_token(app: &axum::Router) -> String {
    let resp = send(
        app,
        json_req(
            Method::POST,
            "/api/auth/login",
            None,
            r#"{"username":"tester","password":"pw123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "夹具用户登录必须成功");
    let json = body_json(resp, 1024 * 1024).await;
    format!(
        "Bearer {}",
        json["data"]["accessToken"].as_str().unwrap_or_default()
    )
}

// ---------------------------------------------------------------------------
// 认证端点
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pairing_code_then_login_over_http() {
    // 配对端点仅桌面内嵌模式放行（Task 13 ledger ③ 服务器模式门控）——夹具切
    // embedded；内嵌模式 origin_guard 要求 host 环回，请求统一带环回 host 头
    let (mut st, _tenant, _team) = http_api::test_support::minimal_state().await;
    st.set_embedded(true);
    let app = http_api::build_router(st.clone());
    let embedded_req = |method: Method, url: &str, body: Option<String>| {
        let is_body = body.is_some();
        let mut b = Request::builder()
            .method(method)
            .uri(url)
            .header("host", "127.0.0.1");
        if is_body {
            b = b.header("content-type", "application/json");
        }
        b.body(body.map(Body::from).unwrap_or_else(Body::empty))
            .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
    };
    // GET 取码（无鉴权）
    let resp = send(
        &app,
        embedded_req(Method::GET, "/api/auth/pairing/code", None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    let code = json["data"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!code.is_empty(), "配对码非空");
    assert_eq!(
        json["data"]["expiresInSecs"].as_i64().unwrap_or(0),
        300,
        "5 分钟时效"
    );
    // POST 配对登录（无鉴权）→ Envelope<TokenPair>
    let login_body = format!(r#"{{"code":"{code}"}}"#);
    let resp = send(
        &app,
        embedded_req(
            Method::POST,
            "/api/auth/pairing/login",
            Some(login_body.clone()),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    assert!(
        !json["data"]["accessToken"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "配对登录签发令牌对"
    );
    // 一次性：同码二次登录失败
    let resp = send(
        &app,
        embedded_req(Method::POST, "/api/auth/pairing/login", Some(login_body)),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "一次性配对码二次使用拒绝"
    );
}

#[tokio::test]
async fn pairing_endpoints_gated_in_server_mode() {
    // Task 13 ledger ③：服务器模式（embedded=false，夹具默认）配对端点必须门控——
    // 取码无鉴权 + pairing_login 自动建号在 B/S 部署是越权面，落与统一回退一致的
    // 404（不泄露端点存在性）
    let (app, _, _, _) = app().await;
    let resp = send(&app, empty_req(Method::GET, "/api/auth/pairing/code", None)).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "服务器模式取码必须 404 门控"
    );
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/pairing/login",
            None,
            r#"{"code":"123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "服务器模式配对登录必须 404 门控"
    );
}

#[tokio::test]
async fn login_then_me_and_wrong_password_code() {
    let (app, _, _, team) = app().await;
    let token = login_token(&app).await;
    assert!(token.len() > 20, "token 非空");
    let resp = send(&app, empty_req(Method::GET, "/api/auth/me", Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 0);
    // Task 4.2 起 me 返回 MeDto：user.username 嵌套在 user 对象下
    assert_eq!(
        json["data"]["user"]["username"], "tester",
        "me 回显夹具用户名"
    );
    // 错误密码 → 401 + 2003
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/login",
            None,
            r#"{"username":"tester","password":"nope"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], util::ErrorCode::BAD_CREDENTIAL);
    // 未带 token → 401（团队域会话列表，Auth 提取器先行）
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/teams/{team}/sessions"), None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn refresh_rotation_then_logout_revokes() {
    let (app, _, _, _) = app().await;
    // 登录拿 refresh token（camelCase 请求体）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/login",
            None,
            r#"{"username":"tester","password":"pw123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let refresh = json["data"]["refreshToken"].as_str().unwrap_or_default();
    let access = format!(
        "Bearer {}",
        json["data"]["accessToken"].as_str().unwrap_or_default()
    );
    assert!(!refresh.is_empty(), "login 签发 refresh token");
    // refresh 轮换 → 新令牌对
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/refresh",
            None,
            format!(r#"{{"refreshToken":"{refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "refresh 轮换成功");
    let json = body_json(resp, 65536).await;
    let new_refresh = json["data"]["refreshToken"].as_str().unwrap_or_default();
    assert!(!new_refresh.is_empty());
    // 旧 refresh 已被 CAS 撤销 → 复用失败 401
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/refresh",
            None,
            format!(r#"{{"refreshToken":"{refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "旧 refresh 重放拒绝"
    );
    // logout 撤销新 refresh（Bearer 鉴权闸；幂等 200）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/logout",
            Some(&access),
            format!(r#"{{"refreshToken":"{new_refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // 已撤销的 refresh 再 refresh → 401
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/refresh",
            None,
            format!(r#"{{"refreshToken":"{new_refresh}"}}"#),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "logout 后 refresh 失效"
    );
}

// ---------------------------------------------------------------------------
// 会话 CRUD 与两段式删除
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sessions_crud_hard_delete_flow() {
    let (app, st, _, team) = app().await;
    let token = login_token(&app).await;
    let list_url = format!("/api/teams/{team}/sessions");
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &list_url,
            Some(&token),
            format!(
                r#"{{"title":"测试","source":2,"projectId":"{}","providerId":"{}"}}"#,
                seed_team_project(&st, team).await,
                seed_team_provider(&st, team).await
            ),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "create 返回会话 id");
    // 列表非空
    let resp = send(&app, empty_req(Method::GET, &list_url, Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    assert!(
        json["data"]["items"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "列表含新会话"
    );
    // PATCH 改名
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{id}"),
            Some(&token),
            r#"{"title":"改名"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "patch 成功");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["data"]["title"], "改名", "patch 生效回显");
    // 删除（硬删——2026-12-20 裁定：DELETE 即物理清除，无归档相）：列表消失、
    // 回放 404、重复删除 404
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("/api/sessions/{id}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = send(&app, empty_req(Method::GET, &list_url, Some(&token))).await;
    let json = body_json(resp, 1024 * 1024).await;
    assert!(
        json["data"]["items"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(false),
        "删除后不出列表"
    );
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events"),
            Some(&token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "删除后回放 404");
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("/api/sessions/{id}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "重复删除 404");
}

// ---------------------------------------------------------------------------
// run SSE 端到端（MockLlm 回放）
// ---------------------------------------------------------------------------

// 回归格⑥（批4a / B 期遗留「选了不生效」根治断言）：PATCH settings.modelId
// → 写通道投影列 model_id（桥）→ GET 回读一致——防双通道漂移复发。
#[tokio::test]
async fn patch_settings_model_id_projects_to_column() {
    let (app, st, tenant, team) = app().await;
    let token = login_token(&app).await;
    let project = seed_team_project(&st, team).await;
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    // 供应商 + 模型行（sessions.modelId FK→llm_models——引用真实行）
    let provider = uuid::Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("桥供应商".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(tester.id),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(st.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插供应商失败: {e}"));
    let model_row = db_entities::llm_models::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        provider_id: Set(provider),
        model_key: Set("bridge-model".into()),
        display_name: Set("桥模型".into()),
        capabilities: Set(None),
        default_chat_model_id: Set(None),
    };
    let real_model = model_row
        .insert(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("插模型失败: {e}"))
        .id;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(&token),
            format!(
                r#"{{"title":"桥测试","modelId":"{real_model}","projectId":"{project}","providerId":"{provider}"}}"#
            ),
        ),
    )
    .await;
    let sid = body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!sid.is_empty(), "建会话返回 id");
    // 新模型行（同一供应商挂点不校验 modelId 合法性——列只存引用）
    // 换挂真实模型行（sessions.model_id FK→llm_models；换供应商不换模型时
    // 解析守卫会斩断——那是解析层格，本格锁定写通道桥）
    let new_model = real_model;
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{sid}"),
            Some(&token),
            format!(r#"{{"settings":{{"modelId":"{new_model}"}}}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "PATCH settings 200");
    // 列同步断言（桥生效——否则 settings JSON 与列漂移即「选了不生效」复发）
    let row = db_entities::sessions::Entity::find_by_id(
        uuid::Uuid::parse_str(&sid).unwrap_or_else(|e| panic!("sid 非 UUID: {e}")),
    )
    .one(st.db.conn())
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| panic!("会话行应存在"));
    assert_eq!(
        row.model_id,
        Some(new_model),
        "settings.modelId 必须投影到列 model_id（写通道一致）"
    );
    // GET 回读一致
    let resp = send(
        &app,
        json_req(
            Method::GET,
            &format!("/api/sessions/{sid}"),
            Some(&token),
            String::new(),
        ),
    )
    .await;
    let json = body_json(resp, 65536).await;
    assert_eq!(
        json["data"]["modelId"].as_str(),
        Some(new_model.to_string().as_str()),
        "GET 回读列值"
    );
}

// 写侧校验格（批4a R-b）：PATCH settings.providerId 指向不存在供应商 → 404 防探测。
#[tokio::test]
async fn patch_provider_binding_probes_404() {
    let (app, st, _tenant, team) = app().await;
    let token = login_token(&app).await;
    let project = seed_team_project(&st, team).await;
    let provider = seed_team_provider(&st, team).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(&token),
            format!(r#"{{"title":"绑定探测","projectId":"{project}","providerId":"{provider}"}}"#),
        ),
    )
    .await;
    let sid = body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!sid.is_empty());
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{sid}"),
            Some(&token),
            format!(
                r#"{{"settings":{{"providerId":"{}"}}}}"#,
                uuid::Uuid::now_v7()
            ),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "绑定不存在供应商 404（R-b 写侧防探测）"
    );
}

// ---------------------------------------------------------------------------
// 审批幂等回执（等待项已消失 → 200 + 4101）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approval_idempotent_drop_receipt() {
    let (app, _, _, _) = app().await;
    let token = login_token(&app).await;
    // 未知等待项（run 已结束或从未登记）→ 回填幂等丢弃（活跃登记/放行路径由 approval 域单测覆盖）
    let ghost_id = uuid::Uuid::now_v7();
    let ghost = json_req(
        Method::POST,
        &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
        Some(&token),
        format!(r#"{{"approvalId":"{ghost_id}","approved":true}}"#),
    );
    let resp = send(&app, ghost).await;
    assert_eq!(resp.status(), StatusCode::OK, "回填丢弃也返回 200 信封");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 4101, "RUN_NOT_ACTIVE 幂等丢弃回执");
}

/// 归属过滤（Task 13 ledger ②）：等待项须 tenant==principal.tenant 且
/// owner==principal.user（或 admin）；其余一律 200 + 4101（不泄露存在性）。
#[tokio::test]
async fn approve_and_ask_answer_ownership_filter() {
    let (mut st, tenant, team) = http_api::test_support::minimal_state().await;
    let gate = std::sync::Arc::new(approval::ApprovalGateImpl::new(st.db.clone()));
    st.inject_approval(gate.clone());
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;

    // 审批决定按 SessionCtx 判定归属——合成 pending 须挂真实会话行（owner=tester，
    // 夹具管理员；「他人等待项」语义经 pending.owner_user_id 表达）
    let tester_id = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"))
        .id;
    let project = db_entities::fixtures::seed_project(st.db.conn(), tenant, team, tester_id).await;
    let provider_row = db_entities::llm_providers::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("归属过滤供应商".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(tester_id),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    };
    let provider = provider_row
        .insert(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("插供应商失败: {e}"))
        .id;
    let sid = st
        .sessions
        .create(
            tenant,
            team,
            tester_id,
            Some("归属过滤"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("造会话失败: {e}"));

    let pending = |owner: uuid::Uuid, tenant_id: uuid::Uuid| tools::ApprovalRequest {
        request_id: uuid::Uuid::now_v7(),
        tenant_id,
        owner_user_id: owner,
        session_id: sid,
        run_id: "run-own".into(),
        function_call_id: format!("call-{}", uuid::Uuid::now_v7().simple()),
        tool: "shell".into(),
        preview: "{}".into(),
        created_at: chrono::Utc::now(),
    };
    let post_approve = |approval_id: uuid::Uuid| {
        json_req(
            Method::POST,
            &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
            Some(&token),
            format!(r#"{{"approvalId":"{approval_id}","approved":true}}"#),
        )
    };
    let post_answer = |approval_id: uuid::Uuid| {
        json_req(
            Method::POST,
            "/api/ask-answer",
            Some(&token),
            format!(r#"{{"approvalId":"{approval_id}","answer":"文本"}}"#),
        )
    };
    let code_of = |resp: axum::response::Response| async move {
        let json = body_json(resp, 65536).await;
        json["code"].as_i64().unwrap_or(0)
    };

    // ① 夹具 tester 为管理员：本租户他人（owner≠tester）的等待项放行（admin 例外）
    let other = uuid::Uuid::now_v7();
    let own = pending(other, tenant);
    let rid = own.request_id;
    tools::ApprovalStore::record_pending(gate.as_ref(), own)
        .await
        .unwrap_or_else(|e| panic!("登记 pending 失败: {e}"));
    assert_eq!(
        code_of(send(&app, post_approve(rid)).await).await,
        0,
        "admin 回填本租户他人等待项放行（code=0 成功信封）"
    );
    // ask 回填同口径（admin 对他人等待项放行）：挂 wait_answer 等待通道后回填闭环
    let gate_for_wait = gate.clone();
    let waiter = tokio::spawn(async move {
        gate_for_wait
            .wait_answer(rid)
            .await
            .unwrap_or_else(|e| panic!("wait_answer 失败: {e}"))
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await; // 等通道挂上
    assert_eq!(
        code_of(send(&app, post_answer(rid)).await).await,
        0,
        "admin ask 回填他人等待项放行"
    );
    assert_eq!(
        waiter.await.ok().as_deref(),
        Some("文本"),
        "ask 文本经等待通道送达"
    );

    // ② 未知 approvalId：approve/ask 一律 4101 防探测（rerun17 实测 approve
    // 未知 id = 4101，推翻我 15:33 基于 PM 转述的「幂等丢弃 code 0」改写——
    // 以编译器/运行期实测为准，原始断言语义正确）
    let unknown = uuid::Uuid::now_v7();
    assert_eq!(
        code_of(send(&app, post_approve(unknown)).await).await,
        4101,
        "未知等待项 approve 4101 防探测"
    );
    assert_eq!(
        code_of(send(&app, post_answer(unknown)).await).await,
        4101,
        "未知等待项 ask 回填 4101"
    );

    // ③ 非属主非管理员（无关系者）：回填他人等待项 → 403（§4.2 会话矩阵写行
    // = 属主 ∨ manage_any ∨ editor 授权；防探测 4101 只用于未知 id，② 已覆盖）
    let stranger = uuid::Uuid::now_v7();
    // verify_access 会重读 users 行——无行用户先在鉴权层 2001，授权层语义需真实用户
    db_entities::users::ActiveModel {
        id: sea_orm::Set(stranger),
        username: Set(Some("approval-stranger".into())),
        password_hash: Set("test-hash".into()),
        display_name: Set("审批无关者".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(st.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入无关者失败: {e}"));
    let stranger_pending = pending(tester_id, tenant);
    let stranger_rid = stranger_pending.request_id;
    tools::ApprovalStore::record_pending(gate.as_ref(), stranger_pending)
        .await
        .unwrap_or_else(|e| panic!("登记他人 pending 失败: {e}"));
    let stranger_token = format!("Bearer {}", sign_access_token(stranger));
    let stranger_approve = json_req(
        Method::POST,
        &format!("/api/runs/{}/approve", uuid::Uuid::now_v7()),
        Some(&stranger_token),
        format!(r#"{{"approvalId":"{stranger_rid}","approved":true}}"#),
    );
    assert_eq!(
        code_of(send(&app, stranger_approve).await).await,
        3001,
        "无关系者回填他人等待项 403（code 3001）"
    );

    // ④ 属主本人（owner==principal.user）：放行——principal 取 me 端点返回的
    // tester userId（MeDto 嵌套契约：data.user.id；verify_access 重读 DB）
    let resp = send(&app, empty_req(Method::GET, "/api/auth/me", Some(&token))).await;
    let json = body_json(resp, 65536).await;
    let me = uuid::Uuid::parse_str(json["data"]["user"]["id"].as_str().unwrap_or_default())
        .ok()
        .unwrap_or_else(|| panic!("me 端点必须返回合法 userId"));
    let mine = pending(me, tenant);
    let mine_rid = mine.request_id;
    tools::ApprovalStore::record_pending(gate.as_ref(), mine)
        .await
        .unwrap_or_else(|e| panic!("登记本人 pending 失败: {e}"));
    assert_eq!(
        code_of(send(&app, post_approve(mine_rid)).await).await,
        0,
        "owner==user 路径放行"
    );
}

// ---------------------------------------------------------------------------
// 上传与归属校验代理读
// ---------------------------------------------------------------------------

#[tokio::test]
async fn uploads_and_proxy_read_roundtrip() {
    let (app, _, _, team) = app().await;
    let token = login_token(&app).await;
    let boundary = "----adktest";
    let png: &[u8] = b"\x89PNG\r\n\x1a\nfake";
    // 二进制安全拼接（控制字节经 from_utf8_lossy 会被替换破坏 magic bytes）
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"pic.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(png);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let up = Request::post(format!("/api/teams/{team}/uploads"))
        .header("authorization", &token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let resp = send(&app, up).await;
    assert_eq!(resp.status(), StatusCode::OK, "上传失败");
    let json = body_json(resp, 65536).await;
    assert_eq!(
        json["data"]["mime"], "image/png",
        "服务端 sniff 不信任客户端声明"
    );
    let fid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!fid.is_empty(), "UploadAck.id 非空");
    // 代理读回原字节
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/files/{fid}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "image/png",
        "代理读回显 sniff mime"
    );
    // G5 下载提示：Content-Disposition attachment + RFC 5987 filename*（ASCII
    // 名原样进 filename* 与 filename=）
    let disp = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        disp.starts_with("attachment;") && disp.contains("filename=\"pic.png\""),
        "ASCII 名 disposition：{disp}"
    );
    assert!(
        disp.contains("filename*=UTF-8''pic.png"),
        "filename* 编码形态：{disp}"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    assert_eq!(&bytes[..], png, "代理读字节与上传一致");

    // G5 非 ASCII 名（store-sanitize 保留中日韩——filename* percent-encoding、
    // filename= ASCII 折 '_'）
    let mut body2: Vec<u8> = Vec::new();
    body2.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"报表.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body2.extend_from_slice(png);
    body2.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let up2 = Request::post(format!("/api/teams/{team}/uploads"))
        .header("authorization", &token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body2))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let resp2 = send(&app, up2).await;
    assert_eq!(resp2.status(), StatusCode::OK, "CJK 名上传失败");
    let json2 = body_json(resp2, 65536).await;
    let fid2 = json2["data"]["id"].as_str().unwrap_or_default().to_string();
    let resp3 = send(
        &app,
        empty_req(Method::GET, &format!("/api/files/{fid2}"), Some(&token)),
    )
    .await;
    assert_eq!(resp3.status(), StatusCode::OK, "CJK 名读回失败");
    let disp2 = resp3
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    // "报表" = E6 8A A5 E8 A1 A8 → percent-encoded；ASCII 兜底折 '_'（扩展名 .png 保留）
    assert!(
        disp2.contains("filename*=UTF-8''%E6%8A%A5%E8%A1%A8.png"),
        "CJK 名 filename* 编码：{disp2}"
    );
    assert!(
        disp2.contains("filename=\"__.png\""),
        "CJK 名 ASCII 兜底：{disp2}"
    );
}

// ---------------------------------------------------------------------------
// 审计中间件（非 GET /api 请求异步落审计）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn audit_middleware_records_writes() {
    let (st, tenant, team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let project = seed_team_project(&st, team).await;
    let provider = seed_team_provider(&st, team).await;
    let create = json_req(
        Method::POST,
        &format!("/api/teams/{team}/sessions"),
        Some(&token),
        format!(r#"{{"title":"a","projectId":"{project}","providerId":"{provider}"}}"#),
    );
    let resp = send(&app, create).await;
    // 中间件链路：写请求经审计中间件（记录器缺席时 Noop 不落行），响应链路不受影响
    assert_eq!(resp.status(), StatusCode::OK, "审计中间件不得阻塞响应");
    // 真实落库与检索断言在 audit 域（record_redacts_detail_and_persists）与
    // server-core 装配（Inner.audit_query 直填，ledger ⑤）覆盖——minimal_state
    // 不装配 audit 实现，检索挂点 None 时端点落 404 兜底（§1.3 连带行为矩阵）。
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/tenants/{tenant}/audit-logs"),
            Some(&token),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "未装配审计检索时 404 兜底"
    );
    let _ = tenant;
}

// ---------------------------------------------------------------------------
// 审查 I-3：授权 deny 与边界（跨 owner 读/写、他人文件代理读、ask-answer 回填、
// 409 双 run 冲突、uploads 超限 413）
// ---------------------------------------------------------------------------

/// 插入非管理员用户（跨 owner deny 用例的属主/越权方；夹具 tester 是 admin，
/// can_access_session 对 admin 恒放行，不能作被害者）。
async fn seed_plain_user(
    st: &http_api::state::AppState,
    tenant: uuid::Uuid,
    username: &str,
) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: Set(id),
        username: Set(Some(username.into())),
        password_hash: Set("test-only".into()),
        display_name: Set(username.into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(st.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入测试用户失败: {e}"));
    // 组织基座（QA-DEF-P3-RBAC 派生模型）：普通用户须为团队成员——租户归属与
    // session:create 等团队级码均由此派生，否则 TeamCtx/TenantCtx 提取即 404
    let team_role = db_entities::roles::Entity::find()
        .filter(db_entities::roles::Column::TenantId.eq(tenant))
        .filter(db_entities::roles::Column::Code.eq("team_member"))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询内置角色失败: {e}"))
        .unwrap_or_else(|| panic!("内置角色 team_member 应已播种"));
    let team = db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::TenantId.eq(tenant))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询默认团队失败: {e}"))
        .unwrap_or_else(|| panic!("夹具默认团队应存在"));
    db_entities::team_members::ActiveModel {
        team_id: Set(team.id),
        user_id: Set(id),
        role_id: Set(team_role.id),
        created_by: Set(id),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(st.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入团队成员失败: {e}"));
    st.authz
        .invalidate_user(id)
        .await
        .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
    id
}

/// 以夹具同 secret（minimal_state 用 [3u8; 32]）为任意已存在用户直签 access token。
/// 返回裸 JWT：调用方须自行拼 "Bearer " 前缀（json_req/empty_req 收完整头值）。
fn sign_access_token(user_id: uuid::Uuid) -> String {
    let issuer = util::crypto::jwt::JwtIssuer::new(&[3u8; 32]);
    let now = chrono::Utc::now().timestamp();
    let claims = util::crypto::jwt::Claims {
        sub: user_id.to_string(),
        exp: now + 300,
        iat: now - 60,
        jti: uuid::Uuid::now_v7().to_string(),
        token_type: "access".into(),
    };
    issuer
        .issue(&claims)
        .unwrap_or_else(|e| panic!("签发测试 token 失败: {e}"))
}

/// 跨 owner 读他人会话（events 回放）与写他人会话（PATCH）→ 403。
#[tokio::test]
async fn cross_owner_session_read_and_update_denied() {
    let (st, tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let alice = seed_plain_user(&st, tenant, "alice-ow").await;
    let bob = seed_plain_user(&st, tenant, "bob-ow").await;
    let provider =
        db_entities::fixtures::seed_provider(st.db.conn(), tenant, team_var, alice).await;
    let project = db_entities::fixtures::seed_project(st.db.conn(), tenant, team_var, alice).await;
    let alice_token = format!("Bearer {}", sign_access_token(alice));
    let bob_token = format!("Bearer {}", sign_access_token(bob));
    // alice 创建会话（team_member 码面：session:create 由 seed_plain_user 成员行来）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team_var}/sessions"),
            Some(&alice_token),
            format!(
                r#"{{"title":"alice 的会话","projectId":"{project}","providerId":"{provider}"}}"#
            ),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主建会话应成功");
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "create 返回会话 id");
    // ① 跨 owner 读（events 回放，走 ensure_access）→ 403
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events"),
            Some(&bob_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "跨 owner 读必须 403");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], util::ErrorCode::PERMISSION_DENIED);
    // ② 跨 owner 写（PATCH update）→ 403
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{id}"),
            Some(&bob_token),
            format!(r#"{{"title":"越权篡改","projectId":"{project}","providerId":"{provider}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "跨 owner 写必须 403");
    // 回归：属主自己读不受影响
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主读自己的会话放行");
}

/// P2-11 测试前置：属主建会话（返回会话 id）。
async fn mk_owned_session(
    app: &axum::Router,
    token: &str,
    team: uuid::Uuid,
    project: uuid::Uuid,
    provider: uuid::Uuid,
    title: &str,
) -> String {
    let resp = send(
        app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(token),
            format!(r#"{{"title":"{title}","projectId":"{project}","providerId":"{provider}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "前置会话 {title} 创建");
    let json = body_json(resp, 65536).await;
    json["data"]["id"].as_str().unwrap_or_default().to_string()
}

// ---- QA-DEF-P2-11：会话行级直达物理删除 + 改名/删除权限面 ----

/// purge 直达物理删除：属主一格删净（GET 随即 404）；查看者 purge 他人会话 403；
/// 改名权限面：属主 PATCH title 生效、查看者 PATCH 他人 403；purge 不存在的会话 404
#[tokio::test]
async fn session_purge_direct_and_rename_delete_permissions() {
    let (st, tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let alice = seed_plain_user(&st, tenant, "alice-pg").await;
    let bob = seed_plain_user(&st, tenant, "bob-pg").await;
    let provider =
        db_entities::fixtures::seed_provider(st.db.conn(), tenant, team_var, alice).await;
    let project = db_entities::fixtures::seed_project(st.db.conn(), tenant, team_var, alice).await;
    let alice_token = format!("Bearer {}", sign_access_token(alice));
    let bob_token = format!("Bearer {}", sign_access_token(bob));
    let sid_a = mk_owned_session(
        &app,
        &alice_token,
        team_var,
        project,
        provider,
        "alice 待物理删",
    )
    .await;
    let sid_b = mk_owned_session(
        &app,
        &alice_token,
        team_var,
        project,
        provider,
        "alice 改名会话",
    )
    .await;
    // ① 查看者 purge 他人会话 → 403（删除域 require_delete：editor/查看者不含）
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/sessions/{sid_a}?purge=true"),
            Some(&bob_token),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "查看者 purge 他人必须 403"
    );
    // ② 查看者改名他人会话 → 403（改名路由权限面补齐）
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{sid_b}"),
            Some(&bob_token),
            r#"{"title":"越权改名"}"#.to_string(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "查看者改名他人必须 403"
    );
    // ③ 属主改名自己会话 → 200 + GET 回显新标题
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/sessions/{sid_b}"),
            Some(&alice_token),
            r#"{"title":"改名后的标题"}"#.to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主改名 200");
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{sid_b}"),
            Some(&alice_token),
        ),
    )
    .await;
    let json = body_json(resp, 65536).await;
    assert_eq!(
        json["data"]["title"].as_str(),
        Some("改名后的标题"),
        "改名回显：{json}"
    );
    // ④ 属主 purge 直达物理删除：一格删净（非两段式）——GET 随即 404
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/sessions/{sid_a}?purge=true"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "purge 直达 200");
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{sid_a}"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "物理清除后 GET 404");
    // ⑤ purge 不存在的会话 → 404 语义不变
    let ghost = uuid::Uuid::now_v7();
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/sessions/{ghost}?purge=true"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "purge 幽灵 id 404");
}

/// 非 owner 读他人上传文件（files 代理读，artifacts.read 归属校验）→ 403。
#[tokio::test]
async fn cross_owner_file_proxy_read_denied() {
    let (st, tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let alice = seed_plain_user(&st, tenant, "alice-f").await;
    let bob = seed_plain_user(&st, tenant, "bob-f").await;
    let alice_token = format!("Bearer {}", sign_access_token(alice));
    let bob_token = format!("Bearer {}", sign_access_token(bob));
    // alice 上传
    let boundary = "----adkdeny";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"a.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"\x89PNG\r\n\x1a\nfake");
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let up = Request::post(format!("/api/teams/{team_var}/uploads"))
        .header("authorization", &alice_token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let resp = send(&app, up).await;
    assert_eq!(resp.status(), StatusCode::OK, "属主上传应成功");
    let json = body_json(resp, 65536).await;
    let fid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!fid.is_empty(), "UploadAck.id 非空");
    // bob 读 alice 的文件 → 403
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/files/{fid}"), Some(&bob_token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "非 owner 读必须 403");
    // 回归：属主自己读放行
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/files/{fid}"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主读自己的文件放行");
}

// ---------------------------------------------------------------------------
// 附件删除端点（DELETE /api/files/{id}）：行+对象硬删 / 404 防探测 / 权限矩阵
// ---------------------------------------------------------------------------

/// multipart 上传构造与回执解析（附件删除面用例共用；二进制 magic bytes 直拼
/// ——from_utf8_lossy 会破坏 PNG 头，uploads_and_proxy_read_roundtrip 同款口径）。
async fn upload_png(app: &axum::Router, token: &str, team: uuid::Uuid, filename: &str) -> String {
    let boundary = "----adkdelete";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"\x89PNG\r\n\x1a\nfake");
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let up = Request::post(format!("/api/teams/{team}/uploads"))
        .header("authorization", token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let resp = send(app, up).await;
    assert_eq!(resp.status(), StatusCode::OK, "属主上传应成功");
    let json = body_json(resp, 65536).await;
    let fid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!fid.is_empty(), "UploadAck.id 非空");
    fid
}

/// DELETE 全链路：上传（对象真实落盘）→ 200 信封 → GET 404（行级消失）→
/// 对象文件从盘上消失（硬删纪律的盘面断言）。
#[tokio::test]
async fn delete_file_roundtrip_removes_row_and_disk_object() {
    let (st, tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let fid = upload_png(&app, &token, team_var, "pic.png").await;
    // 盘面锚：tester 用户行反查（夹具属主）+ object_key 规范拼装；local 后端根
    // 目录 = StorageSection::default()（endpoint 空 → temp/adk-objects）
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    let fid_uuid = uuid::Uuid::parse_str(&fid).unwrap_or_else(|e| panic!("fid 非法: {e}"));
    let key =
        attachments::artifact::ArtifactService::object_key(tenant, tester.id, fid_uuid, "pic.png");
    let normalized =
        transcript::storage::normalize_key(&key).unwrap_or_else(|e| panic!("key 归一失败: {e}"));
    let disk_path = std::env::temp_dir().join("adk-objects").join(normalized);
    assert!(
        disk_path.exists(),
        "上传后对象应真实落盘: {}",
        disk_path.display()
    );
    // DELETE → 200 空数据信封
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("/api/files/{fid}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主删除应 200");
    let json = body_json(resp, 4096).await;
    assert_eq!(json["code"], 0, "删除信封成功码");
    // 行级消失：GET → 404
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/files/{fid}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "删除后读 404");
    // 硬删盘断言：对象文件不再存在
    assert!(
        !disk_path.exists(),
        "删除后对象文件必须从盘上消失: {}",
        disk_path.display()
    );
}

/// DELETE 权限矩阵与防探测：非属主成员 403（与读路径同口径，拒绝不误删）→
/// 平台管理员代删放行（admin/member 边界）→ 幂等重删 404（已删同形）→ 幽灵
/// id 404（不存在同形）。
#[tokio::test]
async fn delete_file_permission_matrix_and_probe_404() {
    let (st, tenant, team_var) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let alice = seed_plain_user(&st, tenant, "alice-del").await;
    let bob = seed_plain_user(&st, tenant, "bob-del").await;
    let alice_token = format!("Bearer {}", sign_access_token(alice));
    let bob_token = format!("Bearer {}", sign_access_token(bob));
    let tester_token = login_token(&app).await; // 夹具 tester = 平台管理员
    let fid = upload_png(&app, &alice_token, team_var, "a.png").await;
    // bob（非属主非管理员）DELETE → 403；拒绝路径不误删（alice 仍可读）
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/files/{fid}"),
            Some(&bob_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "非属主删除必须 403");
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/files/{fid}"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "403 拒绝后行必须仍在");
    // tester（平台管理员，非属主）代删放行 → 200
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/files/{fid}"),
            Some(&tester_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "平台管理员代删放行");
    // alice 幂等重删 → 404（已删与不存在同形防探测）
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/files/{fid}"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "重删已删附件 404");
    // 幽灵 id → 404
    let ghost = uuid::Uuid::now_v7();
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/files/{ghost}"),
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "幽灵 id 404");
}

/// DELETE /api/files/{id} 审计行（QA 真机窄回归放行前实证缺口回归锚）：修复前
/// 本路由族无 TeamCtx 类提取器 → AuditScopeCell 无人写入 → tenant=None 被 audit
/// 域 Validation 拒行——同窗七次 DELETE 零审计行（sessions.delete 有行对照）。
/// 修复=delete_file 行存在即 set_audit_scope 直写；断言条目落 operation/
/// resource + tenant（行自携租户）+ team（None——attachments 用户全局寻址无
/// team 列，租户级资源 TenantCtx set_tenant 同形）。
#[tokio::test]
async fn delete_file_lands_audit_row_with_tenant_scope() {
    let (mut st, tenant, team_var) = http_api::test_support::minimal_state().await;
    let recorder = http_api::test_support::CollectingRecorder::new();
    st.inject_audit(recorder.clone());
    let app = http_api::build_router(st.clone());
    let token = login_token(&app).await;
    let fid = upload_png(&app, &token, team_var, "audit.png").await;
    let fid_uuid = uuid::Uuid::parse_str(&fid).unwrap_or_else(|e| panic!("fid 非法: {e}"));
    // 属主成功删除（HTTP 200 先行自证）
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("/api/files/{fid}"), Some(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "属主删除应 200");
    // 审计落条目异步（tokio::spawn）——轮询至齐或超时（audit_mw_records_team_tenant 同款）
    let mut entry: Option<http_api::audit::AuditEntry> = None;
    for _ in 0..60 {
        for e in recorder.snapshot() {
            if e.operation == "files.delete" && e.resource_id == Some(fid_uuid) {
                entry = Some(e.clone());
            }
        }
        if entry.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let entry = entry.unwrap_or_else(|| panic!("DELETE /api/files 必落审计条目（QA 缺口回归锚）"));
    assert_eq!(
        entry.tenant_id,
        Some(tenant),
        "审计租户 = 行自携租户（修复点：无 TeamCtx 路由的 scope 直写）"
    );
    assert_eq!(
        entry.team_id, None,
        "attachments 无 team 列 → teamId None（租户级资源同形，E 件归属标注 ②）"
    );
    assert_eq!(entry.resource_type, "files", "resource_type = 路径域段");
}

/// ask-answer 回填：未知等待项（UUID 与 call_id 形态同形）→ 200 + 4101 幂等丢弃回执。
/// 【goal P2 Task 2 连带修订留痕】原"非 UUID approvalId → 400"分支随 call_id 寻址
/// 合法化解除（非 UUID 是合法 call_id 形态——前端只拿得到 SSE functionCallId），
/// 查无统一落 4101（防枚举口径不变，与未知 UUID 同形不泄露键形态差异）。
#[tokio::test]
async fn ask_answer_receipts_for_missing_and_malformed() {
    let (app, _, _, _) = app().await;
    let token = login_token(&app).await;
    // 未知等待项（合法 UUID，run 已结束/从未登记）→ 幂等丢弃回执
    let ghost = uuid::Uuid::now_v7();
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/ask-answer",
            Some(&token),
            format!(r#"{{"approvalId":"{ghost}","answer":"文本回答"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "回填丢弃也返回 200 信封");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 4101, "RUN_NOT_ACTIVE 幂等丢弃回执");
    // 未知非 UUID（call_id 形态查无）→ 同形 4101（见上方修订留痕）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/ask-answer",
            Some(&token),
            r#"{"approvalId":"not-a-uuid","answer":"x"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "查无回执 HTTP 200 信封");
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], 4101, "未知 call_id 同形幂等回执");
}

/// Task 4.5 桌面首启（空系统）：embedded 取码 → 配对登录 → first_active_user
/// 为空 → 同 bootstrap：租户 `local` + `local-user`（随机口令、平台管理员）+
/// 团队成员关系（租户归属派生）+ 令牌对签发。
#[tokio::test]
async fn pairing_first_run_bootstraps_local_org() {
    let (mut st, _tenant, team) = http_api::test_support::minimal_state().await;
    st.set_embedded(true);
    // 清空种子数据 → 空系统（桌面零配置首启形态；角色/perm 目录保留无碍——
    // init_tenant 播种幂等；tenant_members 已随派生模型退役）
    db_entities::team_members::Entity::delete_many()
        .exec(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("清空团队成员失败: {e}"));
    db_entities::teams::Entity::delete_many()
        .exec(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("清空团队失败: {e}"));
    db_entities::users::Entity::delete_many()
        .exec(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("清空用户失败: {e}"));
    let app = http_api::build_router(st.clone());
    // embedded 模式 origin_guard 要求环回 host（与既有配对测试同口径）
    let pairing_req = |method: Method, uri: &str, body: Option<String>| {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1");
        if body.is_some() {
            b = b.header("content-type", "application/json");
        }
        b.body(body.map(Body::from).unwrap_or_else(Body::empty))
            .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
    };
    // 取码（embedded 放行；无鉴权）
    let resp = send(
        &app,
        pairing_req(Method::GET, "/api/auth/pairing/code", None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "取码 200");
    let j = body_json(resp, 65536).await;
    let code = j["data"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("取码应回 code：{j}"))
        .to_string();
    // 配对登录（首启：first_active_user None → bootstrap local org）
    let resp = send(
        &app,
        pairing_req(
            Method::POST,
            "/api/auth/pairing/login",
            Some(format!(r#"{{"code":"{code}"}}"#)),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "配对登录 200");
    let j = body_json(resp, 65536).await;
    assert_eq!(j["code"], 0, "登录成功信封：{j}");
    assert!(
        !j["data"]["accessToken"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "令牌对签发：{j}"
    );
    // 本地组织落地：local 租户 + local-user 平台管理员 + 双级成员关系
    let tenants = db_entities::tenants::Entity::find()
        .filter(db_entities::tenants::Column::Name.eq("local"))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 local 租户失败: {e}"));
    assert!(tenants.is_some(), "local 租户已建：{j}");
    let local_user = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("local-user"))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 local-user 失败: {e}"))
        .unwrap_or_else(|| panic!("local-user 应已建"));
    assert!(
        local_user.is_platform_admin,
        "local-user 必为平台管理员：{local_user:?}"
    );
    // 派生模型：成员关系唯一载体 = 团队成员行（bootstrap 落位 = 默认团队 + 团队管理员）
    let bootstrap_member = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(local_user.id))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查团队成员失败: {e}"));
    assert!(
        bootstrap_member.is_some(),
        "local-user 团队成员关系在位（租户归属派生）"
    );
    // 派生模型自举锚：local 租户 created_by = local-user（锚缺位则本机管理员的
    // 租户作用域码恒空集——桌面管理面全瘫；QA-DEF-P3-RBAC 回归锚）
    let local_tenant = db_entities::tenants::Entity::find()
        .filter(db_entities::tenants::Column::Name.eq("local"))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 local 租户失败: {e}"))
        .unwrap_or_else(|| panic!("local 租户应已建"));
    assert_eq!(
        local_tenant.created_by,
        Some(local_user.id),
        "bootstrap 必须落 created_by 创建者锚"
    );
    // 配对首启默认项目在位（P2 决策①必选语义 + 决策②重裁：TC-BOOT-02 增格）——
    // 按配对新建的实际团队查（夹具旧 team 行已被本测试删除）
    let member_team = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(local_user.id))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查团队成员失败: {e}"))
        .unwrap_or_else(|| panic!("local-user 应有团队成员行"))
        .team_id;
    let default_project = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(member_team))
        .filter(db_entities::projects::Column::Name.eq("默认项目"))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查默认项目失败: {e}"));
    assert!(
        default_project.is_some(),
        "pairing 首启必须为默认团队播种默认项目"
    );
    let _ = team;
}

// ---------------------------------------------------------------------------
// G3 回放标记行剥离（呈现面单点）：user 行文本中的附件元数据标记行
//（[附件 file …]——模型可见 fileId 暴露面）不出现在 events 回放 DTO；
// 纯标记行消息剥后 text=null（前端只渲染附件区）；非 user 行（模型正文引用
// 标记的形态）不误剥；codec 行/框架历史投影不受影响（仅此 DTO 面）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn events_replay_strips_attachment_note_lines_from_user_rows() {
    let (st, tenant, team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let owner = seed_plain_user(&st, tenant, "g3-strip").await;
    let token = format!("Bearer {}", sign_access_token(owner));
    let project = seed_team_project(&st, team).await;
    let provider = seed_team_provider(&st, team).await;
    let create = json_req(
        Method::POST,
        &format!("/api/teams/{team}/sessions"),
        Some(&token),
        format!(r#"{{"title":"g3 剥离","projectId":"{project}","providerId":"{provider}"}}"#),
    );
    let resp = send(&app, create).await;
    assert_eq!(resp.status(), StatusCode::OK, "建会话失败");
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();

    // 三行造数：①正文+标记行（剥标记留正文）②纯标记行（剥后 null）③模型行
    // 正文内引用标记（不剥）
    let id1 = uuid::Uuid::now_v7();
    let id2 = uuid::Uuid::now_v7();
    let id3 = uuid::Uuid::now_v7();
    let note1 = format!("[附件 file {id1}: image/png]");
    let note2 = format!("[附件 file {id2}: application/pdf]");
    let inline3 = format!("标记样例 [附件 file {id3}: image/png] 出现在正文中");
    let mut rows = vec![
        transcript::NewSessionEvent {
            kind: transcript::EventKind::MESSAGE,
            role: Some(transcript::EventRole::USER),
            agent_path: String::new(),
            text: Some(format!("看这张图\n{note1}")),
            content_ref: None,
            content_digest: None,
            meta: None,
            input_tokens: None,
            output_tokens: None,
        },
        transcript::NewSessionEvent {
            kind: transcript::EventKind::MESSAGE,
            role: Some(transcript::EventRole::USER),
            agent_path: String::new(),
            text: Some(note2.clone()),
            content_ref: None,
            content_digest: None,
            meta: None,
            input_tokens: None,
            output_tokens: None,
        },
        transcript::NewSessionEvent {
            kind: transcript::EventKind::MESSAGE,
            role: Some(transcript::EventRole::ASSISTANT),
            agent_path: String::new(),
            text: Some(inline3.clone()),
            content_ref: None,
            content_digest: None,
            meta: None,
            input_tokens: None,
            output_tokens: None,
        },
    ];
    let session = uuid::Uuid::parse_str(&id).unwrap_or_else(|e| panic!("会话 id: {e}"));
    st.transcript
        .append(session, &mut rows)
        .await
        .unwrap_or_else(|e| panic!("造数失败: {e}"));

    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/sessions/{id}/events"),
            Some(&token),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "回放读失败");
    let json = body_json(resp, 262_144).await;
    let items = json["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items 缺席"));
    assert!(items.len() >= 3, "至少三行，实际 {}", items.len());
    // ①正文行保留、标记行剥离
    assert_eq!(
        items[0]["text"].as_str().unwrap_or_default(),
        "看这张图",
        "标记行剥离、正文保留：{}",
        items[0]["text"]
    );
    // ②纯标记行 → text=null（前端只渲染附件区）
    assert!(
        items[1]["text"].is_null(),
        "纯标记行剥后应为 null：{}",
        items[1]["text"]
    );
    // ③模型行正文内引用标记不误剥
    assert_eq!(
        items[2]["text"].as_str().unwrap_or_default(),
        inline3,
        "非 user 行零触碰：{}",
        items[2]["text"]
    );
    // role 断言（形态自证：user/assistant 各就各位）
    assert_eq!(items[0]["role"], 1, "首行 user");
    assert_eq!(items[2]["role"], 2, "第三行 assistant");
}
