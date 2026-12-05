//! 静态托管：apps/web/dist 的 SPA（dist 不存在时装配方已告警并跳过挂载）。
//! 目录访问自动补 index.html；SPA 前端路由刷新依赖前端自身 hash 路由兜底
//! （V1 不再叠加 fallback index.html service，避免吞掉 /api 未匹配路径的 404 语义）。
use tower_http::services::ServeDir;

pub fn serve_dir(static_dir: &std::path::Path) -> ServeDir {
    ServeDir::new(static_dir).append_index_html_on_directories(true)
}
