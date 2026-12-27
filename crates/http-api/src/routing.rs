//! 集群执行面会话门（feature "cluster"；P4 起 307/sticky/`session_assignments` 写面
//! 已整体退役）。**所有 run/stream/steer/cancel/events 请求一律本机处理**——跨节点
//! 执行由共享队列（`adk_runs` claim 单赢家）+ 共享 bus 天然支撑（P1/P2 已实证），
//! 任意节点接入无 307、无 session affinity。中间件只剩三件事：
//! ① Bearer 鉴权前置（401）——匿名流量不得触达执行面 handler；
//! ② 会话行存在性（404）——与 solo SessionCtx 防探测同语义（存在性不可证即不存在）；
//! ③ 审计作用域直写（`set_audit_scope`）后直接 `next.run(req)` 放行。
//! `session_assignments` 表**停写保留**（历史行仍被 authn/authz 批删级联清理；
//! 只读保留供二进制级回滚，见蓝图 §5 P4）。
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use sea_orm::EntityTrait;
use uuid::Uuid;

/// 执行面会话门依赖（server-core 集群装配注入中间件）：鉴权与库连接。
pub struct ClusterSessionGate {
    /// 鉴权前置：与 handler `Auth` 提取器同源校验（verify_access），
    /// 401 文案同 error_map 统一信封。
    pub auth: Arc<auth::authn::AuthService>,
    /// 会话存在性前置：读 sessions 行，不存在 404。
    pub db: db_core::Database,
}

/// 从 `/api/sessions/{id}/(run|run/stream|steer|cancel|events)` 提取会话 id；其余
/// 路径返回 None（中间件放行）。拦截面只有会话执行面端点——会话本体读改
/// （GET/PATCH/DELETE /api/sessions/{id}）与未知子资源不判定。
pub fn extract_session_id(path: &str) -> Option<Uuid> {
    let rest = path.strip_prefix("/api/sessions/")?;
    let (id, action) = rest.split_once('/')?;
    if !matches!(action, "run" | "run/stream" | "steer" | "cancel" | "events") {
        return None;
    }
    Uuid::parse_str(id).ok()
}

/// 执行面会话门中间件（middleware::from_fn_with_state 适配）。仅拦截会话执行面
/// 路径（run/run/stream/steer/cancel/events，见 [`extract_session_id`]）；先过鉴权
/// 与存在性两道门，随后写审计作用域并**无条件放行本机处理**（无 307 分支——
/// P4 蓝绿灰度期的 `ClusterRouter::decide`/`decide_events`/`RoutingDecision::
/// RedirectTo` 已随 sticky 面整体退役，git 历史可溯）。
pub async fn sse_routing_mw(
    State(svc): State<Arc<ClusterSessionGate>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let Some(session_id) = extract_session_id(&path) else {
        return next.run(req).await;
    };
    // 前置门①：Bearer 鉴权——与 handler Auth 提取器同源同文案（统一信封 401）。
    let bearer = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split_once(' ')
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                .map(|(_, token)| token.to_string())
        });
    let verified = match bearer {
        Some(token) => svc.auth.verify_access(&token).await.is_ok(),
        None => false,
    };
    if !verified {
        return crate::error_map::error_response(
            util::AppError::Unauthenticated,
            &crate::error_map::new_trace_id(),
        );
    }
    // 前置门②：会话行存在性——不存在 404（与 solo SessionCtx 防探测同语义：
    // 不区分归属，行级消失即 404）。库读失败同 404 口径（存在性不可证即不存在）。
    let session_row = match db_entities::sessions::Entity::find_by_id(session_id)
        .one(svc.db.conn())
        .await
    {
        Ok(row) => row,
        Err(_) => {
            return crate::error_map::error_response(
                util::AppError::NotFound,
                &crate::error_map::new_trace_id(),
            );
        }
    };
    let Some(session_row) = session_row else {
        return crate::error_map::error_response(
            util::AppError::NotFound,
            &crate::error_map::new_trace_id(),
        );
    };
    // 审计作用域直写（返工对照 audit_mw 发现 #9 语义保留）：执行面请求在会话行
    // 在途即写（tenant + team），handler 早退/流中断不丢审计作用域。
    crate::middleware::audit_mw::set_audit_scope(session_row.tenant_id, Some(session_row.team_id));
    // P4：无任何路由判定——所有执行面请求本机处理（native 执行链跨节点天然可达）。
    next.run(req).await
}
