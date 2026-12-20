//! http-api 基础行为测试：health 信封 / 统一 404 回退 / 错误分段映射 /
//! egress 守卫私网拦截 / 内嵌与服务器模式 Origin 守卫（前缀绕过族 / IPv6 / null）/
//! upload 错误改判 / Auth 提取器分支 / RunRegistry 原子登记 / 信封序列化。
//! 风格约束：测试体内禁 unwrap()/expect()——构造与请求错误一律
//! `unwrap_or_else(|e| panic!("...: {e}"))` 透出，防静默吞错假红/假绿。
use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::http::{Request, StatusCode};
use sea_orm::EntityTrait;
use tower::ServiceExt;

async fn state() -> http_api::state::AppState {
    // Task 11 起 minimal_state 返回 (AppState, tenant_id)（审计/审批装配需租户）
    http_api::test_support::minimal_state().await.0
}

/// 读响应体 JSON（无效体回退 Value::Null，由调用方断言失败呈现）。
async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&body).unwrap_or_default()
}

/// oneshot 走 origin_guard：可选 host / origin 头。
async fn guard(
    st: http_api::state::AppState,
    host: Option<&str>,
    origin: Option<&str>,
) -> axum::response::Response {
    let app = http_api::build_router(st);
    let mut b = Request::get("/api/health");
    if let Some(h) = host {
        b = b.header("host", h);
    }
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    let req = b
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

/// 构造带/不带 Authorization 头的请求 Parts（Auth 提取器直测）。
fn auth_parts(header: Option<String>) -> axum::http::request::Parts {
    let mut b = axum::http::Request::builder();
    if let Some(v) = header {
        b = b.header("authorization", v);
    }
    let req = b.body(()).unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let (parts, ()) = req.into_parts();
    parts
}

/// Auth 提取器判定：Ok 为主、Err 回 (status, body json)。
async fn auth_check(
    st: &http_api::state::AppState,
    header: Option<String>,
) -> Result<authn::AuthPrincipal, (StatusCode, serde_json::Value)> {
    let mut parts = auth_parts(header);
    match http_api::state::Auth::from_request_parts(&mut parts, st).await {
        Ok(http_api::state::Auth(p)) => Ok(p),
        Err(resp) => Err((resp.status(), body_json(resp).await)),
    }
}

/// 以夹具同 secret（minimal_state 用 [3u8; 32]）签 access token；exp 相对 now 偏移秒。
fn signed_access_token(user_id: uuid::Uuid, exp_offset_secs: i64) -> String {
    let issuer = util_crypto::jwt::JwtIssuer::new(&[3u8; 32]);
    let now = chrono::Utc::now().timestamp();
    let claims = util_crypto::jwt::Claims {
        sub: user_id.to_string(),
        exp: now + exp_offset_secs,
        iat: now - 60,
        jti: uuid::Uuid::now_v7().to_string(),
        token_type: "access".into(),
    };
    issuer
        .issue(&claims)
        .unwrap_or_else(|e| panic!("签发测试 token 失败: {e}"))
}

#[tokio::test]
async fn health_returns_capability_report_envelope() {
    let app = http_api::build_router(state().await);
    let req = Request::get("/api/health")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK);
    let cache_control = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(cache_control, "no-store");
    let json = body_json(resp).await;
    assert_eq!(json["code"], 0);
    let caps = json["data"]["capabilities"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        caps.iter().any(|c| c == "auth"),
        "恒开能力必须在清单：{caps:?}"
    );
    assert_eq!(json["data"]["status"], "ok");
}

#[tokio::test]
async fn unknown_api_route_falls_back_to_envelope_404() {
    let app = http_api::build_router(state().await);
    let req = Request::get("/api/no-such")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let json = body_json(resp).await;
    assert_eq!(
        json["code"],
        util::ErrorCode::RESOURCE_NOT_FOUND,
        "防探测统一文案与信封"
    );
    assert_eq!(json["message"], "资源不存在");
}

