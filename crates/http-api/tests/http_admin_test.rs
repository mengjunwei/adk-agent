//! 端点组 B 行为测试（Task 12）：providers/models CRUD 与密钥脱敏 / probe、
//! MCP 管理 CRUD 与 ghost probe 404、shell 规则优先级排序、perm-tree 只读、
//! 管理面权限码门控（非管理员 403）。
//! 风格约束：测试体内禁 unwrap()/expect()——构造与请求错误一律
//! `unwrap_or_else(|e| panic!("...: {e}"))` 或 `unwrap_or_default()` 透出（workspace lints）。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tower::ServiceExt;

/// 夹具路由 + (tenant, team) id——组织基座起管理面端点全部带租户/团队路径段。
async fn app() -> (axum::Router, uuid::Uuid, uuid::Uuid) {
    let (st, tenant, team) = http_api::test_support::minimal_state().await;
    (http_api::build_router(st), tenant, team)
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
    let (app, _, team) = app().await;
    let t = login_token(&app).await;
    // 创建：明文 apiKey 入库（信封加密），响应仅回 keySuffix（末 5 位）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/providers"),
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
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/teams/{team}/providers"),
            Some(&t),
        ),
    )
    .await;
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
            &format!("/api/teams/{team}/providers/{id}/probe"),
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
    let (app, _, team) = app().await;
    let t = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/providers"),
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
            &format!("/api/teams/{team}/models"),
            Some(&t),
            format!(r#"{{"providerId":"{pid}","modelKey":"gpt-x","displayName":"GPT X"}}"#),
        ),
    )
    .await;
    let status = resp.status();
    let json = body_json(resp, 65536).await;
    assert_eq!(status, StatusCode::OK, "POST models 200：{json}");
    let mid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!mid.is_empty(), "create 返回 model id");
    // patch 置默认（自引用：default_chat_model_id = 本行 id）
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/teams/{team}/models/{mid}"),
            Some(&t),
            r#"{"isDefault":true}"#.into(),
        ),
    )
    .await;
    let status = resp.status();
    let json = body_json(resp, 65536).await;
    assert_eq!(status, StatusCode::OK, "PATCH models 200：{json}");
    // 列表回显 isDefault
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/teams/{team}/models"), Some(&t)),
    )
    .await;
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

// ---- QA-DEF-P2-07：供应商删除语义显式化（owner 实测「删不掉」）----

/// 无绑定会话的供应商删除 → 200，其下模型随 CASCADE 一并消失（与弹窗文案一致）
#[tokio::test]
async fn provider_delete_cascades_models_without_bound_sessions() {
    let (app, _, team) = app().await;
    let t = login_token(&app).await;
    // 前置 provider + 两个模型
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/providers"),
            Some(&t),
            r#"{"name":"cascade-p","protocol":1,"baseUrl":"https://api.example.com","apiKey":"sk-x"}"#
                .into(),
        ),
    )
    .await;
    let pid = body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    for key in ["m-a", "m-b"] {
        let resp = send(
            &app,
            json_req(
                Method::POST,
                &format!("/api/teams/{team}/models"),
                Some(&t),
                format!(r#"{{"providerId":"{pid}","modelKey":"{key}","displayName":"{key}"}}"#),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "前置模型 {key} 创建");
    }
    // 删除供应商
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/teams/{team}/providers/{pid}"),
            Some(&t),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "无绑定会话删除 200");
    // 供应商消失 + 模型 CASCADE 清零
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/teams/{team}/providers"),
            Some(&t),
        ),
    )
    .await;
    let text = {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).to_string()
    };
    assert!(!text.contains(&pid), "供应商行已消失：{text}");
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/teams/{team}/models"), Some(&t)),
    )
    .await;
    let json = body_json(resp, 1024 * 1024).await;
    let left = json["data"].as_array().cloned().unwrap_or_default();
    assert!(
        left.iter()
            .all(|m| m["providerId"].as_str() != Some(pid.as_str())),
        "模型随 CASCADE 一并消失：{left:?}"
    );
}

