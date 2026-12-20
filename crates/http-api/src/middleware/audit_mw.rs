//! 审计 tower 中间件：非 GET 的 /api 请求异步落审计（不阻塞响应）。
//! 租户作用域（组织与权限基座 Task 4.3）：提取器 / `SessionCtx` 把解析出的
//! 租户写入请求扩展的 [`AuditScopeCell`]，本中间件在处理器返回后读取——
//! 平台级操作记 `Uuid::nil()`；路径段推导保留为无单元格时的兜底。
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use uuid::Uuid;

/// 审计条目的 IP 提取（内联最小实现：仅 x-forwarded-for 首段；直连场景回退 unknown）。
mod http_api_audit_ip {
    pub fn client_ip(headers: &axum::http::HeaderMap) -> String {
        headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|| "unknown".into())
    }
}

/// 审计作用域单元格（spec §6.5）：中间件在请求扩展预插，提取器 / 会话上下文
/// 写入解析出的租户；中间件在处理器返回后读取。平台/认证域操作（无租户解析面）
/// 兜底 `Uuid::nil()`（QA 格③ P2-C 收口——见 audit_mw 内注释）。
#[derive(Clone)]
pub struct AuditScopeCell(std::sync::Arc<std::sync::Mutex<Option<Uuid>>>);

impl AuditScopeCell {
    pub fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(None)))
    }

    pub fn set_tenant(&self, tenant: Uuid) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(tenant);
        }
    }

    pub fn tenant(&self) -> Option<Uuid> {
        self.0.lock().ok().and_then(|g| *g)
    }
}

impl Default for AuditScopeCell {
    fn default() -> Self {
        Self::new()
    }
}

pub async fn audit_mw(
    State(state): State<crate::AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let auth_header = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let ip = http_api_audit_ip::client_ip(req.headers());
    // 预插审计作用域单元格（提取器写入面——Task 4.3）
    let scope_cell = AuditScopeCell::new();
    req.extensions_mut().insert(scope_cell.clone());
    let resp = next.run(req).await;
    if path.starts_with("/api/") && method != axum::http::Method::GET {
        let state = state.clone();
        let status = resp.status();
        // operation 取 域.动作（/api/sessions/{id} 第二段是 UUID，按 method 推导更稳定）
        let domain = path_segment(&path, 1).to_string();
        let action = match method {
            axum::http::Method::POST => "create",
            axum::http::Method::PATCH | axum::http::Method::PUT => "update",
            axum::http::Method::DELETE => "delete",
            _ => "other",
        };
        let operation = format!("{domain}.{action}");
        let resource_type = domain;
        // /api/{domain}/{id}：id 为第 3 段（split 索引 2）
        let resource_id = path_segment(&path, 2).parse::<Uuid>().ok();
        let principal = auth_header
            .as_deref()
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|t| t.to_string());
        // 租户作用域解析（spec §6.5）：单元格（提取器/SessionCtx 写入面）优先；
        // 平台/认证域路径无租户解析面 → `Uuid::nil()` 兜底（QA 格③ P2-C：原实现
        // 传 None 被 `AuditRecorderImpl::write` 的 NOT NULL 守卫拒收、`let _` 吞错
        // ——平台域变更操作审计整链缺失；与本 crate AdkAuditBridge 的「无归属兜底
        // nil」惯例对齐）。其余无单元格路径维持 None（不落行，行为不变）。
        let tenant_id = scope_cell.tenant().or_else(|| {
            (path.starts_with("/api/platform/") || path.starts_with("/api/auth/"))
                .then_some(Uuid::nil())
        });
        tokio::spawn(async move {
            let user_id = resolve_user_id(&state, principal.as_deref()).await;
            // 租户取请求作用域单元格（提取器/SessionCtx 解析面）；平台/认证域 →
            // Uuid::nil()（spec §6.5，见上）
            let entry = crate::audit::AuditEntry {
                tenant_id,
                user_id,
                operation: operation.clone(),
                resource_type,
                resource_id,
                detail: Some(serde_json::json!({ "status": status.as_u16() })),
                ip,
                trace_id: crate::error_map::new_trace_id(),
                timestamp: chrono::Utc::now(),
            };
            if let Some(recorder) = state.audit.clone()
                && let Err(e) = recorder.record(entry).await
            {
                // 失败不再静默（P2-C 连带：`let _` 吞错使审计缺口不可观测）——
                // warn 留痕（trace 细节在 entry.trace_id 与响应信封可对上）
                tracing::warn!(operation = %operation, code = e.code, "审计落库失败（audit_mw）");
            }
        });
    }
    resp
}

/// Bearer token → user_id（无效/缺失 token 落 None——审计仍记录匿名操作）。
async fn resolve_user_id(state: &crate::AppState, token: Option<&str>) -> Option<Uuid> {
    match token {
        Some(t) => match state.auth.verify_access(t).await {
            Ok(p) => Some(p.user_id),
            Err(_) => None,
        },
        None => None,
    }
}

fn path_segment(path: &str, idx: usize) -> &str {
    path.split('/')
        .filter(|s| !s.is_empty())
        .nth(idx)
        .unwrap_or("")
}
