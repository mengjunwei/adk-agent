//! 上下文提取器测试（组织与权限基座 Task 4.3，spec §5.1 失败语义 + §4.2 会话矩阵
//! + §6.5 审计作用域）：
//! - `TeamCtx`：非成员 404（防探测合并）/ 成员缺码 403；
//! - `TenantCtx`：非租户成员 404；
//! - `PlatformAdmin`：非平台管理员 403；
//! - `SessionCtx`：属主 / admin(manage_any) / editor / viewer / 无关系 读写矩阵；
//! - 审计中间件：租户作用域单元格经提取器写入、平台操作记 None。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect（workspace lints）。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

use http_api::test_support::sign_access_token;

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

/// `TeamCtx`：团队不存在 / 用户不在其中（且租户级角色未授予团队级码）→ 404
/// ——与不存在同形，防探测（spec §5.1）。
#[tokio::test]
async fn team_ctx_404_for_non_member() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    // 仅租户成员（tenant_member 零码）：未挂团队 → team_access None → 404
    let mate = org.add_account("ctx-404-mate").await;
    let token = sign_access_token(mate);
    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{}/sessions", org.team),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "非团队成员 404（防探测）");
    // 团队 id 不存在：同形 404（任一身份）
    let admin_token = sign_access_token(org.admin_user);
    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{}/sessions", Uuid::now_v7()),
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "团队不存在 404");
}

/// `TeamCtx`：成员缺码 403——team_member 有 read/use 无 `provider:manage`，
/// 新建供应商（需 manage）必须 403 而非 404。
#[tokio::test]
async fn team_ctx_403_when_missing_code() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let mate = org.add_account("ctx-403-mate").await;
    org.add_team_member(mate, "team_member").await;
    let token = org.login("ctx-403-mate").await;
    let (status, _) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{}/providers", org.team),
        Some(&token),
        Some(serde_json::json!({ "name": "p", "protocol": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "成员缺 provider:manage 403");
}

/// `TenantCtx`：全局用户（无该租户成员行）→ 404——租户不存在与非成员同形。
#[tokio::test]
async fn tenant_ctx_404_for_non_member() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let loner = org.add_account("ctx-tenant-loner").await;
    let token = sign_access_token(loner);
    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{}/roles", org.tenant),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "非租户成员 404（防探测）");
    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/tenants/{}/roles", Uuid::now_v7()),
        Some(&sign_access_token(org.admin_user)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "租户不存在 404");
}

/// `PlatformAdmin`：普通用户（is_platform_admin=false）打平台端点 → 403。
#[tokio::test]
async fn platform_admin_403_for_normal_user() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let plain = org.add_account("ctx-plain").await;
    let token = sign_access_token(plain);
    for path in ["/api/platform/tenants", "/api/platform/users"] {
        let (status, _) = send(&app, Method::GET, path, Some(&token), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "非平台管理员 403：{path}");
    }
}

