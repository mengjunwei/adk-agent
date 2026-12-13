//! goal 端点（Task 9）：goals 表唯一事实源的创建、只读回读与恢复操作。
//!
//! - `POST /api/sessions/{session_id}/goal`（body：objective 必填 / tokenBudget
//!   可选）→ `GoalLifecycle::start_goal` 建目标并启动首轮无人值守轮（真机流程
//!   测试发现 #5：原版只有 GET/PATCH——start_goal 全套机制在但无生产入口，
//!   goal 无法创建即无人值守域不可用，本端点补齐创建面）；
//! - `GET /api/sessions/{session_id}/goal` → `GoalSnapshot`；无 goal 时以空信封
//!   data 承载"未设置"语义（goals 表是唯一事实源，前端重进经 GET 回读——goal
//!   事件不落 session_events，SSE `GoalUpdated` 只是实时推送）；
//! - `PATCH /api/sessions/{session_id}/goal`（body：objective/status/tokenBudget/
//!   expectedGoalId 可选）→ 字段更新走 `GoalStore::update`（CASE ① 状态机：complete
//!   冻结 / budget_limited 不被降级覆盖 / 预算回落）；status 请求 active 且此前非
//!   active → `GoalLifecycle::resume_goal` 触发续跑（前端恢复按钮后端——解除暂停并
//!   enqueue 下一轮；active 死链经同入口补 enqueue，Task 9 force 语义）。
//!
//! 鉴权照既有会话路由模板：`sessions::ensure_access`（属主本人/管理员/
//! session:manage_any/授权读；跨租户资源不可见 → 404 防探测既有口径）。
//! goal 未装配（`Inner.goal = None`：GoalSection.enabled=false 或装配降级）时
//! 端点兜底 404——能力缺席与资源缺席同形，不暴露内部装配状态。
use axum::extract::{Path, State};
use axum::response::Response;
use std::sync::Arc;
use uuid::Uuid;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{AppState, Auth};

/// goal 域运行时挂点（server-core 装配直填；测试经 `AppState::set_goal` 注入）。
#[derive(Clone)]
pub struct GoalRuntime {
    /// goals 表读写门面（GET 回读 / PATCH 字段更新）。
    pub store: Arc<goal::GoalStore>,
    /// 生命周期编排（PATCH 恢复的续跑 enqueue 入口；与 worker 从同一
    /// GoalSection 构造——server-core 装配段防漂移，Task 8 备查③）。
    pub lifecycle: Arc<goal::GoalLifecycle>,
}

/// PATCH 请求体（camelCase，与 wire DTO 命名口径一致）。
/// `objective`/`token_budget` 为 None 保留原值（GoalStore.update 语义；预算
/// 不提供清除入口）；`status` 走 GoalStatus.parse（非法值 400）；`expected_goal_id`
/// 非空做 CAS（防并发误改）。
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct GoalPatch {
    pub objective: Option<String>,
    pub status: Option<String>,
    pub token_budget: Option<i64>,
    pub expected_goal_id: Option<String>,
}

/// POST body：objective 必填（域层 4096 上限由 lifecycle/store 校验），tokenBudget 可选。
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct GoalCreate {
    pub objective: String,
    pub token_budget: Option<i64>,
}

