//! 静态托管：apps/web/dist 的 SPA（dist 不存在时装配方已告警并跳过挂载）。
//! 目录访问自动补 index.html；SPA 前端路由刷新依赖前端自身 hash 路由兜底。
//!
//! 审查 C1 修复：axum 0.8 的 `nest_service("/", ...)` 对根路径直接 panic
//! （"Nesting at the root is no longer supported"），改由 `Router::fallback_service`
//! 承载；ServeDir 未命中文件经 `not_found_service` 落统一 404 信封
//! （crate::fallback_not_found），/api 未匹配与非 API 未命中路径的 404 语义一致。
//! not_found_service 外层的 SetStatus 仅强制 404 状态码——信封本就是 404，不改变语义。
//!
//! 缓存头（item 282 P2 追加）：ServeDir 默认不输出 Cache-Control/ETag——浏览器
//! 启发式缓存旧 index.html 会继续指向已撤下的旧 bundle（发版后白屏/旧版）。
//! 策略按路径分两档（其余路径不动，保持既有静态响应形态），且**仅 2xx 成功响应
//! 注入**（404 信封等错误响应不得带长缓存）：
//! - `/` 与 `*.html`：`Cache-Control: no-cache`——每次使用前回源校验（新
//!   index.html 立即生效）；
//! - `/assets/*`（Vite 内容哈希文件名）：`Cache-Control: public, max-age=31536000,
//!   immutable`——同 URL 内容恒不变，可长期强缓存。
use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::Response;
use tower_http::services::ServeDir;

/// 路径 → Cache-Control 值（None = 不注入，保持 ServeDir 默认响应头）。
fn cache_control_for(path: &str) -> Option<&'static str> {
    if path == "/" || path.ends_with(".html") {
        Some("no-cache")
    } else if path.starts_with("/assets/") {
        Some("public, max-age=31536000, immutable")
    } else {
        None
    }
}

/// 静态响应缓存头中间件（须包在 ServeDir 外层：请求路径在 Next 消费前取出）。
/// 仅 2xx 成功响应注入——`/assets/*` 未命中时落 404 信封，不得带 immutable
/// 长缓存（否则错误响应会被当作资源内容长期缓存）。
async fn apply_cache_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut resp = next.run(req).await;
    if resp.status().is_success()
        && let Some(value) = cache_control_for(&path)
        && let Ok(header) = HeaderValue::from_str(value)
    {
        resp.headers_mut().insert(CACHE_CONTROL, header);
    }
    resp
}

pub fn serve_dir(static_dir: &std::path::Path) -> axum::Router {
    let not_found = axum::Router::new().fallback(crate::fallback_not_found);
    let dir = ServeDir::new(static_dir)
        .append_index_html_on_directories(true)
        .not_found_service(not_found);
    // Router::layer 作用于 fallback 服务（axum 0.8：fallback_router/catch_all_fallback
    // 同层），静态响应经中间件补缓存头。
    axum::Router::new()
        .fallback_service(dir)
        .layer(middleware::from_fn(apply_cache_headers))
}
