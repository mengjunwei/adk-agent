//! Host/Origin 白名单中间件（§4.3 桌面 solo 安全模型）。
//! 内嵌模式：Host 必须 127.0.0.1/localhost/[::1]；Origin 须环回**或**命中
//! ADK_ALLOWED_ORIGINS 显式注入表（QA-DEF-P2-06：局域网 B/S 访问口，全等匹配，
//! 默认未注入 = 仅环回不回退）（防 DNS rebinding）。
//! 服务器模式：Origin 存在时必须在 allowed_origins（环回硬编码除外）；CORS 由 tower-http CorsLayer 挂载。
//! 审查 I-1：host 一律按**全等**比较——前缀式 starts_with 会被 `127.0.0.1.evil.com`
//! 绕过（DNS rebinding 下守卫失效）；端口任意（解析后剥离），IPv6 字面量整体比较。
use axum::extract::{Request, State};
use axum::http::{HeaderName, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::AppState;

/// 环回白名单（host 全等项；IPv6 带方括号字面量）。
const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

/// Host/authority → host：剥 ":port" 仅当冒号后为纯数字（审查 M-2）。
/// 单冒号 + 纯数字端口 → 剥离；方括号 IPv6（`[::1]` / `[::1]:3000`）整体保留括号形式；
/// 其余（`host:` / `host:abc` / 多冒号非方括号）原样返回，交由全等比较 fail-closed。
fn host_of_authority(authority: &str) -> &str {
    if let Some(end) = authority.find(']')
        && authority.starts_with('[')
    {
        let tail = &authority[end + 1..];
        let port_ok = tail.is_empty()
            || tail
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        if port_ok {
            return &authority[..=end];
        }
        return authority;
    }
    match authority.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    }
}

/// Origin 头 → host（含方括号 IPv6 字面量）：scheme 仅认 http(s)，authority 截到
/// path/query/fragment 前。非 http(s) 形态（如 `null`、`file://`）返回 None（不落环回集合）。
fn origin_host(origin: &str) -> Option<&str> {
    let bare = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))?;
    let authority = bare.split(['/', '?', '#']).next().unwrap_or_default();
    (!authority.is_empty()).then(|| host_of_authority(authority))
}

/// host 环回判定：全等命中白名单（大小写不敏感，DNS host 惯例）。
fn is_loopback_host(h: &str) -> bool {
    let lower = h.to_ascii_lowercase();
    LOOPBACK_HOSTS.contains(&lower.as_str())
}

/// Origin/Host 拒绝统一信封（审查 M-4）：3001 PERMISSION_DENIED + HTTP 403 + no-store。
fn forbidden(message: &'static str) -> Response {
    let env = util::ErrorEnvelope {
        code: util::ErrorCode::PERMISSION_DENIED,
        message: message.to_string(),
        detail: None,
        trace_id: crate::error_map::new_trace_id(),
    };
    (
        StatusCode::FORBIDDEN,
        [("cache-control", "no-store")],
        axum::Json(env),
    )
        .into_response()
}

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
    if state.embedded {
        if !is_loopback_host(host_of_authority(&host)) {
            return forbidden("host 不在环回白名单");
        }
        if let Some(o) = &origin {
            let loopback = origin_host(o).is_some_and(is_loopback_host);
            // QA-DEF-P2-06（owner 手机端实测拦）：环回硬编码追加**显式注入**的额外
            // origin（ADK_ALLOWED_ORIGINS，全等，server 模式同源语义）——局域网 B/S
            // 访问口（手机经 http://<局域网IP>:5173）。默认 env 未设 = 白名单仍仅环回，
            // 安全面不回退；注入即运营者显式动作，与 server 模式同一信任级。
            if !loopback && !state.allowed_origins.contains(o) {
                return forbidden("origin 不在环回白名单");
            }
        }
    } else if let Some(o) = &origin {
        // 服务器模式：环回硬编码同改 host 全等（审查 I-1 前缀绕过族），其余精确命中白名单
        let loopback = origin_host(o).is_some_and(is_loopback_host);
        if !loopback && !state.allowed_origins.contains(o) {
            return forbidden("origin 不在白名单");
        }
    }
    next.run(req).await
}
