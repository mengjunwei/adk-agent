//! 组织与权限路由测试（组织与权限基座 Task 4.4，spec §5 路由表 + §4 矩阵）：
//! 平台门控、租户/团队成员与角色 CRUD、内置角色与最后管理员保护、me 汇总、
//! 旧路径移除（不做双路径）、可见性/授权矩阵、会话列表授权。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use tower::ServiceExt;

use http_api::test_support::sign_access_token as signed_access_token;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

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

/// 平台端点非平台管理员 403（tester 是平台管理员——用 downgrade 普通位验证）。
#[tokio::test]
async fn platform_endpoints_require_platform_admin() {
    let org = http_api::test_support::minimal_org().await;
    // 造一个非平台管理员普通用户
    let plain = org
        .state
        .auth
        .create_account_on(org.state.db.conn(), "plain", "pw-123456", None, false)
        .await
        .unwrap_or_else(|e| panic!("建号失败: {e}"));
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(plain);
    let (status, _) = send(
        &app,
        Method::GET,
        "/api/platform/tenants",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "非平台管理员 403");
    let (status, _) = send(&app, Method::GET, "/api/platform/users", Some(&token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "账号列表同 403");
    // 平台管理员本人可访问
    let admin_token = signed_access_token(org.admin_user);
    let (status, _) = send(
        &app,
        Method::GET,
        "/api/platform/users",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "平台管理员可列账号");
}

/// 建租户（带首个管理员）原子：租户 + 默认团队 + 内置角色 + 管理员成员行。
#[tokio::test]
async fn tenant_create_is_atomic_with_first_admin() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let admin_token = signed_access_token(org.admin_user);
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&admin_token),
        Some(serde_json::json!({
            "name": "原子租户",
            "adminUsername": "atomic-admin",
            "adminPassword": "pw-atomic-8"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建租户 200：{body}");
    let tenant_id = body["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!tenant_id.is_empty(), "回执带租户 id：{body}");
    // 管理员账号已建 + 是该租户成员
    let uid = org
        .state
        .auth
        .find_active_by_username("atomic-admin")
        .await
        .unwrap_or_else(|e| panic!("查名失败: {e}"));
    let uid = uid.unwrap_or_else(|| panic!("管理员账号应已建"));
    // 经 me 汇总可见该租户与团队（默认团队已随 init_tenant 建）
    let (status, me) = send(
        &app,
        Method::GET,
        "/api/auth/me",
        Some(&signed_access_token(uid)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tenants = me["data"]["tenants"]
        .as_array()
        .unwrap_or_else(|| panic!("tenants 数组：{me}"));
    assert!(
        tenants
            .iter()
            .any(|t| t["id"].as_str() == Some(tenant_id.as_str())),
        "me 应含新租户：{me}"
    );
    assert!(
        !me["data"]["teams"].as_array().unwrap_or(&vec![]).is_empty(),
        "me 应含默认团队：{me}"
    );
}

/// 租户成员添加端点退役（QA-DEF-P3-RBAC 派生模型案 2）：/api/tenants/{id}/members
/// 只读派生视图，POST 405——成员管理统一归团队页。
#[tokio::test]
async fn tenant_member_add_endpoint_is_retired() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let (status, _) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{}/members", org.tenant),
        Some(&token),
        Some(serde_json::json!({
            "username": "new-member",
            "roleCode": "team_member",
            "password": "pw-member-8"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "退役端点 POST 405");
}

/// 一步化加入（QA-DEF-P3-RBAC 派生模型）：局外人直接加团队成员——租户归属随
/// 团队归属派生；原「成员必须先属于租户」（4705）守卫随 tenant_members 退役。
#[tokio::test]
async fn team_member_add_accepts_outsider_one_step() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    // 局外人账号（不在任何租户/团队）
    let outsider = org
        .state
        .auth
        .create_account_on(org.state.db.conn(), "outsider", "pw-out-123", None, false)
        .await
        .unwrap_or_else(|e| panic!("建号失败: {e}"));
    let role = db_entities::roles::Entity::find()
        .filter(db_entities::roles::Column::TenantId.eq(org.tenant))
        .filter(db_entities::roles::Column::Code.eq("team_member"))
        .one(org.state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查角色失败: {e}"))
        .unwrap_or_else(|| panic!("内置角色 team_member 应已播种"));
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{}/members", org.team),
        Some(&token),
        Some(serde_json::json!({
            "userId": outsider.to_string(),
            "roleId": role.id.to_string()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "局外人一步化入队 200：{body}");
    // 租户归属派生在位：outsider 经 /me 可见该租户与团队
    let (status, me) = send(
        &app,
        Method::GET,
        "/api/auth/me",
        Some(&signed_access_token(outsider)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "me 200：{me}");
    assert!(
        !me["data"]["teams"].as_array().unwrap_or(&vec![]).is_empty(),
        "一步化后 me 应含默认团队：{me}"
    );
}

/// 角色 CRUD + 内置角色拒改拒删（4702）。
#[tokio::test]
async fn role_crud_and_builtin_protection() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    // 建自定义角色（团队级）
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&token),
        Some(serde_json::json!({
            "code": "ops_lead",
            "name": "运维组长",
            "scope": 2,
            "perms": ["provider:use"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建角色 200：{body}");
    let role_id = body["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!role_id.is_empty(), "回执带角色 id：{body}");
    // W-NEW-09 契约强化：缺 scope 显式拒绝（不再静默默认租户级——隐性行为漂移族根治）
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&token),
        Some(serde_json::json!({ "code": "no_scope", "name": "缺层级" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "缺 scope 400：{body}");
    assert_eq!(body["code"], 1001, "1001 参数段：{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("scope 必填"),
        "点名文案含 scope 必填：{body}"
    );
    // E 件归属标注 ③：团队锚角色——创建携锚回显 + 列表投影；租户级带锚互斥拒绝
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&token),
        Some(serde_json::json!({
            "code": "anchored_ops",
            "name": "锚定运维",
            "scope": 2,
            "teamId": org.team,
            "perms": ["provider:use"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建锚定角色 200：{body}");
    assert_eq!(
        body["data"]["teamId"],
        org.team.to_string(),
        "回执携团队锚：{body}"
    );
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&token),
        Some(serde_json::json!({
            "code": "mixed_anchor",
            "name": "错锚",
            "scope": 1,
            "teamId": org.team
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "租户级角色带锚 400：{body}"
    );
    let (_, list) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&token),
        None,
    )
    .await;
    let anchored = list["data"]
        .as_array()
        .unwrap_or_else(|| panic!("角色列表：{list}"))
        .iter()
        .find(|r| r["code"] == "anchored_ops")
        .unwrap_or_else(|| panic!("锚定角色应在列表：{list}"));
    assert_eq!(
        anchored["teamId"],
        org.team.to_string(),
        "列表行携团队锚（RoleDto.teamId 投影）：{anchored}"
    );
    // 改名
    let (status, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/tenants/{}/roles/{}", org.tenant, role_id),
        Some(&token),
        Some(serde_json::json!({ "name": "运维组长甲" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // 内置角色（tenant_admin）拒改拒删——先取列表找 builtin
    let (_, list) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&token),
        None,
    )
    .await;
    let builtin = list["data"]
        .as_array()
        .unwrap_or_else(|| panic!("角色列表：{list}"))
        .iter()
        .find(|r| r["builtin"].as_bool() == Some(true))
        .unwrap_or_else(|| panic!("应有内置角色：{list}"))["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/tenants/{}/roles/{}", org.tenant, builtin),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "4702 落 400 信封：{body}");
    assert_eq!(body["code"], 4702, "内置角色拒删 4702：{body}");
}

/// 租户成员移除端点退役（QA-DEF-P3-RBAC 派生模型）：/api/tenants/{id}/members/{uid}
/// DELETE 405——创建者锚结构性保护（无租户级成员行可移，4701 随 tenant_members
/// 退役；团队级最后管理员保护归 remove_team_member 服务面）。
#[tokio::test]
async fn tenant_member_remove_endpoint_is_retired() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/tenants/{}/members/{}", org.tenant, org.admin_user),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "退役端点未注册（fallback 同形 404，不泄露端点存在性）"
    );
}

/// W-NEW-10 根治回归：无 adminUsername 建租户=**操作人自举为创建者**（原空租户
/// 占位致创建者自己 3002、默认团队缺失、多租户链路全断）——创建后操作人立即可
/// 入本租户 teams 页且默认团队已播种。
#[tokio::test]
async fn tenant_create_without_admin_bootstraps_operator() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    // 无 adminUsername 建 walk-t1（QA 多租户矩阵同构请求）
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&token),
        Some(serde_json::json!({ "name": "walk-t1-repro" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建租户 200：{body}");
    let tenant_id = body["data"]["id"].as_str().unwrap_or_default().to_string();
    // 创建者（操作人）立即可入：teams 列表 200 且默认团队已播种
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{}/teams", tenant_id),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "创建者 teams 列表 200（不再 3002）：{body}"
    );
    let ns: Vec<String> = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data：{body}"))
        .iter()
        .filter_map(|m| m["name"].as_str().map(|x| x.to_string()))
        .collect();
    assert!(
        ns.iter().any(|n| n == "默认团队"),
        "默认团队事务内播种在位：{body}"
    );
    // 建团队同链路可达（QA 第二证据：弹窗创建不再 3002）
    let (status, body) = send(
        &app,
        Method::POST,
        &teams_url_of(tenant_id),
        Some(&token),
        Some(serde_json::json!({ "name": "walk-t1-team-b" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "创建者建团队 200：{body}");
}

/// W-NEW-11：租户域全局用户目录搜索（UserSelector 候选源）——挂成员权门控、
/// q 关键词（username/displayName contains）、最小投影、停用号过滤。
#[tokio::test]
async fn directory_users_search_contract() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    // 造一个可搜账号（active）
    let _ = org.add_account("dir-target").await;
    // q 关键词命中：最小投影（id/username/displayName）
    let (status, body) = send(
        &app,
        Method::GET,
        &format!(
            "/api/tenants/{}/directory-users?q=dir-target&limit=20",
            org.tenant
        ),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "目录搜索 200：{body}");
    let rows = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data：{body}"));
    assert!(
        rows.iter()
            .any(|r| r["username"].as_str() == Some("dir-target")),
        "关键词命中目录行：{body}"
    );
    let row = rows
        .iter()
        .find(|r| r["username"].as_str() == Some("dir-target"))
        .unwrap_or_else(|| panic!("目录行"));
    assert!(
        !row["id"].as_str().unwrap_or_default().is_empty()
            && !row["displayName"].as_str().unwrap_or_default().is_empty(),
        "最小投影字段：{row}"
    );
    // 未命中：空数组
    let (status, body) = send(
        &app,
        Method::GET,
        &format!(
            "/api/tenants/{}/directory-users?q=absent-nobody",
            org.tenant
        ),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["data"].as_array().unwrap_or(&vec![]).is_empty(),
        "未命中空数组：{body}"
    );
}

fn teams_url_of(tenant_id: String) -> String {
    format!("/api/tenants/{}/teams", tenant_id)
}

/// 派生成员视图正例（QA-DEF-P3-RBAC 案 2）：GET /api/tenants/{id}/members =
/// 团队成员并集 + 行内来源团队标注（tester 经默认团队 team_admin 行入列）。
#[tokio::test]
async fn tenant_members_derived_view_lists_union() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    // 再入一步化一名成员（team_member 行）
    let mate = org.add_account("view-mate").await;
    org.add_team_member(mate, "team_member").await;
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{}/members", org.tenant),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "派生视图 200：{body}");
    let rows = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data：{body}"));
    assert!(
        rows.iter()
            .any(|r| r["userId"].as_str() == Some(&org.admin_user.to_string())),
        "tester（team_admin 行）应在派生视图：{body}"
    );
    let mate_row = rows
        .iter()
        .find(|r| r["userId"].as_str() == Some(&mate.to_string()))
        .unwrap_or_else(|| panic!("mate 应在派生视图：{body}"));
    assert_eq!(
        mate_row["roleCode"], "team_member",
        "行内角色标注：{mate_row}"
    );
    assert!(
        !mate_row["teamName"].as_str().unwrap_or_default().is_empty(),
        "行内来源团队标注非空：{mate_row}"
    );
}

/// /me 恢复实证口径（QA-DEF-P3-RBAC 在线事故第四查的回归锚）：code:0 且
/// user/isPlatformAdmin/tenants/teams 全字段完整、租户与团队 perms 非空。
#[tokio::test]
async fn me_returns_full_context_with_derived_perms() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let (status, body) = send(&app, Method::GET, "/api/auth/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "me 200：{body}");
    assert_eq!(body["code"], 0, "信封 code:0：{body}");
    let d = &body["data"];
    assert!(
        !d["user"]["id"].as_str().unwrap_or_default().is_empty()
            && !d["user"]["username"]
                .as_str()
                .unwrap_or_default()
                .is_empty()
            && !d["user"]["displayName"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
        "user 字段完整：{body}"
    );
    assert_eq!(
        d["isPlatformAdmin"].as_bool(),
        Some(true),
        "平台管理员标记在位：{body}"
    );
    let tenants = d["tenants"]
        .as_array()
        .unwrap_or_else(|| panic!("tenants：{body}"));
    assert!(!tenants.is_empty(), "tenants 非空：{body}");
    for t in tenants {
        assert!(
            !t["id"].as_str().unwrap_or_default().is_empty()
                && !t["name"].as_str().unwrap_or_default().is_empty()
                && !t["roleCode"].as_str().unwrap_or_default().is_empty(),
            "租户行字段完整：{t}"
        );
        assert!(
            !t["perms"].as_array().unwrap_or(&vec![]).is_empty(),
            "创建者锚：租户作用域码非空：{t}"
        );
    }
    let teams = d["teams"]
        .as_array()
        .unwrap_or_else(|| panic!("teams：{body}"));
    assert!(!teams.is_empty(), "teams 非空：{body}");
    for t in teams {
        assert!(
            !t["id"].as_str().unwrap_or_default().is_empty()
                && !t["tenantId"].as_str().unwrap_or_default().is_empty()
                && !t["tenantName"].as_str().unwrap_or_default().is_empty()
                && !t["name"].as_str().unwrap_or_default().is_empty()
                && !t["roleCode"].as_str().unwrap_or_default().is_empty(),
            "团队行字段完整：{t}"
        );
        assert!(
            !t["perms"].as_array().unwrap_or(&vec![]).is_empty(),
            "团队作用域码非空：{t}"
        );
    }
}

/// W-NEW-08：teams 列表 `?include_archived=true` 契约——缺省仅活跃；true 含
/// 归档行；恢复（PATCH archived:false）后回活跃列表。
#[tokio::test]
async fn list_teams_include_archived_contract() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let teams_url = format!("/api/tenants/{}/teams", org.tenant);
    // 建第二团队并归档
    let (status, body) = send(
        &app,
        Method::POST,
        &teams_url,
        Some(&token),
        Some(serde_json::json!({ "name": "归档演练组" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建团队 200：{body}");
    let team_id = body["data"]["id"].as_str().unwrap_or_default().to_string();
    let (status, body) = send(
        &app,
        Method::PATCH,
        &format!("/api/tenants/{}/teams/{}", org.tenant, team_id),
        Some(&token),
        Some(serde_json::json!({ "archived": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "归档 200：{body}");
    let names = |b: &serde_json::Value| -> Vec<String> {
        b["data"]
            .as_array()
            .unwrap_or_else(|| panic!("data：{b}"))
            .iter()
            .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
            .collect()
    };
    // 缺省：仅活跃，无归档行
    let (status, body) = send(&app, Method::GET, &teams_url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ns = names(&body);
    assert!(
        !ns.iter().any(|n| n == "归档演练组"),
        "缺省列表不含归档行：{body}"
    );
    // true：含归档行（archivedAt 非空照发）
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("{teams_url}?include_archived=true"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "include_archived 200：{body}");
    let ns = names(&body);
    assert!(
        ns.iter().any(|n| n == "归档演练组"),
        "true 含归档行：{body}"
    );
    // camelCase alias 对照（projects includeArchived 先例形态）
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("{teams_url}?includeArchived=true"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "alias 200：{body}");
    assert!(
        names(&body).iter().any(|n| n == "归档演练组"),
        "camelCase alias 同效：{body}"
    );
    // 恢复后回活跃列表
    let (status, body) = send(
        &app,
        Method::PATCH,
        &format!("/api/tenants/{}/teams/{}", org.tenant, team_id),
        Some(&token),
        Some(serde_json::json!({ "archived": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "恢复 200：{body}");
    let (status, body) = send(&app, Method::GET, &teams_url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ns = names(&body);
    assert!(
        ns.iter().any(|n| n == "归档演练组"),
        "恢复后回活跃列表：{body}"
    );
}

/// 局外人访问团队端点 404（非成员且无团队级码——防探测与不存在同形）。
#[tokio::test]
async fn outsider_gets_404_on_team_endpoints() {
    let org = http_api::test_support::minimal_org().await;
    let outsider = org
        .state
        .auth
        .create_account_on(org.state.db.conn(), "guest-404", "pw-guest-8", None, false)
        .await
        .unwrap_or_else(|e| panic!("建号失败: {e}"));
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(outsider);
    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{}/members", org.team),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "局外人 404");
}

/// 旧路径全部移除（spec §5 全量 15 族 + 其 {id} 子路径；QA TC-MTX-05 清单对账）。
#[tokio::test]
async fn old_paths_are_gone() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    for path in [
        // 单查/列表族（spec §5 移除清单 15 族）——/api/sessions、/api/mcp-servers、
        // /api/skills GET 已随 QA-DEF-P3-GLOBALVIEW（owner 裁定：跨团队聚合视图，
        // 二期含 skill/mcp）以**新语义**回归（聚合列表，脱离团队前缀），移出本
        // 断言清单；POST 仍 404/405（聚合只读）
        "/api/models",
        "/api/uploads",
        "/api/users",
        "/api/roles",
        "/api/tenants",
        "/api/org-units",
        "/api/grants",
        "/api/shell-rules",
        "/api/approval-rules",
        "/api/schedules",
        "/api/audit-logs",
        // 子路径族（原路由表存在过的 {id} 形态一并断言）——/api/providers{,/probe}
        // 随 GLOBALVIEW 聚合回归移出（GET 聚合列表上线）
        "/api/models/m-id",
        "/api/models/m-id",
        "/api/mcp-servers/m-id",
        "/api/mcp-servers/m-id/probe",
        "/api/skills/s-id",
        "/api/skills/s-id/content",
        "/api/users/u-id",
        "/api/roles/r-id",
        "/api/shell-rules/s-id",
        "/api/approval-rules/a-id",
        "/api/schedules/sc-id",
    ] {
        let (status, _) = send(&app, Method::GET, path, Some(&token), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "旧路径 {path} 应 404");
    }
    // 列表+新建双形态：POST 旧列表路径同样不复存在（不做双路径）——
    // /api/sessions、/api/providers GET 已回归为 GLOBALVIEW 聚合列表（只读），
    // POST 保持 405（路径已注册、方法未开放）
    for path in ["/api/uploads", "/api/users"] {
        let (status, _) = send(
            &app,
            Method::POST,
            path,
            Some(&token),
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "旧路径 POST {path} 应 404");
    }
}

/// me 汇总（合并团队权限集）：tester（tenant_admin）在默认团队的 perms 应含
/// 团队级码（租户级角色码在团队作用域生效——tenant_admin_role_applies_in_every_team）。
#[tokio::test]
async fn me_returns_merged_team_perms() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let (status, me) = send(&app, Method::GET, "/api/auth/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        me["data"]["isPlatformAdmin"], true,
        "tester 平台管理员：{me}"
    );
    assert_eq!(me["data"]["user"]["username"], "tester");
    let teams = me["data"]["teams"]
        .as_array()
        .unwrap_or_else(|| panic!("teams：{me}"));
    let default_team = teams
        .iter()
        .find(|t| t["id"].as_str() == Some(org.team.to_string().as_str()))
        .unwrap_or_else(|| panic!("me 应含默认团队：{me}"));
    let perms = default_team["perms"]
        .as_array()
        .unwrap_or_else(|| panic!("perms：{me}"));
    let codes: Vec<&str> = perms.iter().filter_map(|p| p.as_str()).collect();
    assert!(
        codes.contains(&"team:manage_members"),
        "团队 perms 应含租户级角色带来的 team:manage_members：{codes:?}"
    );
    assert!(
        codes.contains(&"provider:use"),
        "团队 perms 应含 provider:use：{codes:?}"
    );
}

/// 成员缺码 403（非 404）：租户成员（tenant_member，零码）打成员管理 → 403；
/// 团队成员（team_member，有 read/use 无 manage）新建供应商 → 403。404 只属于
/// 非成员（防探测），成员身份下缺码一律 403（spec §5.1 失败语义）。
#[tokio::test]
async fn member_without_code_gets_403() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    // 派通成员（team_member：read/use 无 manage；member:manage 缺）
    let mate = org.add_account("no-code-mate").await;
    org.add_team_member(mate, "team_member").await;
    let token = org.login("no-code-mate").await;
    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{}/members", org.tenant),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "派通成员缺 member:manage 403"
    );
    // 同一成员新建供应商需 provider:manage → 403（成员身份，非 404）
    let (status, _) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{}/providers", org.team),
        Some(&token),
        Some(serde_json::json!({ "name": "p", "protocol": 1 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "团队成员缺 provider:manage 403"
    );
}

/// 供应商可见性 × 授权矩阵（spec §4.1 逐格）：团队可见/私有 × viewer / editor /
/// 属主 / `provider:manage`。行级面：私有行对无授权成员不可见（列表过滤）；
/// 授权 viewer 可见不可改；editor 可改不可删不可共享；manage 非属主全通过。
#[tokio::test]
async fn provider_visibility_and_grants_matrix() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let admin = org.login("tester").await;
    let list_url = format!("/api/teams/{}/providers", org.team);
    let res = |id: &str| format!("/api/teams/{}/resources/providers/{id}", org.team);

    // 属主（tester）建供应商（默认团队可见），再切私有
    let (status, body) = send(
        &app,
        Method::POST,
        &list_url,
        Some(&admin),
        Some(serde_json::json!({ "name": "matrix-p", "protocol": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建供应商 200：{body}");
    let pid = body["data"]["id"].as_str().unwrap_or_default().to_string();
    let res_url = res(&pid) + "/visibility";
    let (status, body) = send(
        &app,
        Method::PATCH,
        &res_url,
        Some(&admin),
        Some(serde_json::json!({ "visibility": 2 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "属主切私有 200：url={res_url} body={body}"
    );

    // 三类观察者：只读成员（team_member）、manage 非属主（团队级 team_admin 行）
    let viewer = org.add_account("matrix-viewer").await;
    org.add_team_member(viewer, "team_member").await;
    let manager = org.add_account("matrix-manager").await;
    org.add_team_member(manager, "team_admin").await;
    let viewer_token = org.login("matrix-viewer").await;
    let manager_token = org.login("matrix-manager").await;
    let _ = manager;

    // 私有行：无授权成员列表不可见
    let (status, body) = send(&app, Method::GET, &list_url, Some(&viewer_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let listed = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("列表：{body}"));
    assert!(
        !listed
            .iter()
            .any(|m| m["id"].as_str() == Some(pid.as_str())),
        "私有行不得出现在无授权成员列表：{body}"
    );
    // 无授权成员不可写 grants（共享门 = manage ∨ 属主）
    let (status, _) = send(
        &app,
        Method::PUT,
        &(res(&pid).clone() + "/grants"),
        Some(&viewer_token),
        Some(serde_json::json!({ "grants": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "无共享权改 grants 403");

    // viewer 授权：列表可见，PATCH 仍 403（editor 才可改）
    let (status, body) = send(
        &app,
        Method::PUT,
        &(res(&pid).clone() + "/grants"),
        Some(&admin),
        Some(serde_json::json!({ "grants": [
            { "userId": viewer.to_string(), "relation": "viewer" }
        ] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "属主写 grants 200：{body}");
    let (status, body) = send(&app, Method::GET, &list_url, Some(&viewer_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let listed = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("列表：{body}"));
    assert!(
        listed
            .iter()
            .any(|m| m["id"].as_str() == Some(pid.as_str())),
        "viewer 授权后私有行可见：{body}"
    );
    let (status, _) = send(
        &app,
        Method::PATCH,
        &format!("{list_url}/{pid}"),
        Some(&viewer_token),
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "viewer 不可改（§4.1 修改行）"
    );

    // 升格 editor：可改（§4.1 修改例外）、不可删、不可共享
    let (status, body) = send(
        &app,
        Method::PUT,
        &(res(&pid).clone() + "/grants"),
        Some(&admin),
        Some(serde_json::json!({ "grants": [
            { "userId": viewer.to_string(), "relation": "editor" }
        ] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "升格 editor：{body}");
    let (status, _) = send(
        &app,
        Method::PATCH,
        &format!("{list_url}/{pid}"),
        Some(&viewer_token),
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "editor 可改（§4.1 修改行）");
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("{list_url}/{pid}"),
        Some(&viewer_token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "editor 不可删（§4.1 删除行）"
    );
    let (status, _) = send(
        &app,
        Method::PATCH,
        &(res(&pid) + "/visibility"),
        Some(&viewer_token),
        Some(serde_json::json!({ "visibility": 1 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "editor 不可改可见性（§4.1 共享行）"
    );

    // manage 非属主：私有行可见、可改可见性、可删（§4.1 manage 全通过）
    let (status, body) = send(&app, Method::GET, &list_url, Some(&manager_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let listed = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("列表：{body}"));
    assert!(
        listed
            .iter()
            .any(|m| m["id"].as_str() == Some(pid.as_str())),
        "manage 持有者私有行可见：{body}"
    );
    let (status, _) = send(
        &app,
        Method::PATCH,
        &(res(&pid) + "/visibility"),
        Some(&manager_token),
        Some(serde_json::json!({ "visibility": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manage 可改可见性");
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("{list_url}/{pid}"),
        Some(&manager_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manage 可删");
}

/// 会话列表授权（spec §4.2 列表 = 自己的 ∪ 被授权的；manage_any 全团队；
/// mine_only 恒严格本人）。
#[tokio::test]
async fn session_list_follows_grants() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let list_url = format!("/api/teams/{}/sessions", org.team);

    // 三个团队成员各建一席：alice / bob / carol（一步化团队成员行）
    let alice = org.add_account("list-alice").await;
    let bob = org.add_account("list-bob").await;
    let carol = org.add_account("list-carol").await;
    org.add_team_member(alice, "team_member").await;
    org.add_team_member(bob, "team_member").await;
    org.add_team_member(carol, "team_member").await;
    let alice_token = org.login("list-alice").await;
    let bob_token = org.login("list-bob").await;
    let carol_token = org.login("list-carol").await;
    let admin_token = org.login("tester").await;

    // 默认项目行（sessions.projectId 必填 FK 父行；两用户造会话共用）
    let project = db_entities::fixtures::seed_project(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    // 供应商行（sessions.providerId 必填 FK 父行；两用户造会话共用）
    let provider = db_entities::fixtures::seed_provider(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    let create = |app: &axum::Router, url: &str, token: &str, title: &str| {
        let app = app.clone();
        let url = url.to_string();
        let token = token.to_string();
        let title = title.to_string();
        async move {
            let (status, body) = send(
                &app,
                Method::POST,
                &url,
                Some(&token),
                Some(serde_json::json!({ "title": title, "projectId": project, "providerId": provider })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "建会话 200：{body}");
            body["data"]["id"].as_str().unwrap_or_default().to_string()
        }
    };
    let sa = create(&app, &list_url, &alice_token, "alice-s").await;
    let sb = create(&app, &list_url, &bob_token, "bob-s").await;

    let ids_of = |body: &serde_json::Value| -> Vec<String> {
        body["data"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items：{body}"))
            .iter()
            .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
            .collect()
    };
    // 初始：各见自己的
    let (status, body) = send(&app, Method::GET, &list_url, Some(&bob_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ids = ids_of(&body);
    assert!(ids.contains(&sb), "bob 见自己的会话：{ids:?}");
    assert!(
        !ids.contains(&sa),
        "未授权时 bob 不见 alice 的会话：{ids:?}"
    );

    // alice 授权 bob viewer：bob 列表 = 自己的 ∪ 被授权的
    let (status, body) = send(
        &app,
        Method::PUT,
        &format!("/api/teams/{}/resources/session/{sa}/grants", org.team),
        Some(&alice_token),
        Some(serde_json::json!({ "grants": [
            { "userId": bob.to_string(), "relation": "viewer" }
        ] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "属主授权 viewer：{body}");
    let (status, body) = send(&app, Method::GET, &list_url, Some(&bob_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ids = ids_of(&body);
    assert!(
        ids.contains(&sa) && ids.contains(&sb),
        "授权后并集：{ids:?}"
    );
    // mine_only 恒严格本人
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("{list_url}?mine_only=true"),
        Some(&bob_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ids = ids_of(&body);
    assert!(
        ids.contains(&sb) && !ids.contains(&sa),
        "mine_only 严格本人：{ids:?}"
    );

    // 无授权第三人不出现他人会话；manage_any（tester/tenant_admin）见全团队
    let (status, body) = send(&app, Method::GET, &list_url, Some(&carol_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ids = ids_of(&body);
    assert!(
        !ids.contains(&sa) && !ids.contains(&sb),
        "无授权第三人不见他人会话：{ids:?}"
    );
    let (status, body) = send(&app, Method::GET, &list_url, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ids = ids_of(&body);
    assert!(
        ids.contains(&sa) && ids.contains(&sb),
        "manage_any 全团队：{ids:?}"
    );

    // B 判别断言（C3 终裁）：成员缺 `session:create` 但有授权 → 列表 200 可见
    // （列表纯成员语义，无码不拦读面）；写操作门不放宽，新建仍 403。
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&admin_token),
        Some(serde_json::json!({
            "code": "browse_only",
            "name": "只读浏览",
            "scope": 2,
            "perms": ["menu:sessions"]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "建无 session:create 的团队级角色：{body}"
    );
    let browsr = org.add_account("list-browsr").await;
    org.add_team_member(browsr, "browse_only").await;
    let browsr_token = org.login("list-browsr").await;
    let (status, body) = send(
        &app,
        Method::PUT,
        &format!("/api/teams/{}/resources/session/{sa}/grants", org.team),
        Some(&alice_token),
        Some(serde_json::json!({ "grants": [
            { "userId": browsr.to_string(), "relation": "viewer" }
        ] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "属主授权 browsr viewer：{body}");
    let (status, body) = send(&app, Method::GET, &list_url, Some(&browsr_token), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "缺 session:create 但有授权的成员可列（B 判别）：{body}"
    );
    let ids = ids_of(&body);
    assert!(ids.contains(&sa), "browsr 经授权见 SA：{ids:?}");
    assert!(!ids.contains(&sb), "browsr 不见未授权的 SB：{ids:?}");
    let (status, _) = send(
        &app,
        Method::POST,
        &list_url,
        Some(&browsr_token),
        Some(serde_json::json!({ "title": "browsr 试建", "projectId": project, "providerId": provider })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "缺 session:create 新建 403（写门不放宽；projectId 已带——422 不会抢在 403 前）"
    );
}

/// W-NEW-10/234 之③：platform 租户管理端点——改名/停用/删除（PlatformAdmin 门控）。
/// 硬删裁定（2026-12-20）：DELETE = 行级删除 + 归属链级联全清，无归档态。
#[tokio::test]
async fn platform_tenant_rename_disable_delete_contract() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    // 建靶租户（无 adminUsername=操作人自举）
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "rename-target" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建靶租户 200：{json}");
    let tid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let detail_url = format!("/api/platform/tenants/{tid}");

    // 改名
    let (status, json) = send(
        &app,
        Method::PATCH,
        &detail_url,
        Some(&t),
        Some(serde_json::json!({ "name": "renamed-tenant" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "改名 200：{json}");
    assert_eq!(json["data"]["name"], "renamed-tenant", "改名生效：{json}");

    // 停用
    let (status, json) = send(
        &app,
        Method::PATCH,
        &detail_url,
        Some(&t),
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "停用 200：{json}");
    assert_eq!(json["data"]["status"], 0, "停用生效：{json}");

    // 列表回体契约（Frontend 状态列/停用恢复钮数据驱动依据）：status 透出；
    // archivedAt 字段随软删机制退役（回体无该键）
    let (status, json) = send(&app, Method::GET, "/api/platform/tenants", Some(&t), None).await;
    assert_eq!(status, StatusCode::OK, "列表 200：{json}");
    let row = json["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data 应为数组：{json}"))
        .iter()
        .find(|r| r["name"] == "renamed-tenant")
        .unwrap_or_else(|| panic!("改名后靶租户行应在列表：{json}"));
    assert_eq!(row["status"], 0, "列表透出停用态：{json}");
    assert!(
        row.get("archivedAt").is_none(),
        "archivedAt 键已随软删退役（回体不含）：{json}"
    );

    // 硬删（行级删除 + 归属链级联；无 GET detail 端点，经库断言）
    let (status, _) = send(&app, Method::DELETE, &detail_url, Some(&t), None).await;
    assert_eq!(status, StatusCode::OK, "删除 200");
    {
        use sea_orm::{ColumnTrait as CC, EntityTrait as ET, QueryFilter as QF};
        let tidv = uuid::Uuid::parse_str(&tid).unwrap_or_else(|e| panic!("租户 id 解析失败: {e}"));
        let row = db_entities::tenants::Entity::find_by_id(tidv)
            .one(org.state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查租户失败: {e}"));
        assert!(row.is_none(), "硬删后 DB 无行（行级消失）：{row:?}");
        // 归属链级联：靶租户的团队/成员/角色随清（DB 无派生行）
        let teams = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tidv))
            .all(org.state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 teams 失败: {e}"));
        assert!(teams.is_empty(), "靶租户团队级联消失：{teams:?}");
    }
    // 删除后列表无行（租户消失即列表面消失——硬删语义）
    let (status, json) = send(&app, Method::GET, "/api/platform/tenants", Some(&t), None).await;
    assert_eq!(status, StatusCode::OK, "删除后列表 200：{json}");
    assert!(
        !json["data"]
            .as_array()
            .unwrap_or_else(|| panic!("data 应为数组：{json}"))
            .iter()
            .any(|r| r["id"].as_str() == Some(tid.as_str())),
        "删除后列表无靶租户行：{json}"
    );
}

// ---------------------------------------------------------------------------
// 批③验收缺陷回归（QA 格③ Fail 六缺陷 D1–D6；硬删裁定修订：status 1 启用 /
// 0 停用保留可恢复；删除 = 行级消失，D2 走 DELETE）
// ---------------------------------------------------------------------------

/// QA D1（P1 停用放行）回归：租户停用后成员读/写/me/登录全链显式拒绝——
/// 停用前成员可读（控制面），停用后 teams 读/写 404（防探测合并 3002）、me 不再
/// 回显停用租户、唯一租户已停用的成员登录显式拒绝 4707；存活租户成员登录不受
/// 影响（防过度阻断对照面）。
#[tokio::test]
async fn disabled_tenant_member_access_rejected_and_login_gated() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    // 建靶租户（adminUsername 建号即成员——QA 同构）
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({
            "name": "d1-target",
            "adminUsername": "d1-member",
            "adminPassword": "pw-d1-123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建靶租户 200：{json}");
    let tid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let member = org
        .state
        .auth
        .find_active_by_username("d1-member")
        .await
        .unwrap_or_else(|e| panic!("查名失败: {e}"))
        .unwrap_or_else(|| panic!("靶租户管理员应已建"));
    let member_token = signed_access_token(member);

    // 控制面：停用前成员可读（200）
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{tid}/teams"),
        Some(&member_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "停用前成员可读：{body}");

    // 停用
    let (status, json) = send(
        &app,
        Method::PATCH,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "停用 200：{json}");
    assert_eq!(json["data"]["status"], 0, "停用生效：{json}");

    // 读探针：404 + 3002（防探测合并——成员身份但租户终态整体出界）
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{tid}/teams"),
        Some(&member_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "停用后成员读 404：{body}");
    assert_eq!(body["code"], 3002, "读探针 3002 信封：{body}");
    // 写探针：同拒（QA 写探针形态 POST teams）
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{tid}/teams"),
        Some(&member_token),
        Some(serde_json::json!({ "name": "d1-write-probe" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "停用后成员写 404：{body}");
    assert_eq!(body["code"], 3002, "写探针 3002 信封：{body}");

    // me：停用租户与所属团队不再回显（QA 格②「完整返回停用租户上下文」即缺陷）
    let (status, me) = send(&app, Method::GET, "/api/auth/me", Some(&member_token), None).await;
    assert_eq!(status, StatusCode::OK, "me 200：{me}");
    assert!(
        !me["data"]["tenants"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|x| x["id"].as_str() == Some(tid.as_str())),
        "me 不回显停用租户：{me}"
    );
    assert!(
        !me["data"]["teams"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|x| x["tenantId"].as_str() == Some(tid.as_str())),
        "me 不回显停用租户的团队：{me}"
    );

    // 登录面（QA 第五探针）：唯一租户已停用 → 4707 显式拒绝（凭据本身正确——
    // 非 2003，拒绝语义点名租户终态）
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "d1-member", "password": "pw-d1-123" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "停用租户成员登录拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4707, "登录拒绝 4707 TENANT_INACTIVE：{body}");

    // 对照面：存活租户成员登录不受影响（防过度阻断回归）
    let control = org.add_account("d1-control").await;
    org.add_team_member(control, "team_member").await;
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "d1-control", "password": "pw-123456" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "存活租户成员登录 200：{body}");
    assert_eq!(body["code"], 0, "对照面 code:0：{body}");

    // 恢复后成员回到界内（停用/恢复数据通路双向成立——QA「恢复语义在数据层可用」）
    let (status, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        Some(serde_json::json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "恢复 200");
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{tid}/teams"),
        Some(&member_token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "恢复后成员可读（缓存已即时失效）：{body}"
    );
}

/// QA D2（P2 软删放行）回归（硬删修订：DELETE 即行级消失）：已删租户成员读/me/登录全链
/// 显式拒绝——删除具备隔离效力。
#[tokio::test]
async fn archived_tenant_member_access_rejected_and_login_gated() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({
            "name": "d2-target",
            "adminUsername": "d2-member",
            "adminPassword": "pw-d2-123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建靶租户 200：{json}");
    let tid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let member = org
        .state
        .auth
        .find_active_by_username("d2-member")
        .await
        .unwrap_or_else(|e| panic!("查名失败: {e}"))
        .unwrap_or_else(|| panic!("靶租户管理员应已建"));
    let member_token = signed_access_token(member);

    // 删除（硬删——成员行随删，隔离生效）
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "删除 200");

    // 读探针：404 + 3002
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{tid}/teams"),
        Some(&member_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "已删租户成员读 404：{body}");
    assert_eq!(body["code"], 3002, "读探针 3002 信封：{body}");
    // 写探针：同拒
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{tid}/teams"),
        Some(&member_token),
        Some(serde_json::json!({ "name": "d2-write-probe" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "已删租户成员写 404：{body}");

    // me：已删租户与团队不再回显（QA §4「tenants 仍列该租户、teams 仍列默认团队」即缺陷）
    let (status, me) = send(&app, Method::GET, "/api/auth/me", Some(&member_token), None).await;
    assert_eq!(status, StatusCode::OK, "me 200：{me}");
    assert!(
        !me["data"]["tenants"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|x| x["id"].as_str() == Some(tid.as_str())),
        "me 不回显已删租户：{me}"
    );
    assert!(
        !me["data"]["teams"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|x| x["tenantId"].as_str() == Some(tid.as_str())),
        "me 不回显已删租户的团队：{me}"
    );

    // 登录面：唯一租户已删 → 4707 显式拒绝（QA §4「重新登录 200 派发新 token」即缺陷）
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "d2-member", "password": "pw-d2-123" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "已删租户成员登录拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4707, "登录拒绝 4707 TENANT_INACTIVE：{body}");
}

// QA D3（P2 平台域审计缺失）回归在 context_test::audit_mw_platform_and_auth_writes_record_nil_tenant
// （CollectingRecorder 锁中间件契约：平台/认证域全动作链 nil 租户落行）；
// 实库 NOT NULL 守卫契约由 audit crate record_rejects_missing_tenant 继续锁定。

/// QA D4 回归（硬删裁定修订）：DELETE = 行级删除——列表无行、DB 无行、派生行
/// 级联消失；重复删除 404（行已不存在，防探测与不存在同语义）。
#[tokio::test]
async fn delete_tenant_hard_deletes_row_and_derived_rows() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    // 建靶租户（带管理员——派生链含团队/成员/角色，断言级联消失面）
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({
            "name": "d4-target",
            "adminUsername": "d4-member",
            "adminPassword": "pw-d4-123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建靶租户 200：{json}");
    let tid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let tidv = uuid::Uuid::parse_str(&tid).unwrap_or_else(|e| panic!("租户 id 解析失败: {e}"));

    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "删除 200");

    // 列表无行（硬删语义：租户消失即列表面消失，无「已删除」态行）
    let (status, json) = send(&app, Method::GET, "/api/platform/tenants", Some(&t), None).await;
    assert_eq!(status, StatusCode::OK, "列表 200：{json}");
    assert!(
        !json["data"]
            .as_array()
            .unwrap_or_else(|| panic!("data 应为数组：{json}"))
            .iter()
            .any(|r| r["id"].as_str() == Some(tid.as_str())),
        "删除后列表无靶租户行：{json}"
    );

    // DB 无行 + 派生行级联消失（团队/成员/角色）
    {
        use sea_orm::{ColumnTrait as CC, EntityTrait as ET, QueryFilter as QF};
        let row = db_entities::tenants::Entity::find_by_id(tidv)
            .one(org.state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查租户失败: {e}"));
        assert!(row.is_none(), "删除后 DB 无行（行级消失）：{row:?}");
        let teams = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tidv))
            .all(org.state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 teams 失败: {e}"));
        assert!(teams.is_empty(), "靶租户团队级联消失：{teams:?}");
        let roles = db_entities::roles::Entity::find()
            .filter(db_entities::roles::Column::TenantId.eq(tidv))
            .all(org.state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 roles 失败: {e}"));
        assert!(roles.is_empty(), "靶租户角色级联消失：{roles:?}");
    }

    // 已删行不可再寻址：改名/删除重放均 404（NotFound，与不存在同语义防探测）
    for (method, payload, what) in [
        (
            Method::PATCH,
            Some(serde_json::json!({ "name": "d4-renamed" })),
            "改名",
        ),
        (Method::DELETE, None, "重复删除"),
    ] {
        let (status, body) = send(
            &app,
            method,
            &format!("/api/platform/tenants/{tid}"),
            Some(&t),
            payload,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "已删行{what} 404：{body}");
    }
}

/// QA D5（P1 default 可停用）+ D6（P1 default 可删除）回归：内置 default 租户
/// 停用/删除显式拒绝 4706（数据不翻转——status 保持 1）；
/// 恢复语义与改名不受内置拒面影响。
#[tokio::test]
async fn builtin_default_tenant_disable_and_delete_rejected() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    // 经 API 建同名 default（保护锚 = 内置租户名，与 bootstrap 播种名同源）
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "default" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建 default 租户 200：{json}");
    let tid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let detail_url = format!("/api/platform/tenants/{tid}");

    // D5：停用显式拒绝
    let (status, body) = send(
        &app,
        Method::PATCH,
        &detail_url,
        Some(&t),
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "default 停用拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4706, "4706 BUILTIN_TENANT_PROTECTED：{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("不可停用"),
        "拒绝文案点名停用：{body}"
    );

    // D6：删除显式拒绝
    let (status, body) = send(&app, Method::DELETE, &detail_url, Some(&t), None).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "default 删除拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4706, "4706 BUILTIN_TENANT_PROTECTED：{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("不可删除"),
        "拒绝文案点名删除：{body}"
    );

    // 数据面零翻转：status 仍 1（保护不止于响应码；archivedAt 键已随软删退役）
    let (status, json) = send(&app, Method::GET, "/api/platform/tenants", Some(&t), None).await;
    assert_eq!(status, StatusCode::OK, "列表 200：{json}");
    let row = json["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data 应为数组：{json}"))
        .iter()
        .find(|r| r["id"].as_str() == Some(tid.as_str()))
        .unwrap_or_else(|| panic!("default 行应在列表：{json}"));
    assert_eq!(row["status"], 1, "default status 未被翻转：{json}");
    assert!(
        row.get("archivedAt").is_none(),
        "default archivedAt 未被置值：{json}"
    );

    // 非拒面不受影响：显式恢复（enabled:true）正常放行
    let (status, body) = send(
        &app,
        Method::PATCH,
        &detail_url,
        Some(&t),
        Some(serde_json::json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "恢复语义不在拒面：{body}");

    // PM 裁定并入：default 改名入拒面（名称即保护锚，改名会移锚）→ 4706
    let (status, body) = send(
        &app,
        Method::PATCH,
        &detail_url,
        Some(&t),
        Some(serde_json::json!({ "name": "default" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "default 改名拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4706, "4706 BUILTIN_TENANT_PROTECTED：{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("不可改名"),
        "拒绝文案点名改名：{body}"
    );
}

/// PM 裁定并入（批③格②③续）：refresh 终态门与 login 同语义——唯一租户停用/
/// 已删租户的用户 refresh 换新 → 400 4707 显式拒绝（硬删后成员行随删，同判）；平台管理员
/// 不受终态门约束（对照面）。
#[tokio::test]
async fn refresh_gated_for_dead_tenant_user() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    // 建靶租户 + 首管理员，登录拿 refresh token（存活期成功——与 login 门同链）
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({
            "name": "rf-target",
            "adminUsername": "rf-member",
            "adminPassword": "pw-rf-123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建靶租户 200：{json}");
    let tid = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "rf-member", "password": "pw-rf-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "登录 200：{json}");
    let rt = json["data"]["refreshToken"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!rt.is_empty(), "登录应签发 refreshToken：{json}");

    // 停用 → refresh 显式拒绝 4707（新对签发成功但终态门拦截——与 login 同语义）
    let (status, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "停用 200");
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(serde_json::json!({ "refreshToken": rt })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "停用后 refresh 拒绝 400：{body}"
    );
    assert_eq!(
        body["code"], 4707,
        "refresh 终态门 4707 TENANT_INACTIVE：{body}"
    );

    // 恢复 → 重新登录（被拒那笔 refresh 已轮换烧掉旧 token——轮换先于终态门，
    // 客户端须重登）→ refresh 回通路（对照：存活租户成员续期不受影响）
    let (status, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        Some(serde_json::json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "恢复 200");
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "rf-member", "password": "pw-rf-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "恢复后重登 200：{json}");
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(serde_json::json!({ "refreshToken": json["data"]["refreshToken"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "存活租户成员 refresh 200：{body}");
    let rt = body["data"]["refreshToken"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    // 删除 → 同拒（rotated 后的 refresh token 在手，删除后换新被终态门拦截）
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/platform/tenants/{tid}"),
        Some(&t),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "删除 200");
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(serde_json::json!({ "refreshToken": rt })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "删除后 refresh 拒绝 400：{body}"
    );
    assert_eq!(
        body["code"], 4707,
        "refresh 终态门 4707 TENANT_INACTIVE：{body}"
    );

    // 对照面：平台管理员 refresh 不受终态门约束
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "tester", "password": "pw123456" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin 登录 200：{json}");
    let admin_rt = json["data"]["refreshToken"].as_str().unwrap_or_default();
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(serde_json::json!({ "refreshToken": admin_rt })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "平台管理员 refresh 200：{body}");
    assert_eq!(body["code"], 0, "对照面 code:0：{body}");
}

/// QA 补漏 D-2：租户名全局唯一——同名创建显式拒绝 4708 TENANT_NAME_TAKEN
/// （含 trim 空白变体与已归档行占用）；改名面同码契约统一（原 1001 参数段归位
/// 4700 组织域段）；名称唯一化同时封死「新建第二台 default 抢 BUILTIN_TENANT_NAME
/// 保护锚」绕过面（保护锚闭环件，见 D-2 评估）。
#[tokio::test]
async fn tenant_name_globally_unique_on_create() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let t = signed_access_token(org.admin_user);
    // 首建成功
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "dup-name" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "首建 200：{json}");
    // 同名再建 → 4708
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "dup-name" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "同名再建拒绝 400：{body}");
    assert_eq!(body["code"], 4708, "4708 TENANT_NAME_TAKEN：{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("已被其他租户占用"),
        "拒绝文案点名占用：{body}"
    );
    // trim 空白变体同名同拒（存储口径 trim 后比对）
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "  dup-name  " })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "空白变体同名拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4708, "空白变体 4708：{body}");

    // 保护锚闭环面：default 占位后，第二台 default 同拒
    let (status, _) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "default" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "default 首建 200");
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "default" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "第二台 default 拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4708, "第二台 default 4708：{body}");

    // 改名撞占用：他租户改名撞既有名 → 同码 4708（含撞 default——绕 default
    // 改名拒面的「先改名后占锚」路径封死）
    let (status, json) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&t),
        Some(serde_json::json!({ "name": "renamer" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "renamer 建 200：{json}");
    let tid2 = json["data"]["id"].as_str().unwrap_or_default().to_string();
    let (status, body) = send(
        &app,
        Method::PATCH,
        &format!("/api/platform/tenants/{tid2}"),
        Some(&t),
        Some(serde_json::json!({ "name": "default" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "改名撞 default 拒绝 400：{body}"
    );
    assert_eq!(body["code"], 4708, "改名撞名 4708：{body}");
}
