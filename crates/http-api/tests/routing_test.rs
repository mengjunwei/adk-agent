//! 集群执行面会话门测试：仅 cluster profile 编译（solo profile 整文件置空，
//! `cargo test --workspace` 不带 --features cluster 时不得编译失败）。
//! P4 口径：307/sticky/`session_assignments` 写面已退役——所有执行面请求本机
//! 处理（无 Location、零落行）；中间件保留鉴权 401 / 会话 404 / 审计作用域三前置。
#![cfg(feature = "cluster")]

mod common;

use std::sync::Arc;

use http_api::routing::{ClusterSessionGate, extract_session_id};
use sea_orm::ActiveModelTrait;
use sea_orm::EntityTrait;
use sea_orm::Set;

async fn new_gate() -> Option<(Arc<ClusterSessionGate>, Arc<db_core::Database>)> {
    let db = common::setup_db().await?;
    Some((
        Arc::new(ClusterSessionGate {
            // 与 handler Auth 提取器同 issuer 密钥（sign_access_token 测试锚）——
            // 同密钥签发的 access token 可验
            auth: Arc::new(auth::authn::AuthService::new(
                db.as_ref().clone(),
                util::crypto::jwt::JwtIssuer::new(&[3u8; 32]),
            )),
            db: db.as_ref().clone(),
        }),
        db,
    ))
}

/// 造组织链 + 会话行（前置门②的正例夹具）：租户 → 未停用用户 → 团队 →
/// 项目 → 供应商 → 会话。返回 (user_id, session_id)。
async fn seed_session(db: &db_core::Database) -> (uuid::Uuid, uuid::Uuid) {
    use sea_orm::ActiveModelTrait;
    let now = chrono::Utc::now();
    let tenant = uuid::Uuid::now_v7();
    let user = uuid::Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(Some(user)),
        name: Set("gate-t".into()),
        brand_ref: Set(None),
        created_at: Set(now),
        status: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(user),
        username: Set(Some("gate-user".into())),
        password_hash: Set(util::crypto::password::hash_password("pw123456").unwrap_or_default()),
        display_name: Set("gate".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插用户失败: {e}"));
    let team = db_entities::fixtures::seed_team(db.conn(), tenant, user).await;
    let provider = uuid::Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("gate-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(user),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插供应商失败: {e}"));
    let project = db_entities::fixtures::seed_project(db.conn(), tenant, team, user).await;
    let sid = uuid::Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(sid),
        tenant_id: Set(tenant),
        owner_user_id: Set(user),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("执行面会话门测试会话".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插会话行失败: {e}"));
    (user, sid)
}

/// assignment 行计数（P4 回归断言：表停写——任何请求形态都不得产生新行）。
async fn assignment_count(db: &db_core::Database) -> u64 {
    db_entities::session_assignments::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("assignments 查询失败: {e}"))
        .len() as u64
}

#[test]
fn extract_session_id_parses_and_rejects() {
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/run")),
        Some(sid)
    );
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/steer")),
        Some(sid)
    );
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/cancel")),
        Some(sid)
    );
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/events")),
        Some(sid)
    );
    // run/stream 同入拦截面（审计作用域与存在性前置对刷新恢复订阅同样生效）
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/run/stream")),
        Some(sid)
    );
    // 会话本体读改（GET/PATCH/DELETE /api/sessions/{id}）不在拦截面
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}")),
        None,
        "无子动作的会话本体路径不在拦截面"
    );
    // 未知子资源同样不在拦截面
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/messages")),
        None
    );
    assert_eq!(extract_session_id("/api/sessions/not-a-uuid/run"), None);
    assert_eq!(extract_session_id("/api/sessions"), None);
    assert_eq!(extract_session_id("/api/health"), None);
}

/// P4 回归锁（307 消失 + assignment 停写）：已认证 + 会话真实存在的执行面请求
/// **本机放行**——无 307、无 Location、`session_assignments` 零写入（表停写保留，
/// 仅历史行级联清理）。handler 侧因测试 Router 未挂执行域而 404（路由未注册面）
/// ——任何状态码都证明请求已穿越会话门（非 307 短路）。
#[tokio::test]
async fn authenticated_existing_session_passes_through_without_307_or_assignment() {
    let Some((gate, db)) = new_gate().await else {
        return;
    };
    let (uid, sid) = seed_session(&db).await;
    let token = http_api::test_support::sign_access_token(uid);
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "executed-locally" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&gate),
            http_api::routing::sse_routing_mw,
        ));
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{sid}/run"))
        .header("authorization", format!("Bearer {token}"))
        .body(axum::body::Body::empty())
        .ok();
    let Some(req) = req else {
        return;
    };
    let resp = app.oneshot(req).await.ok();
    let Some(resp) = resp else {
        return;
    };
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "已认证 + 会话存在必须本机放行（307 分支已退役）"
    );
    assert!(
        resp.headers().get("location").is_none(),
        "执行面响应不得携带 Location（307 重定向面已删除）"
    );
    assert_eq!(
        assignment_count(&db).await,
        0,
        "放行路径同样零 assignment 落行（P4 停写）"
    );
}

