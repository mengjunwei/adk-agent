//! axum REST+SSE 唯一入口：统一信封 / 错误码分段映射 / 审计协议 /
//! egress 守卫 / Origin 白名单 / 健康探针（端点组于 Task 12 扩充）。
pub mod audit;
// egress 守卫事实源下沉 util（web_fetch 等服务端域共用）；此处重导出保住
// `crate::egress::` 既有调用面（providers/mcp_servers/egress 测试）零改动。
pub use util::egress;
pub mod context;
pub mod envelope;
pub mod error_map;
pub mod middleware;
pub mod origin;
pub mod routes;
#[cfg(feature = "cluster")]
pub mod routing;
pub mod state;
#[cfg(feature = "test-support")]
pub mod test_support;

#[cfg(feature = "cluster")]
use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};

pub use state::AppState;

/// 内嵌模式默认禁 CORS（不设置任何 allow 头）；服务器模式白名单为空时同样不放行任何源。
fn cors_layer(state: &AppState) -> tower_http::cors::CorsLayer {
    if state.embedded || state.allowed_origins.is_empty() {
        tower_http::cors::CorsLayer::new()
    } else {
        let list: Vec<axum::http::HeaderValue> = state
            .allowed_origins
            .iter()
            .filter_map(|o| o.parse().ok())
            .collect();
        tower_http::cors::CorsLayer::new()
            .allow_origin(tower_http::cors::AllowOrigin::list(list))
            .allow_methods(tower_http::cors::Any)
            .allow_headers(tower_http::cors::Any)
    }
}

/// 组装全部路由与中间件（端点组 A/B 全量，签名不变）。静态托管仅当 static_dir
/// 存在时挂载；cfg 门控路由（mcp/oidc）必须在 layer 之前追加——Router::layer 只
/// 作用于此前注册的路由，后插路由会绕过中间件链。
pub fn build_router(state: AppState) -> Router {
    let cors = cors_layer(&state);
    let router = build_routes(&state)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::audit_mw::audit_mw,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            origin::origin_guard,
        ))
        .layer(cors);
    router.with_state(state)
}

/// 集群装配入口（feature "cluster"；Task 11）：与 [`build_router`] 同构，唯一差异
/// 是集群路由判定中间件置于 audit_mw **内层**（先 layer 者在内，ledger Task 11
/// 硬要求⑤）——请求先落 audit 再到路由判定，307 短路响应同样经 audit 链落审计；
/// 若挂在外层，降级窗口的 run/steer/cancel 请求将绕过审计直达 307（审计缺口）。
#[cfg(feature = "cluster")]
pub fn build_router_with_cluster(
    state: AppState,
    cluster_router: Arc<crate::routing::ClusterRouter>,
) -> Router {
    let cors = cors_layer(&state);
    let router = build_routes(&state)
        .layer(axum::middleware::from_fn_with_state(
            cluster_router,
            crate::routing::sse_routing_mw,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::audit_mw::audit_mw,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            origin::origin_guard,
        ))
        .layer(cors);
    router.with_state(state)
}