/// POST：建目标并启动首轮无人值守轮（`GoalLifecycle::start_goal`）。
pub async fn create_goal(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(session_id): Path<Uuid>,
    axum::Json(body): axum::Json<GoalCreate>,
) -> Response {
    let Some(goal_rt) = state.goal.clone() else {
        return goal_disabled_fallback();
    };
    let sctx = match crate::context::load_session_ctx(&state, &p, session_id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_write() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    if body.objective.trim().is_empty() {
        return error_response(
            util::AppError::Invalid("objective 必填".into()),
            &new_trace_id(),
        );
    }
    match goal_rt
        .lifecycle
        .start_goal(
            sctx.tenant_id,
            &p.user_id.to_string(),
            session_id,
            &body.objective,
            body.token_budget,
        )
        .await
    {
        Ok(snap) => ok_json(snap),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// GET：当前会话的 goal 快照回读。
pub async fn get_goal(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(session_id): Path<Uuid>,
) -> Response {
    let Some(goal_rt) = state.goal.clone() else {
        return goal_disabled_fallback();
    };
    let sctx = match crate::context::load_session_ctx(&state, &p, session_id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_read() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    match goal_rt
        .store
        .get_for_session(sctx.tenant_id, session_id)
        .await
    {
        Ok(Some(snap)) => ok_json(snap),
        // 无 goal：404 语义以空信封承载（前端判空即"未设置目标"）
        Ok(None) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// PATCH：字段更新或恢复续跑（status=active 且此前非 active → resume_goal）。
pub async fn patch_goal(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(session_id): Path<Uuid>,
    axum::Json(body): axum::Json<GoalPatch>,
) -> Response {
    let Some(goal_rt) = state.goal.clone() else {
        return goal_disabled_fallback();
    };
    let sctx = match crate::context::load_session_ctx(&state, &p, session_id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_write() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    // 状态解析先行（非法值 400，不触库）
    let req_status = match body.status.as_deref() {
        None => None,
        Some(s) => match goal::GoalStatus::parse(s) {
            Some(st) => Some(st),
            None => {
                return error_response(
                    util::AppError::Invalid(format!(
                        "goal status 非法：{s}（合法值 active/paused/blocked/budget_limited）"
                    )),
                    &new_trace_id(),
                );
            }
        },
    };
    // 定位当前行（单会话单 goal；归属性已在 ensure_access 校验，行不存在按
    // 不可见处理——与 GET 的 None 空信封不同，PATCH 是操作，目标缺失报 404）
    let current = match goal_rt
        .store
        .get_for_session(sctx.tenant_id, session_id)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => {
            tracing::warn!(error = %e, "goal 定位失败");
            return error_response(e, &new_trace_id());
        }
    };
    let goal_uid = match Uuid::parse_str(&current.goal_id) {
        Ok(id) => id,
        Err(e) => {
            return error_response(
                util::AppError::Database(format!("goal 行 goal_id 非法 UUID：{e}")),
                &new_trace_id(),
            );
        }
    };
    // 恢复分派：请求 active 一律走 resume_goal——其 active+在途分支幂等原样返回，
    // 使 active 死链（续跑入队失败的残局）单步恢复可达（Task 7 审查登记项）
    if req_status == Some(goal::GoalStatus::Active) {
        return match goal_rt.lifecycle.resume_goal(goal_uid).await {
            Ok(Some(snap)) => ok_json(snap),
            Ok(None) => error_response(util::AppError::NotFound, &new_trace_id()),
            Err(e) => error_response(e, &new_trace_id()),
        };
    }
    // 常规字段更新（CASE ① 状态机承载全部语义）
    match goal_rt
        .store
        .update(
            goal_uid,
            body.objective.as_deref(),
            req_status,
            body.token_budget,
            body.expected_goal_id.as_deref(),
        )
        .await
    {
        Ok(Some(snap)) => ok_json(snap),
        // None = 行已被并发覆盖/CAS 不命中（complete 冻结返回原快照非 None）
        Ok(None) => error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// goal 未装配兜底（Inner.goal = None：enabled=false 或装配降级——404）。
fn goal_disabled_fallback() -> Response {
    error_response(util::AppError::NotFound, &new_trace_id())
}

/// DELETE（后端联动批 3，GoalBar 清除按钮后端）：清除目标 = 行删除（含 complete
/// 终态——显式销毁动作不受 CASE ① 冻结约束）+ 在途轮取消（`GoalLifecycle::
/// clear_goal`：Running 心跳感知取消 / Queued claim 短路 / Waiting 停靠不再恢复
/// ——目标与产出的清理语义）。返回被删快照；无 goal 幂等 200 空对象（重复清除
/// 与"未设置"同为已清除语义，不 404 防探测无意义面——归属已在 ensure_access
/// 收口，前端以回包判空收敛卡面）。回包后前端本地归零（goal_loaded null）——
/// goal 事件不落 session_events，删除无快照可推 SSE（BusGoalSink 停推语义）。
pub async fn delete_goal(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(session_id): Path<Uuid>,
) -> Response {
    let Some(goal_rt) = state.goal.clone() else {
        return goal_disabled_fallback();
    };
    let sctx = match crate::context::load_session_ctx(&state, &p, session_id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_write() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    match goal_rt
        .lifecycle
        .clear_goal(sctx.tenant_id, session_id)
        .await
    {
        Ok(Some(snap)) => ok_json(snap),
        Ok(None) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