/// P4 回归锁：未认证（无 Bearer）执行面请求必须 401，且零 assignment 落行
///（表停写 + 鉴权前置保留——匿名流量不得触达执行面 handler）。
#[tokio::test]
async fn unauthenticated_run_is_401_and_writes_no_assignment() {
    let Some((gate, db)) = new_gate().await else {
        return;
    };
    let (_uid, sid) = seed_session(&db).await;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "executed" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&gate),
            http_api::routing::sse_routing_mw,
        ));
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{sid}/run"))
        .body(axum::body::Body::empty())
        .ok();
    let Some(req) = req else {
        return;
    };
    let resp = app.oneshot(req).await.ok();
    let Some(resp) = resp else {
        return;
    };
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "未认证执行面请求必须 401（鉴权前置保留）"
    );
    assert_eq!(
        assignment_count(&db).await,
        0,
        "未认证请求不得触发 assignment 落行"
    );
}

/// P4 回归锁：令牌非法（错签发密钥/非 access）同样 401 且零落行——校验失败
/// 与缺失同语义（与 handler Auth 提取器一致）。
#[tokio::test]
async fn invalid_token_run_is_401_and_writes_no_assignment() {
    let Some((gate, db)) = new_gate().await else {
        return;
    };
    let (_uid, sid) = seed_session(&db).await;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "executed" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&gate),
            http_api::routing::sse_routing_mw,
        ));
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{sid}/run"))
        .header("authorization", "Bearer not-a-jwt")
        .body(axum::body::Body::empty())
        .ok();
    let Some(req) = req else {
        return;
    };
    let resp = app.oneshot(req).await.ok();
    let Some(resp) = resp else {
        return;
    };
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "非法令牌必须 401（与缺失同语义）"
    );
    assert_eq!(
        assignment_count(&db).await,
        0,
        "令牌非法不得触发 assignment 落行"
    );
}

/// P4 回归锁：已认证但会话不存在 → 404（与 solo SessionCtx 防探测同语义），
/// 且对任意 UUID 零 assignment 落行。
#[tokio::test]
async fn authenticated_missing_session_is_404_and_writes_no_assignment() {
    let Some((gate, db)) = new_gate().await else {
        return;
    };
    let (uid, _sid) = seed_session(&db).await;
    let token = http_api::test_support::sign_access_token(uid);
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "executed" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&gate),
            http_api::routing::sse_routing_mw,
        ));
    let ghost = uuid::Uuid::new_v4(); // 不存在的会话
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{ghost}/run"))
        .header("authorization", format!("Bearer {token}"))
        .body(axum::body::Body::empty())
        .ok();
    let Some(req) = req else {
        return;
    };
    let resp = app.oneshot(req).await.ok();
    let Some(resp) = resp else {
        return;
    };
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "已认证 + 不存在会话必须 404（solo SessionCtx 同语义防探测）"
    );
    assert_eq!(
        assignment_count(&db).await,
        0,
        "不存在会话不得触发 assignment 落行"
    );
}

/// P4 回归锁：307 场景不再发生——即使存在历史 sticky assignment 行（P4 前遗留）
/// 与远端存活节点视图，执行面请求也绝不重定向（无 decide/assign 判定分支）。
#[tokio::test]
async fn legacy_assignment_row_never_triggers_redirect() {
    let Some((gate, db)) = new_gate().await else {
        return;
    };
    let (uid, sid) = seed_session(&db).await;
    // 预置一条历史 assignment 行（模拟 P4 前遗留 sticky 数据——停写保留表中的
    // 旧行不得影响 P4 行为）
    db_entities::session_assignments::ActiveModel {
        session_id: Set(sid),
        node_id: Set(uuid::Uuid::now_v7()),
        lease_expires_at: Set(chrono::Utc::now() + chrono::Duration::seconds(30)),
        generation: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("预置历史 assignment 行失败: {e}"));
    let token = http_api::test_support::sign_access_token(uid);
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "executed-locally" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&gate),
            http_api::routing::sse_routing_mw,
        ));
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{sid}/run"))
        .header("authorization", format!("Bearer {token}"))
        .body(axum::body::Body::empty())
        .ok();
    let Some(req) = req else {
        return;
    };
    let resp = app.oneshot(req).await.ok();
    let Some(resp) = resp else {
        return;
    };
    assert_ne!(
        resp.status(),
        StatusCode::TEMPORARY_REDIRECT,
        "历史 assignment 行不得触发 307（判定分支已删除）"
    );
    assert!(resp.headers().get("location").is_none());
    assert_eq!(
        assignment_count(&db).await,
        1,
        "历史行保持原样（停写：不续租不重指派）"
    );
}
