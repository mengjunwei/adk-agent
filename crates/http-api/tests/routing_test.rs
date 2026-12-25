//! 集群路由判定测试：仅 cluster profile 编译（solo profile 整文件置空，
//! `cargo test --workspace` 不带 --features cluster 时不得编译失败）。
#![cfg(feature = "cluster")]

mod common;

use std::sync::Arc;

use agent::SessionLease;
use common::FakeView;
use http_api::routing::{ClusterRouter, RoutingDecision, extract_session_id};
use sea_orm::ActiveModelTrait;
use sea_orm::EntityTrait;
use sea_orm::Set;

async fn new_router(
    nodes: Vec<(String, String, u64)>,
    healthy: bool,
) -> Option<(
    Arc<ClusterRouter>,
    Arc<db_core::Database>,
    agent::StoreSessionLease,
)> {
    let db = common::setup_db().await?;
    let view = Arc::new(FakeView::with(nodes));
    let transcript = common::transcript_for(&db).await?;
    // 租约桥接（评审 M-1）：SessionRouter 直收 StoreSessionLease 实例（防重入
    // 门闩在实例字段——裸 InMemoryLeaseStore 不可直传，e93b732 直替后同款）；
    // 桥接随元组携出——holder 面测试经同一桥接落远端执行 guard
    let lease = agent::StoreSessionLease::new(Arc::new(adk_core::InMemoryLeaseStore::new()));
    let router = Arc::new(cluster::SessionRouter::new(
        db.clone(),
        view.clone() as Arc<dyn cluster::MembershipView>,
        lease.clone(),
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok()?,
    ));
    // 固定健康态的探针：healthy 传入值决定（不启动后台任务）
    let probe = if healthy {
        kv_redis::test_support::static_probe(true)
    } else {
        kv_redis::test_support::static_probe(false)
    };
    Some((
        Arc::new(ClusterRouter {
            native_gate: None,
            router,
            self_node: "http://10.0.0.9:8080".into(),
            self_node_uuid: uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok()?,
            probe,
            // M5 鉴权前置：与 handler Auth 提取器同源（同 issuer 密钥签发的
            // access token 可验）——sign_access_token 测试锚同款
            auth: Arc::new(authn::AuthService::new(
                db.as_ref().clone(),
                util_crypto::jwt::JwtIssuer::new(&[3u8; 32]),
            )),
            db: db.as_ref().clone(),
        }),
        db,
        lease,
    ))
}