/// 仍有会话绑定的供应商删除（QA-DEF-P2-09 owner 定案：**始终允许**）→ 200；
/// bound-sessions 清单先给出影响面（标题可见）；删除后会话原样保留、模型清空
#[tokio::test]
async fn provider_delete_with_bound_sessions_succeeds_and_sessions_survive() {
    let (app, _, team) = app().await;
    let t = login_token(&app).await;
    // 前置 provider + model + project + 绑定该供应商的会话
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/providers"),
            Some(&t),
            r#"{"name":"bound-p","protocol":1,"baseUrl":"https://api.example.com","apiKey":"sk-x"}"#
                .into(),
        ),
    )
    .await;
    let pid = body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/models"),
            Some(&t),
            format!(r#"{{"providerId":"{pid}","modelKey":"m-keep","displayName":"keep"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "前置模型创建");
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/projects"),
            Some(&t),
            r#"{"name":"del-guard-project"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "前置项目创建");
    let prj = body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(&t),
            format!(r#"{{"title":"绑定守卫会话","projectId":"{prj}","providerId":"{pid}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "前置绑定会话创建");
    let sid = body_json(resp, 65536).await["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    // bound-sessions 清单：删除前影响面可见（1 条，标题可辨）
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/teams/{team}/providers/{pid}/bound-sessions"),
            Some(&t),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "bound-sessions 200");
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "绑定清单恰 1 条：{json}");
    assert_eq!(
        items.first().and_then(|s| s["title"].as_str()),
        Some("绑定守卫会话"),
        "清单含会话标题：{items:?}"
    );
    // 删除被绑定的供应商 → **始终成功**（owner 定案：不逐个手清会话）
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/teams/{team}/providers/{pid}"),
            Some(&t),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "绑定会话不拦删除");
    // 供应商消失 + 模型 CASCADE 清空
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/teams/{team}/providers"),
            Some(&t),
        ),
    )
    .await;
    let text = {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).to_string()
    };
    assert!(!text.contains(&pid), "供应商行已消失：{text}");
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/teams/{team}/models"), Some(&t)),
    )
    .await;
    let json = body_json(resp, 1024 * 1024).await;
    let left = json["data"].as_array().cloned().unwrap_or_default();
    assert!(
        left.iter()
            .all(|m| m["providerId"].as_str() != Some(pid.as_str())),
        "模型随 CASCADE 一并消失：{left:?}"
    );
    // 绑定会话**原样保留**（悬空 providerId 为设计内状态，运行期显式报错兜底）
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("/api/sessions/{sid}"), Some(&t)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "会话在删除供应商后存活");
    let json = body_json(resp, 65536).await;
    assert_eq!(
        json["data"]["settings"]["providerId"].as_str(),
        Some(pid.as_str()),
        "settings 里 providerId 悬空保留（设计内状态，不静默重绑）：{json}"
    );
    // bound-sessions 端点随供应商删除 → 404（防探测语义）
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/teams/{team}/providers/{pid}/bound-sessions"),
            Some(&t),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "删后清单端点 404");
}

