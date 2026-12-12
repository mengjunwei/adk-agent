//! 端点组 B 行为测试（Task 12）：providers/models CRUD 与密钥脱敏 / probe、
//! MCP 管理 CRUD 与 ghost probe 404、shell 规则优先级排序、perm-tree 只读、
//! 管理面权限码门控（非管理员 403）。
//! 风格约束：测试体内禁 unwrap()/expect()——构造与请求错误一律
//! `unwrap_or_else(|e| panic!("...: {e}"))` 或 `unwrap_or_default()` 透出（workspace lints）。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tower::ServiceExt;

async fn app() -> axum::Router {
    let (st, _) = http_api::test_support::minimal_state().await;
    http_api::build_router(st)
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

/// 空体请求构造（GET/DELETE/probe）。
fn empty_req(method: Method, url: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(url);
    if let Some(t) = token {
        b = b.header("authorization", t);
    }
    b.body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

/// 登录取 access token（夹具用户 tester/pw123456），返回 "Bearer {jwt}"。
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

#[tokio::test]
async fn providers_crud_masks_api_key() {
    let app = app().await;
    let t = login_token(&app).await;
    // 创建：明文 apiKey 入库（信封加密），响应仅回 keySuffix（末 5 位）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/providers",
            Some(&t),
            r#"{"name":"openai","protocol":1,"baseUrl":"https://api.openai.com","apiKey":"sk-live-abcdefgh123456"}"#
                .into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    let id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "create 返回 provider id");
    assert_eq!(
        json["data"]["keySuffix"].as_str().unwrap_or_default(),
        "23456",
        "仅回显 key 末 5 位"
    );
    // 列表任何响应不得出现明文密钥
    let resp = send(&app, empty_req(Method::GET, "/api/providers", Some(&t))).await;
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert!(
        !text.contains("sk-live-abcdefgh123456"),
        "明文密钥不得出现在任何响应"
    );
    // probe：baseUrl 为公网但测试环境无外联——断言不 500 崩溃（探测失败折叠为
    // 200 + ok:false 或分段错误，均属可接受结论）
    let resp = send(
        &app,
        empty_req(
            Method::POST,
            &format!("/api/providers/{id}/probe"),
            Some(&t),
        ),
    )
    .await;
    let json = body_json(resp, 65536).await;
    assert!(
        json["code"].as_i64().unwrap_or(0) >= 6000
            || json["data"]["ok"].as_bool() == Some(false)
            || json["code"].as_i64() == Some(0),
        "probe 结论必须是分段错误或折叠探测结果：{json}"
    );
}

#[tokio::test]
async fn models_crud_with_provider_link() {
    let app = app().await;
    let t = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/providers",
            Some(&t),
            r#"{"name":"p1","protocol":1,"baseUrl":"https://api.example.com","apiKey":"sk-x"}"#
                .into(),
        ),
    )
    .await;
    let json = body_json(resp, 65536).await;
    let pid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!pid.is_empty(), "前置 provider 创建成功");
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/models",
            Some(&t),
            format!(r#"{{"providerId":"{pid}","modelKey":"gpt-x","displayName":"GPT X"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    let mid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!mid.is_empty(), "create 返回 model id");
    // patch 置默认（自引用：default_chat_model_id = 本行 id）
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/models/{mid}"),
            Some(&t),
            r#"{"isDefault":true}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // 列表回显 isDefault
    let resp = send(&app, empty_req(Method::GET, "/api/models", Some(&t))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1);
    assert!(
        items
            .first()
            .is_some_and(|m| m["isDefault"].as_bool() == Some(true)),
        "patch 置默认后列表回显 isDefault：{items:?}"
    );
}

