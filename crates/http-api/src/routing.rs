//! 集群 SSE 路由判定中间件（feature "cluster"；设计 §3.1 会话路由 + §5.6 降级矩阵）。
//! 职责边界：
//! - 本节点会话 → 放行（Execute）；
//! - 远端会话且 bus 健康 → 放行（SSE handler 经 bus 订阅转发——计划 4 已实现，本计划不重复）；
//! - 远端会话且总线降级 → 307 临时重定向到执行节点 origin（前端 fetch 直连执行节点续流）。
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use cluster::SessionRouter;
use kv_redis::KvHealthProbe;

/// 路由判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingDecision {
    /// 放行（本节点执行，或远端但 bus 可用的转发路径）
    Execute,
    /// 总线降级：307 到执行节点地址（含 scheme 的 origin）
    RedirectTo(String),
}

/// 集群路由判定服务（server-core 集群装配注入中间件）。
/// self_node_uuid 是本节点 UUID（头部身份映射；与 SessionRouter 的 self_node_uuid 同源）。
pub struct ClusterRouter {
    pub router: Arc<SessionRouter>,
    pub self_node: String,
    pub self_node_uuid: Uuid,
    pub probe: Arc<KvHealthProbe>,
}

impl ClusterRouter {
    /// 会话路由判定（sticky assignment 由 SessionRouter.assign 兜底完成）。
    pub async fn decide(&self, session_id: Uuid) -> RoutingDecision {
        let node = self
            .router
            .assign(session_id)
            .await
            .unwrap_or(self.self_node_uuid);
        if node == self.self_node_uuid || self.probe.healthy() {
            RoutingDecision::Execute
        } else {
            let addr = self
                .router
                .live_addr(node)
                .await
                .unwrap_or(self.self_node.clone());
            RoutingDecision::RedirectTo(addr)
        }
    }
}

/// 从 `/api/sessions/{id}/...` 路径提取会话 id；其余路径返回 None（中间件放行）。
pub fn extract_session_id(path: &str) -> Option<Uuid> {
    let rest = path.strip_prefix("/api/sessions/")?;
    let id = rest.split('/').next()?;
    Uuid::parse_str(id).ok()
}

/// SSE 路由判定中间件（middleware::from_fn_with_state 适配）。
/// 仅拦截会话子资源路径（run/steer/cancel/events）；判定 Execute 一律放行。
pub async fn sse_routing_mw(
    State(svc): State<Arc<ClusterRouter>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    match extract_session_id(&path) {
        Some(session_id) => match svc.decide(session_id).await {
            RoutingDecision::Execute => next.run(req).await,
            RoutingDecision::RedirectTo(loc) => {
                (StatusCode::TEMPORARY_REDIRECT, [("Location", loc)]).into_response()
            }
        },
        None => next.run(req).await,
    }
}
