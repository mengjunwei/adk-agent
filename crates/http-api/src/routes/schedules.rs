//! scheduler 管理端点（二期 P2 触发层）：/api/schedules 四端点映射
//! `ScheduleStore` trait（upsert/get/list/set_paused/delete——零自建 SQL）。
//! 权限：scheduler:manage 门控（perms.rs 常量 + bootstrap 播种）。
//! store 缺席（cfg.scheduler.enabled=false）→ 统一"未启用"错误响应。
use axum::extract::{Path, State};
use axum::response::Response;
use chrono::Utc;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use uuid::Uuid;

use crate::context::TenantCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::AppState;

/// ScheduleStore 的 Err（adk_core::AdkError）→ AppError::Upstream（与 pump 唯一信封出口同源形态）。
fn adk_upstream(e: adk_core::AdkError) -> util::AppError {
    util::AppError::Upstream(format!("{} {}", e.code, e.message))
}

const SCHED_NOT_ENABLED: &str = "scheduler 未启用（config.scheduler.enabled）";

/// 触发 run 的 target 记录值（board_dispatch::CONSUME_TARGET 同款契约：Runner
/// 单 agent 不按 target 路由——仅记录字段，观测/审计面用）。ScheduleBody 不暴露
/// agent target 字段：管理面不路由 agent，会话模型经绑定会话既有模型链解析。
pub const SCHEDULE_TARGET: &str = "schedule-fire";

fn not_enabled() -> Response {
    error_response(
        util::AppError::Invalid(SCHED_NOT_ENABLED.into()),
        &new_trace_id(),
    )
}

/// 目标会话行 → 归属团队（schedule 行自身无 team 列——adk_core::Schedule 存储
/// 无归属面；teamId 经 targetSession join sessions.team_id 派生。会话行缺席
/// （幽灵 target/已删会话）→ None，前端按「无归属」展示）。
async fn session_team(state: &AppState, session_id: Option<&str>) -> Option<Uuid> {
    let id = session_id.and_then(|s| Uuid::parse_str(s).ok())?;
    db_entities::sessions::Entity::find_by_id(id)
        .one(state.db.conn())
        .await
        .ok()
        .flatten()
        .map(|s| s.team_id)
}

/// 批量版（列表行）：session id 集 → id→team_id 映射（一次查询，避免逐行 N+1）。
async fn session_team_map(
    state: &AppState,
    rows: &[adk_core::Schedule],
) -> std::collections::HashMap<Uuid, Uuid> {
    let ids: Vec<Uuid> = rows
        .iter()
        .filter_map(|s| {
            s.run
                .session_id
                .as_deref()
                .and_then(|v| Uuid::parse_str(v).ok())
        })
        .collect();
    if ids.is_empty() {
        return std::collections::HashMap::new();
    }
    db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::Id.is_in(ids))
        .all(state.db.conn())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.id, s.team_id))
        .collect()
}

/// Schedule → JSON（spec 展开 + 派生字段，前端卡片直用）。teamId = 目标会话
/// 归属团队（E 件归属标注 ①：定时任务行内归宿展示；行自身无团队列，join 面见
/// [`session_team`]）。
fn schedule_json(s: &adk_core::Schedule, team_id: Option<Uuid>) -> serde_json::Value {
    let spec = match &s.spec {
        adk_core::ScheduleSpec::Cron { expr, timezone } => serde_json::json!({
            "kind": "cron", "expr": expr, "timezone": timezone,
        }),
        adk_core::ScheduleSpec::At(at) => serde_json::json!({
            "kind": "at", "at": at.to_rfc3339(),
        }),
        adk_core::ScheduleSpec::Every(d) => serde_json::json!({
            "kind": "every", "period_secs": d.as_secs(),
        }),
        other => serde_json::json!({ "kind": format!("{other:?}") }),
    };
    let missed = match &s.missed {
        adk_core::MissedFirePolicy::Skip => serde_json::json!("skip"),
        adk_core::MissedFirePolicy::FireOnce => serde_json::json!("fire_once"),
        adk_core::MissedFirePolicy::CatchUp(n) => serde_json::json!({ "catch_up": n }),
        other => serde_json::json!(format!("{other:?}")),
    };
    serde_json::json!({
        "id": s.id,
        "spec": spec,
        // camelCase 对齐 wire 全域约定（"nextFireAt 回显恒空"真相：响应面 snake_case
        // 与前端/wire camel 期望失配——值一直都在，字段名不对；管理面当前前端零消费，
        // 统一无破坏）
        "missedPolicy": missed,
        "paused": s.paused,
        "nextFireAt": s.next_fire_at.map(|t| t.to_rfc3339()),
        "revision": s.revision,
        "targetSession": s.run.session_id.as_deref().unwrap_or_default(),
        "teamId": team_id.map(|v| v.to_string()),
        "text": s.run.input.get("text").cloned().unwrap_or_default(),
    })
}