#[tokio::test]
async fn mcp_servers_crud_and_probe_notfound() {
    let (app, _, team) = app().await;
    let t = login_token(&app).await;
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/mcp-servers"),
            Some(&t),
            r#"{"slug":"fetch","displayName":"抓取服务","transport":1,"command":"npx","args":["-y","mcp-server-fetch"],"env":{}}"#
                .into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "mcp feature 开启时可用");
    // ghost probe（未登记 id）→ 404
    let ghost = empty_req(
        Method::POST,
        &format!(
            "/api/teams/{team}/mcp-servers/{}/probe",
            uuid::Uuid::now_v7()
        ),
        Some(&t),
    );
    let resp = send(&app, ghost).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn shell_rules_crud_ordered_by_priority() {
    let (app, tenant, _) = app().await;
    let t = login_token(&app).await;
    let url = format!("/api/tenants/{tenant}/shell-rules");
    for (priority, pattern) in [(10, "rm -rf *"), (5, "git status")] {
        let create = json_req(
            Method::POST,
            &url,
            Some(&t),
            format!(r#"{{"priority":{priority},"pattern":"{pattern}","action":0,"enabled":true}}"#),
        );
        let resp = send(&app, create).await;
        assert_eq!(resp.status(), StatusCode::OK, "create priority={priority}");
    }
    let resp = send(&app, empty_req(Method::GET, &url, Some(&t))).await;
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

/// E 件归属标注 ④：规则挂团队——创建携锚（校验：非本租户团队 404 防探测 /
/// 非法 UUID 400 / 操作者不在成员集 403）、列表行投影 teamId、?teamId= 过滤
/// （批准的过滤面：严格等值，NULL 锚全域行仅在全量视图出现）。
#[tokio::test]
async fn rules_carry_team_attribution_and_filter() {
    let (app, tenant, team) = app().await;
    let t = login_token(&app).await;
    let shell_url = format!("/api/tenants/{tenant}/shell-rules");
    // 全域规则（无锚，存量语义）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &shell_url,
            Some(&t),
            r#"{"priority":20,"pattern":"git push","action":1}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "全域规则 200");
    // 锚定规则（操作者 tester 在夹具默认团队——成员集校验放行）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &shell_url,
            Some(&t),
            format!(r#"{{"priority":30,"pattern":"cargo test","action":2,"teamId":"{team}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "锚定规则 200");
    // 负例：非法 UUID 400 / 非本租户团队 404（防探测）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &shell_url,
            Some(&t),
            r#"{"priority":1,"pattern":"x","action":0,"teamId":"not-a-uuid"}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "非法 teamId 400");
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &shell_url,
            Some(&t),
            format!(
                r#"{{"priority":1,"pattern":"x","action":0,"teamId":"{}"}}"#,
                uuid::Uuid::now_v7()
            ),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "非本租户团队 404");

    // 列表投影：全域行 teamId null、锚定行携团队
    let resp = send(&app, empty_req(Method::GET, &shell_url, Some(&t))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 2, "全量视图两条：{json}");
    let anchored = items
        .iter()
        .find(|r| r["pattern"] == "cargo test")
        .unwrap_or_else(|| panic!("锚定行缺席：{json}"));
    assert_eq!(
        anchored["teamId"],
        team.to_string(),
        "锚定行携团队：{anchored}"
    );
    let wide = items
        .iter()
        .find(|r| r["pattern"] == "git push")
        .unwrap_or_else(|| panic!("全域行缺席：{json}"));
    assert!(wide["teamId"].is_null(), "全域行 teamId null：{wide}");

    // 过滤面：?teamId= 严格等值——只回锚定行
    let resp = send(
        &app,
        empty_req(Method::GET, &format!("{shell_url}?teamId={team}"), Some(&t)),
    )
    .await;
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "过滤只回锚定行：{json}");
    assert_eq!(items[0]["pattern"], "cargo test");
    // 无锚定行的团队 → 空数组
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("{shell_url}?teamId={}", uuid::Uuid::now_v7()),
            Some(&t),
        ),
    )
    .await;
    let json = body_json(resp, 1024 * 1024).await;
    assert!(
        json["data"].as_array().map(Vec::is_empty).unwrap_or(false),
        "无锚定行团队过滤为空：{json}"
    );

    // approval 规则同构：携锚创建 + 列表投影
    let approval_url = format!("/api/tenants/{tenant}/approval-rules");
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &approval_url,
            Some(&t),
            format!(r#"{{"scope":0,"tool":"shell","prefix":"cargo build","teamId":"{team}"}}"#),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "锚定审批规则 200");
    let resp = send(&app, empty_req(Method::GET, &approval_url, Some(&t))).await;
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    let anchored = items
        .iter()
        .find(|r| r["prefix"] == "cargo build")
        .unwrap_or_else(|| panic!("审批锚定行缺席：{json}"));
    assert_eq!(
        anchored["teamId"],
        team.to_string(),
        "审批规则行携团队锚：{anchored}"
    );
}

#[tokio::test]
async fn perm_tree_readonly_no_post_route() {
    let (app, _, _) = app().await;
    let t = login_token(&app).await;
    let resp = send(&app, empty_req(Method::GET, "/api/perm-tree", Some(&t))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    let items = json["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        items.len(),
        auth::authz::perms::CATALOG.len(),
        "种子即全部权限码"
    );
    let post = send(&app, empty_req(Method::POST, "/api/perm-tree", Some(&t))).await;
    assert_eq!(
        post.status(),
        StatusCode::METHOD_NOT_ALLOWED,
        "只读端点无写路径"
    );
}

#[tokio::test]
async fn admin_endpoints_require_permission() {
    // 组织基座门控语义：平台端点非平台管理员 403；租户端点成员缺码 403
    //（无成员关系是 404 防探测面——由 org_routes_test 覆盖）
    let org = http_api::test_support::minimal_org().await;
    let plain = org.add_account("perm-plain").await;
    org.add_team_member(plain, "team_member").await;
    let app = http_api::build_router(org.state.clone());
    let t = format!(
        "Bearer {}",
        http_api::test_support::sign_access_token(plain)
    );
    // 平台账号管理：PlatformAdmin 门 → 非平台管理员 403
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/platform/users",
            Some(&t),
            r#"{"username":"bob","password":"pw123456"}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "非平台管理员打平台端点必须 403"
    );
    // 租户团队管理：TenantCtx 放行（是成员）+ team:manage 缺码 → 403
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/tenants/{}/teams", org.tenant),
            Some(&t),
            r#"{"name":"t2"}"#.into(),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "租户成员缺 team:manage 必须 403"
    );
}

