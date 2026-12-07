//! 子代理回读端点（subagent P3 Task 5）：launches+adk_runs 事实源的只读派生回读。
//!
//! - `GET /api/sessions/{session_id}/subagents` → `Vec<SubagentSnapshot>`；
//!   SubagentRecord 状态/result/budget 每请求经 `SubagentRecord::from_runs` 现算
//!   （无第二份可漂移状态——subagent 域存储裁定）；`subagent_snapshot` 映射函数
//!   单一源落本模块（server-core `BusSubagentSink` 同源消费——server-core 依赖
//!   http-api 方向合法，REST 回读与 SSE 推送两处映射不复制双写）。
//!
//! 鉴权照既有会话路由模板：`sessions::ensure_access`（属主本人/管理员/
//! session:manage_any/授权读；跨租户资源不可见 → 404 防探测既有口径）。
//! 子代理域未装配（`Inner.subagents = None`：SubagentSection.enabled=false 或
//! 装配降级）时端点兜底 404——能力缺席与资源缺席同形，不暴露内部装配状态。
use axum::extract::{Path, State};
use axum::response::Response;
use std::sync::Arc;
use uuid::Uuid;

use subagent::LaunchStore;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{AppState, Auth};

/// 子代理域运行时挂点（server-core 装配直填；测试经 `AppState::set_subagents` 注入）。
#[derive(Clone)]
pub struct SubagentRuntime {
    /// 五方法宿主（list 派生入口——scope 三元组过滤 + from_runs 现算）。
    pub host: Arc<dyn adk_core::SubagentHost>,
    /// launch 登记存储（快照映射的 notify_parent/parent_session_id 补源——
    /// SubagentRecord 无此二源）。
    pub launches: Arc<LaunchStore>,
}

/// GET：当前会话的全部子代理快照（登记序 created_at 升序——host.list 语义）。
pub async fn list_session_subagents(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(session_id): Path<Uuid>,
) -> Response {
    let Some(rt) = state.subagents.clone() else {
        return subagents_disabled_fallback();
    };
    if let Err(e) = crate::routes::sessions::ensure_access(&state, &p, session_id).await {
        return error_response(e, &new_trace_id());
    }
    // scope 三元组 = 调用者 adk 身份（identity_of 口径：app=租户 UUID 串/user/会话
    // ——host.list 按 launches 行归属四键过滤，异 scope 行一律不可见）
    let scope = adk_core::SubagentScope::new(
        p.tenant_id.to_string(),
        p.user_id.to_string(),
        session_id.to_string(),
    );
    let records = match rt.host.list(&scope).await {
        Ok(records) => records,
        Err(error) => {
            // adk 错误经 upstream 同款映射收敛（AppError 出口——Global Constraints）
            return error_response(
                util::AppError::Upstream(format!(
                    "subagent list 失败：{} {}",
                    error.code, error.message
                )),
                &new_trace_id(),
            );
        }
    };
    // 每 record 补 launch 行（notify_parent/parent_session_id 快照源）；行缺失/重建
    // 失败按单条跳过——登记先行是派生面不变式，缺失属内部一致性损坏，不 500 拖垮
    // 整列表
    let mut out = Vec::with_capacity(records.len());
    for record in &records {
        let row = rt.launches.get(&record.id).await.ok().flatten();
        let Some(row) = row else {
            tracing::warn!(subagent = %record.id, "launch 登记行缺失，回读单条跳过");
            continue;
        };
        let Ok(launch) = subagent::row_to_launch(&row) else {
            tracing::warn!(subagent = %record.id, "launch 行重建失败，回读单条跳过");
            continue;
        };
        out.push(subagent_snapshot(record, &launch));
    }
    ok_json(out)
}

/// `SubagentRecord`+launch → wire 快照映射（subagent P3 Task 4 落 server-core、
/// Task 5 移入本模块单一源——REST 回读与 BusSubagentSink 两消费方同源防漂移）；
/// result/error 经 board envelope clip 1024B——SSE/REST 不透原文；时间 RFC3339。
pub fn subagent_snapshot(
    record: &adk_core::SubagentRecord,
    launch: &adk_core::SubagentLaunch,
) -> wire::SubagentSnapshot {
    wire::SubagentSnapshot {
        id: record.id.clone(),
        name: record.name.clone(),
        agent: record.target.clone(),
        status: record.status.as_str().to_string(),
        // 启动方式透出（fork Task 4）："fresh" | "fork"——BusSubagentSink 与
        // REST GET 两消费方经本单一映射源自动生效
        mode: launch.mode.as_str().to_string(),
        session_id: record.session_id.clone(),
        parent_session_id: launch.parent.session_id.clone(),
        depth: record.depth,
        runs: record.runs,
        task: record.task.clone(),
        result_preview: record
            .result
            .as_ref()
            .map(|r| board::envelope::clip_preview(r)),
        error_preview: record
            .error
            .as_ref()
            .map(|e| board::envelope::clip_preview(e)),
        notify_parent: launch.notify_parent,
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
    }
}

/// 子代理域未装配兜底（Inner.subagents = None：enabled=false 或装配降级——404）。
fn subagents_disabled_fallback() -> Response {
    error_response(util::AppError::NotFound, &new_trace_id())
}
