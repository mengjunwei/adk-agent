//! QA 补漏扫 D-1 回归：GLOBALVIEW 聚合列表终态门——死租户成员在
//! projects/providers/mcp-servers/skills/sessions 五个聚合面均不见死租户行
//! （200 空集——列表面防探测口径，无新码；拒绝语义与批③ 404+3002 单资源面
//! 同族不同形：列表的「拒绝」= 行消失）。删除前对照面行可见（泄漏实锤口径与
//! 修复同框锁定）。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use tower::ServiceExt;

use http_api::test_support::sign_access_token as signed_access_token;
use sea_orm::{ActiveModelTrait, Set};

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = req
        .header("content-type", "application/json")
        .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_else(|e| panic!("读体失败: {e}"));
    let json = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}))
    };
    (status, json)
}

/// 死租户成员聚合泄漏探针：靶租户建成员 + 五面资源行，删除（硬删）后成员五聚合列表
/// 全空（终态门生效）；删除前五面均见该行（对照面）。
#[tokio::test]
async fn aggregate_lists_exclude_dead_tenant_rows() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    // 靶租户 + 成员（adminUsername 建号即创建者锚——聚合成员臂的成员行）
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({
            "name": "agg-target",
            "adminUsername": "agg-member",
            "adminPassword": "pw-agg-123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建靶租户 200：{json}");
    let tid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let tid = uuid::Uuid::parse_str(&tid).unwrap_or_else(|e| panic!("租户 id 解析失败: {e}"));
    let member = org
        .state
        .auth
        .find_active_by_username("agg-member")
        .await
        .unwrap_or_else(|e| panic!("查名失败: {e}"))
        .unwrap_or_else(|| panic!("靶租户管理员应已建"));
    let m = signed_access_token(member);
    let team = org
        .state
        .tenant_team
        .default_team_of(tid)
        .await
        .unwrap_or_else(|e| panic!("靶租户默认团队缺失: {e}"));

    // 五面资源行：项目/供应商（fixtures）+ 技能/MCP（ActiveModel 直插，字段与
    // 管理面写入同形）+ 会话（API 面——成员为创建者锚持 session:create）
    let project = db_entities::fixtures::seed_project(org.state.db.conn(), tid, team, member).await;
    let provider =
        db_entities::fixtures::seed_provider(org.state.db.conn(), tid, team, member).await;
    db_entities::skills::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tid),
        slug: Set("agg-skill".into()),
        display_name: Set("聚合探针技能".into()),
        version: Set(None),
        description: Set(String::new()),
        tags: Set(serde_json::json!([])),
        allowed_tools: Set(serde_json::json!([])),
        refs: Set(serde_json::json!([])),
        trigger_only: Set(false),
        content: Set("probe".into()),
        builtin: Set(false),
        enabled: Set(true),
        plugin_id: Set(None),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        owner_user_id: Set(member),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 skills 失败: {e}"));
    db_entities::mcp_servers::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tid),
        slug: Set("agg-mcp".into()),
        display_name: Set("聚合探针MCP".into()),
        transport: Set(1),
        command: Set(None),
        args: Set(None),
        env_enc: Set(None),
        env_mask: Set(None),
        base_url: Set(None),
        headers_enc: Set(None),
        headers_mask: Set(None),
        enabled: Set(true),
        plugin_id: Set(None),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        owner_user_id: Set(member),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 mcp_servers 失败: {e}"));
    let (status, json) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/sessions"),
        Some(&m),
        Some(serde_json::json!({
            "title": "agg-sess",
            "projectId": project,
            "providerId": provider
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建会话 200：{json}");
    let session_id = json["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!session_id.is_empty(), "会话 id：{json}");

    // 删除前对照：五聚合面均见该租户行（泄漏形态基线——成员臂活着）
    let (status, json) = send(&app, Method::GET, "/api/projects", Some(&m), None).await;
    assert_eq!(status, StatusCode::OK, "projects 聚合 200：{json}");
    assert!(
        !json["data"]["items"]
            .as_array()
            .unwrap_or(&vec![])
            .is_empty(),
        "删除前 projects 应含靶租户行：{json}"
    );
    let (status, json) = send(&app, Method::GET, "/api/providers", Some(&m), None).await;
    assert_eq!(status, StatusCode::OK, "providers 聚合 200：{json}");
    assert!(
        !json["data"]["items"]
            .as_array()
            .unwrap_or(&vec![])
            .is_empty(),
        "删除前 providers 应含靶租户行：{json}"
    );
    let (status, json) = send(&app, Method::GET, "/api/skills", Some(&m), None).await;
    assert_eq!(status, StatusCode::OK, "skills 聚合 200：{json}");
    assert!(
        !json["data"]["items"]
            .as_array()
            .unwrap_or(&vec![])
            .is_empty(),
        "删除前 skills 应含靶租户行：{json}"
    );
    let (status, json) = send(&app, Method::GET, "/api/mcp-servers", Some(&m), None).await;
    assert_eq!(status, StatusCode::OK, "mcp-servers 聚合 200：{json}");
    assert!(
        !json["data"]["items"]
            .as_array()
            .unwrap_or(&vec![])
            .is_empty(),
        "删除前 mcp-servers 应含靶租户行：{json}"
    );
    let (status, json) = send(&app, Method::GET, "/api/sessions", Some(&m), None).await;
    assert_eq!(status, StatusCode::OK, "sessions 聚合 200：{json}");
    assert!(
        json["data"]["items"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|s| s["id"].as_str() == Some(session_id.as_str())),
        "删除前 sessions 应含探针会话：{json}"
    );

    // 删除靶租户（硬删——租户与资源行级消失）
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "删除 200");

    // 五面复探：行全部消失（终态门生效——死租户团队不产生聚合可见臂）
    for path in [
        "/api/projects",
        "/api/providers",
        "/api/skills",
        "/api/mcp-servers",
    ] {
        let (status, json) = send(&app, Method::GET, path, Some(&m), None).await;
        assert_eq!(status, StatusCode::OK, "{path} 聚合 200：{json}");
        assert!(
            json["data"]["items"]
                .as_array()
                .unwrap_or(&vec![])
                .is_empty(),
            "{path} 死租户行应全部消失（QA D-1 泄漏探针）：{json}"
        );
    }
    let (status, json) = send(&app, Method::GET, "/api/sessions", Some(&m), None).await;
    assert_eq!(status, StatusCode::OK, "sessions 聚合 200：{json}");
    assert!(
        !json["data"]["items"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|s| s["id"].as_str() == Some(session_id.as_str())),
        "sessions 死租户会话应消失（成员臂+授权臂终态门）：{json}"
    );
}
