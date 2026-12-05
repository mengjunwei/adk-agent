//! Host/Origin 白名单中间件（§4.3 桌面 solo 安全模型）。
//! 内嵌模式：Host 必须 127.0.0.1/localhost 且不得携带外部 Origin（防 DNS rebinding）。
//! 服务器模式：Origin 存在时必须在 allowed_origins；CORS 由 tower-http CorsLayer 挂载。
use axum::extract::{Request, State};
use axum::http::{HeaderName, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::AppState;

pub async fn origin_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(HeaderName::from_static("host"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let origin = req
        .headers()
        .get(HeaderName::from_static("origin"))
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let host_ok = |h: &str| {
        let bare = h.split(':').next().unwrap_or_default();
        bare == "127.0.0.1" || bare == "localhost" || bare == "[::1]"
    };
    if state.embedded {
        if !host_ok(&host) {
            return (StatusCode::FORBIDDEN, "host not allowed").into_response();
        }
        if let Some(o) = origin {
            let bare = o
                .trim_start_matches("https://")
                .trim_start_matches("http://");
            let ok = bare.starts_with("127.0.0.1") || bare.starts_with("localhost");
            if !ok {
                return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
            }
        }
    } else if let Some(o) = origin
        && !o.starts_with("http://127.0.0.1")
        && !state.allowed_origins.contains(&o)
    {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    next.run(req).await
}