pub async fn list(State(state): State<AppState>, ctx: TenantCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SCHEDULER_MANAGE) {
        return resp;
    }
    let Some(store) = state.schedules.clone() else {
        return not_enabled();
    };
    match store.list().await {
        Ok(rows) => {
            let teams = session_team_map(&state, &rows).await;
            ok_json(
                rows.iter()
                    .map(|s| {
                        let team = s
                            .run
                            .session_id
                            .as_deref()
                            .and_then(|v| Uuid::parse_str(v).ok())
                            .and_then(|id| teams.get(&id).copied());
                        schedule_json(s, team)
                    })
                    .collect::<Vec<_>>(),
            )
        }
        Err(e) => error_response(adk_upstream(e), &new_trace_id()),
    }
}

pub async fn get_one(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, id)): Path<(Uuid, String)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SCHEDULER_MANAGE) {
        return resp;
    }
    let Some(store) = state.schedules.clone() else {
        return not_enabled();
    };
    match store.get(&id).await {
        Ok(Some(s)) => {
            let team = session_team(&state, s.run.session_id.as_deref()).await;
            ok_json(schedule_json(&s, team))
        }
        Ok(None) => error_response(
            util::AppError::Upstream(format!("schedule 不存在：{id}")),
            &new_trace_id(),
        ),
        Err(e) => error_response(adk_upstream(e), &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleBody {
    /// schedule id（省略时服务端生成 uuid）
    pub id: Option<String>,
    pub spec: serde_json::Value,
    /// 目标会话 id（触发时在该会话上下文 enqueue run；归属=操作者校验）
    pub target_session_id: String,
    /// 触发时注入 user turn 的文本
    pub text: String,
    /// "skip" | "fire_once" | {"catch_up": n}（省略 = skip）
    pub missed_policy: Option<serde_json::Value>,
    pub paused: Option<bool>,
}

/// body → adk Schedule（spec 三态解析 + missed 策略解析；非法即 Invalid）。
fn parse_body(body: &ScheduleBody) -> Result<adk_core::Schedule, String> {
    let spec = match body.spec.get("kind").and_then(|k| k.as_str()) {
        Some("cron") => adk_core::ScheduleSpec::Cron {
            expr: body
                .spec
                .get("expr")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .into(),
            timezone: body
                .spec
                .get("timezone")
                .and_then(|v| v.as_str())
                .unwrap_or("UTC")
                .into(),
        },
        Some("every") => adk_core::ScheduleSpec::Every(std::time::Duration::from_secs(
            body.spec
                .get("period_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        )),
        Some("at") => adk_core::ScheduleSpec::At(
            body.spec
                .get("at")
                .and_then(|v| v.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&chrono::Utc))
                .unwrap_or_else(Utc::now),
        ),
        other => {
            return Err(format!("spec.kind 非法：{other:?}（支持 cron/every/at）"));
        }
    };
    let missed = match body.missed_policy.as_ref() {
        Some(v) if v.get("catch_up").is_some() => adk_core::MissedFirePolicy::CatchUp(
            v.get("catch_up").and_then(|n| n.as_u64()).unwrap_or(1) as u32,
        ),
        Some(v) if v.as_str() == Some("fire_once") => adk_core::MissedFirePolicy::FireOnce,
        _ => adk_core::MissedFirePolicy::Skip,
    };
    let id = body
        .id
        .clone()
        .unwrap_or_else(|| Uuid::now_v7().to_string());
    let paused = body.paused.unwrap_or(false);
    let run = adk_core::run_store::NewRun::new(
        // 队列名由服务端统一（SchedulerSection.queue 对齐 "tasks"——管理面不暴露）
        "tasks",
        // app_name/user_id 在 upsert 前由调用方覆盖目标会话归属（见下）
        String::new(),
        String::new(),
        // target 位 = agent 记录值（SCHEDULE_TARGET，非会话 id）；无人值守消费
        // 前提是 session 绑定（下方 with_session_id）——goal worker execute_run ①
        // 对无绑定 run 直接 reject（finish Failed）
        SCHEDULE_TARGET,
        serde_json::json!({ "text": body.text, "source": "scheduler" }),
    )
    .with_session_id(body.target_session_id.clone());
    let mut schedule = adk_core::Schedule::new(id, spec, run, missed);
    schedule.paused = paused;
    // 初始 next_fire_at（流程测试 #6 真根因）：驱动 due 查询按 next_fire_at 过滤，
    // 创建链不落初始值（恒 NULL）则行永不进 due 集——schedules 建得进、永不触发。
    // 初始期定式 = `spec.next_after(now)`（框架文档钦定：新 schedule 首个 fire 期；
    // At 即时刻本身/未来时刻，cron/every 为 now 后首期）。None = 无后续发生（即刻
    // 终态，等价手动暂停——不因算期失败拒绝创建）
    schedule.next_fire_at = schedule.spec.next_after(chrono::Utc::now()).unwrap_or(None);
    Ok(schedule)
}

pub async fn upsert(
    State(state): State<AppState>,
    ctx: TenantCtx,
    body: Option<axum::Json<ScheduleBody>>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SCHEDULER_MANAGE) {
        return resp;
    }
    let Some(store) = state.schedules.clone() else {
        return not_enabled();
    };
    let Some(axum::Json(body)) = body else {
        return error_response(
            util::AppError::Invalid("请求体缺失".into()),
            &new_trace_id(),
        );
    };
    let schedule = match parse_body(&body) {
        Ok(s) => s,
        Err(msg) => return error_response(util::AppError::Invalid(msg), &new_trace_id()),
    };
    // 归属覆盖：app_name/user_id 以操作者为准（管理面操作即代表租户管理该会话）
    let mut owned = schedule;
    owned.run.app_name = ctx.tenant_id.to_string();
    owned.run.user_id = ctx.principal.user_id.to_string();
    match store.upsert(owned).await {
        Ok(s) => {
            let team = session_team(&state, s.run.session_id.as_deref()).await;
            ok_json(schedule_json(&s, team))
        }
        Err(e) => error_response(
            // 类别失真修正（可观测性批评审 I1）：存储内部错曾被 Invalid 包装成
            // 400 返回——改 Database（500 类，用户面脱敏、日志带细节）+code 对齐
            util::AppError::Database(format!("schedule 保存失败：{} {}", e.code, e.message)),
            &new_trace_id(),
        ),
    }
}

/// PATCH 挂起/恢复（set_paused 语义：revision 仅在变化时移动）。
pub async fn set_paused(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, id)): Path<(Uuid, String)>,
    body: axum::Json<PausedBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SCHEDULER_MANAGE) {
        return resp;
    }
    let Some(store) = state.schedules.clone() else {
        return not_enabled();
    };
    match store.set_paused(&id, body.paused).await {
        Ok(s) => {
            let team = session_team(&state, s.run.session_id.as_deref()).await;
            ok_json(schedule_json(&s, team))
        }
        Err(e) => error_response(adk_upstream(e), &new_trace_id()),
    }
}

