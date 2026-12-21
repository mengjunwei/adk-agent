//! 审计 tower 中间件：非 GET 的 /api 请求异步落审计（不阻塞响应）。
//! 租户作用域（组织与权限基座 Task 4.3）：提取器 / `SessionCtx` 把解析出的
//! 租户写入请求扩展的 [`AuditScopeCell`]，本中间件在处理器返回后读取——
//! 平台级操作记 `Uuid::nil()`；路径段推导保留为无单元格时的兜底。
//!
//! 返工对照（WSL 集成测试发现 #9 run/approve 面审计行恒缺失）：run/approve 族
//! 路由经 `context::load_session_ctx` 函数解析会话上下文（不走 FromRequestParts
//! 提取器），作用域单元格无人写入 → tenant=None → audit 域 Validation 1001 拒行
//! （「审计落库失败」WARN），该面审计覆盖为零；集群 307 重定向窗（handler 未及
//! 运行）同病。修复=作用域单元格升 task_local 双通道写面：请求扩展单元格保留
//! （中间件/路由层访问面不变），同一单元格挂 task_local 作用域贯穿 handler 栈——
//! `load_session_ctx` / `resolve_pending` / `sse_routing_mw` 等无 parts 形参的
//! 共享漏斗经 [`set_audit_scope`] 直写（作用域外静默 no-op），单元格无人写入的
//! 审计缺口在会话域全链闭合。
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use uuid::Uuid;

tokio::task_local! {
    /// 本请求的审计作用域单元格（audit_mw 挂载，贯穿 handler 调用栈）。
    static AUDIT_SCOPE_TASKLOCAL: AuditScopeCell;
}

/// 审计作用域写入面（无 request parts 形参的共享漏斗用）：tenant + 可选 team。
/// 请求作用域内有效（audit_mw 挂载的 task_local）；作用域外（测试直调/后台任务
/// 等非请求栈形态）静默 no-op 不 panic。
pub fn set_audit_scope(tenant: Uuid, team: Option<Uuid>) {
    let _ = AUDIT_SCOPE_TASKLOCAL.try_with(|cell| cell.set_scope(tenant, team));
}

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

/// 审计作用域内部态：租户 + 可选团队（Option 对）。
type AuditScopeInner = std::sync::Arc<std::sync::Mutex<Option<(Uuid, Option<Uuid>)>>>;

/// 审计作用域单元格（spec §6.5）：中间件在请求扩展预插，提取器 / 会话上下文
/// 写入解析出的租户；中间件在处理器返回后读取。平台/认证域操作（无租户解析面）
/// 兜底 `Uuid::nil()`（QA 格③ P2-C 收口——见 audit_mw 内注释）。
#[derive(Clone)]
pub struct AuditScopeCell(AuditScopeInner);

impl AuditScopeCell {
    pub fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(None)))
    }

    /// 提取器写入面：租户 + 可选团队（TeamCtx 携出 team_id；租户级路由无团队
    /// 解析面为 None——E 件归属标注 ② 审计行 teamId 源头）。
    pub fn set_scope(&self, tenant: Uuid, team: Option<Uuid>) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some((tenant, team));
        }
    }

    pub fn set_tenant(&self, tenant: Uuid) {
        self.set_scope(tenant, None);
    }

    /// (租户, 团队) 快照（中间件返回后读取）。
    pub fn scope(&self) -> Option<(Uuid, Option<Uuid>)> {
        self.0.lock().ok().and_then(|g| *g)
    }

    pub fn tenant(&self) -> Option<Uuid> {
        self.scope().map(|(t, _)| t)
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
    // 预插审计作用域单元格（提取器写入面——Task 4.3）；同一单元格挂 task_local
    // 作用域贯穿 handler 栈（返工对照发现 #9：load_session_ctx 等 parts-less
    // 漏斗的写入面，见模块注释）
    let scope_cell = AuditScopeCell::new();
    req.extensions_mut().insert(scope_cell.clone());
    let resp = AUDIT_SCOPE_TASKLOCAL
        .scope(scope_cell.clone(), next.run(req))
        .await;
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
        // 作用域快照先于 spawn 读取（task_local 不随 tokio::spawn 传播）；
        // 租户/团队取请求作用域单元格（提取器/共享漏斗写入面）；平台/认证域
        // → Uuid::nil()（spec §6.5，见上）；团队仅 TeamCtx 路由携带（E 件 ②）
        let (tenant_id, team_id) = scope_cell
            .scope()
            .map(|(t, team)| (Some(t), team))
            .unwrap_or_else(|| {
                (
                    (path.starts_with("/api/platform/") || path.starts_with("/api/auth/"))
                        .then_some(Uuid::nil()),
                    None,
                )
            });
        tokio::spawn(async move {
            let user_id = resolve_user_id(&state, principal.as_deref()).await;
            let entry = crate::audit::AuditEntry {
                tenant_id,
                team_id,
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
