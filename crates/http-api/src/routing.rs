//! 集群 SSE 路由判定中间件（feature "cluster"；设计 §3.1 会话路由 + §5.6 降级矩阵）。
//! 职责边界（判定分面，M1/M2 修复后）：
//! - 执行面（run/run-status/run-stream/steer/cancel）：按会话 guard 持有者（真实
//!   执行节点）/sticky assignment 寻址，远端一律 307 到执行节点 origin——bus 健康
//!   不再放行远端本地执行（非执行节点本地寻址恒失灵，见 [`ClusterRouter::decide`]）；
//! - 事件面（GET /events）：transcript 共享库 + bus 订阅跨节点可服务——远端 sticky
//!   且 bus 健康 → 放行本地订阅转发；降级 → 307 到 sticky 节点（原 §5.6 语义保持）。
//!
//! 【鉴权与存在性前置（审查 M5 修复，owner 2026-12-20 裁定）】执行面拦截面在
//! decide()（assign 落行 + 租约获取）之前先做两道门：① Bearer 鉴权——未认证/令牌
//! 非法一律 401，session_assignments（无 FK、无 TTL 回收）与租约写面对匿名流量
//! 关闭；② 会话行存在性——不存在会话 404（与 solo SessionCtx 防探测同语义），
//! 杜绝已认证流量对任意 UUID 批量触发 assignment 行写入。
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sea_orm::EntityTrait;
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
    /// 鉴权前置服务（M5 修复）：与 handler `Auth` 提取器同源校验（verify_access），
    /// 401 文案同 error_map 统一信封。
    pub auth: Arc<authn::AuthService>,
    /// 会话存在性前置（M5 修复）：decide 前读 sessions 行，不存在 404。
    pub db: db_core::Database,
    /// 原生内核准入谓词（与 `AppState` 共享同一个 `NativeAdmissionGate` 实例）：
    /// native 会话在 `/run`/`run/stream`/`steer`/`cancel` 直接本机放行，不走 `decide`/307。
    pub native_gate: Option<Arc<dyn agent::native_kernel::NativeRoutePredicate>>,
}

impl ClusterRouter {
    /// 执行面判定（run/run-status/run-stream/steer/cancel；集群审查 M1/M2 修复）。
    ///
    /// 寻址事实源 = 会话 guard 持有者（真实执行节点）：run 进行中 owner=执行节点
    /// （600s 执行 guard），空闲 sticky 期 owner=最近指派节点。bus 健康与否不再作为
    /// 这些路径的远端放行依据——非执行节点本地寻址恒失灵（steer/cancel 4101/false
    /// 静默失败、run_status 读本地注册表误报无活跃、run_stream 空 EOF）。两段：
    /// ① holder=本节点 → Execute；holder=远端且地址可达 → 307 到执行节点；
    /// ② 无有效 holder（全集群无指派）→ sticky assign 仲裁：本节点 Execute，远端
    ///    一律 307（原「bus 健康 → 放行远端本地执行」即 M1 结构缺口，删除）。
    pub async fn decide(&self, session_id: Uuid) -> RoutingDecision {
        if let Ok(Some(holder)) = self.router.lease_holder(session_id).await {
            if holder == self.self_node_uuid {
                return RoutingDecision::Execute;
            }
            if let Some(addr) = self.router.live_addr(holder).await {
                if addr != self.self_node {
                    return RoutingDecision::RedirectTo(addr);
                }
                // holder 地址解析回本节点（异常视图/同址误配）：放行自处理防自环
                return RoutingDecision::Execute;
            }
            // holder 节点查无地址（失联/视图未收敛）：落回 sticky 面（接管面兜底）
        }
        let node = self
            .router
            .assign(session_id)
            .await
            .unwrap_or(self.self_node_uuid);
        if node == self.self_node_uuid {
            return RoutingDecision::Execute;
        }
        match self.router.live_addr(node).await {
            Some(addr) if addr != self.self_node => RoutingDecision::RedirectTo(addr),
            _ => RoutingDecision::Execute,
        }
    }

