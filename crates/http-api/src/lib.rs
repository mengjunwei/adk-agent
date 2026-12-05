//! axum REST+SSE 唯一入口：统一信封 / 错误码分段映射 / 审计协议 /
//! egress 守卫 / Origin 白名单 / 健康探针（端点组于 Task 11/12 扩充）。
pub mod audit;
pub mod egress;
pub mod envelope;
pub mod error_map;
pub mod origin;
pub mod routes;
pub mod state;
#[cfg(feature = "test-support")]
pub mod test_support;

use axum::Router;
use axum::routing::get;

pub use state::AppState;

/// 组装全部路由与中间件（Task 11/12 扩充端点，签名不变）。
pub fn build_router(state: AppState) -> Router {
    // 内嵌模式默认禁 CORS（不设置任何 allow 头）；服务器模式白名单为空时同样不放行任何源
    let cors = if state.embedded || state.allowed_origins.is_empty() {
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
    };
    Router::new()
        .route("/api/health", get(routes::health::health))
        .fallback(fallback_not_found)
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
