//! axum REST+SSE 唯一入口：统一信封 / 错误码分段映射 / 审计协议 /
//! egress 守卫 / Origin 白名单 / 健康探针（端点组于 Task 12 扩充）。
pub mod audit;
pub mod egress;
pub mod envelope;
pub mod error_map;
pub mod middleware;
pub mod origin;
pub mod routes;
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

/// 组装全部路由与中间件（Task 12 扩充端点，签名不变）。
pub fn build_router(state: AppState) -> Router {
    let cors = cors_layer(&state);
    Router::new()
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
        .fallback(fallback_not_found)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::audit_mw::audit_mw,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            origin::origin_guard,
        ))
        .layer(cors)
        .with_state(state)
}

/// 统一回退：404 + 标准错误信封（防探测统一文案，§1.3 API 路由行）。
async fn fallback_not_found() -> axum::response::Response {
    crate::error_map::error_response(util::AppError::NotFound, &crate::error_map::new_trace_id())
}