#[tokio::test]
async fn mcp_servers_crud_and_probe_notfound() {
    let app = app().await;
    let t = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/mcp-servers",
            Some(&t),
            r#"{"slug":"fetch","transport":1,"command":"npx","args":["-y","mcp-server-fetch"],"env":{}}"#
                .into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "mcp feature 开启时可用");
    // ghost probe（未登记 id）→ 404
    let ghost = empty_req(
        Method::POST,
        &format!("/api/mcp-servers/{}/probe", uuid::Uuid::now_v7()),
        Some(&t),
    );
    let resp = send(&app, ghost).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn shell_rules_crud_ordered_by_priority() {
    let app = app().await;
    let t = login_token(&app).await;
    for (priority, pattern) in [(10, "rm -rf *"), (5, "git status")] {
        let create = json_req(
            Method::POST,
            "/api/shell-rules",
            Some(&t),
            format!(r#"{{"priority":{priority},"pattern":"{pattern}","action":0,"enabled":true}}"#),
        );
        let resp = send(&app, create).await;
        assert_eq!(resp.status(), StatusCode::OK, "create priority={priority}");
    }
    let resp = send(&app, empty_req(Method::GET, "/api/shell-rules", Some(&t))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 2);
    assert_eq!(
        items
            .first()
            .and_then(|m| m["priority"].as_i64())
            .unwrap_or(0),
        5,
        "priority 升序在前"
    );
}

#[tokio::test]
async fn perm_tree_readonly_no_post_route() {
    let app = app().await;
    let t = login_token(&app).await;
    let resp = send(&app, empty_req(Method::GET, "/api/perm-tree", Some(&t))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), authz::perms::CATALOG.len(), "种子即全部权限码");
    let post = send(&app, empty_req(Method::POST, "/api/perm-tree", Some(&t))).await;
    assert_eq!(
        post.status(),
        StatusCode::METHOD_NOT_ALLOWED,
        "只读端点无写路径"
    );
}

#[tokio::test]
async fn admin_endpoints_require_permission() {
    // minimal_state 的 tester 是 is_admin=true（角色链短路放行）；此处降级为
    // 普通用户（is_admin=false 且无角色）校验 403
    let (st, _) = http_api::test_support::minimal_state().await;
    st.downgrade_to_normal_user().await;
    let app = http_api::build_router(st);
    let t = login_token(&app).await;
    // 用户创建需要 org:manage
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/users",
            Some(&t),
            r#"{"username":"bob","password":"pw123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "无 org:manage 必须 403"
    );
    // 租户创建需要 tenant:manage
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/tenants",
            Some(&t),
            r#"{"name":"t2"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---- 审查 I4：唯一默认语义（置第二个默认后首行不再是默认） ----

