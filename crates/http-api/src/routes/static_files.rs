//! 静态托管：apps/web/dist 的 SPA（dist 不存在时装配方已告警并跳过挂载）。
//! 目录访问自动补 index.html；SPA 前端路由刷新依赖前端自身 hash 路由兜底。
//!
//! 审查 C1 修复：axum 0.8 的 `nest_service("/", ...)` 对根路径直接 panic
//! （"Nesting at the root is no longer supported"），改由 `Router::fallback_service`
//! 承载；ServeDir 未命中文件经 `not_found_service` 落统一 404 信封
//! （crate::fallback_not_found），/api 未匹配与非 API 未命中路径的 404 语义一致。
//! not_found_service 外层的 SetStatus 仅强制 404 状态码——信封本就是 404，不改变语义。
use tower_http::services::ServeDir;
use tower_http::set_status::SetStatus;

pub fn serve_dir(static_dir: &std::path::Path) -> ServeDir<SetStatus<axum::Router>> {
    let not_found = axum::Router::new().fallback(crate::fallback_not_found);
    ServeDir::new(static_dir)
        .append_index_html_on_directories(true)
        .not_found_service(not_found)
}