#[derive(serde::Deserialize)]
pub struct PausedBody {
    pub paused: bool,
}

pub async fn delete(
    State(state): State<AppState>,
    ctx: TenantCtx,
    Path((_tenant_id, id)): Path<(Uuid, String)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SCHEDULER_MANAGE) {
        return resp;
    }
    let Some(store) = state.schedules.clone() else {
        return not_enabled();
    };
    match store.delete(&id).await {
        Ok(()) => ok_json(serde_json::json!({ "deleted": id })),
        Err(e) => error_response(adk_upstream(e), &new_trace_id()),
    }
}

/// 测试注入口（feature test-support 门控，仅测试期编译）：经 AppState 装配期
/// Arc 独占窗口直填 schedules 挂点——test_support 夹具恒 None 且不新增 state
/// setter（state.rs 归属装配面），注入窗口约束与 set_goal 同款（共享后调用
/// debug 断言失败）。
#[cfg(feature = "test-support")]
pub fn inject_schedule_store(
    state: &mut crate::state::AppState,
    store: std::sync::Arc<dyn adk_core::ScheduleStore>,
) {
    let exclusive = std::sync::Arc::get_mut(&mut state.inner);
    debug_assert!(
        exclusive.is_some(),
        "inject_schedule_store 需在 AppState 共享（clone/构建 router）前调用"
    );
    if let Some(i) = exclusive {
        i.schedules = Some(store);
    }
}