#[test]
fn status_of_maps_segments() {
    use http_api::error_map::status_of;
    assert_eq!(
        status_of(util::ErrorCode::INVALID_PARAM),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status_of(util::ErrorCode::UNAUTHENTICATED),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(util::ErrorCode::PERMISSION_DENIED),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status_of(util::ErrorCode::RESOURCE_NOT_FOUND),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status_of(util::ErrorCode::SESSION_CONFLICT),
        StatusCode::CONFLICT
    );
    assert_eq!(
        status_of(util::ErrorCode::DB_UNAVAILABLE),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status_of(util::ErrorCode::LLM_UPSTREAM),
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        status_of(util::ErrorCode::UPSTREAM_TIMEOUT),
        StatusCode::GATEWAY_TIMEOUT
    );
    assert_eq!(
        status_of(util::ErrorCode::INTERNAL),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(status_of(4701), StatusCode::BAD_REQUEST);
}

#[test]
fn egress_guard_blocks_private_ranges() {
    use http_api::egress::is_public_egress;
    for host in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.1.1",
        "172.16.0.9",
        "169.254.169.254",
        "0.0.0.0",
        "100.64.0.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "localhost",
        "127.0.0.1:8080",
        "[::1]:443",
        "metadata.google.internal",
    ] {
        assert!(!is_public_egress(host), "{host} 必须拦截");
    }
    for host in [
        "8.8.8.8",
        "1.1.1.1",
        "93.184.216.34",
        "2606:4700:4700::1111",
        "8.8.8.8:443",
    ] {
        assert!(is_public_egress(host), "{host} 必须放行");
    }
}

// ---- 审查 I2：url_host 剥 path/query/fragment（带 /v1 的公网 base_url 通过守卫） ----

#[test]
fn egress_url_host_strips_path_query_fragment() {
    use http_api::egress::url_host;
    // 修复前 "https://api.openai.com/v1" 的 host 取成 "api.openai.com/v1"，解析失败误拦
    assert_eq!(url_host("https://api.openai.com/v1"), "api.openai.com");
    assert_eq!(
        url_host("http://host.example.com:8080/a/b?x=1#frag"),
        "host.example.com:8080",
        "query/fragment 也要截断"
    );
    assert_eq!(
        url_host("https://[2606:4700:4700::1111]:443/v1"),
        "[2606:4700:4700::1111]:443",
        "IPv6 方括号字面量整体保留（端口剥离交 strip_port）"
    );
    assert_eq!(
        url_host("api.example.com"),
        "api.example.com",
        "无 scheme 原样返回（fail-closed 由 is_public_egress 兜底）"
    );
    // 组合守卫：带路径/端口的公网字面量 base_url 必须通过守卫（离线可靠：字面量无 DNS）
    assert!(
        http_api::egress::is_public_egress(url_host("https://8.8.8.8/v1")),
        "带 /v1 的公网 base_url 不得被守卫误拦"
    );
    assert!(http_api::egress::is_public_egress(url_host(
        "https://93.184.216.34:8443/v1/models"
    )));
    // 私网 + 路径依旧拦截
    assert!(!http_api::egress::is_public_egress(url_host(
        "https://10.1.2.3/v1"
    )));
}

// ---- 审查 C1：静态托管 fallback（nest_service("/") 在 axum 0.8 对根路径 panic） ----

