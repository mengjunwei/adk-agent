//! Run 登记：单会话单活跃 run（§4.1 运行行）。
//! 契约 A：steer/cancel/approve 由 agent::AgentService 以 (tenant_id, owner_user_id, session_id)
//! 寻址，审批/ask 回填由 approval::ApprovalGateImpl 承接（Task 9）——注册表只承担
//! "单活跃"簿记与关停窗口的取消广播。
//! 审查 I-2：原 assert_idle + register 两步分离存在 TOCTOU（并发双 run 双双通过
//! 空闲检查），合并为单锁 check-and-insert 的 register_or_fail 原子完成。
use std::collections::HashMap;
use std::sync::Mutex;
use util::{AppError, AppResult};
use uuid::Uuid;

pub struct ActiveRun {
    pub run_id: Uuid,
    pub session_id: Uuid,
}

/// 簿记双表：run_id -> 活跃 run；session_id -> run_id（单活跃约束）。
/// 单锁保护（原子性来源）。
#[derive(Default)]
struct Books {
    runs: HashMap<Uuid, ActiveRun>,
    by_session: HashMap<Uuid, Uuid>,
}

#[derive(Default)]
pub struct RunRegistry {
    books: Mutex<Books>,
}

impl RunRegistry {
    /// 原子登记（审查 I-2）：同持锁 check-and-insert；会话已有活跃 run → Conflict。
    pub fn register_or_fail(&self, session_id: Uuid, run_id: Uuid) -> AppResult<()> {
        let mut b = self
            .books
            .lock()
            .map_err(|_| AppError::Internal("run 注册表锁中毒".into()))?;
        if b.by_session.contains_key(&session_id) {
            return Err(AppError::Conflict("会话已有进行中的 run".into()));
        }
        b.by_session.insert(session_id, run_id);
        b.runs.insert(run_id, ActiveRun { run_id, session_id });
        Ok(())
    }

    /// 收尾摘除（幂等；仅当会话仍指向该 run 时清理映射）。
    pub fn remove(&self, run_id: Uuid) {
        let Ok(mut b) = self.books.lock() else { return };
        if let Some(run) = b.runs.remove(&run_id)
            && b.by_session.get(&run.session_id).copied() == Some(run_id)
        {
            b.by_session.remove(&run.session_id);
        }
    }

    /// 关停窗口：取全部活跃会话（调用方逐一经 AgentService::cancel 发取消，§5.2 第 1 步）。
    /// by_session 键即 session_id——旧实现 values() 返回的是 run_id，与关停按会话
    /// 寻址（契约 A）不符，新测试暴露后顺带修正。
    pub fn active_sessions(&self) -> Vec<Uuid> {
        self.books
            .lock()
            .map(|b| b.by_session.keys().copied().collect())
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.books.lock().map(|b| b.runs.is_empty()).unwrap_or(true)
    }
}