// ---- 审查 I4：唯一默认语义（置第二个默认后首行不再是默认） ----

/// 建一个 provider 返回 id（模型域测试公共前置）。
async fn create_provider_id(app: &axum::Router, t: &str, team: uuid::Uuid) -> String {
    let resp = send(
        app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/providers"),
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
async fn create_model_id(
    app: &axum::Router,
    t: &str,
    team: uuid::Uuid,
    pid: &str,
    key: &str,
) -> String {
    let resp = send(
        app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/models"),
            Some(t),
            format!(r#"{{"providerId":"{pid}","modelKey":"{key}"}}"#),
        ),
    )
    .await;
    let status = resp.status();
    let json = body_json(resp, 65536).await;
    assert_eq!(status, StatusCode::OK, "前置 model 创建成功：{json}");
    let mid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!mid.is_empty(), "model id 必须回显");
    mid
}

/// 读模型列表 (modelKey → isDefault) 映射。
async fn default_map(app: &axum::Router, t: &str, team: uuid::Uuid) -> Vec<(String, bool)> {
    let resp = send(
        app,
        empty_req(Method::GET, &format!("/api/teams/{team}/models"), Some(t)),
    )
    .await;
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
    let (app, _, team) = app().await;
    let t = login_token(&app).await;
    let pid = create_provider_id(&app, &t, team).await;
    let m1 = create_model_id(&app, &t, team, &pid, "m1").await;
    let m2 = create_model_id(&app, &t, team, &pid, "m2").await;
    // m1 置默认
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/teams/{team}/models/{m1}"),
            Some(&t),
            r#"{"isDefault":true}"#.into(),
        ),
    )
    .await;
    let status = resp.status();
    let json = body_json(resp, 65536).await;
    assert_eq!(status, StatusCode::OK, "m1 PATCH 置默认 200：{json}");
    // m2 置默认：修复前 UNIQUE(tenant, default_chat_model_id) 唯一冲突落 503
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/teams/{team}/models/{m2}"),
            Some(&t),
            r#"{"isDefault":true}"#.into(),
        ),
    )
    .await;
    let status = resp.status();
    let json = body_json(resp, 65536).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "后置默认必须成功（唯一默认收敛）：{json}"
    );
    // m1 不再是默认，m2 是唯一默认
    let map = default_map(&app, &t, team).await;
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
    let (st, _, team) = http_api::test_support::minimal_state().await;
    // 其它租户整套组织（tenants+users+teams）+ 其名下 provider 行（FK 合法、
    // 租户与团队均不匹配；供应商行自组织基座迁移起挂团队）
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
            &format!("/api/teams/{team}/models"),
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
    let (app, tenant, _) = app().await;
    let t = login_token(&app).await;
    let roles_url = format!("/api/tenants/{tenant}/roles");
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &roles_url,
            Some(&t),
            r#"{"code":"ops","name":"运维","scope":1}"#.into(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "建角色 200（name 必填）");
    let json = body_json(resp, 65536).await;
    let rid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!rid.is_empty(), "role id 必须回显");
    // DELETE /api/tenants/{tenant}/roles/{id}：无路由 → 405 的死代码期已修
    let resp = send(
        &app,
        empty_req(Method::DELETE, &format!("{roles_url}/{rid}"), Some(&t)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "delete_role 必须可达");
    // 列表确认已删
    let resp = send(&app, empty_req(Method::GET, &roles_url, Some(&t))).await;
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
    let (st, tenant, team) = http_api::test_support::minimal_state().await;
    let pid = uuid::Uuid::now_v7();
    // 伪造密文：信封 AAD 绑定行身份，乱字节必解密失败；base_url 用公网字面量
    // IP（守卫必过，离线无 DNS），确保失败发生在凭证解密而非网络/守卫层。
    // 供应商行挂夹具团队——属主取夹具 tester。
    let tester = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询夹具用户失败: {e}"))
        .unwrap_or_else(|| panic!("夹具用户 tester 应存在"));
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
            &format!("/api/teams/{team}/providers/{pid}/probe"),
            Some(&t),
        ),
    )
    .await;
    let status = resp.status();
    let json = body_json(resp, 65536).await;
    assert_eq!(status, StatusCode::OK, "probe 路由可达：{json}");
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
    let (app, tenant, team) = app().await;
    let t = login_token(&app).await;
    // shell 规则空 pattern（空 glob 匹配一切命令）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            &format!("/api/tenants/{tenant}/shell-rules"),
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
            &format!("/api/tenants/{tenant}/approval-rules"),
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
    let pid = create_provider_id(&app, &t, team).await;
    let mid = create_model_id(&app, &t, team, &pid, "m-dn").await;
    let resp = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/teams/{team}/models/{mid}"),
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

