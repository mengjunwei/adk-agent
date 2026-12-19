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
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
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

/// POST /api/teams/{team}/skills（管理员 token）。
async fn post_skill(
    state: &http_api::state::AppState,
    team: Uuid,
    user: Uuid,
    body: serde_json::Value,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::post(format!("/api/teams/{team}/skills"))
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

async fn get_list(
    state: &http_api::state::AppState,
    team: Uuid,
    user: Uuid,
) -> axum::response::Response {
    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/teams/{team}/skills"))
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
    let (state, team, user) = state_with_tester().await;
    let resp = post_skill(
        &state,
        team,
        user,
        serde_json::json!({ "slug": "route-demo", "displayName": "路由演示", "content": valid_skill_md() }),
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

    let resp = get_list(&state, team, user).await;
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
    let (state, team, user) = state_with_tester().await;
    // 无 frontmatter 的裸文本（校验链 ② 框架解析失败）
    let resp = post_skill(
        &state,
        team,
        user,
        serde_json::json!({ "slug": "route-demo", "displayName": "路由演示", "content": "没有 frontmatter 的正文" }),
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
    let (state, team, user) = state_with_tester().await;
    let id = create_route_demo(&state, team, user).await;

    let app = http_api::build_router(state.clone());
    let req = Request::patch(format!("/api/teams/{team}/skills/{id}"))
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
    let status = resp.status();
    let j = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "PATCH 应 200：{j}");

    let resp = get_list(&state, team, user).await;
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
    let (state, team, user) = state_with_tester().await;
    let id = create_route_demo(&state, team, user).await;

    let app = http_api::build_router(state.clone());
    let req = Request::get(format!("/api/teams/{team}/skills/{id}/content"))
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
    let status = resp.status();
    let json = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "content 回读 200：{json}");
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
    let (state, team, user) = state_with_tester().await;
    let id = create_route_demo(&state, team, user).await;

    let app = http_api::build_router(state.clone());
    let req = Request::delete(format!("/api/teams/{team}/skills/{id}"))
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
    let status = resp.status();
    let j = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "DELETE 应 200：{j}");

    let resp = get_list(&state, team, user).await;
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
    let (state, team, user) = state_with_tester().await;
    create_route_demo(&state, team, user).await;

    // 非成员（无任何团队成员行的局外人账号）打团队域列表 → TeamCtx 404（防探测，
    // 与不存在同形——组织基座 §5.1 失败语义）。派生模型下 tester 是创建者锚 +
    // 团队行持有者，恒有准入，不能再当「非成员」观察者。
    let outsider_user = {
        let id = uuid::Uuid::now_v7();
        db_entities::users::ActiveModel {
            id: sea_orm::Set(id),
            username: sea_orm::Set(Some("skill-outsider".into())),
            deleted_username: sea_orm::Set(None),
            password_hash: sea_orm::Set("test-only".into()),
            display_name: sea_orm::Set("技能局外".into()),
            is_platform_admin: sea_orm::Set(false),
            created_at: sea_orm::Set(chrono::Utc::now()),
            deleted_at: sea_orm::Set(None),
            disabled_at: sea_orm::Set(None),
        }
        .insert(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("插入局外人失败: {e}"));
        state
            .authz
            .invalidate_user(id)
            .await
            .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
        id
    };
    let resp = get_list(&state, team, outsider_user).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "非团队成员 404（防探测合并）"
    );

    // 成员缺 skill:manage（team_member 只有 read/use）：新建必须 403；
    // 列表门按 §5.2 降为 skill:read → 200 可见（团队可见行）
    let mate_user = {
        let id = uuid::Uuid::now_v7();
        db_entities::users::ActiveModel {
            id: sea_orm::Set(id),
            username: sea_orm::Set(Some("skill-mate".into())),
            deleted_username: sea_orm::Set(None),
            password_hash: sea_orm::Set("test-only".into()),
            display_name: sea_orm::Set("技能队友".into()),
            is_platform_admin: sea_orm::Set(false),
            created_at: sea_orm::Set(chrono::Utc::now()),
            deleted_at: sea_orm::Set(None),
            disabled_at: sea_orm::Set(None),
        }
        .insert(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("插入队友失败: {e}"));
        let tenant = db_entities::tenants::Entity::find()
            .one(state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查租户失败: {e}"))
            .unwrap_or_else(|| panic!("夹具租户应存在"));
        let team_role = db_entities::roles::Entity::find()
            .filter(db_entities::roles::Column::TenantId.eq(tenant.id))
            .filter(db_entities::roles::Column::Code.eq("team_member"))
            .one(state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查角色失败: {e}"))
            .unwrap_or_else(|| panic!("内置角色 team_member 应已播种"));
        db_entities::team_members::ActiveModel {
            team_id: sea_orm::Set(team),
            user_id: sea_orm::Set(id),
            role_id: sea_orm::Set(team_role.id),
            created_by: sea_orm::Set(id),
            created_at: sea_orm::Set(chrono::Utc::now()),
        }
        .insert(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("插入团队成员失败: {e}"));
        state
            .authz
            .invalidate_user(id)
            .await
            .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
        id
    };
    let resp = get_list(&state, team, mate_user).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "team_member 列表门为 skill:read → 200"
    );
    let resp = post_skill(
        &state,
        team,
        mate_user,
        serde_json::json!({ "slug": "mate-skill", "displayName": "队友技能", "content": valid_skill_md() }),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "成员缺 skill:manage 新建必须 403"
    );

    // 无 token：Bearer 提取器 401（既有鉴权面）
    let app = http_api::build_router(state);
    let req = Request::get(format!("/api/teams/{team}/skills"))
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

/// minimal_state（skill 域服务随 feature 默认装配）+ 默认团队 id + 夹具用户 id。
async fn state_with_tester() -> (http_api::state::AppState, Uuid, Uuid) {
    let (state, _tenant, team) = http_api::test_support::minimal_state().await;
    let user = tester_user_id(state.db.conn()).await;
    (state, team, user)
}

/// 创建 route-demo skill 并返回 id（复用合法 frontmatter；失败即 panic 呈现）。
async fn create_route_demo(state: &http_api::state::AppState, team: Uuid, user: Uuid) -> Uuid {
    let resp = post_skill(
        state,
        team,
        user,
        serde_json::json!({ "slug": "route-demo", "displayName": "路由演示", "content": valid_skill_md() }),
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