/// 建一个 provider 返回 id（模型域测试公共前置）。
async fn create_provider_id(app: &axum::Router, t: &str) -> String {
    let resp = send(
        app,
        json_req(
            Method::POST,
            "/api/providers",
            Some(t),
            r#"{"name":"p","protocol":1,"baseUrl":"https://api.example.com"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "前置 provider 创建成功");
    let json = body_json(resp, 65536).await;
    let pid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!pid.is_empty(), "provider id 必须回显");
    pid
}

/// 建一个 model 返回 id。
async fn create_model_id(app: &axum::Router, t: &str, pid: &str, key: &str) -> String {
    let resp = send(
        app,
        json_req(
            Method::POST,
            "/api/models",
            Some(t),
            format!(r#"{{"providerId":"{pid}","modelKey":"{key}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "前置 model 创建成功");
    let json = body_json(resp, 65536).await;
    let mid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!mid.is_empty(), "model id 必须回显");
    mid
}

/// 读模型列表 (modelKey → isDefault) 映射。
async fn default_map(app: &axum::Router, t: &str) -> Vec<(String, bool)> {
    let resp = send(app, empty_req(Method::GET, "/api/models", Some(t))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    json["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            (
                m["modelKey"].as_str().unwrap_or_default().to_string(),
                m["isDefault"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

#[tokio::test]
async fn setting_second_default_clears_first() {
    let app = app().await;
    let t = login_token(&app).await;
    let pid = create_provider_id(&app, &t).await;
    let m1 = create_model_id(&app, &t, &pid, "m1").await;
    let m2 = create_model_id(&app, &t, &pid, "m2").await;
    // m1 置默认
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/models/{m1}"),
            Some(&t),
            r#"{"isDefault":true}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // m2 置默认：修复前 UNIQUE(tenant, default_chat_model_id) 唯一冲突落 503
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/models/{m2}"),
            Some(&t),
            r#"{"isDefault":true}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "后置默认必须成功（唯一默认收敛）"
    );
    // m1 不再是默认，m2 是唯一默认
    let map = default_map(&app, &t).await;
    let defaults: Vec<_> = map.iter().filter(|(_, d)| *d).collect();
    assert_eq!(defaults.len(), 1, "同租户只允许一个默认：{map:?}");
    assert!(
        map.iter().any(|(k, d)| k == "m2" && *d),
        "最后设置者必须胜出：{map:?}"
    );
    assert!(
        map.iter().all(|(k, d)| k == "m1" && !*d || k == "m2"),
        "m1 必须被清默认：{map:?}"
    );
}

// ---- 审查 I5：模型-提供者跨租户关联拒绝（400 参数错误而非 FK 503） ----

#[tokio::test]
async fn create_model_rejects_cross_tenant_provider() {
    use sea_orm::{ActiveModelTrait, Set};
    let (st, _) = http_api::test_support::minimal_state().await;
    // 其它租户整套组织（tenants+users+teams）+ 其名下 provider 行（FK 合法、
    // 租户不匹配；供应商行自组织基座迁移起挂团队）
    let other = db_entities::fixtures::seed_org_new(st.db.conn(), false).await;
    let other_pid = uuid::Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(other_pid),
        tenant_id: Set(other.tenant),
        name: Set("foreign".into()),
        protocol: Set(1),
        base_url: Set(String::new()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(other.team),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        owner_user_id: Set(other.owner),
    }
    .insert(st.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入他租户 provider 失败: {e}"));
    let app = http_api::build_router(st);
    let t = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/models",
            Some(&t),
            format!(r#"{{"providerId":"{other_pid}","modelKey":"m"}}"#),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "跨租户 provider id 必须参数校验拒绝"
    );
    let json = body_json(resp, 65536).await;
    assert_eq!(json["code"], util::ErrorCode::INVALID_PARAM);
}

// ---- 审查 I6：delete_role 路由补挂（此前 handler 已实现但不可达） ----

#[tokio::test]
async fn role_delete_route_reachable() {
    let app = app().await;
    let t = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/roles",
            Some(&t),
            r#"{"code":"ops"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    let rid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!rid.is_empty(), "role id 必须回显");
    // DELETE /api/roles/{id}：修复前无路由 → 405，不可达死代码
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("/api/roles/{rid}"), Some(&t)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "delete_role 必须可达");
    // 列表确认已删
    let resp = send(&app, empty_req(Method::GET, "/api/roles", Some(&t))).await;
    let json = body_json(resp, 1024 * 1024).await;
    let codes: Vec<_> = json["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|m| m["code"].as_str().map(|s| s.to_string()))
        .collect();
    assert!(
        !codes.contains(&"ops".to_string()),
        "删除后列表不得含该角色：{codes:?}"
    );
}

// ---- 审查 M2：凭证解密失败跳过匿名探测 ----

#[tokio::test]
async fn probe_with_undecryptable_key_skips_anonymous_probe() {
    use sea_orm::{ActiveModelTrait, Set};
    let (st, tenant) = http_api::test_support::minimal_state().await;
    let pid = uuid::Uuid::now_v7();
    // 伪造密文：信封 AAD 绑定行身份，乱字节必解密失败；base_url 用公网字面量
    // IP（守卫必过，离线无 DNS），确保失败发生在凭证解密而非网络/守卫层。
    // 供应商行自组织基座迁移起挂团队——属主取夹具 tester，补 teams 父行。
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询夹具用户失败: {e}"))
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
    let team = db_entities::fixtures::seed_team(st.db.conn(), tenant, tester.id).await;
    db_entities::llm_providers::ActiveModel {
        id: Set(pid),
        tenant_id: Set(tenant),
        name: Set("broken-key".into()),
        protocol: Set(1),
        base_url: Set("https://8.8.8.8".into()),
        api_key_enc: Set(Some(vec![1u8, 2, 3, 4])),
        key_suffix: Set(Some("wxyz9".into())),
        enabled: Set(true),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        owner_user_id: Set(tester.id),
    }
    .insert(st.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入伪密文 provider 失败: {e}"));
    let app = http_api::build_router(st);
    let t = login_token(&app).await;
    let resp = send(
        &app,
        empty_req(
            Method::POST,
            &format!("/api/providers/{pid}/probe"),
            Some(&t),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 65536).await;
    assert_eq!(
        json["data"]["ok"].as_bool(),
        Some(false),
        "解密失败必须折叠为探测失败：{json}"
    );
    let msg = json["data"]["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("解密失败"),
        "必须报告凭证解密失败（不得匿名外联探测）：{msg}"
    );
}

// ---- 审查 M4：规则/模型字段校验补强 ----

#[tokio::test]
async fn validation_rejects_empty_pattern_tool_and_display_name() {
    let app = app().await;
    let t = login_token(&app).await;
    // shell 规则空 pattern（空 glob 匹配一切命令）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/shell-rules",
            Some(&t),
            r#"{"priority":1,"pattern":"","action":0}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "空 pattern 必须拒绝"
    );
    // approval 规则 tool/prefix 双空（永不命中的脏数据）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/approval-rules",
            Some(&t),
            r#"{"scope":0}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "tool/prefix 双空必须拒绝"
    );
    // patch_model displayName 空串
    let pid = create_provider_id(&app, &t).await;
    let mid = create_model_id(&app, &t, &pid, "m-dn").await;
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/models/{mid}"),
            Some(&t),
            r#"{"displayName":""}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "displayName 空串必须拒绝"
    );
}