/// W-NEW-12 回归（PM 派单双断言）：账号页建号一步化入首租户默认团队——
/// ① 新账号 /api/auth/me 的 tenants ≥1（建号即归属，无归属态消灭）；
/// ② TeamMembers 候选源（directory-users）含全局新账号。
#[tokio::test]
async fn create_user_onboards_into_first_tenant_and_directory() {
    let (app, tenant, _) = app().await;
    let t = login_token(&app).await;
    let uname = format!("w12-user-{}", uuid::Uuid::now_v7().simple());
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/platform/users",
            Some(&t),
            r#"{"username":"__U__","password":"pw123456","displayName":"W12"}"#
                .replace("__U__", &uname),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "建号 200");
    let json = body_json(resp, 65536).await;
    let uid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!uid.is_empty(), "回执带账号 id：{json}");

    // ① 新账号视角 me：tenants ≥1（一步化归属派生；真实登录取 token）
    let body_w12 = r#"{"username":"__U__","password":"pw123456"}"#.replace("__U__", &uname);
    let login_resp = send(
        &app,
        json_req(Method::POST, "/api/auth/login", None, body_w12),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK, "新账号登录 200");
    let login_json = body_json(login_resp, 65536).await;
    let t2 = login_json["data"]["accessToken"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        !t2.is_empty(),
        "登录应签发 accessToken：{}",
        serde_json::to_string(&login_json).unwrap_or_default()
    );
    let t2 = format!("Bearer {t2}"); // json_req/empty_req 直放 header——需 RFC6750 scheme 前缀
    let resp = send(&app, empty_req(Method::GET, "/api/auth/me", Some(&t2))).await;
    assert_eq!(resp.status(), StatusCode::OK, "me 200");
    let json = body_json(resp, 65536).await;
    let tenants_n = json["data"]["tenants"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    assert!(
        tenants_n >= 1,
        "一步化：新账号 me tenants ≥1，实际 {tenants_n}：{json}"
    );

    // ② 候选源含全局新账号（TeamMembersPage UserSelector 远程搜索契约）
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/tenants/{tenant}/directory-users?q={uname}&limit=20"),
            Some(&t),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "目录搜索 200");
    let json = body_json(resp, 65536).await;
    let names: Vec<String> = json["data"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|r| r["username"].as_str().map(|x| x.to_string()))
        .collect();
    // 无 q 全目录对照（区分「LIKE 失配」与「目录作用域空」）
    let resp_all = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/tenants/{tenant}/directory-users"),
            Some(&t),
        ),
    )
    .await;
    let json_all = body_json(resp_all, 65536).await;
    let names_all: Vec<String> = json_all["data"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|r| r["username"].as_str().map(|x| x.to_string()))
        .collect();
    let code_all = json_all["code"].to_string();
    assert!(
        names.iter().any(|n| n == &uname),
        "候选源含全局新账号：q 目录 {names:?}；全目录 code={code_all} 名单 {names_all:?}"
    );
}

