//! axum REST+SSE 唯一入口：统一信封 / 错误码分段映射 / 审计协议 /
//! egress 守卫 / Origin 白名单 / 健康探针（端点组于 Task 12 扩充）。
pub mod audit;
pub mod egress;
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
            "/api/sessions",
            get(routes::sessions::list).post(routes::sessions::create),
        )
        .route(
            "/api/sessions/{id}",
            axum::routing::patch(routes::sessions::patch).delete(routes::sessions::delete),
        )
        // run 生命周期（SSE 事件统一经 bus 回流下发）
        .route("/api/sessions/{id}/run", post(routes::run::run))
        .route("/api/sessions/{id}/steer", post(routes::run::steer))
        .route("/api/sessions/{id}/cancel", post(routes::run::cancel))
        .route("/api/sessions/{id}/events", get(routes::sessions::events))
        // 审批回填（契约 A 唯一入口 AgentService::approve）与 ask 文本回填
        .route("/api/runs/{run_id}/approve", post(routes::run::approve))
        .route("/api/ask-answer", post(routes::run::ask_answer))
        // 上传与归属校验代理读（放宽 axum 默认 2MB body limit 仅限本路由：
        // artifact::MAX_UPLOAD_BYTES=20MB + multipart 封装头部余量，超限判定由
        // artifacts.store 落 4501 + 413 改判——axum 层截断会绕过统一信封）
        .route(
            "/api/uploads",
            post(routes::uploads::upload)
                .layer(axum::extract::DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/api/files/{id}", get(routes::uploads::get_file))
        // 模型域（provider:manage 门控；api_key 信封加密入库，响应只回尾 5 位）
        .route(
            "/api/providers",
            get(routes::providers::list_providers).post(routes::providers::create_provider),
        )
        .route(
            "/api/providers/{id}",
            axum::routing::patch(routes::providers::patch_provider)
                .delete(routes::providers::delete_provider),
        )
        .route(
            "/api/providers/{id}/probe",
            post(routes::providers::probe_provider),
        )
        .route(
            "/api/models",
            get(routes::providers::list_models).post(routes::providers::create_model),
        )
        .route(
            "/api/models/{id}",
            axum::routing::patch(routes::providers::patch_model)
                .delete(routes::providers::delete_model),
        )
        // 规则（rules:manage 门控；approval_rules 唯一索引用 prefix_digest 口径）
        .route(
            "/api/shell-rules",
            get(routes::rules::list_shell).post(routes::rules::create_shell),
        )
        .route(
            "/api/shell-rules/{id}",
            axum::routing::delete(routes::rules::delete_shell),
        )
        .route(
            "/api/approval-rules",
            get(routes::rules::list_approval).post(routes::rules::create_approval),
        )
        .route(
            "/api/approval-rules/{id}",
            axum::routing::delete(routes::rules::delete_approval),
        )
        // 审计检索（audit:read；查询挂点接通归 Task 13，当前 404 兜底）
        .route("/api/audit-logs", get(routes::audit_logs::list))
        // 管理面（org:manage / tenant:manage 门控）
        .route(
            "/api/org-units",
            get(routes::admin::list_org_units).post(routes::admin::create_org_unit),
        )
        .route(
            "/api/roles",
            get(routes::admin::list_roles).post(routes::admin::create_role),
        )
        .route(
            "/api/roles/{id}",
            axum::routing::delete(routes::admin::delete_role),
        )
        .route(
            "/api/users",
            get(routes::admin::list_users).post(routes::admin::create_user),
        )
        .route(
            "/api/users/{id}",
            axum::routing::delete(routes::admin::delete_user),
        )
        .route(
            "/api/tenants",
            get(routes::admin::list_tenants).post(routes::admin::create_tenant),
        )
        .route(
            "/api/grants",
            get(routes::admin::list_grants).post(routes::admin::create_grant),
        )
        // 只读权限码树（登录即可读；无写路径）
        .route("/api/perm-tree", get(routes::admin::perm_tree))
        // 统一回退：404 + 标准错误信封（防探测统一文案，§1.3 API 路由行）。
        // 门控端点（如服务器模式的 pairing，Task 13 ledger ③）复用本形态，文案与
        // fallback 完全一致，不泄露端点存在性。
        .fallback(fallback_not_found);
    #[cfg(feature = "mcp")]
    {
        router = router
            .route(
                "/api/mcp-servers",
                get(routes::mcp_servers::list).post(routes::mcp_servers::create),
            )
            .route(
                "/api/mcp-servers/{id}",
                axum::routing::patch(routes::mcp_servers::patch)
                    .delete(routes::mcp_servers::delete),
            )
            .route(
                "/api/mcp-servers/{id}/probe",
                post(routes::mcp_servers::probe),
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
    let router = router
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

/// 统一回退：404 + 标准错误信封（防探测统一文案，§1.3 API 路由行）。
/// 门控端点（如服务器模式的 pairing，Task 13 ledger ③）复用本形态，文案与
/// fallback 完全一致，不泄露端点存在性。
pub(crate) async fn fallback_not_found() -> axum::response::Response {
    crate::error_map::error_response(util::AppError::NotFound, &crate::error_map::new_trace_id())
}
