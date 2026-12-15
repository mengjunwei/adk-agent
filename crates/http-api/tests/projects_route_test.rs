//! 项目域路由测试（P2 项目域批 2，QA 评审口径：R-b 挂载防探测 404 / R-c 过滤空列表 /
//! 隔离硬性项）：
//! - CRUD 与归档生命周期（软删幂等、列表默认不含归档、include_archived 可查、重名 1001）；
//! - 门控（member 可读不可管）与跨团队防探测 404（不区分「不存在」与「不在本团队」）；
//! - 会话挂点：新建带项目 / 换挂校验 / 显式摘除 / `?project_id=none|uuid|不存在` 过滤；
//! - 团队任务列表：goals 经 session 派生项目归属 + 过滤档。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use tower::ServiceExt;
use uuid::Uuid;

use http_api::test_support::sign_access_token as signed_access_token;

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

fn data(json: &serde_json::Value) -> serde_json::Value {
    json.get("data").cloned().unwrap_or(serde_json::Value::Null)
}

/// Page 信封（data.items）取 id 数组；裸数组形态直接读（防御两种信封）。
fn page_ids(json: &serde_json::Value) -> Vec<String> {
    let d = data(json);
    let arr = d.get("items").or_else(|| d.as_array().map(|_| &d));
    arr.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|r| r["id"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// 普通团队成员（team_member 角色——可读可挂载不可管理）。
async fn add_team_member_user(
    state: &http_api::state::AppState,
    tenant: Uuid,
    team: Uuid,
    admin: Uuid,
) -> String {
    let user = Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: Set(user),
        username: Set(Some(format!("member-{}", user.simple()))),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("成员".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("建成员用户失败: {e}"));
    let role = db_entities::roles::Entity::find()
        .filter(db_entities::roles::Column::TenantId.eq(tenant))
        .filter(db_entities::roles::Column::Code.eq("team_member"))
        .one(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 team_member 角色失败: {e}"))
        .unwrap_or_else(|| panic!("team_member 角色应已播种"));
    db_entities::team_members::ActiveModel {
        team_id: Set(team),
        user_id: Set(user),
        role_id: Set(role.id),
        created_by: Set(admin),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插团队成员失败: {e}"));
    signed_access_token(user)
}

#[tokio::test]
async fn projects_crud_and_archive_lifecycle() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let base = format!("/api/teams/{}/projects", org.team);

    // 建
    let (status, body) = send(
        &app,
        Method::POST,
        &base,
        Some(&token),
        Some(serde_json::json!({ "name": "deploy", "description": "部署线" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建项目 200：{body}");
    let pid = data(&body)["id"].as_str().unwrap_or_default().to_string();
    assert!(!pid.is_empty());
    assert_eq!(
        data(&body)["teamId"].as_str(),
        Some(org.team.to_string().as_str())
    );

    // 重名 1001（UNIQUE(team_id, name) 的应用层形态）
    let (status, body) = send(
        &app,
        Method::POST,
        &base,
        Some(&token),
        Some(serde_json::json!({ "name": "deploy" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "同团队重名拒绝：{body}");
    assert_eq!(body["code"].as_i64(), Some(1001), "重名走参数错误：{body}");

    // 改名 + 描述清空（显式 null）
    let (status, body) = send(
        &app,
        Method::PATCH,
        &format!("{base}/{pid}"),
        Some(&token),
        Some(serde_json::json!({ "name": "deploy-v2", "description": null })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "改名 200：{body}");
    assert_eq!(data(&body)["name"].as_str(), Some("deploy-v2"));

    // 归档（DELETE = 软删）→ 默认列表不含 → includeArchived 含 → 幂等归档
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("{base}/{pid}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "归档 200：{body}");
    // QA-DEF-P2-10 新契约：data = { project: ProjectDto, movedSessions }——无绑定
    // 会话时 movedSessions = 0
    assert!(
        data(&body)["project"]["archivedAt"].is_string(),
        "回执 project 带归档时间：{body}"
    );
    assert_eq!(
        data(&body)["movedSessions"].as_i64(),
        Some(0),
        "无绑定会话迁移计数 0：{body}"
    );
    let (status, body) = send(&app, Method::GET, &base, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    // QA-DEF-P2-10：默认列表不含归档项目；归档路径自愈的「默认项目」在列
    let arr = data(&body).as_array().cloned().unwrap_or_default();
    assert!(
        !arr.iter().any(|p| p["id"].as_str() == Some(pid.as_str())),
        "默认列表不含归档：{body}"
    );
    assert!(
        arr.iter().any(|p| p["name"].as_str() == Some("默认项目")),
        "自愈的默认项目在列：{body}"
    );
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("{base}?includeArchived=true"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // QA-DEF-P2-10：含归档列表 = 归档项目 + 自愈默认项目两行
    let arr = data(&body).as_array().cloned().unwrap_or_default();
    assert_eq!(arr.len(), 2, "含归档参数可查（归档 + 自愈默认）：{body}");
    assert!(
        arr.iter()
            .any(|p| p["id"].as_str() == Some(pid.as_str()) && p["archivedAt"].is_string()),
        "归档项目在含归档列表：{body}"
    );
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("{base}/{pid}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "幂等归档 200");
}

#[tokio::test]
async fn projects_gate_and_cross_team_probing_404() {
    let org = http_api::test_support::minimal_org().await;
    let member = add_team_member_user(&org.state, org.tenant, org.team, org.admin_user).await;
    let app = http_api::build_router(org.state.clone());
    let admin = signed_access_token(org.admin_user);
    let base = format!("/api/teams/{}/projects", org.team);

    // member：读 200（project:read 在 team_member 预设）、建 403（manage 不在）
    let (status, _) = send(&app, Method::GET, &base, Some(&member), None).await;
    assert_eq!(status, StatusCode::OK, "member 可读");
    let (status, body) = send(
        &app,
        Method::POST,
        &base,
        Some(&member),
        Some(serde_json::json!({ "name": "越权" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "member 建项目 403：{body}");

    // admin 建项目；第二团队同名项目存在 → 本团队视角异团队 id 一律 404（不区分不存在）
    let (status, body) = send(
        &app,
        Method::POST,
        &base,
        Some(&admin),
        Some(serde_json::json!({ "name": "本团队项目" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pid = data(&body)["id"].as_str().unwrap_or_default().to_string();

    // 异团队项目（direct db 造——防探测语义不依赖路由可达）
    let other_team = Uuid::now_v7();
    let other_project = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::teams::ActiveModel {
        id: Set(other_team),
        tenant_id: Set(org.tenant),
        name: Set("第二团队".into()),
        created_by: Set(org.admin_user),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("建第二团队失败: {e}"));
    db_entities::projects::ActiveModel {
        id: Set(other_project),
        tenant_id: Set(org.tenant),
        team_id: Set(other_team),
        name: Set("异团队项目".into()),
        description: Set(None),
        created_by: Set(org.admin_user),
        archived_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("建异团队项目失败: {e}"));
    let phantom = Uuid::now_v7();
    // 本团队合法 id 作对照：200
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("{base}/{pid}"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "本团队项目可读：{body}");
    for probe in [
        other_project.to_string().as_str(),
        phantom.to_string().as_str(),
    ] {
        let (status, _) = send(
            &app,
            Method::GET,
            &format!("{base}/{probe}"),
            Some(&admin),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "异团队/不存在项目 404 同形（防探测合并）：{probe}"
        );
        let (status, _) = send(
            &app,
            Method::PATCH,
            &format!("{base}/{probe}"),
            Some(&admin),
            Some(serde_json::json!({ "name": "探测" })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "异团队/不存在 PATCH 404 同形：{probe}"
        );
    }
}

#[tokio::test]
async fn sessions_project_mount_filter_and_probing_404() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let team = org.team;

    // 两个项目
    let mk = |name: &str| serde_json::json!({ "name": name });
    let (st, b1) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/projects"),
        Some(&token),
        Some(mk("p1")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b1}");
    let p1 = data(&b1)["id"].as_str().unwrap_or_default().to_string();
    // 供应商行（sessions.providerId 必填 FK 父行）
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(org.tenant),
        team_id: Set(org.team),
        name: Set("mount-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(org.admin_user),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 mount provider 失败: {e}"));
    let (_, b2) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/projects"),
        Some(&token),
        Some(mk("p2")),
    )
    .await;
    let p2 = data(&b2)["id"].as_str().unwrap_or_default().to_string();

    // 必选语义（决策①）：缺 projectId → 400（serde 必填字段缺失）
    let (st, _) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/sessions"),
        Some(&token),
        Some(serde_json::json!({ "title": "缺项目" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "缺 projectId 必填（axum Json rejection 422）"
    );

    // 建会话挂 p1
    let (st, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/sessions"),
        Some(&token),
        Some(serde_json::json!({ "title": "挂载会话", "projectId": p1, "providerId": provider })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "建会话挂 p1：{body}");
    let sid = data(&body)["id"].as_str().unwrap_or_default().to_string();
    assert_eq!(
        data(&body)["projectId"].as_str(),
        Some(p1.as_str()),
        "回执带项目挂点"
    );

    // 非法 projectId（异团队/不存在/非 uuid）→ 404 同形（R-b）
    let others = [Uuid::now_v7().to_string(), "not-a-uuid".to_string()];
    for probe in others {
        let (st, _) = send(
            &app,
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(&token),
            Some(
                serde_json::json!({ "title": "探测", "projectId": probe, "providerId": provider }),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "挂点防探测 404：{probe}");
    }

    // 过滤档（R-c）：指定=命中、none=排除、不存在=空列表
    let (st, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/sessions?project_id={p1}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ids = page_ids(&body);
    assert!(ids.iter().any(|i| i == &sid), "指定项目过滤命中：{body}");

    // 过滤：无匹配项目 → 空列表（R-c：查询语义无匹配即空，不适用资源 404）
    let phantom = Uuid::now_v7();
    let (st, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/sessions?project_id={phantom}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "不存在的 project_id 不报错（R-c）：{body}"
    );
    assert!(page_ids(&body).is_empty(), "空列表而非 404：{body}");
    // 非法值（非 UUID）→ 同空列表（必选语义下无「未挂」档）
    let (st, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/sessions?project_id=not-a-uuid"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "非法过滤值 200 空列表：{body}");
    assert!(page_ids(&body).is_empty(), "非法过滤值空列表：{body}");

    // QA-DEF-P2-03 回归格：首屏 `before=`（空串游标）→「无游标 = 首页」语义，
    // 不得 1001（owner 实测侧栏首屏死屏根因）；非空合法游标 200；非空非法游标 400
    let (st, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/sessions?before=&limit=30"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "空串 before= 首页语义 200：{body}");
    assert!(
        page_ids(&body).iter().any(|i| i == &sid),
        "空游标拉到会话：{body}"
    );
    let (st, _) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/sessions?before=2026-12-14T00:00:00Z&limit=30"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "合法 RFC3339 游标 200");
    let (st, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/sessions?before=not-a-time&limit=30"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "非空非法游标仍 400：{body}");

    // 换挂 p2 → 回执 p2；异团队目标换挂 404（必选语义：摘除消失，只能换挂）
    let (st, body) = send(
        &app,
        Method::PATCH,
        &format!("/api/sessions/{sid}"),
        Some(&token),
        Some(serde_json::json!({ "projectId": p2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "换挂 p2：{body}");
    assert_eq!(data(&body)["projectId"].as_str(), Some(p2.as_str()));
    let (st, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/sessions/{sid}"),
        Some(&token),
        Some(serde_json::json!({ "projectId": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "换挂不存在项目 404（R-b）");
    // 必选语义守护：PATCH projectId=null → serde 单层 Option 视作不动（摘除已消失），
    // 回执仍挂 p2
    let (st, body) = send(
        &app,
        Method::PATCH,
        &format!("/api/sessions/{sid}"),
        Some(&token),
        Some(serde_json::json!({ "projectId": serde_json::Value::Null })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "null 视作不动：{body}");
    assert_eq!(
        data(&body)["projectId"].as_str(),
        Some(p2.as_str()),
        "挂点保持 p2"
    );
}

// ---- QA-DEF-P2-10：项目归档事务内把绑定会话移入团队默认项目 ----

/// 归档带会话的项目：会话全数移入「默认项目」（movedSessions 计数回执）、
/// bound-sessions 清单随搬空、会话本身存活可读
#[tokio::test]
async fn project_archive_moves_bound_sessions_to_default_project() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    let team = org.team;
    // 前置：provider 行（sessions.providerId FK 父行，直插）+ 目标项目 + 两个绑定会话
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(org.tenant),
        team_id: Set(org.team),
        name: Set("p10-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(org.admin_user),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("前置 provider 失败: {e}"));
    let mk = |name: &str| serde_json::json!({ "name": name });
    let (st, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/projects"),
        Some(&token),
        Some(mk("p10-move-project")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "前置项目创建：{body}");
    let prj = data(&body)["id"].as_str().unwrap_or_default().to_string();
    let mut sids = Vec::new();
    for title in ["迁移会话甲", "迁移会话乙"] {
        let (st, body) = send(
            &app,
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            Some(&token),
            Some(serde_json::json!({"title": title, "projectId": prj, "providerId": provider.to_string()})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "前置会话 {title} 创建：{body}");
        sids.push(data(&body)["id"].as_str().unwrap_or_default().to_string());
    }
    // bound-sessions 清单：归档前影响面可见（2 条）
    let (st, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/projects/{prj}/bound-sessions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bound-sessions 200：{body}");
    let items = body["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 2, "清单恰 2 条：{items:?}");
    // 归档项目 → movedSessions 回执
    let (st, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/teams/{team}/projects/{prj}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "归档 200：{body}");
    assert_eq!(
        data(&body)["movedSessions"].as_i64(),
        Some(2),
        "回执含迁移会话数：{body}"
    );
    // 两个会话全部移入「默认项目」且存活可读
    let (_, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/projects"),
        Some(&token),
        None,
    )
    .await;
    let default_id = body["data"]
        .as_array()
        .and_then(|ps| {
            ps.iter()
                .find(|p| p["name"].as_str() == Some("默认项目"))
                .and_then(|p| p["id"].as_str())
        })
        .unwrap_or_else(|| panic!("默认项目应在列表：{body}"))
        .to_string();
    for sid in &sids {
        let (st, body) = send(
            &app,
            Method::GET,
            &format!("/api/sessions/{sid}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "会话存活");
        assert_eq!(
            data(&body)["projectId"].as_str(),
            Some(default_id.as_str()),
            "会话 {sid} 移入默认项目：{body}"
        );
    }
    // 归档后原项目 bound-sessions 清空（会话已搬走）
    let (_, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/projects/{prj}/bound-sessions"),
        Some(&token),
        None,
    )
    .await;
    assert!(
        body["data"].as_array().is_some_and(|a| a.is_empty()),
        "搬移后清单清空：{body}"
    );
}

// ---- QA-DEF-P3-GLOBALVIEW 一期：跨团队聚合列表（GET /api/sessions + /api/projects）----

/// 双团队数据聚合：成员用户经聚合端点可见两个团队的项目与会话（行内 teamId
/// 标注在 DTO，前端 join 名称；单/多租户显隐由前端数据驱动——owner 裁定）
#[tokio::test]
async fn global_aggregate_lists_across_member_teams() {
    use sea_orm::ConnectionTrait;
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = signed_access_token(org.admin_user);
    // 第二团队（admin 加为成员，角色=租户内 team_admin）
    let team_b = Uuid::now_v7();
    for (sql, values) in [
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(team_b)),
                sea_orm::Value::Uuid(Some(org.tenant)),
                sea_orm::Value::String(Some("team-b".into())),
                sea_orm::Value::Uuid(Some(org.admin_user)),
                sea_orm::Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
            ],
        ),
        (
            "INSERT INTO team_members (team_id, user_id, role_id, created_by, created_at) \
             SELECT ?, ?, r.id, ?, ? FROM roles r \
             WHERE r.tenant_id = ? AND r.code = 'team_admin' LIMIT 1",
            vec![
                sea_orm::Value::Uuid(Some(team_b)),
                sea_orm::Value::Uuid(Some(org.admin_user)),
                sea_orm::Value::Uuid(Some(org.admin_user)),
                sea_orm::Value::ChronoDateTimeUtc(Some(chrono::Utc::now())),
                sea_orm::Value::Uuid(Some(org.tenant)),
            ],
        ),
    ] {
        let stmt = sea_orm::Statement::from_sql_and_values(org.state.db.backend(), sql, values);
        if let Err(e) = org.state.db.conn().execute_raw(stmt).await {
            panic!("第二团队种子失败：{e}");
        }
    }
    // B 团队项目 + 供应商行（会话 FK）+ B 团队会话
    let (st, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team_b}/projects"),
        Some(&token),
        Some(serde_json::json!({"name":"gv-project-b"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "B 团队项目创建：{body}");
    let prj_b = data(&body)["id"].as_str().unwrap_or_default().to_string();
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(org.tenant),
        team_id: Set(team_b),
        name: Set("gv-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(org.admin_user),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(org.state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("B 团队供应商种子失败：{e}"));
    let (st, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team_b}/sessions"),
        Some(&token),
        Some(serde_json::json!({"title":"gv-session-b","projectId":prj_b,"providerId":provider.to_string()})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "B 团队会话创建：{body}");
    // 聚合 sessions：含 B 团队会话（行 teamId = team_b）
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/sessions?limit=100",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "聚合 sessions 200：{body}");
    let items = body["data"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        items
            .iter()
            .any(|s| s["teamId"].as_str() == Some(team_b.to_string().as_str())),
        "聚合含 B 团队会话：{items:?}"
    );
    // 聚合 providers：含 B 团队供应商（行 teamId 标注——gv1 轮冒烟抓到的
    // 漏注册缺口，本断言为回归锚）
    let (st, body) = send(&app, Method::GET, "/api/providers", Some(&token), None).await;
    assert_eq!(st, StatusCode::OK, "聚合 providers 200");
    let prov_items = body["data"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        prov_items
            .iter()
            .any(|p| p["teamId"].as_str() == Some(team_b.to_string().as_str())),
        "聚合含 B 团队供应商：{prov_items:?}"
    );
    // 聚合 projects：含 B 团队项目（行内 teamId 标注）
    let (st, body) = send(&app, Method::GET, "/api/projects", Some(&token), None).await;
    assert_eq!(st, StatusCode::OK, "聚合 projects 200");
    let items = body["data"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        items
            .iter()
            .any(|p| p["teamId"].as_str() == Some(team_b.to_string().as_str())),
        "聚合含 B 团队项目：{items:?}"
    );
    assert!(
        items
            .iter()
            .any(|p| p["name"].as_str() == Some("gv-project-b")),
        "gv-project-b 在列：{items:?}"
    );
    // mine_only=true 口径存在性
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/sessions?mine_only=true&limit=100",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "mine_only 口径 200：{body}");
    // 旧契约守护：POST /api/sessions 仍 404（聚合只读，无双路径）
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/sessions",
        Some(&token),
        Some(serde_json::json!({"title":"x"})),
    )
    .await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED, "聚合路径只读：POST 405");
}
