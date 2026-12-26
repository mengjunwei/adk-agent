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

    /// 会话活跃 run 查询（GET run 运行态端点数据源）：Some(run_id) = 该会话有
    /// 进行中的 run。锁中毒落 None（与 active_sessions/is_empty 同款降级口径——
    /// 运行态查询是只读探针，中毒不该把它放大成 500）。
    pub fn active_run(&self, session_id: Uuid) -> Option<Uuid> {
        self.books.lock().ok()?.by_session.get(&session_id).copied()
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

use axum::extract::{Path, Query, State};
use axum::response::sse::{Event as SseFrame, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use futures::stream::Stream;
use tokio_stream::wrappers::ReceiverStream;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::AppState;
use crate::state::Auth;
use sea_orm::{ColumnTrait, EntityTrait};

use super::sessions::ensure_access;

/// run SSE：归属校验 → bus 订阅 → 原子登记单活跃 → 契约 A run 后台执行 → 帧流下发。
pub async fn run(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<wire::dto::RunRequest>,
) -> Response {
    // ledger ④：owner_user_id 统一取会话属主（协作者/管理员代操作时 adk 身份
    // 寻址保持与属主自跑一致）；组织基座 Task 4.4——租户/团队同源会话行
    //（归属团队不再经 default_team_of 过渡解析）
    let sctx = match crate::context::load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_write() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    let owner_user_id = sctx.row.owner_user_id;
    let s_tenant_id = sctx.tenant_id;
    let s_team_id = sctx.row.team_id;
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
    // 契约 B：RunInput 直收 Vec<wire::dto::RunMessage>（无转换层）；wire RunRequest
    // 本身无 thinking 字段（保持 wire DTO 零改动不 bump 协议），运行布尔元数据取自
    // 会话 settings.thinkingLevel（off → false，其余 true）；真正的 typed effort
    // 下发在 AgentService::assemble 按会话 settings 装配 before_model_callback。
    let thinking_level = agent::thinking::settings_thinking_level(sctx.row.settings.as_ref());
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
        thinking: agent::thinking::thinking_input_flag(&thinking_level),
    };
    // 原生内核分支（H-1 单一谓词 use_native_session）：入队 DurableRunStore + 共享 bus SSE 回流，
    // 不登记本地 RunRegistry、不在本请求进程直接跑 AgentService::run、不去 307。
    if state.use_native_session(id).await
        && let Some(rt) = &state.native_kernel
    {
        // P2 审批恢复链（前端 approve/ask-answer 后的空文本 resume run，`run.start('')`）：
        // **不新建 run**——同 `concurrency_key` 的在途 run 会被 `OnConflict::Reject` 拒
        // （4002），而前端契约是「POST /run 返回这一轮的 SSE」。故空文本且有在途 native
        // run 时改为挂回该 run 的共享 bus 流（decide+wake 已由 approve 端点完成；
        // `resume_target` 对停靠且已有决定的 run 补 wake，幂等收敛 approve 侧 wake 失败）。
        let empty_resume =
            input.messages.iter().all(|m| m.text.trim().is_empty()) && input.attachments.is_empty();
        if empty_resume {
            match rt.control.resume_target(s_tenant_id, id).await {
                Ok(Some(st)) => {
                    return native_sse_response(native_async_stream_sse(
                        st.business_run_id,
                        bus_rx,
                        Some((state.db.clone(), id)),
                    ));
                }
                // 无在途 run：仅当会话仍有未消费的审批决定（「分先后批准」：上一 resume 轮
                // 已收尾，第二个决定需新一轮 RESUME HELD CALLS 消费）才新建 resume 轮。
                // P2 D-P2-4：否则本轮已收尾（approve 自动 wake 的恢复 run 已跑完）——
                // 前端 approve/ask-answer 后固定再发空文本 `run.start('')`，若据此 submit
                // 会新建一条空用户轮 run（模型收到空消息多产一轮）。此时返回 200 空 SSE
                // 流立即 EOF（与 `run_stream` 无活跃 run 同形：前端零特判、不 submit、
                // 不写 transcript、不调模型）。真人输入侧空文本本就被 Composer 拦死
                // （`text.trim().length === 0` 不发；附件-only 发送 `attachments` 非空 →
                // `empty_resume=false` 走正常提交），不受影响。
                Ok(None) => match rt.control.has_pending_approval_resume(id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        drop(bus_rx);
                        let mut resp =
                            Sse::new(futures::stream::empty::<Result<SseFrame, Infallible>>())
                                .into_response();
                        resp.headers_mut().insert(
                            "cache-control",
                            axum::http::HeaderValue::from_static("no-cache"),
                        );
                        return resp;
                    }
                    Err(e) => return error_response(e, &new_trace_id()),
                },
                Err(e) => return error_response(e, &new_trace_id()),
            }
        }
        match rt
            .control
            .submit(
                s_tenant_id,
                s_team_id,
                owner_user_id,
                id,
                &input,
                adk_core::OnConflict::Reject,
            )
            .await
        {
            Ok(_sub) => {
                return native_sse_response(native_async_stream_sse(
                    Some(input.run_id.clone()),
                    bus_rx,
                    Some((state.db.clone(), id)),
                ));
            }
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    let Some(agent) = available_agent(&state) else {
        return error_response(
            util::AppError::Invalid("本节点未装配 agent 能力".into()),
            &new_trace_id(),
        );
    };
    // 单会话单活跃 run（§4.1 运行行）：原子登记，冲突落 4002 → HTTP 409
    if let Err(e) = state.runs.register_or_fail(id, run_id) {
        return error_response(e, &new_trace_id());
    }
    // 契约 A：AgentService::run(tenant_id, owner_user_id, session_id, RunInput,
    // &mut dyn EventSink)——事件（含落库）全部经 BusSink 下发；审批经
    // tools::AdkConfirmationBridge 登记 pending 并等待 REST approve 回填。
    // 产物桥材料（后端联动批 4）：artifacts + workspace root 双在才挂（缺席 =
    // 桥旁路——能力缺席不降级主事件流）。
    let bridge = match (state.artifacts.clone(), state.tool_workspace_root.clone()) {
        (Some(artifacts), Some(root)) => Some(ArtifactBridgeCtx {
            transcript: state.transcript.clone(),
            tool_ctx: artifact::ToolArtifactCtx {
                tenant_id: s_tenant_id,
                owner_user_id,
                session_id: Some(id),
                workspace_root: root,
            },
            artifacts,
        }),
        _ => None,
    };
    let mut sink = BusSink {
        bus: state.bus.clone(),
        session_id: id,
        bridge,
    };
    let run_agent = agent;
    let spawn_state = state.clone();
    tokio::spawn(async move {
        if let Err(e) = run_agent
            .run(s_tenant_id, s_team_id, owner_user_id, id, input, &mut sink)
            .await
        {
            // Debug 形态携带内层细节（AppError Display 对 Database/Internal 脱敏——
            // 真机流程测试实证 DB 类错误日志无细节不可排障；日志面不该同盲）
            tracing::warn!(error = ?e, "run 执行失败");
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

/// 运行态查询（活跃 run 刷新恢复订阅 · 端点 1）：GET /api/sessions/{id}/run →
/// `{running: bool, runId?: string}`。前端刷新/重进后据此决定是否挂 GET run/stream
/// 恢复订阅并恢复"运行中"UI 态（Composer 打断/插入指示）。数据源 = RunRegistry
/// 簿记（单会话单活跃），鉴权走 ensure_access（只读探针，不取属主身份）。
pub async fn run_status(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    if state.use_native_session(id).await
        && let Some(rt) = &state.native_kernel
    {
        let sctx = match crate::context::load_session_ctx(&state, &p, id).await {
            Ok(c) => c,
            Err(e) => return error_response(e, &new_trace_id()),
        };
        return match rt.control.run_status(sctx.tenant_id, id).await {
            Ok(st) if st.unfinished => {
                // P2：`Waiting`（审批挂起，`not_before=NULL`）**不报 running**——与 legacy
                // 挂起后 `RunRegistry` 已清的口径一致（前端据此不挂 run/stream、不转圈，
                // 审批卡由 `GET /api/sessions/{id}/approvals` 恢复）。M-P1-1 的终态发射
                // 收尾窗（`state=None` + `unfinished`）仍报 running:true，避免帧已发而
                // 查询早于完成 SQL 的假空闲。
                let parked = matches!(st.state, Some(adk_core::RunState::Waiting));
                ok_json(serde_json::json!({
                    "running": !parked,
                    "runId": st.business_run_id.unwrap_or_default(),
                }))
            }
            Ok(_) => ok_json(serde_json::json!({ "running": false })),
            Err(e) => error_response(e, &new_trace_id()),
        };
    }
    match state.runs.active_run(id) {
        Some(run_id) => {
            ok_json(serde_json::json!({ "running": true, "runId": run_id.to_string() }))
        }
        None => ok_json(serde_json::json!({ "running": false })),
    }
}

/// 活跃 run 恢复订阅（活跃 run 刷新恢复订阅 · 端点 2）：GET /api/sessions/{id}/run/stream
/// （SSE）。刷新后重挂的增量通道——订阅该会话 bus 频道（与 POST /run 同一回流通道），
/// 活跃 run 的新事件实时下发；无活跃 run 时空流立即 EOF（前端 consumeSseStream 对
/// 204 无 body 会落信封错误，故统一 200 + 空体，前端零特判走正常流结束路径）。
///
/// 时序关键：**订阅先于注册表查询**——查询见活跃 ⇒ 订阅已就位 ⇒ 其后事件（含终态）
/// 零丢失；反向顺序会在"查询活跃 → 挂流前 run 结束"的窗口把终态帧漏掉（流挂死）。
/// 终态帧（RunFinished/RunError/RunInterrupted）下发后关流并清理注册表、客户端断连
/// 经桥接 tx.send 失败退出——清理链与 POST /run 同款（async_stream_sse 复用）。
///
/// 设计稿 `?afterOrdinal=` 服务端去重不落地（登记）：SseEvent 无序号字段，bus 即时
/// pubsub 不重放历史——挂流时刻起的新事件与已回放终态行天然不重叠，无去重需求；
/// 防重复由前端"回放装载完成后才挂流"的时序保证（useRunRestore enabled=loaded）。
pub async fn run_stream(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let bus_rx = match state.bus.subscribe_session(id).await {
        Ok(rx) => rx,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if state.use_native_session(id).await
        && let Some(rt) = &state.native_kernel
    {
        let sctx = match crate::context::load_session_ctx(&state, &p, id).await {
            Ok(c) => c,
            Err(e) => return error_response(e, &new_trace_id()),
        };
        let st = match rt.control.run_status(sctx.tenant_id, id).await {
            Ok(s) => s,
            Err(e) => return error_response(e, &new_trace_id()),
        };
        // 复审 Low 修法：`run_stream` 只在 `adk_runs` 仍有非终态活跃行（`has_active_row`）时挂流；
        // 仅终态收尾标记窗口（或探测异常保守态）直接空 EOF 走 transcript 回放（终态行已先于帧落库），
        // 避免挂上等一个已发过的终态帧。
        if !st.has_active_row {
            drop(bus_rx);
            let mut resp =
                Sse::new(futures::stream::empty::<Result<SseFrame, Infallible>>()).into_response();
            resp.headers_mut().insert(
                "cache-control",
                axum::http::HeaderValue::from_static("no-cache"),
            );
            return resp;
        }
        return native_sse_response(native_async_stream_sse(
            st.business_run_id,
            bus_rx,
            Some((state.db.clone(), id)),
        ));
    }
    let Some(run_id) = state.runs.active_run(id) else {
        // 无活跃 run：空流立即 EOF（rx 随 handler 返回 drop——bus 转发任务在下一次
        // publish 时因 send 失败退出，与 subscribe_session 既有事件驱动退出形态一致）
        drop(bus_rx);
        let mut resp =
            Sse::new(futures::stream::empty::<Result<SseFrame, Infallible>>()).into_response();
        resp.headers_mut().insert(
            "cache-control",
            axum::http::HeaderValue::from_static("no-cache"),
        );
        return resp;
    };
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

/// EventSink 实现（契约 A）：内核事件 → bus topic（SSE 消费者全部从 bus 收；
/// 单节点 memory pubsub 即时、跨节点同一代码路径，§3.1 sticky 转发）。
/// 产物桥（后端联动批 4）：write_file/edit_file 成功响应抄送对象存储并追加
/// 下发 `ArtifactCreated`（bridge 挂点在——root/artifacts 缺席 None = 桥旁路）。
struct BusSink {
    bus: bus::EventBus,
    session_id: Uuid,
    /// 产物抄送桥上下文（后端联动批 4）：None = 未装配（root/artifacts 缺席）。
    bridge: Option<ArtifactBridgeCtx>,
}

/// 产物桥上下文（run handler 构造时从 AppState 取材料——transcript 落库行 +
/// bus 追加发布同通道；抄送面聚合 artifact::ToolArtifactCtx）。
struct ArtifactBridgeCtx {
    artifacts: Arc<artifact::ArtifactService>,
    transcript: transcript::TranscriptStore,
    tool_ctx: artifact::ToolArtifactCtx,
}

#[async_trait::async_trait]
impl agent::EventSink for BusSink {
    async fn send(&mut self, ev: wire::SseEvent) -> util::AppResult<()> {
        // 产物桥摘取（后端联动批 4）：写文件工具的成功响应（clone 解耦借用——
        // 主事件 move 发布在前，抄送 spawn 在后；ArtifactCreated 经抄送完成后
        // 追加发布，总线序天然在工具完成事件之后——产物卡时序正确）
        let bridge_input = match (&self.bridge, &ev) {
            (
                Some(_),
                wire::SseEvent::ToolCallFinished {
                    tool,
                    is_error,
                    response,
                    ..
                },
            ) if matches!(tool.as_str(), "write_file" | "edit_file") => {
                Some((tool.clone(), *is_error, response.clone()))
            }
            _ => None,
        };
        let published = self.bus.publish_session_event(self.session_id, ev).await;
        if let (Some(bridge), Some((tool, is_error, response))) =
            (self.bridge.as_ref(), bridge_input)
        {
            let ctx = (
                bridge.artifacts.clone(),
                bridge.transcript.clone(),
                bridge.tool_ctx.clone(),
            );
            let bus = self.bus.clone();
            let session_id = self.session_id;
            // 抄送 fire-and-forget（产物是旁路——失败仅 warn 不影响主事件流）
            tokio::spawn(async move {
                let (artifacts, transcript, mut tool_ctx) = ctx;
                // 抄送面会话归属（attended run 必绑会话）
                tool_ctx.session_id = Some(session_id);
                if let Some((artifact_ev, row)) = artifacts
                    .bridge_tool_response(&tool_ctx, &tool, is_error, &response)
                    .await
                {
                    let mut rows = vec![row];
                    if let Err(error) = transcript.append(session_id, &mut rows).await {
                        tracing::warn!(error = %error, "产物落库行写入失败（回放兜底缺席）");
                    }
                    if let Err(error) = bus.publish_session_event(session_id, artifact_ev).await {
                        tracing::warn!(error = %error, "ArtifactCreated 发布失败（旁路）");
                    }
                }
            });
        }
        published
    }
}

/// 会话事件流订阅（F2 分屏面板增流）：GET /api/sessions/{id}/events/stream ——
/// bus 会话频道**直通 SSE**（纯增量：订阅时刻起的新事件实时下发）。与
/// [`run_stream`] 的差异：无 RunRegistry 活跃判定（子会话频道没有 attended run
/// 簿记——子 run 不注册 registry，活跃判定只会立即 EOF）、无终态关流（子会话
/// 频道没有 run 终态帧——客户端断连经桥接发送失败退出，与
/// run_stream 无活跃 run 分支同款通道生命周期）。归属校验同 run_stream
/// （ensure_access 只读探针）；数据源 = run handler 发布面 + goal worker
/// forwarder 子会话轮工具事件转发（server-core BusRunEventForwarder）。
/// 帧名同全局 SSE 协议（serde tag="type"——变体族零扩展）。
pub async fn events_stream(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let bus_rx = match state.bus.subscribe_session(id).await {
        Ok(rx) => rx,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // 直通桥接（无终态判定/清理——订阅通道随 rx drop 而自退）
    let (tx, out_rx) = tokio::sync::mpsc::channel::<wire::SseEvent>(64);
    tokio::spawn(async move {
        let mut rx = bus_rx;
        while let Some(ev) = rx.recv().await {
            if tx.send(ev).await.is_err() {
                break; // SSE 客户端断连（响应体提前 drop）
            }
        }
    });
    let stream = ReceiverStream::new(out_rx).map(|ev| {
        let value = serde_json::to_value(&ev).unwrap_or_default();
        let name = value["type"].as_str().unwrap_or("message").to_string();
        Ok::<_, Infallible>(SseFrame::default().event(name).data(value.to_string()))
    });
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

/// bus 接收器 → SSE 帧流。终态事件（RunFinished/RunError/RunInterrupted）下发后主动
/// 关流并清理注册表——bus 订阅通道常开（broadcast 语义），不主动关流消费端将永不
/// EOF；终态帧本身仍下发（桥接任务 break 前完成 send）。事件名取 serde tag="type"
/// （定稿 SseEvent 变体名即帧名，如 "text_delta"）。
/// native 会话流式响应：与 legacy 同一共享 bus 回流，但在「匹配本 run（或当前活跃 run）终态帧」
/// 到达后干净 EOF 关流——不触碰本地 `RunRegistry`，不受旧 run 迟到终态帧误关新流影响。
fn native_sse_response(
    stream: impl Stream<Item = Result<SseFrame, Infallible>> + Send + 'static,
) -> Response {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeSseFrameAction {
    Forward,
    ForwardAndClose,
    DropOnly,
}

/// M-P1-1 纯状态过滤器：严格按归属 run 过滤帧。遇到外 run `RunStarted` 不转发并锁死后续
/// 无 run_id 增量帧（防串 Run2 delta），但**不提前 break**——仍等本流归属 run 的终态帧到达后
/// 正常下发并关流；`expected=None` 锁定首个 `RunStarted` 作为归属 run，若始终未锁定任何 run
/// （`target` 仍 None）则首个到达的终态帧即安全 `ForwardAndClose`（复审 Low 1 行修法）。
struct NativeSseFilter {
    target: Option<String>,
    foreign_started: bool,
}

impl NativeSseFilter {
    fn apply(&mut self, ev: &wire::SseEvent) -> NativeSseFrameAction {
        match ev {
            wire::SseEvent::RunStarted { run_id } => match self.target.as_deref() {
                None if !self.foreign_started => {
                    self.target = Some(run_id.clone());
                    NativeSseFrameAction::Forward
                }
                Some(exp) if exp == run_id && !self.foreign_started => {
                    NativeSseFrameAction::Forward
                }
                _ => {
                    self.foreign_started = true;
                    NativeSseFrameAction::DropOnly
                }
            },
            wire::SseEvent::RunFinished { run_id }
            | wire::SseEvent::RunError { run_id, .. }
            | wire::SseEvent::RunInterrupted { run_id, .. } => {
                if self.target.is_none() || self.target.as_deref() == Some(run_id.as_str()) {
                    NativeSseFrameAction::ForwardAndClose
                } else {
                    NativeSseFrameAction::DropOnly
                }
            }
            _ => {
                if self.foreign_started {
                    NativeSseFrameAction::DropOnly
                } else {
                    NativeSseFrameAction::Forward
                }
            }
        }
    }
}

/// native SSE 会话存活周期探测间隔（500ms）：硬删提交后即使不发终态帧（跳过标记压制）或
/// 会话 attempt 已停，已连的 HTTP SSE 流也能在 ≤~0.5s 收到干净 EOF（关闭桥任务 → `out_rx` EOF），
/// 绝不靠 15s KeepAlive 永久挂死。稳态每秒 2 次主键点查，开销极低。
const NATIVE_SSE_SESSION_POLL: Duration = Duration::from_millis(500);

fn native_async_stream_sse(
    expected_biz_run_id: Option<String>,
    mut rx: tokio::sync::mpsc::Receiver<wire::SseEvent>,
    session_probe: Option<(db_core::Database, uuid::Uuid)>,
) -> impl Stream<Item = Result<SseFrame, Infallible>> + Send + 'static {
    let (tx, out_rx) = tokio::sync::mpsc::channel::<wire::SseEvent>(64);
    tokio::spawn(async move {
        let mut filter = NativeSseFilter {
            target: expected_biz_run_id,
            foreign_started: false,
        };
        let mut ticker = tokio::time::interval(NATIVE_SSE_SESSION_POLL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // 消耗 interval 的立即首拍，使第一次存活检查落在 500ms 后。
        ticker.tick().await;
        loop {
            tokio::select! {
                item = rx.recv() => {
                    let Some(ev) = item else { break };
                    match filter.apply(&ev) {
                        NativeSseFrameAction::Forward => {
                            if tx.send(ev).await.is_err() {
                                break;
                            }
                        }
                        NativeSseFrameAction::ForwardAndClose => {
                            let _ = tx.send(ev).await;
                            break;
                        }
                        NativeSseFrameAction::DropOnly => {}
                    }
                }
                _ = ticker.tick(), if session_probe.is_some() => {
                    if tx.is_closed() {
                        break;
                    }
                    if let Some((db, sid)) = &session_probe {
                        // 会话硬删（含绕过 purge 批删）：会话行已不存在即 break 关流发 EOF，
                        // 不补发任何 wire 终态事件、不往已删会话写数据。
                        if matches!(db_entities::sessions::Entity::find_by_id(*sid).one(db.conn()).await, Ok(None)) {
                            break;
                        }
                    }
                }
            }
        }
    });
    ReceiverStream::new(out_rx).map(|ev| {
        let value = serde_json::to_value(&ev).unwrap_or_default();
        let name = value["type"].as_str().unwrap_or("message").to_string();
        Ok::<_, Infallible>(SseFrame::default().event(name).data(value.to_string()))
    })
}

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
            .read(p.user_id, p.is_platform_admin, attachment_id)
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
    let sctx = match crate::context::load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_write() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    let owner_user_id = sctx.row.owner_user_id;
    if state.use_native_session(id).await
        && let Some(rt) = &state.native_kernel
    {
        return match rt
            .control
            .steer(sctx.tenant_id, owner_user_id, id, body.content)
            .await
        {
            Ok(steer_id) => ok_json(serde_json::json!({ "steerId": steer_id })),
            Err(e) => run_not_active_or_error(e),
        };
    }
    let Some(agent) = available_agent(&state) else {
        // 无 agent 能力即无活跃 run（幂等语义优先于能力报错，与 approve 同款）
        return run_not_active_receipt("会话无活跃 run");
    };
    // 契约 A：steer(tenant_id, owner_user_id, session_id, text) -> AppResult<String>
    //（返回 steer_id）；wire::dto::SteerRequest 载荷字段为 content
    match agent
        .steer(sctx.tenant_id, owner_user_id, id, body.content)
        .await
    {
        Ok(steer_id) => ok_json(serde_json::json!({ "steerId": steer_id })),
        Err(e) => run_not_active_or_error(e),
    }
}

pub async fn cancel(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    let sctx = match crate::context::load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_write() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    let owner_user_id = sctx.row.owner_user_id;
    if state.use_native_session(id).await
        && let Some(rt) = &state.native_kernel
    {
        return match rt.control.cancel(sctx.tenant_id, id).await {
            Ok(fired) => ok_json(serde_json::json!({ "canceled": fired })),
            Err(e) => run_not_active_or_error(e),
        };
    }
    let Some(agent) = available_agent(&state) else {
        return run_not_active_receipt("会话无活跃 run");
    };
    // 契约 A：cancel 返回 bool（false = 无活跃 run）
    match agent.cancel(sctx.tenant_id, owner_user_id, id).await {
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

/// 审批反向 REST：回填审批等待项（终审 F1 修复：双寻址直调 approval 域——
/// 请求体 approvalId 字段名不变，语义改为 function_call_id 或 request_id 二选一：
/// ① 优先按 function_call_id 走 `ApprovalStore::decide_by_call`（SSE
/// approval_requested.functionCallId 与桥登记 pending 同键，前端审批卡的真实寻址键）；
/// ② 未命中且为 UUID 形态再回落 `decide(request_id)`（桥登记键旧路径兼容）。
/// 归属过滤同口径双寻址（can_touch_pending）。此前经 agent.approve 仅支持 request_id
/// 寻址，而事件不携带该键 → 前端只能以 runId 回填 → 查无 pending 落 4101 假回执 →
/// 桥 60s 超时 Deny（放行链路断）；等待表写回不依赖 agent 能力，与 ask-answer 同款
/// 直调 approval 域挂点）。
/// 归属过滤（Task 13 ledger ②）：等待项 tenant==principal.tenant 且
/// owner==principal.user（或 admin）才可回填；其余（含等待项不存在）一律
/// HTTP 200 + code 4101 幂等丢弃回执——不泄露等待项存在性（§4.1 竞态处理）。
/// 批量范围（query string，不经 wire dto——协议零改动）：`scope=invocation` =
/// 变更集批准（借鉴 harness §7.26）——同 (session, run) 的全部未决兄弟一并回填。
#[derive(Debug, serde::Deserialize)]
pub struct ApproveScope {
    pub scope: Option<String>,
}

/// 单项回填的结果分类（批量聚合用；单项直接透传响应）。
enum ApplyOutcome {
    Applied,
    /// 条目已清/已决（4101 幂等丢弃语义）。
    Gone,
    /// store 故障（错误响应原样透传，批量时 fail-fast）。
    Failed,
}

pub async fn approve(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(run_id): Path<Uuid>,
    Query(q): Query<ApproveScope>,
    axum::Json(body): axum::Json<wire::dto::ApprovalDecision>,
) -> Response {
    let _ = run_id; // 路径 run_id 仅语义占位：回填键是 body.approval_id（双寻址，见上）
    let receipt = || run_not_active_receipt("run 已结束，审批已幂等丢弃");
    // 归属过滤 + 元数据（先于其余判定：等待项不存在/跨租户/非属主一律 4101 同形，
    // 防枚举探测）——target 顺带给出终态事件所需的 (session, callId, tool)
    if !approval_pending_exists(&state, &body.approval_id).await {
        // 未知 id：4101 同形幂等回执（防枚举探测口径不变）
        return receipt();
    }
    let Some(_target) = resolve_pending(&state, &p, &body.approval_id).await else {
        // 等待项存在但会话不可写（无属主/manage_any/editor 关系）：403
        // （spec §4.2 会话矩阵写行——防探测 4101 只保留给未知 id）
        return error_response(util::AppError::Forbidden, &crate::error_map::new_trace_id());
    };
    let Some(gate) = state.approval.clone() else {
        // 归属过滤命中蕴含审批域已装配；保底分支维持幂等语义不泄露
        return receipt();
    };
    // 变更集批量（scope=invocation，借鉴 harness §7.26）：收集同 (session, run)
    // 的全部未决兄弟（含锚点自身）逐项回填——决定语义逐项同款（审计/终态事件
    // 各自落）；remember 规则只作用锚点项（防批量批准喷射 standing 规则）。
    let mut ids = vec![body.approval_id.clone()];
    // 锚点归属（会话可写）成立才展开批量——同 (session, run) 的未决兄弟同权
    if q.scope.as_deref() == Some("invocation")
        && let Ok(rows) = db_entities::approval_pending::Entity::find()
            .all(state.db.conn())
            .await
    {
        let anchor = rows.iter().find(|r| {
            r.function_call_id == body.approval_id
                || (Uuid::parse_str(&body.approval_id).is_ok()
                    && r.id.to_string() == body.approval_id)
        });
        if let Some(a) = anchor
            && crate::context::load_session_ctx(&state, &p, a.session_id)
                .await
                .map(|c| c.can_write())
                .unwrap_or(false)
        {
            for r in &rows {
                if r.session_id == a.session_id
                    && r.run_id == a.run_id
                    && !r.function_call_id.is_empty()
                    && r.function_call_id != body.approval_id
                {
                    ids.push(r.function_call_id.clone());
                }
            }
        }
    }
    let batched = ids.len() > 1;
    let mut applied = 0usize;
    for (i, id) in ids.iter().enumerate() {
        let Some(t) = resolve_pending(&state, &p, id).await else {
            if !batched {
                return receipt();
            }
            continue;
        };
        let (resp, outcome) = apply_one_decision(&state, &gate, t, id, &body, i == 0).await;
        match outcome {
            ApplyOutcome::Applied => {
                applied += 1;
                if !batched {
                    return resp;
                }
            }
            ApplyOutcome::Gone => {
                if !batched {
                    return resp;
                }
            }
            ApplyOutcome::Failed => return resp,
        }
    }
    if applied == 0 {
        return receipt();
    }
    ok_json(serde_json::json!({ "applied": applied }))
}

/// 单项决定回填（原 approve 主体）：原生收件箱路径 → 窄面双寻址兜底；
/// `remember_apply=false` 时跳过 remember 规则落库（批量兄弟项不喷射规则）。
async fn apply_one_decision(
    state: &AppState,
    gate: &Arc<approval::ApprovalGateImpl>,
    target: PendingTarget,
    approval_id: &str,
    body: &wire::dto::ApprovalDecision,
    remember_apply: bool,
) -> (Response, ApplyOutcome) {
    let receipt = || run_not_active_receipt("run 已结束，审批已幂等丢弃");
    // remember 语义（登记项 2 + 后端联动批 1 粒度扩展）：approved=true 且 remember
    // 结构化选择存在时，回填成功后按粒度落规则——tokens+scope 结构化（cortex 对齐
    // 面板：前缀单选 + user/session 两档，offered-only 复核后落作用域规则）优先，
    // 布尔 true（旧客户端）回落整条命令 scope=0 常驻既有语义。deny 路径忽略。
    let remember = if remember_apply
        && body.approved
        && (body.remember.unwrap_or(false) || body.remember_tokens.is_some())
    {
        Some((body.remember_tokens.clone(), body.remember_scope.clone()))
    } else {
        None
    };
    // wire ApprovalDecision{approval_id, approved, note} → tools::ApprovalDecision 映射
    // （goal P2 Task 2：note=Some(非空) 经 answer 文本载体落库——ask_user 语义 =
    // 答案文本，shell 等工具忽略文本等效纯批准；None/空白 = 纯批准既有占位语义
    // 不变。deny 路径 reason 口径不变）
    let decision = if body.approved {
        tools::ApprovalDecision::Approve {
            answer: body.note.clone().filter(|s| !s.trim().is_empty()),
        }
    } else {
        tools::ApprovalDecision::Deny {
            reason: body.note.clone().unwrap_or_else(|| "User declined".into()),
        }
    };
    // ── P2 native 内核分流（RBAC/归属校验已由 `resolve_pending` 完成，与 legacy 同源）──
    // 判定键 = `use_native_session`（全路由统一谓词，含 drain-pin）：native 会话的审批卡
    // 走 `NativeControlPlane::approve_by_call`（框架 SQL `ApprovalStore` 决定 + 业务窄表
    // 卡片 + wake 停靠 run）；非 native 会话一行不动走下方既有双寻址路径。
    if state.native_kernel.is_some() && state.use_native_session(target.session_id).await {
        let Some(rt) = state.native_kernel.as_ref() else {
            return (receipt(), ApplyOutcome::Gone);
        };
        return match rt
            .control
            .approve_by_call(
                target.tenant_id,
                target.owner_user_id,
                target.session_id,
                &target.call_id,
                &decision,
            )
            .await
        {
            Ok(true) => {
                tracing::info!(
                    approval_id = %approval_id,
                    call_id = %target.call_id,
                    approved = body.approved,
                    "审批回填成功（native 内核路径）——决定已落 SQL ApprovalStore + 窄表，停靠 run 已 wake"
                );
                remember_rule_after_approve(gate, approval_id, remember).await;
                emit_approval_resolved(state, &target, body.approved, body.note.as_deref()).await;
                (ok_json(serde_json::json!({})), ApplyOutcome::Applied)
            }
            Ok(false) => {
                // P3 R2-2a/R2-2b：native 会话不再无条件回落 legacy 宽路径——`Ok(false)`
                // = 已决/已消费/CAS 输家/幽灵卡（窄表无未决行），一律 4101 幂等回执
                // （恰 1 个 200 的并发契约 + 全拓扑幽灵卡迟到 approve 显式失败）；
                // 仅窄表仍有该 call 的**未决**行（native 审批面缺席的罕见形态）才允许
                // legacy 双寻址兜底闭环（与既有 B11 权限 403 语义分层不变）。
                if narrow_undecided_exists(state, &target.call_id).await {
                    legacy_apply_one_decision(state, gate, target, approval_id, body, remember)
                        .await
                } else {
                    tracing::warn!(
                        approval_id = %approval_id,
                        call_id = %target.call_id,
                        "审批回填丢弃（4101）：native 卡已决/已消费/已清（不再回落 legacy 宽路径）"
                    );
                    (receipt(), ApplyOutcome::Gone)
                }
            }
            Err(e) => (error_response(e, &new_trace_id()), ApplyOutcome::Failed),
        };
    }
    legacy_apply_one_decision(state, gate, target, approval_id, body, remember).await
}

/// legacy 双寻址回填主体（原 `apply_one_decision` 语义零改动）：原生收件箱主路径 →
/// 窄面双寻址兜底；`remember_apply=false` 时跳过 remember 规则落库。
async fn legacy_apply_one_decision(
    state: &AppState,
    gate: &Arc<approval::ApprovalGateImpl>,
    target: PendingTarget,
    approval_id: &str,
    body: &wire::dto::ApprovalDecision,
    remember: Option<(Option<Vec<String>>, Option<String>)>,
) -> (Response, ApplyOutcome) {
    let receipt = || run_not_active_receipt("run 已结束，审批已幂等丢弃");
    let decision = if body.approved {
        tools::ApprovalDecision::Approve {
            answer: body.note.clone().filter(|s| !s.trim().is_empty()),
        }
    } else {
        tools::ApprovalDecision::Deny {
            reason: body.note.clone().unwrap_or_else(|| "User declined".into()),
        }
    };
    // 双寻址回填（审批链原生化对齐——原生收件箱主路径 + 窄面兜底）：
    // ① gate.decide_native（原生 ApprovalService.decide）：决策落宽视图 store
    //    （apply 自动唤醒 goal 停靠轮——wake 钩子在该路径退役）+ 收件箱请求转
    //    终态；成功后窄联动写等待表（桥轮询通道/工具恢复轮 take_decision 消费）；
    // ② 原生未命中（桥轮询窗内早到决定等纯窄形态——收件箱无 open 请求）回落
    //    现状窄路径：decide_by_call（call_id 优先）→ decide(request_id)，含
    //    mirror 双视图联动与 wake 兜底（收件箱缺席时停靠轮无原生唤醒面）。
    let native_action = if body.approved {
        approval::NativeAction::Approve
    } else {
        approval::NativeAction::Reject {
            reason: body.note.clone().unwrap_or_else(|| "User declined".into()),
        }
    };
    match gate.decide_native(approval_id, native_action).await {
        Ok(Some(_)) => {
            tracing::info!(
                approval_id = %approval_id,
                approved = body.approved,
                "审批回填成功（原生收件箱路径）——决策已落 store，停靠轮由原生 apply 唤醒"
            );
            // 窄联动（桥轮询通道——attended run 本体在 handler future 上等待时经
            // take_decision 拾取即闭环）：失败=条目已清场（run 结束），幂等无害
            let _ =
                tools::ApprovalStore::decide_by_call(gate.as_ref(), approval_id, decision.clone())
                    .await;
            remember_rule_after_approve(gate, approval_id, remember).await;
            emit_approval_resolved(state, &target, body.approved, body.note.as_deref()).await;
            return (ok_json(serde_json::json!({})), ApplyOutcome::Applied);
        }
        Ok(None) => {}
        Err(e) => {
            // 原生决策失败（store 故障/版本冲突风暴）——回落窄面：窄写成功仍可
            // 闭环（mirror 桥 + wake 兜底），warn 留痕
            tracing::warn!(
                approval_id = %approval_id,
                error = %e,
                "原生收件箱决策失败，回落窄面路径"
            );
        }
    }
    // 窄面路径：① call_id 优先（事件与桥登记同键，命中即回执成功）；② 查无回落
    // request_id（UUID 形态旧路径）；非 UUID 且 call_id 查无 = 寻址键已失效（run 已
    // 结束/条目已清），同落 4101 幂等回执不泄露存在性
    let call_hit =
        tools::ApprovalStore::decide_by_call(gate.as_ref(), approval_id, decision.clone()).await;
    let call_hit = match call_hit {
        Ok(v) => v,
        Err(e) => return (error_response(e, &new_trace_id()), ApplyOutcome::Failed),
    };
    if call_hit {
        tracing::info!(
            approval_id = %approval_id,
            approved = body.approved,
            "审批回填成功（call_id 寻址）——等待表决定已写，恢复轮经 resume run 消费"
        );
        // decide wake 钩子（窄兜底路径保留——原生路径的唤醒由 service.apply 承担，
        // 此处只覆盖收件箱缺席的窄形态停靠轮）：回填成功后按 call 键归属查会话，
        // 唤醒其 Waiting 停靠轮
        if let Ok(Some((_, _, session))) =
            tools::ApprovalStore::ownership_by_call(gate.as_ref(), approval_id).await
        {
            wake_parked_after_decide(state, session).await;
        }
        remember_rule_after_approve(gate, approval_id, remember).await;
        emit_approval_resolved(state, &target, body.approved, body.note.as_deref()).await;
        return (ok_json(serde_json::json!({})), ApplyOutcome::Applied);
    }
    let Ok(request_id) = uuid::Uuid::parse_str(approval_id) else {
        tracing::warn!(
            approval_id = %approval_id,
            "审批回填丢弃（4101）：approvalId 非 UUID 且 call_id 查无——寻址键已失效"
        );
        return (receipt(), ApplyOutcome::Gone);
    };
    match tools::ApprovalStore::decide(gate.as_ref(), request_id, decision).await {
        Ok(true) => {
            tracing::info!(
                approval_id = %approval_id,
                approved = body.approved,
                "审批回填成功（request_id 寻址）——等待表决定已写，恢复轮经 resume run 消费"
            );
            if let Ok(Some((_, _, session))) =
                tools::ApprovalStore::ownership(gate.as_ref(), request_id).await
            {
                wake_parked_after_decide(state, session).await;
            }
            remember_rule_after_approve(gate, approval_id, remember).await;
            emit_approval_resolved(state, &target, body.approved, body.note.as_deref()).await;
            (ok_json(serde_json::json!({})), ApplyOutcome::Applied)
        }
        Ok(false) => {
            // 4101 幂等回执（HTTP 200 包装）——真机排障敏感面：回执形态与成功同码，
            // 无日志即无从判断决定面写入成败（真机流程测试误判回填成功的直接成因）
            tracing::warn!(
                approval_id = %approval_id,
                "审批回填丢弃（4101）：双寻址均查无（run 已结束/条目已清/决定已被消费）"
            );
            (receipt(), ApplyOutcome::Gone)
        }
        Err(e) => (error_response(e, &new_trace_id()), ApplyOutcome::Failed),
    }
}

/// remember 规则落库（登记项 2 + 后端联动批 1 粒度扩展）：approve 回填成功后按
/// 粒度选择落规则（approval::remember_standing_rule[_scoped]——词法关/offered-only
/// 复核内聚在域与 tools::suggestion）。
///
/// 粒度分派：`Some((Some(tokens), scope))` 结构化路径——tokens 经
/// `tools::suggestion::validate_remember_prefix` offered-only 复核（恰为等待项
/// 命令的词前缀、N∈{1,2}、首词非 denylist），命中的前缀串落
/// `remember_standing_rule_scoped`（scope="user"→scope=0 长期 / "session"→scope=1
/// 仅本会话——session_id 取等待项行，跨会话防串台）；复核失格/非法 scope 静默
/// 跳过（拒绝落规则——伪造 `["*"]` 宽规则与命令运行器 denylist 在此拦死）。
/// `Some((None, _))` 布尔兼容路径——整条命令为前缀 scope=0 常驻（登记项 2 既有
/// 语义）。`None` = 未勾选不落。
///
/// 规则归属锁定等待项属主（owner：下次该属主同类命令经 standing 判定命中；principal
/// 为 admin 代批时不得把规则记在 admin 名下）。等待项/preview/命令任一不可得（条目
/// 已被 run 收尾清场、preview 非 JSON、缺 command 字段）静默跳过——"记住"是附加物，
/// 单次批准已生效；落库失败仅 warn 不阻断审批回执（与 wake 钩子同款旁路形态）。
async fn remember_rule_after_approve(
    gate: &approval::ApprovalGateImpl,
    approval_id: &str,
    remember: Option<(Option<Vec<String>>, Option<String>)>,
) {
    let Some((tokens, scope)) = remember else {
        return;
    };
    // 归属双寻址（call_id 优先 / request_id 回落）——规则 (tenant, user) 归属的
    // 事实源（审批门去固化租户 Task 2.1：落规则的租户面取等待项行）
    let identity = match tools::ApprovalStore::ownership_by_call(gate, approval_id).await {
        Ok(Some(identity)) => Some(identity),
        _ => match uuid::Uuid::parse_str(approval_id) {
            Ok(rid) => tools::ApprovalStore::ownership(gate, rid)
                .await
                .ok()
                .flatten(),
            Err(_) => None,
        },
    };
    let Some((tenant_id, owner, _)) = identity else {
        tracing::warn!(approval_id = %approval_id, "remember 落规则跳过：等待项归属不可得（条目已清场）");
        return;
    };
    let Some(req) = gate.pending_by_address(approval_id).await.ok().flatten() else {
        tracing::warn!(approval_id = %approval_id, "remember 落规则跳过：等待项 preview 不可得");
        return;
    };
    let Ok(args) = serde_json::from_str::<serde_json::Value>(&req.preview) else {
        tracing::warn!(approval_id = %approval_id, "remember 落规则跳过：preview 非 JSON 形态");
        return;
    };
    let Some(cmd) = args.get("command").and_then(|v| v.as_str()) else {
        tracing::warn!(approval_id = %approval_id, "remember 落规则跳过：preview 缺 command 字段");
        return;
    };
    // 粒度分派（后端联动批 1）：结构化 tokens+scope 优先，布尔回落整条命令常驻
    let remember_result = match tokens {
        Some(tokens) => {
            // offered-only 复核：建议过且恰为命令词前缀的前缀才可落（伪造宽规则拦截）
            let Some(prefix) = tools::suggestion::validate_remember_prefix(cmd, &tokens) else {
                tracing::warn!(
                    approval_id = %approval_id,
                    tokens = ?tokens,
                    "remember 落规则跳过：tokens 未通过 offered-only 复核（非建议前缀/含元字符/denylist）"
                );
                return;
            };
            let scope_code = match scope.as_deref() {
                Some("user") | None => 0i16,
                Some("session") => 1i16,
                Some(other) => {
                    tracing::warn!(
                        approval_id = %approval_id,
                        scope = %other,
                        "remember 落规则跳过：scope 非法（合法 user/session）"
                    );
                    return;
                }
            };
            gate.remember_standing_rule_scoped(
                tenant_id,
                owner,
                req.session_id,
                &req.tool,
                &prefix,
                scope_code,
            )
            .await
        }
        None => {
            gate.remember_standing_rule(tenant_id, owner, &req.tool, cmd)
                .await
        }
    };
    match remember_result {
        Ok(true) => {
            tracing::info!(approval_id = %approval_id, prefix = %cmd, "remember：standing 规则已落库");
        }
        Ok(false) => {
            tracing::info!(approval_id = %approval_id, "remember 跳过：命令不可安全前缀化（词法关失格）");
        }
        Err(e) => {
            tracing::warn!(error = %e, approval_id = %approval_id, "remember 规则落库失败（不阻断审批回执）");
        }
    }
}

/// ask 回填端点（goal P2 Task 2 双路径）：三个回填入口（approve / ask-answer /
/// 等待表只读列表）分工——approve 走 Decision 通道（note 经 answer 文本载体）、
/// ask-answer 走"运行中文本通道优先 + 停靠轮回填兜底"、列表只读供前端审批卡
/// 寻址键兜底（无人值守轮 SSE 不转发审批事件，triage ②-8 的 REST 补位）。
///
/// 路径①运行中通道（56bdb75 原语义不变）：approvalId 为 UUID 时经
/// `submit_ask_answer` 送 answer_tx oneshot（工具真实 await 的文本通道），文本
/// 不落决定面。路径②停靠轮回填（**有意变更**，互审知会点：56bdb75"无人值守
/// 恒 4101"语义锁定解除，对方防护测试按新语义同步修订）：answer_tx 缺失且窄
/// pending 存在时，文本收敛为窄决定 `Approve { answer }` 经 decide_by_call 双寻址
/// 写等待表（决定通道单面收敛——恢复轮重入经 take_decision 取决定消费，文本与
/// 决定同一原子写）+ wake 停靠轮（双视图镜像使恢复扫描真正命中，Task 1 联动桥）。
///
/// 归属过滤（Task 13 ledger ②）：与 approve 同口径——等待项须属本租户且属主
/// 本人（或 admin），否则 4101 幂等回执不泄露存在性；approvalId 非 UUID 是合法
/// call_id 形态（前端只拿得到 SSE functionCallId），查无同落 4101（原"非 UUID
/// 400"分支随 call_id 寻址合法化解除，防枚举口径不变）。
pub async fn ask_answer(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<wire::dto::AskAnswerRequest>,
) -> Response {
    let receipt = || run_not_active_receipt("run 已结束，回答已幂等丢弃");
    // 归属过滤 + 元数据先行（先于键形态判定：查无/跨租户/非属主一律 4101 同形，
    // 防枚举探测）——target 顺带给出终态事件所需的 (session, callId, tool)
    let Some(target) = resolve_pending(&state, &p, &body.approval_id).await else {
        return receipt();
    };
    let Some(gate) = state.approval.clone() else {
        // 归属过滤命中蕴含审批域已装配；保底分支维持幂等语义不泄露
        return receipt();
    };
    // ① 运行中通道优先（原语义）：UUID 形态送 answer_tx；Ok(false) = 通道缺失
    //（非运行中 run / 停靠轮）→ 落停靠回填路径
    if let Ok(request_id) = uuid::Uuid::parse_str(&body.approval_id) {
        match gate
            .submit_ask_answer(request_id, body.answer.clone())
            .await
        {
            Ok(true) => {
                // decide wake 钩子（与 approve 同款）：answer 回填成功唤醒停靠轮
                if let Ok(Some((_, _, session))) =
                    tools::ApprovalStore::ownership(gate.as_ref(), request_id).await
                {
                    wake_parked_after_decide(&state, session).await;
                }
                emit_resolved(&state, &target, "answered", body.answer.trim()).await;
                return ok_json(serde_json::json!({}));
            }
            Ok(false) => {}
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    // ② 停靠回填路径（审批链原生化对齐——原生主路径 + 窄面兜底）：文本经原生
    // Respond 动作落收件箱（outcome=deny+message，模型可读文本——ask 语义的
    // 收件箱侧正确形态）+ 窄联动写 Approve{answer}（工具恢复轮 take_decision
    // 消费的文本通道）；can_touch 已命中，原生/窄双未命中 = 条目已被并发取走/
    // 清理 → 4101 幂等回执同形（不泄露存在性）。
    //
    // 空白串口径（登记项 3）：停靠回填文本为空白 = 无有效回答，拒绝回填（4101
    // 幂等不落库不 wake）——与 approve 端点空白 note 兜底（filter !trim().is_empty）
    // 对称：口径对称 / 垃圾轮次防护 / 防误触。运行中通道（① 路径）原语义不动。
    if body.answer.trim().is_empty() {
        return receipt();
    }
    let decision = tools::ApprovalDecision::Approve {
        answer: Some(body.answer.clone()),
    };
    // ── P2 native 内核分流（与 approve 同源判定键 `use_native_session`）──
    // ask 文本作为 `Approve{answer}` 落框架 SQL ApprovalStore（message 承载文本）+
    // 业务窄表（工具 `hold_or_take_decision` 的 `take_decision` 消费面），并 wake
    // 停靠 run；未命中 native 审批面时回落下方 legacy 双寻址（历史 legacy 会话零改动）。
    if state.native_kernel.is_some() && state.use_native_session(target.session_id).await {
        let Some(rt) = state.native_kernel.as_ref() else {
            return receipt();
        };
        match rt
            .control
            .approve_by_call(
                target.tenant_id,
                target.owner_user_id,
                target.session_id,
                &target.call_id,
                &decision,
            )
            .await
        {
            Ok(true) => {
                tracing::info!(
                    approval_id = %body.approval_id,
                    call_id = %target.call_id,
                    "ask 回填成功（native 内核路径）——文本已落决定面并 wake 停靠 run"
                );
                emit_resolved(&state, &target, "answered", body.answer.trim()).await;
                return ok_json(serde_json::json!({}));
            }
            Ok(false) => {
                // P3 R2-2a/R2-2b（与 approve 同款判据）：native 卡已决/已消费/已清
                // （含幽灵卡）一律 4101 幂等回执；仅窄表仍未决才回落 legacy 双寻址。
                if !narrow_undecided_exists(&state, &target.call_id).await {
                    tracing::warn!(
                        approval_id = %body.approval_id,
                        call_id = %target.call_id,
                        "ask 回填丢弃（4101）：native 卡已决/已消费/已清（不再回落 legacy 宽路径）"
                    );
                    return receipt();
                }
            }
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    // 原生主路径：Respond 决策（apply 自动唤醒 goal 停靠轮）+ 窄联动
    match gate
        .decide_native(
            &body.approval_id,
            approval::NativeAction::Respond {
                text: body.answer.clone(),
            },
        )
        .await
    {
        Ok(Some(_)) => {
            tracing::info!(
                approval_id = %body.approval_id,
                "ask 回填成功（原生收件箱路径）——Respond 决策已落 store，停靠轮由原生 apply 唤醒"
            );
            let _ = tools::ApprovalStore::decide_by_call(
                gate.as_ref(),
                &body.approval_id,
                decision.clone(),
            )
            .await;
            emit_resolved(&state, &target, "answered", body.answer.trim()).await;
            return ok_json(serde_json::json!({}));
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(
                approval_id = %body.approval_id,
                error = %e,
                "原生收件箱 Respond 失败，回落窄面路径"
            );
        }
    }
    // 窄面兜底：窄决定 Approve{answer} 经 decide_by_call 双寻址写等待表
    // + wake 停靠轮（收件箱缺席时的唤醒兜底）。
    let call_hit =
        tools::ApprovalStore::decide_by_call(gate.as_ref(), &body.approval_id, decision.clone())
            .await;
    let call_hit = match call_hit {
        Ok(v) => v,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if call_hit {
        if let Ok(Some((_, _, session))) =
            tools::ApprovalStore::ownership_by_call(gate.as_ref(), &body.approval_id).await
        {
            wake_parked_after_decide(&state, session).await;
        }
        emit_resolved(&state, &target, "answered", body.answer.trim()).await;
        return ok_json(serde_json::json!({}));
    }
    // UUID 回落（request_id 寻址——旧客户端/测试键形态）
    if let Ok(request_id) = uuid::Uuid::parse_str(&body.approval_id) {
        match tools::ApprovalStore::decide(gate.as_ref(), request_id, decision).await {
            Ok(true) => {
                if let Ok(Some((_, _, session))) =
                    tools::ApprovalStore::ownership(gate.as_ref(), request_id).await
                {
                    wake_parked_after_decide(&state, session).await;
                }
                emit_resolved(&state, &target, "answered", body.answer.trim()).await;
                return ok_json(serde_json::json!({}));
            }
            Ok(false) => {}
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    receipt()
}

/// 等待表只读端点（goal P2 Task 2；审批链原生化对齐后改读原生收件箱视图）：
/// 本会话审批等待项列表。
///
/// 数据源：`approval::ApprovalGateImpl::inbox_by_session`——宽 requests 的 open
/// 请求（原生收件箱主面，call_id 经 fingerprint 从停靠调用反查）+ 窄等待表未被
/// 覆盖条目并入（submit 失败/服务未装配的兜底形态），语义对齐框架 InboxQuery
/// 会话过滤。鉴权照既有会话路由模板（`ensure_access`：属主/管理员/
/// session:manage_any/授权读；跨租户资源不可见 → 404 防探测既有口径）。无人值守
/// 轮 SSE 不转发审批事件（triage ②-8 登记延后，挂 board B4-b 实时层评估），前端
/// 审批卡寻址键经本端点兜底获取；goal 未装配不影响——审批域独立挂点
///（agent/auth/approval 恒开）。响应字段 camelCase（callId/tool/preview/createdAt/
/// requestId）——寻址键与 approve/ask-answer 的 approvalId 双寻址（call_id 优先/
/// request_id 回落——原生 apr_ 请求 id 与窄 UUID 形态都命中）对齐，前端 DTO 零感知。
pub async fn list_session_approvals(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(session_id): Path<Uuid>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, session_id).await {
        return error_response(e, &new_trace_id());
    }
    let Some(gate) = state.approval.as_ref() else {
        // 审批域缺席 = 无等待项（幂等空列表——能力缺席不落错误信封）
        return ok_json(serde_json::json!({ "approvals": [] }));
    };
    // P3 R2-1 查询时点宽视图对账：native 装配在场即对本节点内存宽视图与共享审批面
    // （框架 SQL pending + 业务窄表）对账，跨节点已决/已清的幽灵卡在本次响应中即消失
    // （三节点 GET /approvals 视图一致）；失败 fail-open（仅留痕，列表照常返回）。
    if let Some(rt) = state.native_kernel.as_ref()
        && let Err(e) = rt.control.reconcile_session_wide_view(session_id).await
    {
        tracing::warn!(
            session_id = %session_id,
            error = %e,
            "审批列表前宽视图对账失败（fail-open 照常返回列表）"
        );
    }
    let rows = match gate.inbox_by_session(session_id).await {
        Ok(rows) => rows,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    let items: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "requestId": r.request_id,
                "callId": r.call_id,
                "tool": r.tool,
                "preview": r.preview,
                "createdAt": r.created_at,
            })
        })
        .collect();
    ok_json(serde_json::json!({ "approvals": items }))
}

/// decide wake 钩子（窄兜底路径专用——审批链原生化对齐后降级）：goal 停靠轮的
/// 主唤醒面已由原生 ApprovalService.apply 承担（decide → run_store.wake，请求
/// 挂名 run + 同会话 Waiting 且 checkpoint AwaitingApproval 指纹命中的全部轮）；
/// 本钩子只覆盖收件箱缺席的窄形态（原生 decide 未命中、纯窄 decide_by_call 兜底
/// 写决定的停靠轮——submit 失败/服务未装配场景）。goal 挂点缺省（交互域会话/
/// 未启用 goal）no-op；按会话并发键唤醒 Waiting 停靠轮。失败仅 log 不阻断审批
/// 回执——审批写回已成功，wake 仅是加速器（停靠轮另有 wait 档自然到期兜底）。
async fn wake_parked_after_decide(state: &AppState, session_id: Uuid) {
    let Some(goal) = state.goal.as_ref() else {
        return;
    };
    match goal
        .lifecycle
        .wake_session_parked(&session_id.to_string())
        .await
    {
        Ok(n) if n > 0 => {
            tracing::info!(session = %session_id, woken = n, "审批决定后唤醒停靠轮");
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(session = %session_id, error = %e, "审批决定后唤醒停靠轮失败（不阻断回执）");
        }
    }
}

/// 等待项寻址结果（decide 成功后终态事件的元数据源）。
struct PendingTarget {
    session_id: Uuid,
    /// 等待项租户 / 属主（native 分流 `ApprovalScope` 三元组的另两元——`resolve_pending`
    /// 已做会话可写校验，此处只作寻址口径传给 `NativeControlPlane::approve_by_call`）。
    tenant_id: Uuid,
    owner_user_id: Uuid,
    /// 终态事件与前端交互卡的统一寻址键（SSE functionCallId）
    call_id: String,
    tool: String,
}

/// 等待项归属判定 + 元数据解析（Task 13 ledger ②；终审 F1 扩展双寻址）：先按
/// function_call_id 查 pending 归属（SSE callId 寻址优先），未命中且为 UUID 形态
/// 再按 request_id 查（桥登记键回落路径），最后原生收件箱兜底（③——窄等待项被
/// run 收尾清场后收件箱 open 请求仍在，缺失本寻址会让原生停靠项被 4101 拒批）。
/// 命中且 tenant==principal.tenant 且（owner==principal.user 或 admin）→
/// Some(target)；键双双查无 / 跨租户 / 非属主 / 非管理员一律 None（调用方落
/// 4101 幂等回执，防枚举探测）。
/// 等待项是否存在（按 id / call_id 双键，与 resolve_pending 同口径——含原生
/// 收件箱兜底 `native_ownership`）——用于区分「未知 id（4101 防探测）」与
/// 「已存在但无写权（403，spec §4.2）」。
async fn approval_pending_exists(state: &AppState, approval_id: &str) -> bool {
    if approval_id.is_empty() {
        return false;
    }
    if let Ok(rows) = db_entities::approval_pending::Entity::find()
        .all(state.db.conn())
        .await
        && rows.iter().any(|r| {
            r.function_call_id == approval_id
                || (Uuid::parse_str(approval_id).is_ok() && r.id.to_string() == approval_id)
        })
    {
        return true;
    }
    // 原生收件箱兜底：停靠在 native 审批服务（run store）的等待项不在
    // approval_pending 表——漏查会把原生决策误判为未知 id → 4101（rerun20 回归根因）
    if let Some(gate) = state.approval.as_ref()
        && gate
            .native_ownership(approval_id)
            .await
            .ok()
            .flatten()
            .is_some()
    {
        return true;
    }
    false
}

async fn resolve_pending(
    state: &AppState,
    p: &authn::AuthPrincipal,
    approval_id: &str,
) -> Option<PendingTarget> {
    if approval_id.is_empty() {
        return None;
    }
    // 归属判定（组织基座 Task 4.4 用户全局化）：等待项寻址全局唯一（id 是
    // UUID/全局 call_id），租户/属主过滤改为**会话可写**判定（审批回填是写
    // 操作——属主/admin/editor/manage_any 放行；其余 4101 同形幂等回执，防
    // 枚举探测口径不变）。
    let writable = |session: Uuid| {
        Box::pin(async move {
            match crate::context::load_session_ctx(state, p, session).await {
                Ok(c) => c.can_write(),
                Err(_) => false,
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>>
    };
    let gate = state.approval.as_ref()?;
    // ①② 窄等待行双键反查（call_id 优先 / request_id 回落）——db 直查不再经
    // 租户过滤的 list_pending（用户全局化后请求侧无租户上下文）；顺带取终态
    // 事件所需 (session, call_id, tool)
    if let Ok(rows) = db_entities::approval_pending::Entity::find()
        .all(state.db.conn())
        .await
    {
        for r in rows {
            let hit = r.function_call_id == approval_id
                || (Uuid::parse_str(approval_id).is_ok() && r.id.to_string() == approval_id);
            if hit && writable(r.session_id).await {
                return Some(PendingTarget {
                    session_id: r.session_id,
                    tenant_id: r.tenant_id,
                    owner_user_id: r.owner_user_id,
                    call_id: if r.function_call_id.is_empty() {
                        approval_id.to_string()
                    } else {
                        r.function_call_id
                    },
                    tool: r.tool,
                });
            }
        }
    }
    // ③ 原生收件箱兜底（审批链原生化对齐）：窄等待项被 run 收尾清场后
    // （attended clear_pending_approvals），收件箱 open 请求仍在——缺失本寻址
    // 会让原生停靠项被 4101 拒批（批准主路径不可达）。tool 取不到时留空（终态
    // 映射按空工具走 exec 口径）。
    if let Ok(Some((tenant, owner, session))) = gate.native_ownership(approval_id).await
        && writable(session).await
    {
        return Some(PendingTarget {
            session_id: session,
            tenant_id: tenant,
            owner_user_id: owner,
            call_id: approval_id.to_string(),
            tool: String::new(),
        });
    }
    None
}

/// decide 成功后的终态送达（SSE + transcript 落库行两路同源）：实时侧交互卡立即
/// 落定，回放侧经 approval_resolved 行落定——刷新不回退"等待审批"误导态（真机
/// 缺陷：点允许→刷新→又是审批按钮，终态不可见是回放侧成因）。
async fn emit_resolved(state: &AppState, target: &PendingTarget, outcome: &str, summary: &str) {
    let event = wire::SseEvent::ApprovalResolved {
        function_call_id: target.call_id.clone(),
        tool: target.tool.clone(),
        outcome: outcome.to_string(),
    };
    if let Err(error) = state
        .bus
        .publish_session_event(target.session_id, event)
        .await
    {
        tracing::warn!(error = %error, call_id = %target.call_id, "审批终态事件发布失败（决定面已写，旁路）");
    }
    let mut events = vec![transcript::NewSessionEvent {
        kind: transcript::EventKind::APPROVAL_RESOLVED,
        role: Some(transcript::EventRole::SYSTEM),
        agent_path: String::new(),
        text: Some(summary.to_string()),
        content_ref: None,
        content_digest: None,
        meta: Some(serde_json::json!({
            "functionCallId": target.call_id,
            "tool": target.tool,
            "outcome": outcome,
        })),
        input_tokens: None,
        output_tokens: None,
    }];
    if let Err(error) = state
        .transcript
        .append(target.session_id, &mut events)
        .await
    {
        tracing::warn!(error = %error, call_id = %target.call_id, "审批终态落库行写入失败（回放兜底缺席）");
    }
}

/// 窄表该 call 是否仍有**未决**行（P3 R2-2a/R2-2b 分流判据）：approve/ask-answer 的
/// native 分支收到 `approve_by_call → Ok(false)`（已决/已消费/CAS 输家/幽灵卡）时，
/// 只有窄表仍未决才回落 legacy 双寻址；已决或行已消失一律 4101 幂等回执。
/// （`QueryFilter::filter` UFCS——本文件已 import `futures::StreamExt`，裸 `.filter`
/// 会被解析到流 trait。）
async fn narrow_undecided_exists(state: &AppState, call_id: &str) -> bool {
    if call_id.is_empty() {
        return false;
    }
    sea_orm::QueryFilter::filter(
        db_entities::approval_pending::Entity::find(),
        sea_orm::sea_query::Condition::all()
            .add(db_entities::approval_pending::Column::FunctionCallId.eq(call_id))
            .add(db_entities::approval_pending::Column::DecisionJson.is_null()),
    )
    .one(state.db.conn())
    .await
    .map(|r| r.is_some())
    .unwrap_or(false)
}

/// 审批 allow/deny 终态（outcome=approved/denied；note 为用户自由文本——deny 时
/// 即拒绝理由、approve 时是备注）。ask 通道的 answered 终态由 ask-answer 端点
/// 经 [`emit_resolved`] 另行送达。
async fn emit_approval_resolved(
    state: &AppState,
    target: &PendingTarget,
    approved: bool,
    note: Option<&str>,
) {
    let outcome = if approved { "approved" } else { "denied" };
    let note = note.map(str::trim).filter(|s| !s.is_empty());
    let summary = match (approved, note) {
        (true, Some(n)) => n.to_string(),
        (true, None) => "已允许执行".to_string(),
        (false, Some(n)) => n.to_string(),
        (false, None) => "已拒绝".to_string(),
    };
    emit_resolved(state, target, outcome, &summary).await;
}

#[cfg(test)]
mod native_sse_filter_tests {
    use super::*;

    #[test]
    fn native_sse_filter_isolates_runs_and_none_locks_first_started() {
        use NativeSseFrameAction as A;
        let mut f1 = NativeSseFilter {
            target: Some("r1".into()),
            foreign_started: false,
        };
        assert_eq!(
            f1.apply(&wire::SseEvent::TextDelta { delta: "d1".into() }),
            A::Forward
        );
        assert_eq!(
            f1.apply(&wire::SseEvent::RunFinished {
                run_id: "r0".into()
            }),
            A::DropOnly
        );
        assert_eq!(
            f1.apply(&wire::SseEvent::RunStarted {
                run_id: "r2".into()
            }),
            A::DropOnly
        );
        assert_eq!(
            f1.apply(&wire::SseEvent::TextDelta {
                delta: "leak-delta".into()
            }),
            A::DropOnly
        );
        assert_eq!(
            f1.apply(&wire::SseEvent::RunFinished {
                run_id: "r1".into()
            }),
            A::ForwardAndClose
        );

        // expected=None 时若先见 RunStarted，则锁定 r9，非 r9 终态不提前关。
        let mut f2 = NativeSseFilter {
            target: None,
            foreign_started: false,
        };
        assert_eq!(
            f2.apply(&wire::SseEvent::RunStarted {
                run_id: "r9".into()
            }),
            A::Forward
        );
        assert_eq!(f2.target.as_deref(), Some("r9"));
        assert_eq!(
            f2.apply(&wire::SseEvent::RunFinished {
                run_id: "r8".into()
            }),
            A::DropOnly
        );
        assert_eq!(
            f2.apply(&wire::SseEvent::RunFinished {
                run_id: "r9".into()
            }),
            A::ForwardAndClose
        );
    }

    #[test]
    fn native_sse_filter_none_target_first_terminal_closes_and_stream_polls_deleted_session() {
        use NativeSseFrameAction as A;
        let mut f3 = NativeSseFilter {
            target: None,
            foreign_started: false,
        };
        // 尚未锁定任何 run（始终无 RunStarted）→ 第一个到达终态帧直接 ForwardAndClose，不永久挂死。
        assert_eq!(
            f3.apply(&wire::SseEvent::RunInterrupted {
                run_id: "biz-x".into(),
                reason: "r".into(),
            }),
            A::ForwardAndClose
        );
    }

    #[tokio::test]
    async fn native_sse_stream_bridge_closes_eof_when_session_row_deleted() {
        // 直接验证桥任务 + 会话存活周期分支（不经终态帧）：会话行删除后 ≤3s 输出流 EOF。
        let org = crate::test_support::minimal_org().await;
        let project = db_entities::fixtures::seed_project(
            org.state.db.conn(),
            org.tenant,
            org.team,
            org.user,
        )
        .await;
        let provider = db_entities::fixtures::seed_provider(
            org.state.db.conn(),
            org.tenant,
            org.team,
            org.user,
        )
        .await;
        let sid = org
            .state
            .sessions
            .create(
                org.tenant,
                org.team,
                org.user,
                Some("sse-probe"),
                None,
                1,
                project,
                provider,
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("create session: {e}"));
        let db = org.state.db.clone();

        let (tx, rx) = tokio::sync::mpsc::channel::<wire::SseEvent>(16);
        let mut stream = Box::pin(native_async_stream_sse(
            Some("r1".into()),
            rx,
            Some((db.clone(), sid)),
        ));
        tx.send(wire::SseEvent::TextDelta { delta: "d".into() })
            .await
            .unwrap_or_else(|e| panic!("send: {e}"));
        let first = tokio::time::timeout(
            Duration::from_millis(200),
            futures::StreamExt::next(&mut stream),
        )
        .await;
        assert!(matches!(first, Ok(Some(Ok(_)))), "会话存活时应收到非终态帧");
        // 硬删 sessions 行（不发任何终态帧到 bus）→ 500ms 周期检查应触发 EOF。
        org.state
            .sessions
            .purge(org.tenant, sid)
            .await
            .unwrap_or_else(|e| panic!("purge session: {e}"));
        let eof = tokio::time::timeout(
            Duration::from_secs(3),
            futures::StreamExt::next(&mut stream),
        )
        .await;
        assert!(
            matches!(eof, Ok(None)),
            "会话行删除后流必须在有限时间内 EOF（返回 None）：{eof:?}"
        );
        drop(stream);
        drop(tx);
        db.close().await;
    }
}