/// 账号删除硬删语义（2026-12-20 owner 裁定）：DELETE /api/platform/users/{id} 后
/// 行级消失——登录拒（2003 统一文案防探测）、平台账号列表不含、同名可复用（软删
/// 时代的 deleted_username 占名让位随删）。
#[tokio::test]
async fn delete_user_hard_deletes_account_and_frees_username() {
    let (app, _tenant, _) = app().await;
    let t = login_token(&app).await;
    let uname = format!("hd-user-{}", uuid::Uuid::now_v7().simple());
    let mk = |u: &str| {
        r#"{"username":"__U__","password":"pw123456","displayName":"HD"}"#.replace("__U__", u)
    };
    let resp = send(
        &app,
        json_req(Method::POST, "/api/platform/users", Some(&t), mk(&uname)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "建号 200");
    let json = body_json(resp, 65536).await;
    let uid = json["data"]["id"].as_str().unwrap_or_default().to_string();

    // 删除
    let resp = send(
        &app,
        empty_req(
            Method::DELETE,
            &format!("/api/platform/users/{uid}"),
            Some(&t),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "删除 200");

    // 登录拒（行级消失 = 用户不存在——认证面统一文案 401/2003 段防探测）
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/auth/login",
            None,
            r#"{"username":"__U__","password":"pw123456"}"#.replace("__U__", &uname),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "已删账号登录拒 401"
    );

    // 列表不含
    let resp = send(
        &app,
        empty_req(Method::GET, "/api/platform/users", Some(&t)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp, 1024 * 1024).await;
    assert!(
        !json["data"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|u| u["id"].as_str() == Some(uid.as_str())),
        "已删账号不进列表：{json}"
    );

    // 同名可复用（username 唯一键无残留占名）
    let resp = send(
        &app,
        json_req(Method::POST, "/api/platform/users", Some(&t), mk(&uname)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "同名可复用：建号 200");
}

/// E 件归属标注 ⑤：平台账号列表行内租户归属摘要（id+name 数组）——
/// 创建者锚臂 + 成员臂双入臂去重合一（tester 双臂同租户）；纯成员臂账号
/// （W-NEW-12 一步化新号）同样携归属。
#[tokio::test]
async fn platform_users_list_carries_tenant_summary() {
    let (app, tenant, _) = app().await;
    let t = login_token(&app).await;
    // 建全局无归属账号（不挂团队）→ 空摘要
    let uname = format!("sum-user-{}", uuid::Uuid::now_v7().simple());
    let resp = send(
        &app,
        json_req(
            Method::POST,
            "/api/platform/users",
            Some(&t),
            r#"{"username":"__U__","password":"pw123456"}"#.replace("__U__", &uname),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "建号 200");
    let resp = send(
        &app,
        empty_req(Method::GET, "/api/platform/users?q=tester", Some(&t)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "账号列表 200");
    let json = body_json(resp, 1024 * 1024).await;
    let tester_row = json["data"]
        .as_array()
        .unwrap_or_else(|| panic!("账号列表：{json}"))
        .iter()
        .find(|r| r["username"] == "tester")
        .unwrap_or_else(|| panic!("tester 行缺席：{json}"))
        .clone();
    // 双臂合一（成员臂 + 创建者锚臂都指向夹具租户）→ 单条摘要 {id,name}
    let ts = tester_row["tenants"]
        .as_array()
        .unwrap_or_else(|| panic!("tester 行应携 tenants 摘要：{tester_row}"));
    assert_eq!(ts.len(), 1, "双臂命中同租户去重为一条：{tester_row}");
    assert_eq!(ts[0]["id"], tenant.to_string(), "摘要租户 id：{tester_row}");
    assert_eq!(
        ts[0]["name"], "t0",
        "摘要租户名（夹具租户名）：{tester_row}"
    );

    // 新账号臂（W-NEW-12 一步化入首租户默认团队 → 成员臂命中；无创建者锚）——
    // 证明摘要不依赖创建者锚：纯成员行账号也携归属
    let resp = send(
        &app,
        empty_req(
            Method::GET,
            &format!("/api/platform/users?q={uname}"),
            Some(&t),
        ),
    )
    .await;
    let json = body_json(resp, 1024 * 1024).await;
    let row = json["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .find(|r| r["username"] == uname)
        .unwrap_or_else(|| panic!("新账号行缺席：{json}"));
    let ts = row["tenants"]
        .as_array()
        .unwrap_or_else(|| panic!("新账号行应携 tenants 摘要：{row}"));
    assert_eq!(ts.len(), 1, "成员臂单租户：{row}");
    assert_eq!(ts[0]["id"], tenant.to_string(), "成员臂租户 id：{row}");
}