/// 造组织链 + 会话行（M5 前置门②的正例夹具）：租户 → 未停用用户 → 团队 →
/// 项目 → 供应商 → 会话。返回 (user_id, session_id)。
async fn seed_session(db: &db_core::Database) -> (uuid::Uuid, uuid::Uuid) {
    use sea_orm::ActiveModelTrait;
    let now = chrono::Utc::now();
    let tenant = uuid::Uuid::now_v7();
    let user = uuid::Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(Some(user)),
        name: Set("m5-t".into()),
        brand_ref: Set(None),
        created_at: Set(now),
        status: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(user),
        username: Set(Some("m5-user".into())),
        password_hash: Set(util_crypto::password::hash_password("pw123456").unwrap_or_default()),
        display_name: Set("m5".into()),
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
        name: Set("m5-provider".into()),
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
        title: Set(Some("m5 路由前置门测试会话".into())),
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

/// assignment 行计数（M5 回归断言：未认证/不存在会话不得落行——表无 FK 无回收，
/// 一次性写入即永久残留）。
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
    // 拦截面收窄（ledger Task 11 硬要求⑥）：只有会话执行面端点（run/run/stream/
    // steer/cancel/events）触发 assign 落行——读改/未知子资源路径不判定
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/cancel")),
        Some(sid)
    );
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/events")),
        Some(sid)
    );
    // run/stream 同入拦截面：终态判定读本节点 RunRegistry，远端注册表恒空会误判
    // "无活跃 run"立即 EOF——必须随 run 同 307 到执行节点
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}/run/stream")),
        Some(sid)
    );
    // 会话本体读改（GET/PATCH/DELETE /api/sessions/{id}）不得触发 assign 落行
    assert_eq!(
        extract_session_id(&format!("/api/sessions/{sid}")),
        None,
        "无子动作的会话本体路径不在拦截面（未认证读不触发 assign 落行）"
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

#[tokio::test]
async fn local_session_executes() {
    let Some((svc, _db, _lease)) = new_router(
        vec![(
            "http://10.0.0.9:8080".into(),
            "01940000-0000-7000-8000-000000000009".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::Execute,
        "本节点会话即便总线降级也直接执行"
    );
}

/// 事件面（GET /events）保持既有 bus 转发语义：远端 sticky 且 bus 健康 → 放行
/// 本地订阅转发（transcript 共享库 + bus 跨节点可服务）。
#[tokio::test]
async fn events_remote_executes_via_bus_when_healthy() {
    let Some((svc, _db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        true,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide_events(sid).await,
        RoutingDecision::Execute,
        "事件面 bus 健康时远端会话放行（既有转发语义保持）"
    );
}

/// M1 回归锁：执行面（run/steer/cancel/status/stream）远端 sticky 时**即使 bus
/// 健康**也必须 307 到 sticky 节点——原「bus 健康 → 放行远端本地执行」使非执行
/// 节点 steer/cancel 4101/false、run_status 误报无活跃、run_stream 空 EOF
/// （静默失灵的结构缺口）。
#[tokio::test]
async fn run_control_remote_redirects_even_when_bus_healthy() {
    let Some((svc, _db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        true,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::RedirectTo("http://10.0.0.1:8080".into()),
        "执行面远端 sticky 一律 307（bus 健康不改变执行面寻址）"
    );
}

/// M1/M2 回归锁：执行面寻址事实源 = 会话 guard 持有者（真实执行节点）——run 在
/// 远端 A 进行中（600s guard）时，即使 sticky 行已过期（>30s 无心跳窗口），decide
/// 仍必须 307 到 A（而非按失效 sticky 重指派到本节点后本地 4101/EOF）。
#[tokio::test]
async fn run_control_follows_lease_holder_over_stale_sticky() {
    let Some((svc, _db, lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        true,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    let a_uuid = uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000001")
        .ok()
        .unwrap_or_default();
    // 模拟 run 在 A 执行中（600s 执行 guard；不落 assignment 行——模拟 sticky
    // 已过期的稳态窗口）
    let placed = lease
        .acquire(sid, a_uuid, std::time::Duration::from_secs(600))
        .await
        .ok()
        .flatten();
    assert!(placed.is_some(), "前置：远端执行 guard 落定");
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::RedirectTo("http://10.0.0.1:8080".into()),
        "guard 持有者即寻址目标（真实执行节点优先于失效 sticky）"
    );
}

/// M1 回归锁（本节点分支）：guard 持有者 = 本节点 → Execute（本节点即执行节点，
/// 本地寻址本来就对）。
#[tokio::test]
async fn run_control_local_holder_executes() {
    let Some((svc, _db, lease)) = new_router(
        vec![(
            "http://10.0.0.9:8080".into(),
            "01940000-0000-7000-8000-000000000009".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    let self_uuid = uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009")
        .ok()
        .unwrap_or_default();
    let placed = lease
        .acquire(sid, self_uuid, std::time::Duration::from_secs(600))
        .await
        .ok()
        .flatten();
    assert!(placed.is_some(), "前置：本节点执行 guard 落定");
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::Execute,
        "本节点持有执行 guard → Execute"
    );
}

#[tokio::test]
async fn remote_session_redirects_when_bus_down() {
    let Some((svc, _db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    let sid = uuid::Uuid::new_v4();
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::RedirectTo("http://10.0.0.1:8080".into()),
        "总线降级时必须 307 到执行节点（本节点直连降级，设计 §5.6）"
    );
}

/// M5 回归锁（owner 2026-12-20 裁定）：未认证（无 Bearer）执行面请求必须 401，
/// 且全程不触发 assignment 行写入（session_assignments 无 FK 无 TTL 回收——
/// 匿名批量写即一次性残留；这是中间件先于鉴权的放大面闭环）。
#[tokio::test]
async fn unauthenticated_run_is_401_and_writes_no_assignment() {
    let Some((svc, db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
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
            Arc::clone(&svc),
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
        "未认证执行面请求必须 401（M5：判定/落行先于鉴权的放大面关闭）"
    );
    assert_eq!(
        assignment_count(&db).await,
        0,
        "未认证请求不得触发 assignment 落行（M5 回归锚）"
    );
}

/// M5 回归锁：令牌非法（错签发密钥/非 access）同样 401 且零落行——校验失败
/// 与缺失同语义（与 handler Auth 提取器一致）。
#[tokio::test]
async fn invalid_token_run_is_401_and_writes_no_assignment() {
    let Some((svc, db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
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
            Arc::clone(&svc),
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

/// M5 回归锁：已认证但会话不存在 → 404（与 solo SessionCtx 防探测同语义），
/// 且对任意 UUID 零 assignment 落行（无 FK 无回收表的写面收敛到真实会话）。
#[tokio::test]
async fn authenticated_missing_session_is_404_and_writes_no_assignment() {
    let Some((svc, db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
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
            Arc::clone(&svc),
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
        "不存在会话不得触发 assignment 落行（M5 任意 UUID 写入面关闭）"
    );
}

/// 降级 307 全链（M5 门后正例回归）：已认证 + 会话真实存在 + 总线降级 →
/// 照常 307 到执行节点（前置门不得破坏既有判定矩阵）；assignment 落行照常。
#[tokio::test]
async fn middleware_redirects_sse_request() {
    let Some((svc, db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    let (uid, sid) = seed_session(&db).await;
    let token = http_api::test_support::sign_access_token(uid);
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt; // oneshot
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "sse-stream" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&svc),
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
        StatusCode::TEMPORARY_REDIRECT,
        "降级必须回 307（已认证 + 会话存在的前置门正例）"
    );
    let loc = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        loc.contains("10.0.0.1:8080"),
        "Location 必须指向执行节点：{loc}"
    );
    // 硬要求⑦：Location 必须含原路径（307 语义 = 客户端以同方法同 body 重放
    // Location）——仅 origin 会让 POST run 落到对端根路径（404）
    assert!(
        loc.contains(&format!("/api/sessions/{sid}/run")),
        "Location 必须携带原请求路径（307 follow 的 POST 落点）：{loc}"
    );
    // 正例面 assignment 落行照常（decide 的 sticky assign 未被前置门破坏）
    assert!(
        assignment_count(&db).await >= 1,
        "已认证 + 会话存在的判定照常落 assignment 行（sticky 面未破坏）"
    );
}

/// 两阶段视图：首次调用返回远端存活节点，其后恒空——精确模拟 decide 内部
/// assign（第 1 次 live_nodes）与 live_addr（第 2 次）之间节点离开 live 视图、
/// 且 nodes 表无兜底行的窗口（硬要求⑧ 的 307 自环触发面）。
struct TwoPhaseView {
    node: tokio::sync::Mutex<Option<cluster::NodeView>>,
}

#[async_trait::async_trait]
impl cluster::MembershipView for TwoPhaseView {
    async fn live_nodes(&self) -> Vec<cluster::NodeView> {
        self.node.lock().await.take().into_iter().collect()
    }
}

/// 硬要求⑧：live_addr 查无（节点已离开 live 视图且 nodes 表无兜底行）时放行自处理，
/// 不得回退 307 到本节点 origin（自环：307 → 自己 → 再判定 → 再 307 死循环）。
#[tokio::test]
async fn missing_live_addr_executes_instead_of_self_redirect() {
    let Some(db) = common::setup_db().await else {
        return;
    };
    let view = Arc::new(TwoPhaseView {
        node: tokio::sync::Mutex::new(Some(cluster::NodeView {
            node_id: "http://10.0.0.1:8080".into(),
            uuid: "01940000-0000-7000-8000-000000000001".into(),
            addr: "http://10.0.0.1:8080".into(),
            state: "Alive".into(),
            heartbeat: 1,
            load: Default::default(),
        })),
    });
    let Some(transcript) = common::transcript_for(&db).await else {
        return;
    };
    // 租约桥接（评审 M-1，同 make_router）：StoreSessionLease 实例直传
    let lease = agent::StoreSessionLease::new(Arc::new(adk_core::InMemoryLeaseStore::new()));
    let Some(self_uuid) = uuid::Uuid::parse_str("01940000-0000-7000-8000-000000000009").ok() else {
        return;
    };
    let router = Arc::new(cluster::SessionRouter::new(
        db.clone(),
        view.clone() as Arc<dyn cluster::MembershipView>,
        lease,
        Arc::new(transcript),
        "http://10.0.0.9:8080",
        self_uuid,
    ));
    let svc = Arc::new(ClusterRouter {
        native_gate: None,
        router,
        self_node: "http://10.0.0.9:8080".into(),
        self_node_uuid: self_uuid,
        probe: kv_redis::test_support::static_probe(false),
        auth: Arc::new(authn::AuthService::new(
            db.as_ref().clone(),
            util_crypto::jwt::JwtIssuer::new(&[3u8; 32]),
        )),
        db: db.as_ref().clone(),
    });
    let sid = uuid::Uuid::new_v4();
    // decide 内部：assign（第 1 次 live_nodes，取走唯一远端节点）成功指向远端；
    // live_addr（第 2 次 live_nodes）查无——视图空 + nodes 表无兜底行
    assert_eq!(
        svc.decide(sid).await,
        RoutingDecision::Execute,
        "目标地址查无时必须放行自处理（防 307 自环），而非重定向到本节点"
    );
}

/// 返工对照（WSL 集成测试发现 #9 连带——L6 执行单「audit 含 307 行」判据）：
/// 集群 307 重定向窗 handler 不运行、作用域单元格经 sse_routing_mw 会话行直写
/// （task_local 双通道）→ 重定向请求审计行必须存在且租户非空。修复前该窗审计
/// 行恒缺失（单元格无人写入 → tenant None → Validation 1001 拒行），回退即暴露。
#[tokio::test]
async fn audit_mw_records_redirect_307_face() {
    let Some((svc, db, _lease)) = new_router(
        vec![(
            "http://10.0.0.1:8080".into(),
            "01940000-0000-7000-8000-000000000001".into(),
            0,
        )],
        false,
    )
    .await
    else {
        return;
    };
    let (uid, sid) = seed_session(&db).await;
    let (mut state, _tenant, _team) = http_api::test_support::minimal_state().await;
    let recorder = http_api::test_support::CollectingRecorder::new();
    state.inject_audit(recorder.clone());
    // 审计中间件的 user 解析走其 AppState.auth（同 JWT 密钥、独立临时库）——
    // 生产单库同源，测试双库形态需同步种该用户行使 Bearer 回查可命中
    db_entities::users::ActiveModel {
        id: Set(uid),
        username: Set(Some("redirect-audit-user".into())),
        password_hash: Set(util_crypto::password::hash_password("pw123456").unwrap_or_default()),
        display_name: Set("redirect-audit".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("审计侧用户行使失败: {e}"));
    let token = http_api::test_support::sign_access_token(uid);
    use axum::http::Request;
    use tower::ServiceExt;
    let app: axum::Router = axum::Router::new()
        .route(
            "/api/sessions/{id}/run",
            axum::routing::post(|| async { "never-reached" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&svc),
            http_api::routing::sse_routing_mw,
        ))
        // audit_mw 外层（生产中间件链同序：CORS → Origin → audit_mw → 路由判定）
        .layer(axum::middleware::from_fn_with_state(
            state,
            http_api::middleware::audit_mw::audit_mw,
        ));
    let req = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/sessions/{sid}/run"))
        .header("authorization", format!("Bearer {token}"))
        .body(axum::body::Body::empty())
        .ok();
    let Some(resp) = req else { return };
    let resp = app.oneshot(resp).await.ok();
    let Some(resp) = resp else { return };
    assert_eq!(
        resp.status(),
        axum::http::StatusCode::TEMPORARY_REDIRECT,
        "307 面正例（重定向即审计行存在性前提）"
    );
    // 审计落条目异步——轮询至该资源行出现或超时
    let mut entry: Option<http_api::audit::AuditEntry> = None;
    for _ in 0..80 {
        for e in recorder.snapshot() {
            if e.resource_id == Some(sid) {
                entry = Some(e.clone());
            }
        }
        if entry.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let entry = entry.unwrap_or_else(|| panic!("307 重定向请求审计行应存在（发现 #9 连带）"));
    assert!(
        entry.tenant_id.is_some(),
        "307 面审计行租户必须非空（sse_routing_mw 会话行直写）"
    );
    assert_eq!(
        entry.user_id,
        Some(uid),
        "307 面审计行操作者 = Bearer 回查用户"
    );
}