    /// 事件流判定（GET /events；既有 bus 转发设计保持，§5.6）：transcript 共享库 +
    /// bus 订阅跨节点可服务——远端 sticky 且 bus 健康 → 放行本地订阅转发；降级 →
    /// 307 到 sticky 节点。判定探针与健康探针共享标志（原 307 降级语义原样保留）。
    pub async fn decide_events(&self, session_id: Uuid) -> RoutingDecision {
        let node = self
            .router
            .assign(session_id)
            .await
            .unwrap_or(self.self_node_uuid);
        if node == self.self_node_uuid || self.probe.healthy() {
            return RoutingDecision::Execute;
        }
        // 硬要求⑧（Task 11）：目标地址查无（节点已离开 live 视图且 nodes 表无
        // 兜底行）时放行自处理，不回退 307 到本节点 origin——兜底值即本节点
        // 的 307 是自环（307 → 自己 → 再判定 → 再 307 死循环），必须防死循环
        match self.router.live_addr(node).await {
            Some(addr) if addr != self.self_node => RoutingDecision::RedirectTo(addr),
            _ => RoutingDecision::Execute,
        }
    }
}

/// 从 `/api/sessions/{id}/(run|run/stream|steer|cancel|events)` 提取会话 id；其余
/// 路径返回 None（中间件放行）。拦截面收窄（ledger Task 11 硬要求⑥）：只有会话执行
/// 面端点触发 assign 落行——会话本体读改（GET/PATCH/DELETE /api/sessions/{id}）与
/// 未知子资源不判定，未认证读不触发 assignment 行写入。run/stream 同入拦截面：其
/// 终态判定读本节点 RunRegistry——远端节点注册表恒空会把活跃 run 误判"无活跃"立即
/// EOF，必须随 run 同 307 到执行节点。
pub fn extract_session_id(path: &str) -> Option<Uuid> {
    let rest = path.strip_prefix("/api/sessions/")?;
    let (id, action) = rest.split_once('/')?;
    if !matches!(action, "run" | "run/stream" | "steer" | "cancel" | "events") {
        return None;
    }
    Uuid::parse_str(id).ok()
}

/// SSE 路由判定中间件（middleware::from_fn_with_state 适配）。
/// 仅拦截会话执行面路径（run/steer/cancel/events，见 [`extract_session_id`]）；
/// 判定 Execute 一律放行。拦截面内先过鉴权与存在性两道前置门（M5 修复）：
/// 未认证 401 / 会话不存在 404，二者都不触发 decide()（零 assignment 落行）。
pub async fn sse_routing_mw(
    State(svc): State<Arc<ClusterRouter>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let Some(session_id) = extract_session_id(&path) else {
        return next.run(req).await;
    };
    // 前置门①（M5）：Bearer 鉴权——与 handler Auth 提取器同源同文案（统一信封
    // 401）。判定与落行只对已认证流量开放：匿名批量写 assignment 行（无 FK 无
    // 回收）+ 匿名租约获取的放大面就此关闭。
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
    // 前置门②（M5）：会话行存在性——不存在 404（与 solo SessionCtx 防探测同
    // 语义：不区分归属，行级消失即 404）。已认证流量对任意 UUID 的 assignment
    // 行写入面就此关闭（先于 decide 的 assign 落行）。
    let session_row = match db_entities::sessions::Entity::find_by_id(session_id)
        .one(svc.db.conn())
        .await
    {
        Ok(row) => row,
        // 库读失败同 404 口径（防探测合并——存在性不可证即不存在）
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
    // 审计作用域直写（返工对照 audit_mw 发现 #9）：307 重定向窗 handler 不运行、
    // 单元格无人写入 → 重定向请求审计行缺失（L6「audit 含 307 行」判据不可达）。
    // 会话行在途即写（tenant + team）。
    crate::middleware::audit_mw::set_audit_scope(session_row.tenant_id, Some(session_row.team_id));
    // 判定分面（M1/M2）：/events 走 transcript 共享面（bus 健康时跨节点可服务，
    // 既有转发语义保持）；其余执行面（run/run-status/run-stream/steer/cancel）
    // 按 guard 持有者/sticky 寻址——bus 健康不再放行远端本地执行。
    if !path.ends_with("/events")
        && let Some(gate) = &svc.native_gate
        && gate.use_native(session_id).await
    {
        return next.run(req).await;
    }
    let decision = if path.ends_with("/events") {
        svc.decide_events(session_id).await
    } else {
        svc.decide(session_id).await
    };
    match decision {
        RoutingDecision::Execute => next.run(req).await,
        RoutingDecision::RedirectTo(loc) => {
            // 硬要求⑦（Task 11）：Location 必须含原路径（307 语义 = 客户端以
            // 同方法同 body 重放 Location）——仅 origin 会让 POST run 落到对端
            // 根路径（404）。携带 query（events 的游标/since 参数必须保留）
            let target = match req.uri().query() {
                Some(q) => format!("{loc}{path}?{q}"),
                None => format!("{loc}{path}"),
            };
            (StatusCode::TEMPORARY_REDIRECT, [("Location", target)]).into_response()
        }
    }
}