/// 路由注册公共段（layer 链前段）：全部端点 + cfg 门控路由 + fallback 覆盖。
/// cfg 门控路由必须在 layer 之前追加（Router::layer 只作用于此前注册的路由）。
fn build_routes(state: &AppState) -> axum::Router<AppState> {
    // F-6：业务上限 + 充足 multipart 表单开销余量（16 MiB）。业务超限在 handler 内
    // 卡 max_archive_bytes 返回 4801/413；顶破 body limit 的流式超限也由 handler 捕获后
    // 统一映射 4801/413 JSON 信封（不漂成 axum 裸 413 或 400/1001）。
    let archive_body_limit = state
        .cfg
        .skill
        .max_archive_bytes
        .saturating_add(16 * 1024 * 1024);
    let mut router = Router::new()
        .route("/api/health", get(routes::health::health))
        // 认证（login/refresh/pairing 无鉴权；logout/me 需 Bearer）
        .route("/api/auth/login", post(routes::auth::login))
        .route("/api/auth/refresh", post(routes::auth::refresh))
        .route("/api/auth/logout", post(routes::auth::logout))
        .route("/api/auth/me", get(routes::auth::me))
        .route("/api/auth/pairing/code", get(routes::auth::pairing_code))
        .route("/api/auth/pairing/login", post(routes::auth::pairing_login))
        // 会话 CRUD + 两段式删除 + 增量游标回放
        .route(
            "/api/teams/{team_id}/sessions",
            get(routes::sessions::list).post(routes::sessions::create),
        )
        .route("/api/sessions", get(routes::sessions::list_aggregate))
        .route(
            "/api/sessions/{id}",
            get(routes::sessions::get_one)
                .patch(routes::sessions::patch)
                .delete(routes::sessions::delete),
        )
        // run 生命周期（SSE 事件统一经 bus 回流下发；GET run = 运行态查询 +
        // GET run/stream = 活跃 run 刷新恢复订阅，脱管终结双端点）
        .route(
            "/api/sessions/{id}/run",
            post(routes::run::run).get(routes::run::run_status),
        )
        .route(
            "/api/sessions/{id}/run/stream",
            get(routes::run::run_stream),
        )
        .route("/api/sessions/{id}/steer", post(routes::run::steer))
        .route("/api/sessions/{id}/cancel", post(routes::run::cancel))
        .route("/api/sessions/{id}/events", get(routes::sessions::events))
        // 会话事件流订阅（F2 分屏面板增流）：bus 频道直通 SSE——无 RunRegistry
        // 活跃判定/终态关流（子会话频道没有 run 终态帧），客户端断连自退
        .route(
            "/api/sessions/{id}/events/stream",
            get(routes::run::events_stream),
        )
        // goal 回读与恢复（Task 9：goals 表唯一事实源 GET 回读 + PATCH 恢复续跑；
        // goal 未装配时端点兜底 404，见 routes::goals 模块注释）
        .route(
            "/api/sessions/{id}/goal",
            post(routes::goals::create_goal)
                .get(routes::goals::get_goal)
                .patch(routes::goals::patch_goal)
                .delete(routes::goals::delete_goal),
        )
        // 子代理回读与单代理取消（subagent P3 Task 5 + 形态重构批：launches+
        // adk_runs 事实源派生快照数组 / POST cancel 逐代理停止——活跃列表面板
        // 数据通道；域未装配时端点兜底 404，见 routes::subagents 模块注释）
        .route(
            "/api/sessions/{id}/subagents",
            get(routes::subagents::list_session_subagents),
        )
        .route(
            "/api/sessions/{id}/subagents/{launch_id}/cancel",
            post(routes::subagents::cancel_session_subagent),
        )
        // 审批回填（契约 A 唯一入口 AgentService::approve）、ask 文本回填与
        // 等待表只读列举（goal P2 Task 2：无人值守轮审批卡寻址键的 REST 兜底）
        .route("/api/runs/{run_id}/approve", post(routes::run::approve))
        .route("/api/ask-answer", post(routes::run::ask_answer))
        .route(
            "/api/sessions/{id}/approvals",
            get(routes::run::list_session_approvals),
        )
        // 上传与归属校验代理读（放宽 axum 默认 2MB body limit 仅限本路由：
        // artifact::MAX_UPLOAD_BYTES=20MB + multipart 封装头部余量，超限判定由
        // artifacts.store 落 4501 + 413 改判——axum 层截断会绕过统一信封）
        .route(
            "/api/teams/{team_id}/uploads",
            post(routes::uploads::upload)
                .layer(axum::extract::DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/api/files/{id}", get(routes::uploads::get_file))
        // 模型域（provider:manage 门控；api_key 信封加密入库，响应只回尾 5 位）
        .route(
            "/api/providers",
            get(routes::providers::list_providers_aggregate),
        )
        .route(
            "/api/teams/{team_id}/providers",
            get(routes::providers::list_providers).post(routes::providers::create_provider),
        )
        .route(
            "/api/teams/{team_id}/providers/{id}",
            axum::routing::patch(routes::providers::patch_provider)
                .delete(routes::providers::delete_provider),
        )
        .route(
            "/api/teams/{team_id}/providers/{id}/bound-sessions",
            get(routes::providers::list_provider_bound_sessions),
        )
        .route(
            "/api/teams/{team_id}/providers/{id}/probe",
            post(routes::providers::probe_provider),
        )
        .route(
            "/api/teams/{team_id}/models",
            get(routes::providers::list_models).post(routes::providers::create_model),
        )
        .route(
            "/api/teams/{team_id}/models/{id}",
            axum::routing::patch(routes::providers::patch_model)
                .delete(routes::providers::delete_model),
        )
        // 规则（rules:manage 门控；approval_rules 唯一索引用 prefix_digest 口径）
        .route(
            "/api/tenants/{tenant_id}/shell-rules",
            get(routes::rules::list_shell).post(routes::rules::create_shell),
        )
        .route(
            "/api/tenants/{tenant_id}/shell-rules/{id}",
            axum::routing::delete(routes::rules::delete_shell),
        )
        .route(
            "/api/tenants/{tenant_id}/approval-rules",
            get(routes::rules::list_approval).post(routes::rules::create_approval),
        )
        .route(
            "/api/tenants/{tenant_id}/approval-rules/{id}",
            axum::routing::delete(routes::rules::delete_approval),
        )
        // scheduler 管理面（scheduler:manage 门控；store 缺席 = "未启用"错误响应）
        .route(
            "/api/tenants/{tenant_id}/schedules",
            get(routes::schedules::list).post(routes::schedules::upsert),
        )
        .route(
            "/api/tenants/{tenant_id}/schedules/{id}",
            get(routes::schedules::get_one)
                .patch(routes::schedules::set_paused)
                .delete(routes::schedules::delete),
        )
        // 审计检索（audit:read；查询挂点接通归 Task 13，当前 404 兜底）
        .route(
            "/api/tenants/{tenant_id}/audit-logs",
            get(routes::audit_logs::list),
        )
        // 组织管理面（组织基座 Task 4.4，spec §5 路由表）：平台 / 租户 / 团队三级
        .route(
            "/api/platform/tenants",
            get(routes::platform::list_tenants).post(routes::platform::create_tenant),
        )
        .route(
            "/api/platform/tenants/{id}",
            axum::routing::patch(routes::platform::patch_tenant)
                .delete(routes::platform::delete_tenant),
        )
        .route(
            "/api/platform/users",
            get(routes::platform::list_users).post(routes::platform::create_user),
        )
        .route(
            "/api/platform/users/{id}",
            axum::routing::patch(routes::platform::patch_user)
                .delete(routes::platform::delete_user),
        )
        .route(
            "/api/tenants/{tenant_id}/teams",
            get(routes::tenant::list_teams).post(routes::tenant::create_team),
        )
        .route(
            "/api/tenants/{tenant_id}/teams/{team_id}",
            axum::routing::patch(routes::tenant::patch_team),
        )
        .route(
            "/api/tenants/{tenant_id}/members",
            get(routes::tenant::list_tenant_members),
        )
        .route(
            "/api/tenants/{tenant_id}/directory-users",
            get(routes::tenant::search_users),
        )
        // 插件列表/上传：上传限 max_archive_bytes + 2 MiB multipart 头余量（放宽默认 2MB
        // 限制让 handler 层按压缩包大小上限给出标准错误码信封，不被 axum 裸 413 截断）
        .route("/api/plugins", get(routes::plugins::list_aggregate))
        .route(
            "/api/teams/{team_id}/plugins",
            get(routes::plugins::list)
                .post(routes::plugins::upload)
                .layer(axum::extract::DefaultBodyLimit::max(archive_body_limit)),
        )
        .route(
            "/api/teams/{team_id}/plugins/upload",
            post(routes::plugins::upload)
                .layer(axum::extract::DefaultBodyLimit::max(archive_body_limit)),
        )
        .route(
            "/api/teams/{team_id}/plugins/{id}",
            get(routes::plugins::get_one)
                .patch(routes::plugins::set_status)
                .delete(routes::plugins::delete),
        )
        .route(
            "/api/tenants/{tenant_id}/roles",
            get(routes::tenant::list_roles).post(routes::tenant::create_role),
        )
        .route(
            "/api/tenants/{tenant_id}/roles/{role_id}",
            axum::routing::patch(routes::tenant::patch_role).delete(routes::tenant::delete_role),
        )
        .route(
            "/api/teams/{team_id}/members",
            get(routes::team::list_team_members).post(routes::team::add_team_member),
        )
        .route(
            "/api/teams/{team_id}/members/{user_id}",
            axum::routing::patch(routes::team::patch_team_member)
                .delete(routes::team::remove_team_member),
        )
        .route(
            "/api/teams/{team_id}/roles",
            get(routes::team::list_team_roles),
        )
        // 项目域（P2 批 2）：团队内项目分组容器——列表/详情 project:read，
        // 新建/修改/删除 project:manage（删除 = 硬删）
        .route("/api/projects", get(routes::projects::list_aggregate))
        .route(
            "/api/teams/{team_id}/projects",
            get(routes::projects::list).post(routes::projects::create),
        )
        .route(
            "/api/teams/{team_id}/projects/{id}",
            get(routes::projects::get_one)
                .patch(routes::projects::patch)
                .delete(routes::projects::delete),
        )
        .route(
            "/api/teams/{team_id}/projects/{id}/bound-sessions",
            get(routes::projects::list_project_bound_sessions),
        )
        // 团队全体成员（共享选人用；spec §4.3——任何成员可读）
        .route("/api/teams/{team_id}/people", get(routes::team::people))
        // 资源共享（spec §5 团队行 resources/...：grants 全量覆写与可见性切换）
        .route(
            "/api/teams/{team_id}/resources/{tag}/{id}/grants",
            get(routes::sharing::list_grants).put(routes::sharing::put_grants),
        )
        .route(
            "/api/teams/{team_id}/resources/{tag}/{id}/grants/remove",
            post(routes::sharing::delete_grants),
        )
        .route(
            "/api/teams/{team_id}/resources/{tag}/{id}/visibility",
            axum::routing::patch(routes::sharing::patch_visibility),
        )
        // 只读权限码树（登录即可读；无写路径）
        .route("/api/perm-tree", get(routes::tenant::perm_tree))
        // 统一回退：404 + 标准错误信封（防探测统一文案，§1.3 API 路由行）。
        // 门控端点（如服务器模式的 pairing，Task 13 ledger ③）复用本形态，文案与
        // fallback 完全一致，不泄露端点存在性。
        .fallback(fallback_not_found);
    #[cfg(feature = "mcp")]
    {
        router = router
            .route("/api/mcp-servers", get(routes::mcp_servers::list_aggregate))
            .route(
                "/api/teams/{team_id}/mcp-servers",
                get(routes::mcp_servers::list).post(routes::mcp_servers::create),
            )
            .route(
                "/api/teams/{team_id}/mcp-servers/{id}",
                axum::routing::patch(routes::mcp_servers::patch)
                    .delete(routes::mcp_servers::delete),
            )
            .route(
                "/api/teams/{team_id}/mcp-servers/{id}/probe",
                post(routes::mcp_servers::probe),
            );
    }
    #[cfg(feature = "skill")]
    {
        // skill 管理面（二期 skill P2 Task 4：skill:manage 门控；svc 未装配 404
        // 兜底——挂点语义见 routes::skills 模块注释）
        router = router
            .route("/api/skills", get(routes::skills::list_aggregate))
            .route(
                "/api/teams/{team_id}/skills",
                get(routes::skills::list).post(routes::skills::create),
            )
            .route(
                "/api/teams/{team_id}/skills/upload",
                post(routes::skills::upload_archive)
                    .layer(axum::extract::DefaultBodyLimit::max(archive_body_limit)),
            )
            .route(
                "/api/teams/{team_id}/skills/{id}",
                axum::routing::patch(routes::skills::patch).delete(routes::skills::delete),
            )
            .route(
                "/api/teams/{team_id}/skills/{id}/content",
                get(routes::skills::get_content),
            );
    }
    #[cfg(feature = "oidc")]
    {
        // OIDC 回调（feature 门控，§4.1 认证行）；V1 无默认实现方时端点返回错误信封
        router = router.route("/api/auth/oidc/callback", get(routes::auth::oidc_callback));
    }
    // 审查 C1：静态托管走 fallback_service（axum 0.8 的 nest_service("/", ...) 对根
    // 路径直接 panic），未命中文件由 ServeDir::not_found_service 落统一 404 信封；
    // 必须在 layer 之前覆盖 fallback——Router::layer 会作用于已注册的 fallback
    // （axum routing 层对 catch_all_fallback 套 layer），静态响应才能过 audit/origin/cors 链。
    if let Some(dir) = state.static_dir.clone()
        && dir.is_dir()
    {
        router = router.fallback_service(routes::static_files::serve_dir(&dir));
    }
    router
}

/// 统一回退：404 + 标准错误信封（防探测统一文案，§1.3 API 路由行）。
/// 门控端点（如服务器模式的 pairing，Task 13 ledger ③）复用本形态，文案与
/// fallback 完全一致，不泄露端点存在性。
pub(crate) async fn fallback_not_found() -> axum::response::Response {
    crate::error_map::error_response(util::AppError::NotFound, &crate::error_map::new_trace_id())
}

// ---------------------------------------------------------------------------
// 集群层序测试（feature "cluster"；ledger Task 11 硬要求⑤验证面）：路由判定置于
// audit_mw 内层——降级窗口的 307 短路响应必须经 audit 链落审计记录
// ---------------------------------------------------------------------------

#[cfg(all(test, feature = "cluster"))]
mod cluster_layer_tests {
    use super::build_router_with_cluster;
    use crate::audit::{AuditEntry, AuditRecorder};
    use crate::routing::ClusterRouter;
    use futures::future::BoxFuture;
    use std::sync::Arc;

    /// 固定成员视图（单远端节点恒 Alive；测试用静态桩）。
    struct StaticView(Vec<cluster::NodeView>);

    #[async_trait::async_trait]
    impl cluster::MembershipView for StaticView {
        async fn live_nodes(&self) -> Vec<cluster::NodeView> {
            self.0.clone()
        }
    }

    /// 内存收集审计桩（替换 minimal_state 的 no-op 挂点——307 是否经过 audit 链
    /// 的唯一观测面；audit_logs 落库由真实 audit crate 实现承担，测试不触表）。
    struct CollectingRecorder {
        hits: std::sync::Mutex<Vec<AuditEntry>>,
    }

    impl AuditRecorder for CollectingRecorder {
        fn record(&self, entry: AuditEntry) -> BoxFuture<'static, Result<(), util::ErrorEnvelope>> {
            if let Ok(mut g) = self.hits.lock() {
                g.push(entry);
            }
            Box::pin(async move { Ok(()) })
        }
    }

    fn remote_cluster_router(db: db_core::Database) -> Arc<ClusterRouter> {
        let self_uuid = uuid::Uuid::now_v7();
        let view = StaticView(vec![cluster::NodeView {
            node_id: "http://10.0.0.1:8080".into(),
            uuid: uuid::Uuid::now_v7().to_string(),
            addr: "http://10.0.0.1:8080".into(),
            state: "Alive".into(),
            heartbeat: 1,
            load: Default::default(),
        }]);
        let storage = storage::ObjectStorage::new(&config::StorageSection {
            backend: "local".into(),
            endpoint: std::env::temp_dir()
                .join(format!(
                    "adk-cluster-layer-{}",
                    uuid::Uuid::now_v7().simple()
                ))
                .to_string_lossy()
                .replace('\\', "/"),
            bucket: String::new(),
        })
        .unwrap_or_else(|e| panic!("本地存储构造失败：{e}"));
        let transcript = transcript::TranscriptStore::new(db.clone(), storage);
        let router = Arc::new(cluster::SessionRouter::new(
            Arc::new(db.clone()),
            Arc::new(view) as Arc<dyn cluster::MembershipView>,
            // 桥接实例（评审 I-2 后 SessionRouter 收 agent 桥接——防重入同源）
            agent::StoreSessionLease::new(Arc::new(adk_core::InMemoryLeaseStore::new())),
            Arc::new(transcript),
            "http://10.0.0.9:8080",
            self_uuid,
        ));
        Arc::new(ClusterRouter {
            native_gate: None,
            router,
            self_node: "http://10.0.0.9:8080".into(),
            self_node_uuid: self_uuid,
            probe: kv_redis::test_support::static_probe(false),
            // M5 鉴权前置：同 issuer 密钥（sign_access_token 测试锚）+ 会话存在性
            auth: Arc::new(authn::AuthService::new(
                db.clone(),
                util_crypto::jwt::JwtIssuer::new(&[3u8; 32]),
            )),
            db,
        })
    }

    /// 降级窗口 POST run → 307，且 307 短路响应必须已被 audit_mw 记录（若 routing
    /// 判定挂在 audit 外层，短路响应绕过 audit_mw——本断言即层序回归探针）。
    #[tokio::test]
    async fn redirect_response_still_reaches_audit_chain() {
        // minimal_org 四元组（组织基座租户/团队种子随行 + tester 用户 id——M5 前置门
        // 需要已认证请求 + 真实会话行才能到达判定层）
        let org = crate::test_support::minimal_org().await;
        let mut state = org.state;
        let recorder = Arc::new(CollectingRecorder {
            hits: std::sync::Mutex::new(Vec::new()),
        });
        // 独占窗口（inject_mock_agent 同款约束）：注入收集桩替换 no-op
        let exclusive = Arc::get_mut(&mut state.inner);
        debug_assert!(
            exclusive.is_some(),
            "audit 注入需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(inner) = exclusive {
            inner.audit = Some(recorder.clone() as Arc<dyn AuditRecorder>);
        }
        let db = state.inner.db.clone();
        let app = build_router_with_cluster(state, remote_cluster_router(db.clone()));
        // 造会话行（M5 前置门②：判定层只对真实会话开放）+ 签发 tester 令牌
        use sea_orm::ActiveModelTrait;
        use sea_orm::Set;
        let now = chrono::Utc::now();
        let provider = uuid::Uuid::now_v7();
        db_entities::llm_providers::ActiveModel {
            id: Set(provider),
            tenant_id: Set(org.tenant),
            team_id: Set(org.team),
            name: Set("audit-layer-provider".into()),
            protocol: Set(1),
            base_url: Set("https://example.invalid/v1".into()),
            api_key_enc: Set(None),
            key_suffix: Set(None),
            enabled: Set(true),
            owner_user_id: Set(org.admin_user),
            visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插供应商失败: {e}"));
        let project =
            db_entities::fixtures::seed_project(db.conn(), org.tenant, org.team, org.admin_user)
                .await;
        let sid = uuid::Uuid::now_v7();
        db_entities::sessions::ActiveModel {
            id: Set(sid),
            tenant_id: Set(org.tenant),
            owner_user_id: Set(org.admin_user),
            team_id: Set(org.team),
            visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
            project_id: Set(project),
            provider_id: Set(provider),
            title: Set(Some("audit 层序测试会话".into())),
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
        let token = crate::test_support::sign_access_token(org.admin_user);
        let req = axum::http::Request::builder()
            .method(axum::http::Method::POST)
            .uri(format!("/api/sessions/{sid}/run"))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::from("{}"))
            .unwrap_or_else(|e| panic!("请求构造失败：{e}"));
        let resp = tower::ServiceExt::oneshot(app, req).await.ok();
        let Some(resp) = resp else {
            panic!("请求执行失败");
        };
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::TEMPORARY_REDIRECT,
            "降级窗口 POST run 必须 307 到执行节点"
        );
        let loc = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            loc.contains(&format!("/api/sessions/{sid}/run")),
            "Location 携带原路径（硬要求⑦）：{loc}"
        );
        // audit_mw 落记录走 spawn（不阻塞响应）：短暂轮询收集面
        let mut hit = false;
        for _ in 0..40 {
            let count = recorder.hits.lock().map(|g| g.len()).unwrap_or_default();
            if count > 0 {
                hit = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            hit,
            "307 短路响应必须经 audit 链留下审计记录（硬要求⑤层序：routing 判定置于 audit_mw 内层）"
        );
    }
}