/// `SessionCtx` 关系矩阵（spec §4.2）：属主 / admin（manage_any）/ editor /
/// viewer / 无关系 × 读（GET）/ 写（PATCH）/ 共享（PUT grants）/ 删除（DELETE）。
#[tokio::test]
async fn session_ctx_relations() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    // 五类观察者：属主 alice、editor、viewer、manage_any（第二 tenant_admin）、
    // 无关系成员
    let alice = org.add_account("rel-alice").await;
    let editor = org.add_account("rel-editor").await;
    let viewer = org.add_account("rel-viewer").await;
    let outsider = org.add_account("rel-outsider").await;
    org.add_team_member(alice, "team_member").await;
    org.add_team_member(editor, "team_member").await;
    org.add_team_member(viewer, "team_member").await;
    org.add_team_member(outsider, "team_member").await;
    // 派生模型：manage_any 经团队级 team_admin 行（team_member 之上的团队级码；
    // 租户级 tenant_admin 角色不得挂团队行）
    let rel_admin = org.add_account("rel-admin").await;
    org.add_team_member(rel_admin, "team_admin").await;
    let alice_token = org.login("rel-alice").await;
    let editor_token = org.login("rel-editor").await;
    let viewer_token = org.login("rel-viewer").await;
    let admin_token = org.login("rel-admin").await;
    let outsider_token = org.login("rel-outsider").await;

    // 默认项目行 + 供应商行（projectId/providerId 必填 FK 父行）+ 属主建会话
    let project = db_entities::fixtures::seed_project(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    let provider = db_entities::fixtures::seed_provider(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{}/sessions", org.team),
        Some(&alice_token),
        Some(
            serde_json::json!({ "title": "关系矩阵", "projectId": project, "providerId": provider }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "属主建会话 200：{body}");
    let sid = body["data"]["id"].as_str().unwrap_or_default().to_string();
    let session_url = format!("/api/sessions/{sid}");
    let grants_url = format!("/api/teams/{}/resources/session/{sid}/grants", org.team);

    // 属主授权 editor + viewer
    let (status, body) = send(
        &app,
        Method::PUT,
        &grants_url,
        Some(&alice_token),
        Some(serde_json::json!({ "grants": [
            { "userId": editor.to_string(), "relation": "editor" },
            { "userId": viewer.to_string(), "relation": "viewer" }
        ] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "属主写 grants 200：{body}");

    // 读（GET 单查）：属主 / editor / viewer / admin(manage_any) 200；无关系 403
    for (token, expected, who) in [
        (&alice_token, StatusCode::OK, "属主"),
        (&editor_token, StatusCode::OK, "editor"),
        (&viewer_token, StatusCode::OK, "viewer"),
        (&admin_token, StatusCode::OK, "admin"),
        (&outsider_token, StatusCode::FORBIDDEN, "无关系"),
    ] {
        let (status, _) = send(&app, Method::GET, &session_url, Some(token), None).await;
        assert_eq!(status, expected, "读·{who}");
    }
    // viewer 回读 my_relation 投影
    let (status, body) = send(&app, Method::GET, &session_url, Some(&viewer_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["data"]["myRelation"], "viewer",
        "viewer 关系投影：{body}"
    );

    // 写（PATCH）：属主 / editor / admin 200；viewer / 无关系 403
    for (token, expected, who) in [
        (&alice_token, StatusCode::OK, "属主"),
        (&editor_token, StatusCode::OK, "editor"),
        (&viewer_token, StatusCode::FORBIDDEN, "viewer"),
        (&admin_token, StatusCode::OK, "admin"),
        (&outsider_token, StatusCode::FORBIDDEN, "无关系"),
    ] {
        let (status, _) = send(
            &app,
            Method::PATCH,
            &session_url,
            Some(token),
            Some(serde_json::json!({ "title": "矩阵改题" })),
        )
        .await;
        assert_eq!(status, expected, "写·{who}");
    }

    // 共享（PUT grants）：viewer / editor / 无关系 403；admin(manage_any) 200
    for (token, expected, who) in [
        (&viewer_token, StatusCode::FORBIDDEN, "viewer"),
        (&editor_token, StatusCode::FORBIDDEN, "editor"),
        (&outsider_token, StatusCode::FORBIDDEN, "无关系"),
        (&admin_token, StatusCode::OK, "admin"),
    ] {
        let (status, _) = send(
            &app,
            Method::PUT,
            &grants_url,
            Some(token),
            Some(serde_json::json!({ "grants": [] })),
        )
        .await;
        assert_eq!(status, expected, "共享·{who}");
    }

    // 删除（§4.2 = 属主 ∨ manage_any）：editor 403；viewer 403；属主 200
    let (status, _) = send(
        &app,
        Method::DELETE,
        &session_url,
        Some(&editor_token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "editor 不可删（§4.2 删除行）"
    );
    let (status, _) = send(
        &app,
        Method::DELETE,
        &session_url,
        Some(&viewer_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer 不可删");
    let (status, _) = send(&app, Method::DELETE, &session_url, Some(&alice_token), None).await;
    assert_eq!(status, StatusCode::OK, "属主可删");
}

/// 审计作用域单元格（§6.5）：TenantCtx 写请求把租户写入扩展，中间件在处理器
/// 返回后读取落审计——租户操作记该租户、平台操作记 nil 租户（QA 格③ P2-C：
/// 中间件直出 Some(nil)，实库 audit_logs.tenant_id NOT NULL 可落行）。
#[tokio::test]
async fn audit_mw_records_team_tenant() {
    let mut org = http_api::test_support::minimal_org().await;
    let recorder = http_api::test_support::CollectingRecorder::new();
    org.state.inject_audit(recorder.clone());
    let app = http_api::build_router(org.state.clone());
    let admin_token = sign_access_token(org.admin_user);

    // 租户域写（TenantCtx 提取成功 → 单元格 = 该租户）
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/tenants/{}/teams", org.tenant),
        Some(&admin_token),
        Some(serde_json::json!({ "name": "audit-team" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建团队 200：{body}");

    // 平台域写（PlatformAdmin 无租户解析 → 中间件兜底 nil 租户）
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&admin_token),
        Some(serde_json::json!({
            "name": "audit-tenant",
            "adminUsername": "audit-admin",
            "adminPassword": "pw-audit-8"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建租户 200：{body}");

    // 审计落条目异步（tokio::spawn）——轮询至两条齐或超时
    let mut tenant_entry: Option<http_api::audit::AuditEntry> = None;
    let mut platform_entry: Option<http_api::audit::AuditEntry> = None;
    for _ in 0..60 {
        let snap = recorder.snapshot();
        for e in snap {
            if e.resource_id == Some(org.tenant) && tenant_entry.is_none() {
                tenant_entry = Some(e.clone());
            }
            if e.tenant_id == Some(uuid::Uuid::nil())
                && e.operation == "platform.create"
                && platform_entry.is_none()
            {
                platform_entry = Some(e.clone());
            }
        }
        if tenant_entry.is_some() && platform_entry.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let tenant_entry = tenant_entry.unwrap_or_else(|| panic!("租户域写应落审计条目"));
    assert_eq!(
        tenant_entry.tenant_id,
        Some(org.tenant),
        "TenantCtx 写请求审计租户 = 路径租户"
    );
    assert_eq!(tenant_entry.operation, "tenants.create", "操作 = 域.动作");
    assert_eq!(
        tenant_entry.team_id, None,
        "租户级路由无团队解析面 → teamId None"
    );
    // 团队域写（TeamCtx 提取成功 → 单元格 = (租户, 团队)；E 件归属标注 ②）
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{}/providers", org.team),
        Some(&admin_token),
        Some(
            serde_json::json!({ "name": "audit-provider", "protocol": 1, "baseUrl": "https://example.invalid/v1" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建供应商 200：{body}");
    let mut team_entry: Option<http_api::audit::AuditEntry> = None;
    for _ in 0..60 {
        for e in recorder.snapshot() {
            // operation 取路径第二段（/api/{domain}/…）→ 团队域建供应商 = teams.create
            // （与上方租户域 tenants.create 唯一区分）
            if e.operation == "teams.create" && e.team_id.is_some() && team_entry.is_none() {
                team_entry = Some(e.clone());
            }
        }
        if team_entry.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let team_entry = team_entry.unwrap_or_else(|| panic!("团队域写应落审计条目"));
    assert_eq!(
        team_entry.tenant_id,
        Some(org.tenant),
        "TeamCtx 写请求审计租户 = 团队反查租户"
    );
    assert_eq!(
        team_entry.team_id,
        Some(org.team),
        "TeamCtx 写请求审计团队 = 路径团队（audit 行 teamId 源头）"
    );
    let platform_entry = platform_entry.unwrap_or_else(|| panic!("平台域写应落审计条目"));
    assert_eq!(
        platform_entry.tenant_id,
        Some(uuid::Uuid::nil()),
        "平台操作记 nil 租户（QA 格③ P2-C 收口：中间件直出 nil，不再被 write 守卫拒收）"
    );
}

/// QA 格③ P2-C 回归：平台域与认证域**全动作链**审计落行——建/改/删租户与真实
/// 登录均产生 nil 租户条目（operation=域.动作、user_id 回查到操作者），不再被
/// write 守卫拒收后 `let _` 吞错。
#[tokio::test]
async fn audit_mw_platform_and_auth_writes_record_nil_tenant() {
    let mut org = http_api::test_support::minimal_org().await;
    let recorder = http_api::test_support::CollectingRecorder::new();
    org.state.inject_audit(recorder.clone());
    let app = http_api::build_router(org.state.clone());
    let admin_token = sign_access_token(org.admin_user);

    // 平台域三动作：建 → 改 → 删（靶租户经 API 建，非内置名，可删）
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/platform/tenants",
        Some(&admin_token),
        Some(serde_json::json!({ "name": "audit-nil-target" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建靶租户 200：{body}");
    let tid = body["data"]["id"].as_str().unwrap_or_default().to_string();
    let detail_url = format!("/api/platform/tenants/{tid}");
    let (status, body) = send(
        &app,
        Method::PATCH,
        &detail_url,
        Some(&admin_token),
        Some(serde_json::json!({ "name": "audit-nil-renamed" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "改名 200：{body}");
    let (status, _) = send(&app, Method::DELETE, &detail_url, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "删除 200");

    // 认证域：真实登录（tester 平台管理员——终态登录门对平台管理员短路）
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "tester", "password": "pw123456" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "登录 200：{body}");

    // 轮询至四条齐（platform.create/update/delete + auth.create）或超时
    let want = [
        "platform.create",
        "platform.update",
        "platform.delete",
        "auth.create",
    ];
    let mut got: Vec<http_api::audit::AuditEntry> = Vec::new();
    for _ in 0..60 {
        got = recorder
            .snapshot()
            .into_iter()
            .filter(|e| want.contains(&e.operation.as_str()))
            .collect();
        if got.len() >= want.len() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    for op in want {
        let e = got.iter().find(|e| e.operation == op).unwrap_or_else(|| {
            panic!(
                "{op} 应落审计条目（QA P2-C：平台/认证域零记录即缺陷）：{:?}",
                got.iter().map(|e| e.operation.clone()).collect::<Vec<_>>()
            )
        });
        assert_eq!(
            e.tenant_id,
            Some(uuid::Uuid::nil()),
            "{op} 记 nil 租户（audit_logs.tenant_id NOT NULL 由 nil 满足）"
        );
    }
    // 操作者归属：platform.* 三笔经 Bearer 回查到 admin；auth.create（登录）请求
    // 本身不带 Bearer——按匿名落行（resolve_user_id 契约：缺失 token 落 None，
    // 审计仍记录匿名操作）
    for op in ["platform.create", "platform.update", "platform.delete"] {
        let e = got
            .iter()
            .find(|e| e.operation == op)
            .unwrap_or_else(|| panic!("{op} 条目应已收集"));
        assert_eq!(e.user_id, Some(org.admin_user), "{op} 操作者 = admin");
    }
    let login_entry = got
        .iter()
        .find(|e| e.operation == "auth.create")
        .unwrap_or_else(|| panic!("auth.create 条目应已收集"));
    assert_eq!(login_entry.user_id, None, "登录探针按匿名落行（无 Bearer）");
}

// ---------------------------------------------------------------------------
// 返工对照（WSL 集成测试发现 #9 run/approve 面审计行恒缺失）：run/steer/approve
// 族经 load_session_ctx / resolve_pending 漏斗解析上下文（不走 FromRequestParts
// 提取器），作用域单元格无人写入 → tenant None → 该面审计覆盖为零。修复后
// （audit_mw task_local 双通道 + 漏斗级 set_audit_scope）该面审计行必须存在且
// 租户/团队正确——本组测试锁行为（含集群 307 面 routing_test 侧）。
// ---------------------------------------------------------------------------

/// 造会话行（approvals_route_test 同款 FK 链：租户/属主/团队/项目/供应商 → 会话）。
/// 返回 (session_id, team_id)。
async fn insert_session_row(
    conn: &sea_orm::DatabaseConnection,
    tenant: Uuid,
    owner: Uuid,
) -> (Uuid, Uuid) {
    use sea_orm::{ActiveModelTrait, Set};
    let id = Uuid::now_v7();
    let now = chrono::Utc::now();
    let team = db_entities::fixtures::seed_team(conn, tenant, owner).await;
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("audit-run-provider".into()),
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
    db_entities::sessions::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("审计 run 面测试会话".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("造会话行失败: {e}"));
    (id, team)
}

/// run/steer/approve 面审计行存在性：POST run（agent 未装配落业务错误）、POST steer、
/// POST approve（造等待行回填 deny）三笔全部落审计行且租户/团队正确——修复前
/// 三笔 tenant None（Validation 1001 拒行的生产等价形态），任一回退即在此暴露。
#[tokio::test]
async fn audit_mw_run_approve_face_records_rows() {
    let mut org = http_api::test_support::minimal_org().await;
    let recorder = http_api::test_support::CollectingRecorder::new();
    org.state.inject_audit(recorder.clone());
    let app = http_api::build_router(org.state.clone());
    let token = sign_access_token(org.admin_user);
    let owner = org.admin_user;

    let (session, session_team) = insert_session_row(org.state.db.conn(), org.tenant, owner).await;

    // ① run 面（本节点未装配 agent → 业务错误响应；load_session_ctx 已在能力
    //    判定前写入作用域单元格——审计行不因响应成败缺席）
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/sessions/{session}/run"),
        Some(&token),
        Some(serde_json::json!({ "messages": [] })),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "run 面 5xx：{body}"
    );

    // ② steer 面（同漏斗）
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/sessions/{session}/steer"),
        Some(&token),
        Some(serde_json::json!({ "content": "审计探针" })),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "steer 面 5xx：{body}"
    );

    // ③ approve 面：造等待行（tenant/owner/会话齐备）后回填 deny——
    //    resolve_pending → load_session_ctx 写单元格（会话可写判定在途）
    let call_id = format!("call-audit-{}", Uuid::now_v7().simple());
    let run_id = Uuid::now_v7();
    let now = chrono::Utc::now();
    use sea_orm::{ActiveModelTrait, Set};
    db_entities::approval_pending::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(org.tenant),
        session_id: Set(session),
        owner_user_id: Set(owner),
        run_id: Set(run_id.to_string()),
        function_call_id: Set(call_id.clone()),
        tool: Set("shell".into()),
        preview: Set("{\"command\":\"echo audit\"}".into()),
        created_at: Set(now),
        decision_json: Set(None),
        decided_at: Set(None),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("造等待行失败: {e}"));
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/runs/{run_id}/approve"),
        Some(&token),
        Some(
            serde_json::json!({ "approvalId": call_id, "approved": false, "note": "审计探针拒绝" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "deny 回填 200：{body}");

    // 审计落条目异步（tokio::spawn）——轮询至三笔齐或超时
    let mut run_entry: Option<http_api::audit::AuditEntry> = None;
    let mut steer_entry: Option<http_api::audit::AuditEntry> = None;
    let mut approve_entry: Option<http_api::audit::AuditEntry> = None;
    for _ in 0..80 {
        for e in recorder.snapshot() {
            // run/steer 同域同资源键（operation/resource_id 同形）——按 detail.status
            // 区分不出，任一存在即锁「run 面审计行存在」；分别以先后计数区分无必要
            if e.resource_id == Some(session)
                && e.operation == "sessions.create"
                && run_entry.is_none()
            {
                run_entry = Some(e.clone());
            } else if run_entry.is_some()
                && e.resource_id == Some(session)
                && e.operation == "sessions.create"
                && steer_entry.is_none()
            {
                steer_entry = Some(e.clone());
            }
            if e.resource_id == Some(run_id) && approve_entry.is_none() {
                approve_entry = Some(e.clone());
            }
        }
        if run_entry.is_some() && steer_entry.is_some() && approve_entry.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let run_entry = run_entry.unwrap_or_else(|| panic!("run 面审计行应存在（发现 #9 回归）"));
    assert_eq!(
        run_entry.tenant_id,
        Some(org.tenant),
        "run 面审计租户 = 会话租户"
    );
    assert_eq!(
        run_entry.team_id,
        Some(session_team),
        "run 面审计团队 = 会话团队（漏斗级写入携出）"
    );
    let _steer_entry =
        steer_entry.unwrap_or_else(|| panic!("steer 面审计行应存在（发现 #9 回归）"));
    let approve_entry =
        approve_entry.unwrap_or_else(|| panic!("approve 面审计行应存在（发现 #9 回归）"));
    assert_eq!(
        approve_entry.tenant_id,
        Some(org.tenant),
        "approve 面审计租户 = 会话租户"
    );
    assert_eq!(
        approve_entry
            .detail
            .as_ref()
            .and_then(|d| d.get("status"))
            .and_then(|s| s.as_u64()),
        Some(200),
        "approve 面审计行回执态 = 200"
    );
}