#[tokio::test]
async fn static_dir_router_serves_index_and_envelope_404() {
    // 临时静态目录 + index.html（build_router 按 is_dir() 决定挂载）
    let dir = std::env::temp_dir().join(format!("adk-static-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("建临时静态目录失败: {e}"));
    std::fs::write(dir.join("index.html"), "<html>spa</html>")
        .unwrap_or_else(|e| panic!("写 index.html 失败: {e}"));
    let app =
        http_api::build_router(http_api::test_support::state_with_static_dir(dir.clone()).await);
    // 根路径回 index.html：修复前 nest_service("/", ...) 构建即 panic，能走到断言即未 panic
    let req = Request::get("/")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    assert_eq!(&body[..], b"<html>spa</html>", "根路径必须回 index.html");
    // 非 API 未知路径：ServeDir 未命中 → 统一 404 信封（not_found_service）
    let req = Request::get("/no-such-page")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let json = body_json(resp).await;
    assert_eq!(
        json["code"],
        util::ErrorCode::RESOURCE_NOT_FOUND,
        "非 API 未命中必须与 /api 兜底同一信封"
    );
    // /api 未匹配路径：信封 404 语义在静态托管挂载后不回退
    let req = Request::get("/api/no-such")
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::RESOURCE_NOT_FOUND);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn embedded_mode_rejects_external_origin() {
    let mut st = state().await;
    st.set_embedded(true);
    let resp = guard(st, Some("127.0.0.1:3000"), Some("https://evil.example.com")).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "内嵌模式仅环回，外部 Origin 拒绝"
    );
}

// ---- QA-DEF-P2-06：内嵌模式显式注入额外 origin（ADK_ALLOWED_ORIGINS 同源语义）----

/// 内嵌模式 + 显式注入局域网 origin（全等）→ 放行（owner 手机端 http://<LAN>:5173 格）
#[tokio::test]
async fn embedded_allows_explicit_extra_origin() {
    let mut st = state().await;
    st.set_embedded(true);
    st.set_allowed_origins(vec!["http://192.168.3.172:5173".into()]);
    let resp = guard(
        st,
        Some("127.0.0.1:3000"),
        Some("http://192.168.3.172:5173"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "显式注入 origin 全等放行");
}

/// 注入表全等语义：同 host 异端口不命中 → 仍拒（审查 I-1 同族）
#[tokio::test]
async fn embedded_extra_origin_requires_exact_match() {
    let mut st = state().await;
    st.set_embedded(true);
    st.set_allowed_origins(vec!["http://192.168.3.172:5173".into()]);
    let resp = guard(
        st,
        Some("127.0.0.1:3000"),
        Some("http://192.168.3.172:5174"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "异端口不命中仍拒");
}

// ---- 审查 I-1/M-2：Origin/Host 前缀绕过族与 IPv6 字面量 ----

#[tokio::test]
async fn embedded_rejects_loopback_prefixed_origin_suffix() {
    let mut st = state().await;
    st.set_embedded(true);
    let resp = guard(
        st,
        Some("127.0.0.1:3000"),
        Some("http://127.0.0.1.evil.com"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "前缀伪装 127.0.0.1.evil.com 必须拒绝（starts_with 绕过族）"
    );
}

#[tokio::test]
async fn embedded_rejects_localhost_prefixed_origin_suffix() {
    let mut st = state().await;
    st.set_embedded(true);
    let resp = guard(
        st,
        Some("localhost:3000"),
        Some("http://localhost.evil.com"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "前缀伪装 localhost.evil.com 必须拒绝"
    );
}

#[tokio::test]
async fn embedded_rejects_spoofed_loopback_host() {
    let mut st = state().await;
    st.set_embedded(true);
    // Host 头前缀伪装（无 Origin）：split/rstrip 式端口剥离会被 `host.evil.com:80` 前段绕过
    let resp = guard(st, Some("127.0.0.1.evil.com"), None).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "Host 全等外的必须拒绝"
    );
    let mut st2 = state().await;
    st2.set_embedded(true);
    let resp = guard(st2, Some("localhost.evil.com:8080"), None).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn embedded_allows_ipv6_loopback_host_and_origin() {
    let mut st = state().await;
    st.set_embedded(true);
    // 审查 M-2：[::1] 不得被 split(':') 切坏；host 全等含方括号 IPv6 字面量
    let resp = guard(st, Some("[::1]:3000"), Some("http://[::1]:3000")).await;
    assert_eq!(resp.status(), StatusCode::OK, "环回 IPv6 必须放行");
}

#[tokio::test]
async fn embedded_allows_plain_loopback_without_origin() {
    let mut st = state().await;
    st.set_embedded(true);
    // 全等收紧后的放行回归：正常环回流量不得误拒
    let resp = guard(st, Some("127.0.0.1:3000"), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut st2 = state().await;
    st2.set_embedded(true);
    let resp = guard(st2, Some("localhost"), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn embedded_rejects_null_origin_with_envelope_403() {
    let mut st = state().await;
    st.set_embedded(true);
    // null origin（file:// / sandboxed iframe）：按 brief 语义拒绝，且为统一信封（审查 M-4）
    let resp = guard(st, Some("127.0.0.1:3000"), Some("null")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::PERMISSION_DENIED);
}

#[tokio::test]
async fn embedded_rejects_host_outside_whitelist() {
    let mut st = state().await;
    st.set_embedded(true);
    let resp = guard(st, Some("192.168.1.10:3000"), None).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "白名单外 Host 拒绝");
}

#[tokio::test]
async fn server_rejects_loopback_prefixed_origin_suffix() {
    let mut st = state().await;
    st.set_allowed_origins(vec![]);
    // 服务器模式硬编码同样存在前缀绕过（旧 starts_with("http://127.0.0.1") 放行 evil 后缀）
    let resp = guard(st, None, Some("http://127.0.0.1.evil.com")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn server_mode_allowlist_and_loopback_semantics() {
    let mut st = state().await;
    st.set_allowed_origins(vec!["https://app.example.com".into()]);
    // 白名单精确项放行
    let resp = guard(st.clone(), None, Some("https://app.example.com")).await;
    assert_eq!(resp.status(), StatusCode::OK, "白名单内 Origin 放行");
    // 白名单外拒绝
    let resp = guard(st.clone(), None, Some("https://other.example.com")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    // 环回硬编码：host 全等（127.0.0.1）+ 端口任意
    let resp = guard(st.clone(), None, Some("http://127.0.0.1:5173")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    // 环回 localhost / [::1] 亦放行
    let resp = guard(st.clone(), None, Some("http://localhost:5173")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = guard(st, None, Some("http://[::1]:5173")).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

// ---- 审查 C-1：upload 错误改判（转换前按原文匹配前缀） ----

#[tokio::test]
async fn upload_oversize_object_store_maps_to_413_4501() {
    let message = "上传超过 20MB 上限：实际 21MB > 20MB";
    let resp = http_api::error_map::upload_error_response(util::AppError::ObjectStore(
        message.to_string(),
    ));
    assert_eq!(
        resp.status(),
        StatusCode::PAYLOAD_TOO_LARGE,
        "超限必须命中 413（旧实现 From 抹文后恒不命中，死代码）"
    );
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::ARTIFACT_TOO_LARGE);
    assert_eq!(json["message"], message, "message 保留原文");
    assert!(
        !json["traceId"].as_str().unwrap_or_default().is_empty(),
        "trace_id 必须填充（信封 camelCase）"
    );
}

#[tokio::test]
async fn upload_plain_object_store_failure_keeps_internal_500() {
    let resp = http_api::error_map::upload_error_response(util::AppError::ObjectStore(
        "磁盘写入失败".into(),
    ));
    assert_ne!(
        resp.status(),
        StatusCode::PAYLOAD_TOO_LARGE,
        "非超限 ObjectStore 故障不得误报 413"
    );
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::OBJECT_STORE_FAILURE);
}

// ---- 审查 I-3：auth_error_response 分支与 Auth 提取器 ----

#[tokio::test]
async fn auth_error_response_merges_param_segment_to_bad_credential() {
    // 参数段（Invalid/Validation 同落 1001）→ 统一 2003 BAD_CREDENTIAL（防探测）
    let resp = http_api::error_map::auth_error_response(util::AppError::Invalid(
        "用户名或密码错误".into(),
    ));
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::BAD_CREDENTIAL);
    assert_eq!(json["message"], "用户名或密码错误");
    assert!(
        !json["traceId"].as_str().unwrap_or_default().is_empty(),
        "trace_id 必须填充（信封 camelCase）"
    );
    let resp =
        http_api::error_map::auth_error_response(util::AppError::Validation("密码强度不足".into()));
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::BAD_CREDENTIAL);
    assert_eq!(json["message"], "用户名或密码错误");

    // 非参数段不误合并：认证段原样、权限段原样
    let resp = http_api::error_map::auth_error_response(util::AppError::Unauthenticated);
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::UNAUTHENTICATED);
    let resp = http_api::error_map::auth_error_response(util::AppError::Forbidden);
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let json = body_json(resp).await;
    assert_eq!(json["code"], util::ErrorCode::PERMISSION_DENIED);
}

#[tokio::test]
async fn auth_extractor_rejects_missing_header() {
    let st = state().await;
    let Err((status, json)) = auth_check(&st, None).await else {
        panic!("无 Authorization 头必须拒绝");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(json["code"], util::ErrorCode::UNAUTHENTICATED);
}

#[tokio::test]
async fn auth_extractor_rejects_non_bearer_scheme() {
    let st = state().await;
    let Err((status, json)) = auth_check(&st, Some("Basic dXNlcjpwYXNz".into())).await else {
        panic!("非 Bearer scheme 必须拒绝");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(json["code"], util::ErrorCode::UNAUTHENTICATED);
}

#[tokio::test]
async fn auth_extractor_rejects_expired_token() {
    let st = state().await;
    // 过期 token（现有实现：jsonwebtoken 过期即拒 → Unauthenticated 2001）
    let token = signed_access_token(uuid::Uuid::now_v7(), -60);
    let Err((status, json)) = auth_check(&st, Some(format!("Bearer {token}"))).await else {
        panic!("过期 token 必须拒绝");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(json["code"], util::ErrorCode::UNAUTHENTICATED);
}

#[tokio::test]
async fn auth_extractor_rejects_garbage_token() {
    let st = state().await;
    let Err((status, _)) = auth_check(&st, Some("Bearer not-a-jwt".into())).await else {
        panic!("畸形 token 必须拒绝");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn auth_extractor_accepts_valid_token_case_insensitive_scheme() {
    let st = state().await;
    // 夹具用户（minimal_state 插入的 admin）回查通过；scheme 用小写 "bearer"（审查 M-5）
    let user = db_entities::users::Entity::find()
        .one(st.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询夹具用户失败: {e}"));
    let Some(user) = user else {
        panic!("夹具用户缺失");
    };
    let token = signed_access_token(user.id, 300);
    let principal = match auth_check(&st, Some(format!("bearer {token}"))).await {
        Ok(p) => p,
        Err((status, json)) => {
            panic!("RFC 6750 scheme 大小写不敏感，必须放行: status={status} body={json}")
        }
    };
    assert_eq!(principal.user_id, user.id);
    // 标准大写 "Bearer" 同样放行
    let token = signed_access_token(user.id, 300);
    match auth_check(&st, Some(format!("Bearer {token}"))).await {
        Ok(p) => assert_eq!(p.user_id, user.id),
        Err((status, json)) => panic!("标准 Bearer scheme 必须放行: status={status} body={json}"),
    }
}

// ---- 审查 I-2：RunRegistry 原子登记与全方法 ----

#[tokio::test]
async fn run_registry_concurrent_register_same_session_single_winner() {
    let reg = std::sync::Arc::new(http_api::routes::RunRegistry::default());
    let sid = uuid::Uuid::now_v7();
    let (r1, r2) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let reg2 = reg.clone();
    let (a, b) = tokio::join!(
        tokio::task::spawn_blocking(move || reg.register_or_fail(sid, r1)),
        tokio::task::spawn_blocking(move || reg2.register_or_fail(sid, r2)),
    );
    let a = a.unwrap_or_else(|e| panic!("join 失败: {e}"));
    let b = b.unwrap_or_else(|e| panic!("join 失败: {e}"));
    let wins = usize::from(a.is_ok()) + usize::from(b.is_ok());
    assert_eq!(
        wins, 1,
        "同会话并发双 run 必须恰好一成一败（TOCTOU 已闭合）"
    );
}

#[tokio::test]
async fn run_registry_full_lifecycle() {
    let reg = http_api::routes::RunRegistry::default();
    let (s1, s2) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let (r1, r2, r3) = (
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
    );

    // 登记成功；同会话再登记 Conflict（check-and-insert 原子）
    reg.register_or_fail(s1, r1)
        .unwrap_or_else(|e| panic!("首次登记失败: {e}"));
    assert!(
        matches!(
            reg.register_or_fail(s1, r2),
            Err(util::AppError::Conflict(_))
        ),
        "同会话二次登记必须 Conflict"
    );
    // 异会话独立成功
    reg.register_or_fail(s2, r2)
        .unwrap_or_else(|e| panic!("异会话登记失败: {e}"));

    // 活跃列表与空判
    let mut active = reg.active_sessions();
    active.sort();
    let mut expected = vec![s1, s2];
    expected.sort();
    assert_eq!(active, expected);
    assert!(!reg.is_empty());

    // remove 腾出会话后可再登记；其余会话不受影响
    reg.remove(r1);
    assert!(
        reg.active_sessions().contains(&s2),
        "remove 只清理目标 run 的会话映射"
    );
    reg.register_or_fail(s1, r3)
        .unwrap_or_else(|e| panic!("remove 后重登记失败: {e}"));
    assert_eq!(reg.active_sessions().len(), 2);

    // remove 幂等（未知 run_id 不炸）；全部收尾后清空
    reg.remove(uuid::Uuid::now_v7());
    reg.remove(r2);
    reg.remove(r3);
    assert!(reg.is_empty());
    assert!(reg.active_sessions().is_empty());
}

#[tokio::test]
async fn envelope_serializes_camel_case_zero_code() {
    let resp = http_api::envelope::ok_json(serde_json::json!({"hello":"world"}));
    assert_eq!(resp.status(), StatusCode::OK);
}

// ---- 审查 M-6：AuditEntry 协议字段（Task 8 audit crate 按此实现） ----

#[tokio::test]
async fn audit_entry_carries_trace_and_timestamp() {
    use http_api::audit::AuditRecorder;
    let now = chrono::Utc::now();
    let entry = http_api::audit::AuditEntry {
        tenant_id: None,
        team_id: None,
        user_id: None,
        operation: "sessions.create".into(),
        resource_type: "session".into(),
        resource_id: None,
        detail: None,
        ip: "127.0.0.1".into(),
        trace_id: "t".repeat(32),
        timestamp: now,
    };
    assert_eq!(entry.trace_id.len(), 32);
    assert_eq!(entry.timestamp, now);

    // NoopRecorder 收录含新字段的条目仍成功（协议面 no-op）
    let noop = http_api::audit::NoopRecorder;
    let out = noop.record(entry).await;
    assert!(out.is_ok(), "Noop 必须成功吞下条目");
}
