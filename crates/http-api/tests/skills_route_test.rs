//! skill 管理 API 路由测试（二期 skill P2 Task 4）：五端点 REST 面（POST 创建/
//! GET 列表无 content/PATCH 启停/GET 全文/DELETE）+ 坏 frontmatter 校验拒绝
//! （设计语义 422；既有 error_map 分段 1001 参数段落 400——与 mcp/schedules
//! 校验失败同形态，分段映射协议面不变）+ skill:manage 权限门（无权限 403/
//! 无 token 401 既有鉴权面回归）。
//! 夹具形态：goals_route_test 同款（minimal_state，skill 域服务随 feature
//! 默认装配——test_support 内临时物化根）。断言形态纪律：panic! 宏 /
//! unwrap_or_default，禁 unwrap/expect。
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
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

/// 夹具用户（tester）的 user_id（AuthPrincipal 的判定源头）。
async fn tester_user_id(conn: &DatabaseConnection) -> Uuid {
    let m = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(conn)
        .await
        .ok()
        .flatten();
    m.unwrap_or_else(|| panic!("夹具用户 tester 应存在")).id
}

/// 合法 skill 全文（frontmatter name 与 slug 双名一致——校验链 ③）。
fn valid_skill_md() -> String {
    "---\nname: route-demo\ndescription: Route test skill\nversion: 1.0.0\n---\n\n# route-demo\n\n正文。\n".into()
}

/// POST /api/skills（管理员 token）。
async fn post_skill(
    state: &http_api::state::AppState,
    user: Uuid,
    body: serde_json::Value,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::post("/api/skills")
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

async fn get_list(state: &http_api::state::AppState, user: Uuid) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::get("/api/skills")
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
// 用例 1：POST 创建 → 200 id；GET 列表 → 1 条 DTO（无 content 字段）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn create_and_list_skill_roundtrip() {
    let (state, _tenant, user) = state_with_tester().await;
    let resp = post_skill(
        &state,
        user,
        serde_json::json!({ "slug": "route-demo", "content": valid_skill_md() }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "create 应 200");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0, "信封 200：{json}");
    let id = json["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("create 回执应带 id：{json}"))
        .to_string();
    assert!(Uuid::parse_str(&id).is_ok(), "id 应为 UUID 字符串：{id}");

    let resp = get_list(&state, user).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    let items = json["data"]
        .as_array()
        .unwrap_or_else(|| panic!("list data 应为数组：{json}"));
    assert_eq!(items.len(), 1, "应恰好 1 条：{json}");
    let item = &items[0];
    assert_eq!(item["slug"], "route-demo", "slug 回读：{json}");
    assert_eq!(
        item["description"], "Route test skill",
        "冗余列回读：{json}"
    );
    assert_eq!(
        item["allowedTools"],
        serde_json::json!([]),
        "allowedTools camelCase：{json}"
    );
    assert!(
        item["enabled"].as_bool().unwrap_or(false),
        "创建默认启用：{json}"
    );
    assert!(
        !item
            .as_object()
            .map(|m| m.contains_key("content"))
            .unwrap_or(true),
        "列表 DTO 不得携带 content 全文：{json}"
    );
}

// ---------------------------------------------------------------------------
// 用例 2：坏 frontmatter 校验拒绝（设计语义 422；既有映射 1001 参数段 → 400）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn create_invalid_rejected_by_validation() {
    let (state, _tenant, user) = state_with_tester().await;
    // 无 frontmatter 的裸文本（校验链 ② 框架解析失败）
    let resp = post_skill(
        &state,
        user,
        serde_json::json!({ "slug": "route-demo", "content": "没有 frontmatter 的正文" }),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "校验拒绝走参数段既有映射（设计语义 422 落 400——与 mcp 校验失败同形态，不改分段协议）"
    );
}

// ---------------------------------------------------------------------------
// 用例 3：PATCH enabled 翻转 → 列表 enabled=false
// ---------------------------------------------------------------------------

#[tokio::test]
async fn patch_enabled_toggles() {
    let (state, _tenant, user) = state_with_tester().await;
    let id = create_route_demo(&state, user).await;

    let app = http_api::build_router(state.clone());
    let req = Request::patch(format!("/api/skills/{id}"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .header("content-type", "application/json")
        .body(Body::from(r#"{"enabled":false}"#))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK, "PATCH 应 200");

    let resp = get_list(&state, user).await;
    let json = body_json(resp).await;
    let items = json["data"]
        .as_array()
        .unwrap_or_else(|| panic!("list data 应为数组：{json}"));
    assert_eq!(items.len(), 1, "禁用表行保留：{json}");
    assert!(
        !items[0]["enabled"].as_bool().unwrap_or(true),
        "PATCH 后应 enabled=false：{json}"
    );
}

// ---------------------------------------------------------------------------
// 用例 4：GET /content 全文回读
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_content_returns_fulltext() {
    let (state, _tenant, user) = state_with_tester().await;
    let id = create_route_demo(&state, user).await;

    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/skills/{id}/content"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(
        json["data"]["content"],
        valid_skill_md(),
        "全文回读逐字节一致：{json}"
    );
}

// ---------------------------------------------------------------------------
// 用例 5：DELETE → 列表空
// ---------------------------------------------------------------------------

#[tokio::test]
async fn delete_skill() {
    let (state, _tenant, user) = state_with_tester().await;
    let id = create_route_demo(&state, user).await;

    let app = http_api::build_router(state.clone());
    let req = Request::delete(format!("/api/skills/{id}"))
        .header(
            "authorization",
            format!("Bearer {}", signed_access_token(user)),
        )
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK, "DELETE 应 200");

    let resp = get_list(&state, user).await;
    let json = body_json(resp).await;
    assert!(
        json["data"].as_array().map(Vec::is_empty).unwrap_or(false),
        "删除后列表应为空：{json}"
    );
}

// ---------------------------------------------------------------------------
// 用例 6：权限门——无 skill:manage 403 / 无 token 401（既有权限面回归形态）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn route_requires_skill_manage_perm() {
    let (state, _tenant, user) = state_with_tester().await;
    create_route_demo(&state, user).await;

    // 无 skill:manage 权限：管理员降级为普通用户（is_admin=false 且无角色——
    // GrantsBook 默认拒绝语义）
    state.downgrade_to_normal_user().await;
    let resp = get_list(&state, user).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "无 skill:manage 必须 403"
    );

    // 无 token：Bearer 提取器 401（既有鉴权面）
    let app = http_api::build_router(state);
    let req = Request::get("/api/skills")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "无 token 必须 401");
}

// ---------------------------------------------------------------------------
// 夹具组合
// ---------------------------------------------------------------------------

/// minimal_state（skill 域服务随 feature 默认装配）+ 夹具用户 id。
async fn state_with_tester() -> (http_api::state::AppState, Uuid, Uuid) {
    let (state, tenant) = http_api::test_support::minimal_state().await;
    let user = tester_user_id(state.db.conn()).await;
    (state, tenant, user)
}

/// 创建 route-demo skill 并返回 id（复用合法 frontmatter；失败即 panic 呈现）。
async fn create_route_demo(state: &http_api::state::AppState, user: Uuid) -> Uuid {
    let resp = post_skill(
        state,
        user,
        serde_json::json!({ "slug": "route-demo", "content": valid_skill_md() }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "前置 create 应 200");
    let json = body_json(resp).await;
    let id = json["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("前置 create 回执应带 id：{json}"))
        .to_string();
    Uuid::parse_str(&id).unwrap_or_else(|_| panic!("前置 id 应为 UUID：{id}"))
}
