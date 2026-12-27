//! AppError -> ErrorEnvelope -> HTTP status 分段映射（§2.5 分段 × HTTP 语义）。
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use util::{AppError, ErrorEnvelope};

/// 分段 → HTTP status：
/// 1000 参数→400 | 2000 认证→401 | 3001→403 / 3002→404 | 4000 业务→400
/// （4002 单会话冲突→409、4401 MCP 上游不可达→502）| 5000 数据库→503（fail-closed 探针 not-ready）
/// | 6000 上游→502（6002 LLM 上游同归 502、6003 超时→504）| 9000 内部→500。
pub fn status_of(code: i32) -> StatusCode {
    match code {
        0 => StatusCode::OK,
        1000..=1999 => StatusCode::BAD_REQUEST,
        2000..=2999 => StatusCode::UNAUTHORIZED,
        3001 => StatusCode::FORBIDDEN,
        3002 => StatusCode::NOT_FOUND,
        4002 => StatusCode::CONFLICT,
        // 压缩包安装段：4801 大小/解压上限 → 413；4804 同名冲突 → 409（须置于 4000..=4999 宽匹配前）
        4801 => StatusCode::PAYLOAD_TOO_LARGE,
        4804 => StatusCode::CONFLICT,
        // 4401 必须置于业务段 4000..=4999 之前，否则被吞为 400（brief 原顺序不可达，已修正）
        4401 => StatusCode::BAD_GATEWAY,
        4000..=4999 => StatusCode::BAD_REQUEST,
        5000..=5999 => StatusCode::SERVICE_UNAVAILABLE,
        6003 => StatusCode::GATEWAY_TIMEOUT,
        6000..=6999 => StatusCode::BAD_GATEWAY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// 32 hex trace id（与 telemetry traceparent 同源口径）。
pub fn new_trace_id() -> String {
    let d = Sha256::digest(uuid::Uuid::now_v7().as_bytes());
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// 错误链保全律出口日志（真机排障唯一细节出口）：信封对用户面脱敏（Database/
/// Internal 等的 Display 不含内层细节——设计定稿不可动），转换前以 `?err` Debug
/// 形态（AppError derive Debug 含内层细节原文）落日志并关联 trace_id——日志侧
/// 可按 trace_id 把信封与真实失败原因（PoolTimedOut/SQLITE_BUSY/上游报文等）对上。
/// 分级：脱敏变体 WARN（细节有排障价值）；用户输入类（Invalid/NotFound 等，Display
/// 本无敏感细节且被扫描时高频）DEBUG，防噪音刷屏。
fn log_error_detail(err: &AppError, trace_id: &str) {
    let redacted = matches!(
        err,
        AppError::Database(_)
            | AppError::Internal(_)
            | AppError::Upstream(_)
            | AppError::Timeout
            | AppError::Sandbox(_)
            | AppError::ObjectStore(_)
            | AppError::ModelUnavailable(_)
            | AppError::RunNotActive(_)
    );
    if redacted {
        tracing::warn!(error = ?err, trace_id, "请求失败（脱敏变体，细节见 error 字段）");
    } else {
        tracing::debug!(error = ?err, trace_id, "请求失败");
    }
}

pub fn error_response(err: AppError, trace_id: &str) -> Response {
    log_error_detail(&err, trace_id);
    let mut env = ErrorEnvelope::from(err);
    env.trace_id = trace_id.to_string();
    let status = status_of(env.code);
    (status, [("cache-control", "no-store")], axum::Json(env)).into_response()
}

/// 认证端点包装：登录/refresh 路径的失败统一 2003 BAD_CREDENTIAL（防探测，§2.5）。
pub fn auth_error_response(err: AppError) -> Response {
    let trace_id = new_trace_id();
    log_error_detail(&err, &trace_id);
    let mut env = ErrorEnvelope::from(err);
    if matches!(env.code, 1001..=1999) {
        env.code = util::ErrorCode::BAD_CREDENTIAL;
        env.message = "用户名或密码错误".into();
    }
    env.trace_id = trace_id;
    (
        status_of(env.code),
        [("cache-control", "no-store")],
        axum::Json(env),
    )
        .into_response()
}

/// 上传端点包装：超限统一 4501 ARTIFACT_TOO_LARGE + HTTP 413（Task 6 约定的落点）。
/// attachments::artifact::store 以 `ObjectStore`（9102）承载超限语义，其消息固定前缀
/// "上传超过 20MB 上限"（域 crate 注释钦定）。
/// 审查 C-1：前缀匹配必须在 From 转换**之前**按 err 原文进行——From 会把
/// ObjectStore 的 message 抹成"对象存储故障"，转换后再判断恒不命中（413/4501 死代码）。
/// storage.put 的真实存储故障（同为 9102 但前缀不同）保持 500，防误报"文件过大"。
pub fn upload_error_response(err: AppError) -> Response {
    const OVERSIZE_PREFIX: &str = "上传超过 20MB 上限";
    let trace_id = new_trace_id();
    log_error_detail(&err, &trace_id);
    let oversize_message = match &err {
        AppError::ObjectStore(m) if m.starts_with(OVERSIZE_PREFIX) => Some(m.clone()),
        _ => None,
    };
    let mut env = oversize_message.map_or_else(
        || ErrorEnvelope::from(err),
        |m| ErrorEnvelope {
            code: util::ErrorCode::ARTIFACT_TOO_LARGE,
            message: m, // 超限 message 保留原文（含具体限额细节）
            detail: None,
            trace_id: String::new(),
        },
    );
    env.trace_id = trace_id;
    let status = if env.code == util::ErrorCode::ARTIFACT_TOO_LARGE {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        status_of(env.code)
    };
    (status, [("cache-control", "no-store")], axum::Json(env)).into_response()
}