// ---------------------------------------------------------------------------
// 端点组 A（Task 11）：run SSE / steer / cancel / 审批回填 / ask 回答回填
// ---------------------------------------------------------------------------

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::sse::{Event as SseFrame, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use futures::stream::Stream;
use tokio_stream::wrappers::ReceiverStream;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::AppState;
use crate::state::Auth;

use super::sessions::ensure_access;

/// run SSE：归属校验 → bus 订阅 → 原子登记单活跃 → 契约 A run 后台执行 → 帧流下发。
pub async fn run(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<wire::dto::RunRequest>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let Some(agent) = available_agent(&state) else {
        return error_response(
            util::AppError::Invalid("本节点未装配 agent 能力".into()),
            &new_trace_id(),
        );
    };
    // 附件装配放登记之前：失败返回错误不占"单活跃"坑位
    let attachments = match load_attachments(&state, &p, body.attachments).await {
        Ok(a) => a,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // SSE 统一经 bus 订阅回流（订阅先于 run 启动，事件零丢失；单节点 memory pubsub
    // 即时、跨节点同一代码路径，§3.1 sticky 转发）
    let bus_rx = match state.bus.subscribe_session(id).await {
        Ok(rx) => rx,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // 契约 B：RunInput 直收 Vec<wire::dto::RunMessage>（无转换层）；wire RunRequest 未
    // 携带 thinking（V1 不透传，恒 false）；run_id 同时作注册表簿记键与 SSE 终态清理键。
    let run_id = Uuid::now_v7();
    let input = agent::RunInput {
        run_id: run_id.to_string(),
        trace_id: new_trace_id(),
        messages: body.messages,
        attachments,
        model_override: body
            .model_override
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok()),
        thinking: false,
    };
    // 单会话单活跃 run（§4.1 运行行）：原子登记，冲突落 4002 → HTTP 409
    if let Err(e) = state.runs.register_or_fail(id, run_id) {
        return error_response(e, &new_trace_id());
    }
    // 契约 A：AgentService::run(tenant_id, owner_user_id, session_id, RunInput,
    // &mut dyn EventSink)——事件（含落库）全部经 BusSink 下发；审批经
    // tools::AdkConfirmationBridge 登记 pending 并等待 REST approve 回填。
    let mut sink = BusSink {
        bus: state.bus.clone(),
        session_id: id,
    };
    let run_agent = agent;
    let spawn_state = state.clone();
    tokio::spawn(async move {
        if let Err(e) = run_agent
            .run(p.tenant_id, p.user_id, id, input, &mut sink)
            .await
        {
            tracing::warn!(error = %e, "run 执行失败");
        }
        // 兜底摘除（SSE 客户端提前断连时，流侧终态清理不可达）；remove 幂等
        spawn_state.runs.remove(run_id);
    });
    let stream = async_stream_sse(&state, run_id, bus_rx);
    let mut resp = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response();
    resp.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-cache"),
    );
    resp
}

/// agent 挂点：agent 恒开，None = 本节点未装配（测试最小态），handler 落幂等/明确错误。
fn available_agent(state: &AppState) -> Option<Arc<agent::AgentService>> {
    state.agent.clone()
}

/// EventSink 实现（契约 A）：内核事件 → bus topic（SSE 消费者全部从 bus 收；
/// 单节点 memory pubsub 即时、跨节点同一代码路径，§3.1 sticky 转发）。
struct BusSink {
    bus: bus::EventBus,
    session_id: Uuid,
}

#[async_trait::async_trait]
impl agent::EventSink for BusSink {
    async fn send(&mut self, ev: wire::SseEvent) -> util::AppResult<()> {
        self.bus.publish_session_event(self.session_id, ev).await
    }
}

/// bus 接收器 → SSE 帧流。终态事件（RunFinished/RunError/RunInterrupted）下发后主动
/// 关流并清理注册表——bus 订阅通道常开（broadcast 语义），不主动关流消费端将永不
/// EOF；终态帧本身仍下发（桥接任务 break 前完成 send）。事件名取 serde tag="type"
/// （定稿 SseEvent 变体名即帧名，如 "text_delta"）。
fn async_stream_sse(
    state: &AppState,
    run_id: Uuid,
    rx: tokio::sync::mpsc::Receiver<wire::SseEvent>,
) -> impl Stream<Item = Result<SseFrame, Infallible>> + Send + 'static {
    let (tx, out_rx) = tokio::sync::mpsc::channel::<wire::SseEvent>(64);
    let bridge_state = state.clone();
    tokio::spawn(async move {
        let mut rx = rx;
        while let Some(ev) = rx.recv().await {
            let terminal = matches!(
                ev,
                wire::SseEvent::RunFinished { .. }
                    | wire::SseEvent::RunError { .. }
                    | wire::SseEvent::RunInterrupted { .. }
            );
            if terminal {
                bridge_state.runs.remove(run_id);
            }
            if tx.send(ev).await.is_err() {
                break; // SSE 客户端断连（响应体提前 drop）
            }
            if terminal {
                break; // 终态帧已下发，关流收尾
            }
        }
    });
    ReceiverStream::new(out_rx).map(|ev| {
        let value = serde_json::to_value(&ev).unwrap_or_default();
        let name = value["type"].as_str().unwrap_or("message").to_string();
        Ok::<_, Infallible>(SseFrame::default().event(name).data(value.to_string()))
    })
}

/// wire RunRequest.attachments（UploadAck.id 列表）→ 契约 B 的 AttachmentInput：
/// 按 attachments 行取 mime、经 artifact 服务读回字节。
async fn load_attachments(
    state: &AppState,
    p: &authn::AuthPrincipal,
    ids: Vec<String>,
) -> util::AppResult<Vec<attachments::AttachmentInput>> {
    let Some(artifacts) = state.artifacts.clone() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Ok(attachment_id) = Uuid::parse_str(&id) else {
            continue;
        };
        let (bytes, mime) = artifacts
            .read(p.tenant_id, p.user_id, p.is_admin, attachment_id)
            .await?;
        out.push(attachments::AttachmentInput {
            id: attachment_id,
            // attachments 表无 filename 列，V1 置空（登记 deviations）
            filename: String::new(),
            mime_type: mime,
            bytes,
        });
    }
    Ok(out)
}

pub async fn steer(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<wire::dto::SteerRequest>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let Some(agent) = available_agent(&state) else {
        // 无 agent 能力即无活跃 run（幂等语义优先于能力报错，与 approve 同款）
        return run_not_active_receipt("会话无活跃 run");
    };
    // 契约 A：steer(tenant_id, owner_user_id, session_id, text) -> AppResult<String>
    //（返回 steer_id）；wire::dto::SteerRequest 载荷字段为 content
    match agent.steer(p.tenant_id, p.user_id, id, body.content).await {
        Ok(steer_id) => ok_json(serde_json::json!({ "steerId": steer_id })),
        Err(e) => run_not_active_or_error(e),
    }
}

pub async fn cancel(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let Some(agent) = available_agent(&state) else {
        return run_not_active_receipt("会话无活跃 run");
    };
    // 契约 A：cancel 返回 bool（false = 无活跃 run）
    match agent.cancel(p.tenant_id, p.user_id, id).await {
        Ok(fired) => ok_json(serde_json::json!({ "canceled": fired })),
        Err(e) => run_not_active_or_error(e),
    }
}

/// 无活跃 run（契约 A 错误语义 4101）→ HTTP 200 + code 4101 幂等回执，其余经 error_response。
fn run_not_active_or_error(e: util::AppError) -> Response {
    let env = util::ErrorEnvelope::from(&e);
    if env.code == util::ErrorCode::RUN_NOT_ACTIVE {
        return run_not_active_receipt(&env.message);
    }
    error_response(e, &new_trace_id())
}

/// 200 + 4101 幂等回执信封（无 agent 能力 / 等待项已消失的统一丢弃语义，§4.1 竞态处理）。
/// 信封形态为顶层 ErrorEnvelope（不经成功 Envelope 包装——回执的 code 即 4101）。
fn run_not_active_receipt(message: &str) -> Response {
    let env = util::ErrorEnvelope {
        code: util::ErrorCode::RUN_NOT_ACTIVE,
        message: message.to_string(),
        detail: None,
        trace_id: new_trace_id(),
    };
    (
        axum::http::StatusCode::OK,
        [("cache-control", "no-store")],
        axum::Json(env),
    )
        .into_response()
}

/// 审批反向 REST：回填审批等待项（契约 A 唯一入口 AgentService::approve，内部委托
/// Task 9 的 tools::ApprovalStore::decide——选此入口理由：approve 可同时触达 run 生命周期
/// 簿记与等待表，且不必让 http-api 直依 approval 域的裁决细节）。
/// 等待项已消失（run 已结束）→ HTTP 200 + code 4101 幂等丢弃回执（§4.1 竞态处理）。
pub async fn approve(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(run_id): Path<Uuid>,
    axum::Json(body): axum::Json<wire::dto::ApprovalDecision>,
) -> Response {
    let _ = run_id; // 路径 run_id 仅语义占位：回填键是 approval_id（= ApprovalRequest.request_id，全局唯一）
    let Ok(request_id) = uuid::Uuid::parse_str(&body.approval_id) else {
        return error_response(
            util::AppError::Invalid("approvalId 非法".into()),
            &new_trace_id(),
        );
    };
    // 无 agent 能力即无活跃 run（幂等语义优先于能力报错）：同样落 4101 回执
    let Some(agent) = available_agent(&state) else {
        return run_not_active_receipt("run 已结束，审批已幂等丢弃");
    };
    // wire ApprovalDecision{approval_id, approved, note} → tools::ApprovalDecision 映射
    let decision = if body.approved {
        tools::ApprovalDecision::Approve
    } else {
        tools::ApprovalDecision::Deny {
            reason: body.note.clone().unwrap_or_else(|| "用户拒绝".into()),
        }
    };
    match agent.approve(p.tenant_id, request_id, decision).await {
        Ok(true) => ok_json(serde_json::json!({})),
        Ok(false) => run_not_active_receipt("run 已结束，审批已幂等丢弃"),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// ask 回填：文本答案走 approval 等待表的 answer 通道（契约 A/C 均无 ask 文本入口，
/// 直调 approval 域的 submit_ask_answer——不走 Decision 通道）。
pub async fn ask_answer(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<wire::dto::AskAnswerRequest>,
) -> Response {
    let _ = p; // 等待项全局唯一（request_id），V1 不做会话归属过滤（Task 13 装配层收敛）
    let Ok(approval_id) = uuid::Uuid::parse_str(&body.approval_id) else {
        return error_response(
            util::AppError::Invalid("approvalId 非法".into()),
            &new_trace_id(),
        );
    };
    let Some(gate) = state.approval.clone() else {
        return error_response(
            util::AppError::Invalid("本节点未装配审批域".into()),
            &new_trace_id(),
        );
    };
    match gate.submit_ask_answer(approval_id, body.answer).await {
        Ok(true) => ok_json(serde_json::json!({})),
        Ok(false) => run_not_active_receipt("run 已结束，回答已幂等丢弃"),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
