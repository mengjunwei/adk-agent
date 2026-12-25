//! AgentService 会话面：run/steer/cancel/approve + EventSink（设计 §5 生命周期）。
//!
//! 红线（Task 8 审查）：
//! 1. `SessionLeaseGuard` 无 Drop——租约凭据以 `Option<SessionLeaseGuard>` 外置于 `run`、
//!    `run_locked` 借用（runtime 登记时 take）；装配期任何 `?` 提前返回租约仍在
//!    Option 里，收尾统一显式 `SessionLease::release`。panic 路径无法 async 释放，
//!    依赖 TTL（600s）过期自愈。
//! 2. dashmap Ref 不跨 await——`SessionTable` 取快照（clone 出 runner 等所需值）后再 await。
//!
//! 错误语义（契约 A）：会话冲突 4002（Conflict）、模型不可用 4301（ModelUnavailable）、
//! run 非活跃 4101（RunNotActive；cancel 幂等面以 Ok(false) 表达）、LLM 上游 6002
//! （唯一出口 llm::adk_error_envelope，run 启动失败与流内错误同源同出口）。
//! `AppError` 无 Clone：错误收尾用 `ErrorEnvelope::from(&AppError)`（借用映射）构造信封。
use std::sync::Arc;
use std::time::Duration;

use crate::deps::SessionLeaseGuard;
use adk_core::{Content, Event, EventTextDeltas};
use futures::StreamExt;
use tools::{AdkConfirmationBridge, ApprovalCtx, ApprovalDecision};
use transcript::EventKind;
use util::{AppError, AppResult, ErrorEnvelope};
use uuid::Uuid;

use crate::builder::{AgentBuildContext, build_agent, build_runner};
use crate::deps::{AgentDeps, RunInput};
use crate::identity::identity_of;
use crate::runtime::{AgentService, SessionRuntime, SessionTable};
use crate::soft_finish::SoftFinishAgent;
use crate::translate::{Outbound, plan, row_lifecycle, sse_of_error};
use adk_session::SessionService as _;

/// SSE 下发面（L4 http-api 实现；测试用 Vec 捕获）。
#[async_trait::async_trait]
pub trait EventSink: Send {
    async fn send(&mut self, ev: wire::SseEvent) -> AppResult<()>;
}

/// pump 的终止形态（run 收尾据此发终态 SSE，避免错误事件重复下发）。
enum PumpOutcome {
    /// 流自然结束且未被中断 → RunFinished。
    Completed,
    /// 流以 interrupted 事件结束 → RunInterrupted。
    Interrupted,
    /// 挂起收尾（C2 修复）：流内出现确认事件（actions.tool_confirmation 携带，
    /// 框架镜像 llm_agent.rs:282-297 confirmation_event 同事件形态）→ run 以
    /// RunInterrupted{reason: RUN_HELD_REASON} 收尾且**不清审批等待表**——卡与
    /// 等待项存活到回填后的 resume run。
    Held,
    /// 失败：err 上抛；notified=true 表示 pump 内已下发过 RunError SSE（收尾不再重复）。
    Failed { err: AppError, notified: bool },
}

/// guard 续租任务句柄（F-5 修复）：run/resume 执行期按 ttl/3 周期对会话 guard
/// 续租——互斥域本义恢复（run 时长不再受 guard TTL 硬上限，单 run 上限由
/// runLimits/迭代上限承担），宕机/panic 残留 guard 仍靠 TTL 过期自愈（续租
/// 任务随 run 消亡）。正常收尾显式 `stop`（先停续租再释放 guard，防「释放后
/// 续租」噪声）；run 任务 panic/提前 `?` 退出时 Drop 兜底 cancel——续租不得与
/// 死 run 脱钩（否则 panic 残留续租把 guard 永久续命，TTL 自愈失效、会话
/// 死锁 4002）。
pub struct LeaseRenewal {
    stop: Option<tokio_util::sync::CancellationToken>,
}

impl LeaseRenewal {
    /// 停止续租任务（run/resume 收尾必调）。
    pub fn stop(&mut self) {
        if let Some(t) = self.stop.take() {
            t.cancel();
        }
    }
}

impl Drop for LeaseRenewal {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 装配产物：RunStarted 之前的全部构件一次性产出（AgentBuildContext 不可 Clone，
/// 模型/压缩档在 assemble 内按需构造两份；流消费段直接消费，不再有可失败步骤）。
struct Assembled {
    window: u64,
    identity: adk_core::AdkIdentity,
    runner: Arc<adk_runner::Runner>,
    run_config: adk_core::RunConfig,
    user_content: Content,
    /// 当轮团队工具集产物（容量面板分解测量消费——skill 桶字符数 + 工具集）
    team_tools: std::sync::Arc<crate::deps::TeamTools>,
}

impl AgentService {
    /// 执行一次 run：租约 → 模型解析/装配 → Runner 流式消费 → 翻译下发 + 落库。
    /// `team_id`：会话归属团队（组织基座 Task 3.1——工具集按团队解析的事实源）。
    pub async fn run(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        input: RunInput,
        sink: &mut dyn EventSink,
    ) -> AppResult<()> {
        // ① 会话互斥（跨进程租约；None = 已被占用 → 4002）。TTL 来自装配注入
        //（AgentDeps.lease_ttl ← [ha].session_lease_ttl_secs，缺省 600s）
        let mut guard = Some(
            self.deps()
                .leases
                .acquire(session_id, owner_user_id, self.deps().lease_ttl)
                .await?
                .ok_or_else(|| AppError::Conflict("会话已有活跃 run".into()))?,
        );
        // P1 H-1 跨队列 TOCTOU 栅栏：本 guard 持有期间 native submit 抢不到同一把锁，
        // 若此前已有 native 非终态行已提交，这里在本地执行前中止并释放 guard。
        if let Some(cross) = &self.deps().native_cross_guard
            && let Err(e) = cross.check_legacy_can_start(session_id).await
        {
            if let Some(g) = guard.take() {
                let _ = self.deps().leases.release(g).await;
            }
            return Err(e);
        }

        // ② 进程内视图二次确认（快照后立即结束 Ref，不跨 await——红线 2）
        if self
            .runtimes()
            .get(session_id)
            .map(|rt| rt.is_busy())
            .unwrap_or(false)
        {
            if let Some(g) = guard.take() {
                let _ = self.deps().leases.release(g).await;
            }
            return Err(AppError::Conflict("会话已有活跃 run".into()));
        }

        // ②' attended durable 镜像（HA H2）：enqueue（并发键 Reject=跨节点单活跃
        // 事实源，Conflict 归 4002 并释放 guard）+ claim（本节点认领取得 fencing
        // epoch）+ 心跳 spawn。存储故障/被抢降级 Ok(None)=内存簿记照常执行（记忆
        // 域外的旁路面，不阻断 run）；Conflict 路径先释 guard 再上抛（跳过 ④）。
        let attended = match &self.deps().attended_runs {
            Some(durable) => match durable
                .begin(tenant_id, owner_user_id, session_id, &input)
                .await
            {
                Ok(Some(claim)) => {
                    let heartbeat = durable.spawn_heartbeat(&claim);
                    Some(crate::durable::AttendedClaim { claim, heartbeat })
                }
                Ok(None) => None,
                Err(e) => {
                    if let Some(g) = guard.take() {
                        let _ = self.deps().leases.release(g).await;
                    }
                    return Err(e);
                }
            },
            None => None,
        };

        // ②'' guard 执行期续租（F-5）：run 时长不再受 guard TTL 硬上限（互斥域
        //    本义恢复——runLimits 承担上限）；panic/提前退出由 LeaseRenewal Drop
        //    兜底取消——续租不与死 run 脱钩（否则 panic 残留续租使 TTL 自愈失效、
        //    会话死锁 4002）。owner 取 guard 自带凭据（集群 NodeScopedSessionLease
        //    以节点 UUID 覆写 acquire 的 owner 入参——凭据 owner 才是真实持有者，
        //    用 owner_user_id 会在集群下续租恒 stale）。
        let mut renewal = guard
            .as_ref()
            .map(|g| self.spawn_guard_renewal(session_id, g.owner, g.generation));

        // ③ 主体（resolve/装配/流消费/收尾）。guard 以 Option 外置、run_locked 借用：
        //    装配期任何 `?` 提前返回时 guard 仍在 Option 里，④ 统一释放（审查 C2：
        //    按值 move 进 run_locked 会在 runtime 插入前泄漏租约，同会话后续 run 全 4002）
        let outcome = self
            .run_locked(
                tenant_id,
                team_id,
                owner_user_id,
                session_id,
                input,
                &mut guard,
                attended,
                sink,
            )
            .await;
        // ④ 统一清理（红线 1）：先停 guard 续租（F-5——释放后续租会产生 stale
        //    噪声）；guard 未被取走 = 未走到 runtime 登记（装配失败）→ 就地释放；
        //    已被取走 = 随 runtime 条目持有 → remove 后释放
        if let Some(r) = renewal.as_mut() {
            r.stop();
        }
        if let Some(g) = guard.take() {
            let _ = self.deps().leases.release(g).await;
        } else if let Some(g) = self.runtimes().remove(session_id).and_then(|rt| rt.lease) {
            let _ = self.deps().leases.release(g).await;
        }
        outcome
    }

    /// 已持租约的 run 主体；租约凭据经 `guard` 外置（登记 runtime 时 take），装配期
    /// 提前返回不触碰租约。`attended`：本轮 durable 镜像凭据（HA H2，None=域关闭
    /// /降级放行）——装配成功后补 runtime 登记 + checkpoint，终态统一 settle。
    #[allow(clippy::too_many_arguments)]
    async fn run_locked(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        input: RunInput,
        guard: &mut Option<SessionLeaseGuard>,
        attended: Option<crate::durable::AttendedClaim>,
        sink: &mut dyn EventSink,
    ) -> AppResult<()> {
        // 本 run 生命周期起点（审批清场的 created_at 收窄键——见 clear_pending_approvals）
        let run_started_at = chrono::Utc::now();
        // ⓪ run 前预压缩（best-practices §3.5，尽力而为不阻断）：读 usage 种子 +
        //    字符估算，超阈值先摘要压缩落库再放行 runner。独立 resolve 一次拿窗口与
        //    provider（不改 assemble 签名；多一次三级解析查询，成本可接受）。
        if let Ok(resolved) = self
            .deps()
            .resolver
            .resolve(tenant_id, input.model_override, session_id)
            .await
            && let Ok(llm) = llm::ProviderFactory::build(&resolved)
        {
            let identity = identity_of(tenant_id, owner_user_id, session_id)?;
            let report = crate::precompact::precompact_if_needed(
                &self.deps().sessions,
                &identity,
                resolved.context_window,
                llm,
            )
            .await;
            if report.compacted {
                tracing::info!(
                    session_id = %session_id,
                    estimated = report.estimated,
                    threshold = report.threshold,
                    "run 前预压缩已执行"
                );
            }
        }
        // ①-⑥ 装配段（模型解析/ProviderFactory/agent+runner/runtime 登记/user turn）。
        // 审查 I-1：装配失败时 RunStarted 尚未发出、sink 无任何帧——http-api 桥接任务
        // 挂在 bus 接收器 recv 上，客户端 SSE 流永不 EOF（生产"未配置模型"首次 run 即
        // 触发）。统一在此补发 RunError 终态帧后再返回 Err：装配失败必然未发过任何
        // 终态（无去重顾虑，直接发），桥接任务收到终态帧即关流。
        let asm = match self
            .assemble(tenant_id, team_id, owner_user_id, session_id, &input, guard)
            .await
        {
            Ok(a) => a,
            Err(e) => {
                // 信封出口与流内错误同源（借用映射，AppError 无 Clone）；trace_id 与
                // 三臂终态同源补齐。下发失败（客户端已断连）仅吞错——原始装配错误必须
                // 原样上抛供调用方归位 HTTP 状态（http-api 侧 warn 分支保留为双保险）。
                let mut envelope = ErrorEnvelope::from(&e);
                envelope.trace_id = input.trace_id.clone();
                // B1 兜底：装配失败 Runner 流未建立，用户消息未被 Runner 写入——
                // 先落用户行再落错误行（刷新回放顺序：消息在上、错误条在下）。
                if let Ok(identity) = identity_of(tenant_id, owner_user_id, session_id) {
                    self.persist_user_turn_on_failure(
                        &identity,
                        session_id,
                        &input,
                        run_started_at,
                    )
                    .await;
                }
                let assemble_error = ErrorEnvelope::from(&e).message;
                let _ = self
                    .emit(
                        session_id,
                        sink,
                        wire::SseEvent::RunError {
                            run_id: input.run_id.clone(),
                            envelope: envelope.clone(),
                        },
                        row_lifecycle(EventKind::RUN_ERROR, &input.run_id, Some(envelope.message)),
                    )
                    .await;
                // attended 收尾（HA H2）：装配失败=零进展错误终态——durable 判死
                //（retryable:false），不留 claim 给恢复 worker 复活已报错的 run
                if let (Some(a), Some(durable)) = (&attended, self.deps().attended_runs.as_deref())
                {
                    a.settle(
                        durable,
                        adk_core::run_store::RunOutcome::Failed {
                            error: format!("装配失败：{assemble_error}"),
                            retryable: false,
                            backoff: None,
                        },
                    )
                    .await;
                }
                return Err(e);
            }
        };

        // ⑦ 生命周期：RunStarted（失败=客户端断连/桥退场——attended settle
        // Cancelled，不留 claim 给恢复面复活用户已离场的 run）
        if let Err(e) = self
            .emit(
                session_id,
                sink,
                wire::SseEvent::RunStarted {
                    run_id: input.run_id.clone(),
                },
                row_lifecycle(EventKind::RUN_STARTED, &input.run_id, None),
            )
            .await
        {
            if let (Some(a), Some(durable)) = (&attended, self.deps().attended_runs.as_deref()) {
                a.settle(durable, adk_core::run_store::RunOutcome::Cancelled)
                    .await;
            }
            return Err(e);
        }

        // ⑥' attended 补登记 + 进展前 checkpoint（HA H2）：runtime attended_run_id
        // 供 cancel 面 request_cancel 寻址；checkpoint 先落引用再动会话（框架恢复
        // 语义——接管续跑从 checkpoint 重放）。尽力而为：失败仅 warn 不阻断。
        if let Some(a) = &attended {
            self.runtimes().with_mut(session_id, |rt| {
                rt.attended_run_id = Some(a.claim.record.run_id.clone())
            });
            if let Some(durable) = self.deps().attended_runs.as_deref() {
                durable
                    .checkpoint_session(&a.claim, session_id, &input.run_id)
                    .await;
            }
        }
        // ⑥'' 心跳 lost 旗标消费 watcher（F-3）：cancel_requested（跨节点取消）
        // 或 stale epoch（租约被他节点接管）时本地 interrupt 收流——跨节点取消对
        // 存活 run 生效，本节点不再把已取消/已易主的 run 跑完。
        let lost_watcher = attended
            .as_ref()
            .map(|a| self.spawn_lost_watcher(session_id, &a.heartbeat));

        // ⑧ 流式消费 + 翻译下发（拆构装配产物：identity 借用与 user_content move 并存）
        let Assembled {
            window,
            identity,
            runner,
            run_config,
            mut user_content,
            team_tools,
        } = asm;
        // board 消费端注入（best-practices §12.5，形态 1）：runner 就绪后、pump 前
        // 一次性 drain ≤8 条信封 + digest 引导行追加为本轮 user turn 的文本 parts
        // ——at-most-once（drain 即标记 consumed），此点失败窗口最小（runner 已就绪，
        // 注入内容随本轮 user turn 正常落库）。
        if let Some(board) = &self.deps().board {
            // board pending 面三方言升 Uuid 键（返工对照：WSL 集成测试发现 #4——
            // pending_injections.session_id 与 sessions.id 同型），直传 Uuid 不再
            // 绕字符串
            if let Some(digest) = board.board_digest(owner_user_id, session_id).await {
                user_content
                    .parts
                    .push(adk_core::Part::Text { text: digest });
            }
            for (_, envelope) in board
                .drain_pending(session_id, board::DRAIN_LIMIT_PER_RUN)
                .await
            {
                user_content
                    .parts
                    .push(adk_core::Part::Text { text: envelope });
            }
        }
        // 容量面板七桶分解测量（请求前本地测量，fail-open——恒返回七桶，桶内
        // 失败记 0，绝不影响 run；展示数据与 provider usage 两套口径并存）。
        // 会话快照一次装载（state 视图供工具面按激活态枚举 + 事件历史投影），
        // 读取失败按空会话继续（新会话首轮同形态）。
        let breakdown = self
            .measure_breakdown(&identity, &user_content, &team_tools)
            .await;
        let outcome = self
            .pump(
                &identity,
                session_id,
                &input,
                user_content,
                window,
                runner,
                run_config,
                breakdown,
                sink,
                run_started_at,
            )
            .await;
        if let Some(w) = &lost_watcher {
            w.cancel();
        }

        // ⑨ 收尾事件（每个终止形态只发一次终态 SSE）。
        // cancel() 已命中时即使流干净结束（adk 取消检查点静默 return）也按中断收尾。
        let was_cancelled = self
            .runtimes()
            .get(session_id)
            .map(|rt| rt.cancelled)
            .unwrap_or(false);
        // ⑨' attended durable 终态（HA H2）：Completed→Completed / Failed→
        // Failed{retryable:false}（恢复面不复活已报错的 run）/ 挂起·中断·取消→
        // Cancelled（等待连续性由审批域表承载——resume run 是全新 durable run）。
        // 心跳随 settle 停止；fencing 拒绝（stale epoch）只 warn 不覆盖新主。
        // F-3：心跳 lost（cancel_requested/stale）即使本地 interrupt 未及收流
        //（pump 收尾的毫秒窗），durable 侧也按取消收口——框架 finish 的 Completed
        // 分支不受 cancel_requested 影响，必须此处显式归 Cancelled（否则跨节点
        // 取消下 run 照常跑完且 durable 以 Completed 收口，用户拿 4101 回执但
        // 计费已完整发生）。
        let hb_lost = attended.as_ref().is_some_and(|a| a.heartbeat.lost());
        if let (Some(a), Some(durable)) = (&attended, self.deps().attended_runs.as_deref()) {
            let durable_outcome = match (&outcome, was_cancelled || hb_lost) {
                (PumpOutcome::Completed, false) => adk_core::run_store::RunOutcome::Completed(
                    serde_json::json!({ "run_id": input.run_id }),
                ),
                (PumpOutcome::Failed { err, .. }, false) => {
                    // AppError 无 Clone 且 message 非公有一一细节经借用映射信封取
                    adk_core::run_store::RunOutcome::Failed {
                        error: ErrorEnvelope::from(err).message,
                        retryable: false,
                        backoff: None,
                    }
                }
                _ => adk_core::run_store::RunOutcome::Cancelled,
            };
            a.settle(durable, durable_outcome).await;
        }
        // ⑩ 统一清场（审批 pending 兜底取消，I2）前置到三臂终态之前：三臂 emit 的 `?`
        // 短路（SSE 客户端断连）不得跳过清场滞留幽灵 pending（终审必修项①）。pump 已
        // 返回即桥已退出、不会再产生新 pending，前置清场语义等价；清场失败仅告警，
        // 不影响 outcome 返回。挂起收尾（Held）例外：等待表条目是 REST approve 回填
        // 的寻址事实源，必须存活到回填后的 resume run（C2 修复——原实现 run 以
        // interrupted 收尾即清场，前端回填永远 4101）。
        // **只清本 run 的行**（兄弟互杀修复）：其它 run 挂起中、等用户决定的等待项
        // 不得被顺手清掉——真机：两个待审批，批第一个后其 resume run 收尾把第二个
        // 的行也取消了（整会话清场），第二个永远 4101。行的 run_id 维度不齐（shell
        // 登记 ctx.invocation_id、桥登记 input.run_id），故双键：run_id 等于本 run
        // 输入、或 created_at 在本 run 生命周期内（本 run 新登记的幽灵）。
        if !matches!(outcome, PumpOutcome::Held) {
            self.clear_pending_approvals(tenant_id, session_id, &input.run_id, run_started_at)
                .await;
        }
        // ⑪ 三臂终态（每个终止形态只发一次终态 SSE）
        match outcome {
            PumpOutcome::Completed if !was_cancelled => {
                self.emit(
                    session_id,
                    sink,
                    wire::SseEvent::RunFinished {
                        run_id: input.run_id.clone(),
                    },
                    row_lifecycle(EventKind::RUN_FINISHED, &input.run_id, None),
                )
                .await?;
                Ok(())
            }
            PumpOutcome::Failed { err, notified } if !was_cancelled => {
                if !notified {
                    // 统一信封出口：借用映射（AppError 无 Clone）；细节不透出。
                    // trace_id 与流内 sse_of_error 同源（审查 M3）
                    let mut envelope = ErrorEnvelope::from(&err);
                    envelope.trace_id = input.trace_id.clone();
                    self.emit(
                        session_id,
                        sink,
                        wire::SseEvent::RunError {
                            run_id: input.run_id.clone(),
                            envelope: envelope.clone(),
                        },
                        row_lifecycle(EventKind::RUN_ERROR, &input.run_id, Some(envelope.message)),
                    )
                    .await?;
                }
                Err(err)
            }
            // 其余终局统一按中断收尾：cancel 命中（含流静默收束/带错终止）、上游
            // interrupted 事件，或挂起等待审批（Held——reason 携带稳定标记供前端
            // 区分挂起与真实中断，C2 修复）
            PumpOutcome::Interrupted
            | PumpOutcome::Completed
            | PumpOutcome::Held
            | PumpOutcome::Failed { .. } => {
                let reason = if was_cancelled {
                    "用户取消".to_string()
                } else if matches!(outcome, PumpOutcome::Held) {
                    wire::RUN_HELD_REASON.to_string()
                } else {
                    "上游中断".to_string()
                };
                self.emit(
                    session_id,
                    sink,
                    wire::SseEvent::RunInterrupted {
                        run_id: input.run_id.clone(),
                        reason: reason.clone(),
                    },
                    row_lifecycle(EventKind::RUN_INTERRUPTED, &input.run_id, Some(reason)),
                )
                .await?;
                Ok(())
            }
        }
    }

    /// 装配段（RunStarted 之前的全部可失败步骤统一收口）：模型三级解析 → provider
    /// 构造 → agent/runner 装配 → runtime 登记（租约凭据转移）→ 审批桥 → user turn。
    /// 失败即未发出过任何 SSE，由 run_locked 统一补发 RunError 终态帧（审查 I-1）。
    async fn assemble(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        input: &RunInput,
        guard: &mut Option<SessionLeaseGuard>,
    ) -> AppResult<Assembled> {
        // 工具集按团队解析（组织基座 Task 3.1）：ToolsetSource 消费当轮
        // (team_id, tenant_id)——聚合工具集与 skill 指令块字符数随团队变化。
        let team_tools = self.deps().tools.tools_for(team_id, tenant_id).await?;
        // 模型三级解析（请求级 → 会话级 → 全局默认；全链路租户维度）
        // 失败归 4301 MODEL_UNAVAILABLE（审查 I4-1）——**内层点名文案保留**：
        // db_source 的「绑定供应商不存在或已删除…请重选」等不得被固定文案吞掉
        // （W-NEW-07：|_| 销毁内层曾致错误条退化为天书「模型不可用」）
        let resolved = self
            .deps()
            .resolver
            .resolve(tenant_id, input.model_override, session_id)
            .await
            .map_err(|e| match e {
                // 解析域错误（4301/1001 两形态）统一归位 4301 并携带内层文案
                AppError::ModelUnavailable(m) => AppError::ModelUnavailable(m),
                AppError::Invalid(m) => AppError::ModelUnavailable(m),
                other => other,
            })?;
        // provider 构造（test-support 下 mock 优先；失败同样归 4301）。
        // 会话 settings.thinkingLevel 接通（④，QA ②-1 对齐）：解析 ThinkingPlan
        // 下发 ProviderFactory（client 侧 Default 不带参 / Off 关闭思考）+ Level 档
        // 经 agent before_model_callback 写请求级 typed config.effort。
        let thinking_plan =
            crate::thinking::session_thinking_plan_from_db(&self.deps().db, tenant_id, session_id)
                .await;
        let thinking_effort = thinking_plan.request_effort();
        let llm = llm::ProviderFactory::build_with_thinking_plan(&resolved, thinking_plan)
            .map_err(|_| AppError::ModelUnavailable("模型不可用".into()))?;

        // 装配（AgentBuildContext 持 Box<dyn> 不可 Clone，模型/压缩档按需构造两份）
        let window = resolved.context_window;
        // 动态窗口槽（best-practices §3.6）：get_context_remaining 闭包读这里
        if let Some(slot) = &self.deps().window_slot {
            crate::window::write_window_slot(
                slot,
                crate::window::WindowSeed {
                    context_window: resolved.context_window,
                    model_id: resolved.model_id,
                },
            );
        }
        let identity = identity_of(tenant_id, owner_user_id, session_id)?;
        let agent_ctx = self.build_context(
            tenant_id,
            &resolved,
            llm.clone(),
            &team_tools,
            thinking_effort,
        );
        let agent = build_agent(agent_ctx).await?;
        // 软收尾 wrapper（best-practices §2.2）：捕获超限/空轮两类硬 Err，追加
        // 禁工具总结轮把上下文价值保住（取消时随流 drop 自然跳过，不花额外调用）
        let agent = SoftFinishAgent::wrap(Arc::new(agent), llm.clone())?;
        let runner_ctx =
            self.build_context(tenant_id, &resolved, llm, &team_tools, thinking_effort);
        // 记忆挂点（`[memory]` 域）：共享后端（deps.memory，装配期构造一次）+
        // 每 run 适配器构造期绑定 (租户,人,项目) 三键身份（memory_identity 隔离
        // 映射；与会话 AdkIdentity 同源同形，隔离边界一致；team_id 预留）。项目
        // 键取数=session_project_id 租户网关点查 sessions.project_id（必选语义
        // P2 决策①）——同用户跨项目记忆互不可见；行缺失/查询失败防御退化
        // None=全局档双键（debug 记录，不阻断 run）。None=域关闭零挂载
        //（enabled=false 缺省形态，不发生取数点查）。
        let runner_ctx = runner_ctx.with_memory(match self.deps().memory.as_ref() {
            Some(svc) => {
                let mem_project =
                    crate::memory::session_project_id(&self.deps().db, tenant_id, session_id).await;
                let mid = crate::memory::memory_identity(
                    tenant_id,
                    owner_user_id,
                    Some(team_id),
                    mem_project,
                );
                let adapter = adk_memory::MemoryServiceAdapter::new(
                    svc.clone(),
                    mid.app_name.clone(),
                    mid.user_id,
                );
                let adapter = match mid.project_id {
                    Some(pid) => adapter.with_project_id(pid),
                    None => adapter,
                };
                Some(Arc::new(adapter) as Arc<dyn adk_core::Memory>)
            }
            None => None,
        });
        let runner = build_runner(
            agent,
            self.deps().sessions.clone() as Arc<dyn adk_session::SessionService>,
            runner_ctx,
        )
        .await?;
        let runner = Arc::new(runner);

        // 登记会话运行时（租约凭据随条目存放，收尾统一释放）
        self.runtimes().insert(SessionRuntime {
            session_id,
            model_id: resolved.model_id,
            runner: runner.clone(),
            run_token: Some(input.run_id.clone()),
            cancelled: false,
            lease: guard.take(),
            // attended durable run id（HA H2）：run_locked ⑥' 补登记（assemble
            // 不感知 attended 面）
            attended_run_id: None,
        });

        // 审批桥（REST approve 回填的轮询通道）
        // 治理审计接线（对账裁定项二）：RunConfig.audit 挂框架 AuditTrail——
        // governed path 自动记录每次工具决定（Allowed/Denied/ApprovalRequired）
        // 与审批决定（Approved/Rejected），经审计适配器落 audit_logs 表。
        // None（deps 未注入）= 审计旁路，行为不变。
        let mut run_config = adk_core::RunConfig {
            audit: self.deps().audit.clone(),
            // 确认等待无超时拒绝（docs/approval-timeout-semantics.md）：框架对
            // handler 的等待上限到点后 drop 等待 future，且在 approval_store 在场 +
            // 默认 deny_on_confirmation_timeout=false 时把调用转 **held**（spec 3.3
            // §7.3）——run 以等待收尾、等待行保留供 REST 回填，绝不自动拒绝。
            // 该值只是"内联等多久再挂起"的窗口（生产 120s / 测试 30s）。
            tool_confirmation_timeout: self.deps().approval_timeout,
            ..adk_core::RunConfig::default()
        };
        if let Some(store) = &self.deps().approvals {
            let bridge = AdkConfirmationBridge::new(
                store.clone(),
                ApprovalCtx {
                    tenant_id,
                    // 等待项属主=会话属主（Task 13：端点归属过滤事实源——owner==user
                    // 或 admin 才可回填；http-api approve/ask-answer 经 ownership 查询判定）
                    owner_user_id,
                    session_id,
                    run_id: input.run_id.clone(),
                },
            );
            run_config.tool_confirmation_handler = Some(Arc::new(bridge));
            // 原生审批服务接入（审批链原生化对齐）：RunConfigBuilder::approval_service
            // 语义（store 一并装）——governed 停靠自动 submit_call 进收件箱、恢复扫描
            // has_decision 命中原生决策面。attended 非持久 run 无 durable_run_id，决策
            // apply 的 run 唤醒面对其无对象（停靠唤醒经前端 resume run 补丁承载，登记
            // 后续清理评估）；未装配（服务 None）时跳过，行为不变。
            if let Some(service) = store.native_service() {
                run_config.approval_store = service.approval_store();
                run_config.approval_service = Some(service);
            }
        }
        // board 板工具注入（二期 board P4）：deps.board=Some 时以 per-session 身份
        // 构造板工具集经 runtime_toolsets 注入（RunConfig 一等公民，context.rs:1645
        // "available only for this invocation"——身份构建期绑定不可伪造）
        if let Some(store) = &self.deps().board {
            let identity = board::BoardIdentity {
                tenant_id,
                user_id: owner_user_id,
                session_id,
            };
            let mut reg = tools::ToolRegistry::new().with_name("board");
            for t in board::tools::create_board_tools(store.clone(), identity) {
                reg.register(t);
            }
            run_config
                .runtime_toolsets
                .push(adk_core::RuntimeToolset::new(Arc::new(reg)));
        }

        // 子代理四工具注入（subagent P3 Task 4）：装配槽已注入宿主时经框架
        // SubagentTools 注入 runtime_toolsets（governed path 自动——确认门可对
        // start_subagent 要求审批，审计/预算 carve/from_tool_context 全自动；
        // 无身份手工注入——四工具经 from_tool_context 自动取 scope/tracker/幂等键）
        push_subagent_toolsets(
            &mut run_config,
            self.deps().subagent.get(),
            self.deps().approvals.clone(),
        );

        // user turn 组装（消息文本 + 附件归一化）
        let user_content = self.user_content(input).await?;

        Ok(Assembled {
            window,
            identity,
            runner,
            run_config,
            user_content,
            team_tools,
        })
    }

    /// run 收尾统一清场：取消**本 run**残留的审批 pending（此处兜底正常结束/异常
    /// 终止/用户取消三条路上未走到确认回路的幽灵 pending，审查 I2）。
    ///
    /// 收窄口径（兄弟互杀修复）：只动 ① run_id 等于本 run 输入的行（桥登记键）或
    /// ② created_at 在本 run 生命周期内的行（shell/ask 以 invocation_id 登记，键
    /// 维度不齐，用创建时间收窄）。其它 run 挂起中、等用户决定的等待项一律不动
    /// （真机缺陷：批掉第一个审批后其 resume run 收尾把第二个还在等的行也取消，
    /// 第二个永远 4101）。
    async fn clear_pending_approvals(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        run_id: &str,
        run_started_at: chrono::DateTime<chrono::Utc>,
    ) {
        let Some(store) = &self.deps().approvals else {
            return;
        };
        match store.list_pending(tenant_id, Some(session_id)).await {
            Ok(pending) => {
                for req in pending {
                    let mine = req.run_id == run_id || req.created_at >= run_started_at;
                    if !mine {
                        continue;
                    }
                    if let Err(e) = store.cancel_pending(&req.function_call_id).await {
                        tracing::warn!(
                            session_id = %session_id,
                            function_call_id = %req.function_call_id,
                            error = %e,
                            "run 收尾清理审批 pending 失败"
                        );
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    session_id = %session_id,
                    error = %e,
                    "run 收尾拉取审批 pending 列表失败"
                );
            }
        }
    }

    /// Runner 流消费主循环：翻译产出逐一落库/下发；流错误经唯一信封出口转 RunError。
    #[allow(clippy::too_many_arguments)]
    async fn pump(
        &self,
        identity: &adk_core::AdkIdentity,
        session_id: Uuid,
        input: &RunInput,
        user_content: Content,
        window: u64,
        runner: Arc<adk_runner::Runner>,
        run_config: adk_core::RunConfig,
        breakdown: Vec<wire::dto::ContextBreakdownItem>,
        sink: &mut dyn EventSink,
        run_started_at: chrono::DateTime<chrono::Utc>,
    ) -> PumpOutcome {
        let mut stream = match runner
            .run_with_config(
                identity.user_id.clone(),
                identity.session_id.clone(),
                user_content,
                Some(run_config),
            )
            .await
        {
            Ok(s) => s,
            Err(e) => {
                // 启动失败与流内错误同源同出口：adk_error_envelope 唯一映射（Model 组件
                // 归 6002），RunError SSE 就地下发，收尾不再重复（审查 I4-3）。
                // B1 兜底：流未建立 → Runner 的 user turn 未写，补落用户行。
                self.persist_user_turn_on_failure(identity, session_id, input, run_started_at)
                    .await;
                let sse = sse_of_error(&e, &input.run_id, &input.trace_id);
                let row =
                    row_lifecycle(EventKind::RUN_ERROR, &input.run_id, Some(e.message.clone()));
                let notified = self.emit(session_id, sink, sse, row).await.is_ok();
                return PumpOutcome::Failed {
                    err: AppError::Upstream(format!("run 启动失败：{} {}", e.code, e.message)),
                    notified,
                };
            }
        };
        let mut deltas = EventTextDeltas::default();
        let mut interrupted = false;
        // 挂起检测（C2 修复）：确认事件（actions.tool_confirmation 携带）= run 以
        // 挂起收尾（框架 confirmation_event 同事件形态，镜像 llm_agent.rs:282-297）。
        // Held 优先于 interrupted——确认事件同时置 llm_response.interrupted，但语义
        // 是"等待决定"而非中断。
        let mut held = false;
        // usage 种子（best-practices §3.5）：覆盖式保留流内最后一次 provider 上报
        let mut last_usage: Option<adk_core::UsageMetadata> = None;
        while let Some(item) = stream.next().await {
            let ev: Event = match item {
                Ok(e) => e,
                Err(e) => {
                    // 上游错误唯一出口：adk_error_envelope（Model 组件归 6002）。
                    // B1 兜底：错误可能先于 Runner 的 user turn 写入（会话查找/
                    // 只读校验/screening 失败形态），补写自带查重（Runner 已写则跳过）。
                    self.persist_user_turn_on_failure(identity, session_id, input, run_started_at)
                        .await;
                    let sse = sse_of_error(&e, &input.run_id, &input.trace_id);
                    let row =
                        row_lifecycle(EventKind::RUN_ERROR, &input.run_id, Some(e.message.clone()));
                    let notified = self.emit(session_id, sink, sse, row).await.is_ok();
                    return PumpOutcome::Failed {
                        err: AppError::Upstream(format!("{} {}", e.code, e.message)),
                        notified,
                    };
                }
            };
            if ev.actions.tool_confirmation.is_some() {
                held = true;
            }
            if ev.llm_response.interrupted {
                interrupted = true;
            }
            if let Some(u) = &ev.llm_response.usage_metadata {
                last_usage = Some(u.clone());
            }
            let outs = plan(&ev, &input.run_id, &mut deltas, window, Some(&breakdown));
            for o in outs {
                if let Err(e) = self.deliver(session_id, sink, o).await {
                    // SSE 断连（客户端关闭）：用户可能刷新重连——用户消息仍须可回放
                    // （B1 兜底，查重同上）。
                    self.persist_user_turn_on_failure(identity, session_id, input, run_started_at)
                        .await;
                    return PumpOutcome::Failed {
                        err: e,
                        notified: false,
                    };
                }
            }
        }
        // 种子写入（尽力而为）：完成/挂起/中断/失败路径只要流内出现过 usage 就写——
        // 真实消耗已发生，下个 run 的预压缩与窗口工具需要它。启动失败（无 usage）不写。
        if let Some(u) = last_usage {
            self.write_usage_seed(session_id, &u, window, &input.run_id)
                .await;
        }
        if held {
            PumpOutcome::Held
        } else if interrupted {
            PumpOutcome::Interrupted
        } else {
            PumpOutcome::Completed
        }
    }

    /// pump 出口：provider 上报 token 持久化到 session state（codec 行非业务行）。
    /// append_event 携带 state_delta → codec 落库 → 下次 load 重放进 state；
    /// content=None 事件在历史投影中被跳过（adk-runner context.rs:235-236），
    /// 零历史污染。
    async fn write_usage_seed(
        &self,
        session_id: Uuid,
        u: &adk_core::UsageMetadata,
        window: u64,
        run_id: &str,
    ) {
        let mut ev = adk_core::Event::new("usage-seed");
        ev.llm_response.usage_metadata = Some(u.clone());
        ev.actions.state_delta.insert(
            crate::window::USAGE_SEED_KEY.into(),
            crate::window::usage_seed_value(
                i64::from(u.total_token_count),
                window,
                run_id,
                chrono::Utc::now().timestamp(),
            ),
        );
        if let Err(e) = self
            .deps()
            .sessions
            .append_event(&session_id.to_string(), ev)
            .await
        {
            tracing::warn!(session_id = %session_id, error = %e, "usage 种子写入失败（不阻断）");
        }
    }

    /// 容量面板七桶分解测量（run_locked pump 前调用，fail-open）。会话快照一次
    /// 装载：state 视图供工具面按 skill 激活态枚举 + 事件历史投影 messages 桶；
    /// 读取失败按空会话继续（新会话首轮同形态，breakdown 缺历史只少 messages）。
    async fn measure_breakdown(
        &self,
        identity: &adk_core::AdkIdentity,
        user_turn: &adk_core::Content,
        team_tools: &std::sync::Arc<crate::deps::TeamTools>,
    ) -> Vec<wire::dto::ContextBreakdownItem> {
        let snapshot = self.deps().sessions.get_for_identity(identity).await.ok();
        let state_view = snapshot
            .as_ref()
            .map(|s| adk_session::State::all(s.state()));
        let history_events = snapshot
            .as_ref()
            .map(|s| s.events().all())
            .unwrap_or_default();
        crate::context_breakdown::measure(crate::context_breakdown::BreakdownInputs {
            base_instruction: crate::prompts::assemble_base_instruction(
                self.deps().subagent.get().is_some(),
            ),
            skill_prompt_chars: team_tools.skill_prompt_chars,
            tools: team_tools.toolset.clone(),
            app_name: identity.app_name.as_ref().to_string(),
            user_id: identity.user_id.as_ref().to_string(),
            session_id: identity.session_id.as_ref().to_string(),
            state_view,
            history_events,
            user_turn: user_turn.clone(),
        })
        .await
    }

    /// 翻译产出的投递：行落库（失败仅告警不阻断 SSE）+ SSE 下发（失败上抛终止 run）。
    async fn deliver(
        &self,
        session_id: Uuid,
        sink: &mut dyn EventSink,
        o: Outbound,
    ) -> AppResult<()> {
        if let Some(row) = o.row
            && let Err(e) = self.deps().transcript_append(session_id, row).await
        {
            tracing::warn!(
                session_id = %session_id,
                error = ?e,
                "transcript 落库失败（不阻断 SSE 下发）"
            );
        }
        if let Some(sse) = o.sse {
            sink.send(sse).await?;
        }
        Ok(())
    }

    /// 生命周期事件：先落库（失败仅告警不阻断）再下发。
    async fn emit(
        &self,
        session_id: Uuid,
        sink: &mut dyn EventSink,
        sse: wire::SseEvent,
        row: transcript::NewSessionEvent,
    ) -> AppResult<()> {
        if let Err(e) = self.deps().transcript_append(session_id, row).await {
            tracing::warn!(
                session_id = %session_id,
                error = ?e,
                "生命周期行落库失败（不阻断 SSE 下发）"
            );
        }
        sink.send(sse).await
    }

    /// 装配上下文（AgentBuildContext 不可 Clone，两份按同参构造）。
    fn build_context(
        &self,
        tenant_id: Uuid,
        resolved: &llm::ResolvedModel,
        model: Arc<dyn adk_core::Llm>,
        team_tools: &std::sync::Arc<crate::deps::TeamTools>,
        thinking_effort: Option<adk_core::Effort>,
    ) -> AgentBuildContext {
        // 基础指令与分解测量同源（prompts::assemble_base_instruction——防漂移）
        let instruction =
            crate::prompts::assemble_base_instruction(self.deps().subagent.get().is_some());
        AgentBuildContext {
            app_name: tenant_id.to_string(),
            agent_name: "root".into(),
            instruction,
            model,
            tools: team_tools.toolset.clone(),
            max_iterations: 8,
            tool_timeout: Duration::from_secs(60),
            intra: Some(crate::compaction::build_intra(10, 3)),
            events_compaction: None,
            context_compaction: Some(crate::compaction::build_context(
                (resolved.context_window as usize) * 9 / 10,
                3,
            )),
            // 主动压缩 processor：serve 默认不启用（runner 0.8×窗口兜底）；
            // 显式接入点留给会话配置域（阈值需低于 runner 阈值，best-practices §3.7）
            summarizing_history_compactor: None,
            // 无人值守 run store 透传（goal P1 Task 5）：attended 路径恒 None
            durable_runs: self.deps().durable_runs.clone(),
            // 记忆挂点缺省 None（assemble 段经 with_memory 按 deps.memory 接线——
            // 仅 Runner 侧消费，agent 构造侧不挂）
            memory: None,
            thinking_effort,
        }
    }

    /// user turn 组装：messages 文本 parts + 附件归一化 parts。
    async fn user_content(&self, input: &RunInput) -> AppResult<Content> {
        let mut parts = Vec::new();
        for m in &input.messages {
            parts.push(adk_core::Part::Text {
                text: m.text.clone(),
            });
        }
        for a in &input.attachments {
            let norm = self.deps().attachments.normalize(a).await?;
            parts.extend(norm);
        }
        Ok(Content {
            role: "user".into(),
            parts,
        })
    }

    /// 失败路径的用户消息兜底落库（B1 修复，R1 界面验收）：装配失败 / Runner 流
    /// 未建立 / 流内错误先于 Runner 的 user turn 写入时，transcript 里没有
    /// role=USER 行——刷新回放只剩一条 run_error、用户气泡消失（真机证据：
    /// GET /api/sessions/:id/events 仅 1 条 run_error）。经 adk_session store
    /// append（与 Runner 正常写入同一条 codec 通道：MESSAGE role=USER codec 行 +
    /// LLM 历史投影一并恢复，下次 run 上下文不丢用户输入）；Runner 已写则查重
    /// 跳过（流内错误晚于其 user turn 写入的形态）。尽力而为：任何失败仅告警，
    /// 不改变原有错误上抛路径。
    async fn persist_user_turn_on_failure(
        &self,
        identity: &adk_core::AdkIdentity,
        session_id: Uuid,
        input: &RunInput,
        run_started_at: chrono::DateTime<chrono::Utc>,
    ) {
        // 查重：本 run 起始后已有 user 事件（Runner 流内已写）→ 跳过。快照读取
        // 失败按未写处理（尽力落库——缺失是主缺陷，重复由时间窗收窄到最低）。
        // 理论窗口：流内 steer 注入的 user turn 同样 author="user"，若其后紧跟
        // 失败而原始 turn 未写则漏兜底——steer 只在流活跃后发生，此时原始 turn
        // 早已写入，窗口为空（见 runner 流闭包序：user turn 写入先于一切产出）。
        let already = match self.deps().sessions.get_for_identity(identity).await {
            Ok(snap) => snap
                .events()
                .all()
                .iter()
                .any(|ev| ev.author == "user" && ev.timestamp >= run_started_at),
            Err(_) => false,
        };
        if already {
            return;
        }
        // user turn 构造（附件归一化失败降级纯文本——用户文本必须可见）
        let content = match self.user_content(input).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = ?e, "失败兜底 user turn 附件归一化失败，降级纯文本");
                adk_core::Content {
                    role: "user".into(),
                    parts: input
                        .messages
                        .iter()
                        .map(|m| adk_core::Part::Text {
                            text: m.text.clone(),
                        })
                        .collect(),
                }
            }
        };
        // Event 形态与 Runner 的 user turn 写入同构（runner.rs：author="user"、
        // content 挂 llm_response.content；invocation_id 同款 inv-{uuid}）
        let mut ev = adk_core::Event::new(format!("inv-{}", uuid::Uuid::now_v7()));
        ev.author = "user".to_string();
        ev.llm_response.content = Some(content);
        if let Err(e) = self
            .deps()
            .sessions
            .append_event(&session_id.to_string(), ev)
            .await
        {
            tracing::warn!(
                session_id = %session_id,
                error = ?e,
                "失败路径用户消息兜底落库失败（不阻断错误上抛）"
            );
        }
    }

    /// 注入用户消息（steer）：不打断当前 run。
    ///
    /// STEER 行落库责任主体是 run 任务（流内 steering 事件翻译，translate ④）——本方法
    /// 不直接落行，避免"注入文本行 + 流内行"双写污染历史（审查 I3）；注入内容本身经
    /// Runner 的 user turn 事件（codec 行）持久化。
    pub async fn steer(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        text: String,
    ) -> AppResult<String> {
        let identity = identity_of(tenant_id, owner_user_id, session_id)?;
        // 快照 runner 后立即结束 Ref（红线 2），再 await steer
        let runner = self
            .runtimes()
            .get(session_id)
            .map(|rt| rt.runner.clone())
            .ok_or_else(|| AppError::RunNotActive("会话无活跃 run".into()))?;
        let receipt = runner
            .steer(&identity, Content::new("user").with_text(text.clone()))
            .await
            .map_err(|e| AppError::Internal(format!("steer 失败：{} {}", e.code, e.message)))?;
        Ok(receipt.steer_id().to_string())
    }

    /// 取消当前 run：命中返回 true 并由 run 任务收尾落 RUN_INTERRUPTED 行（真实 run_id，
    /// 审查 I3/M1——本方法不直接落行，消除并发 cancel 下的"客户端已收 RunFinished 又
    /// 追加中断行"倒挂）；无活跃 run / 重复 cancel 返回 false（4101 语义，幂等）。
    pub async fn cancel(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<bool> {
        let _ = (tenant_id, owner_user_id);
        // 原子判定 + 标记 + 触发（dashmap 分片锁内同步完成；interrupt 无 await 且其
        // active_runs 锁与 dashmap 无反向持有，无死锁环）：并发二次 cancel 只有一次 true
        //（审查 M7），adk 的取消检查点静默收流，run 收尾据 cancelled 标记发 RunInterrupted
        let fired = self
            .runtimes()
            .with_mut(session_id, |rt| {
                if !rt.is_busy() || rt.cancelled {
                    return false;
                }
                if rt.runner.interrupt(&session_id.to_string()) {
                    rt.cancelled = true;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        // durable request_cancel（HA H2）：本地 interrupt 命中时同步落库——执行
        // 节点存活时心跳可见协作取消；执行节点此后宕机时防「他节点复活已取消
        // run」。尽力而为：落库失败仅 warn（本地取消照常生效）。
        if fired
            && let Some(run_id) = self
                .runtimes()
                .get(session_id)
                .and_then(|rt| rt.attended_run_id.clone())
            && let Some(durable) = &self.deps().attended_runs
        {
            durable.request_cancel(&run_id).await;
        }
        // 执行节点已死面（评审 M-3 补接线）：fired=false = 本地无活跃 runtime
        //（run 在他节点/原执行节点已宕机）——attended 在位时按会话查非终态
        // durable 行补 request_cancel。缺口场景：用户 cancel 落在任意存活节点，
        // 原 fired=false 直接 4101 幂等回执、request_cancel 永不落库——恢复 worker
        // 认领时 cancel_requested=false 把用户已取消的 run 原样复活。尽力而为：
        // 查询/落库失败仅 warn（恢复面收敛不受影响）。
        if !fired && let Some(durable) = &self.deps().attended_runs {
            match durable
                .store()
                .list(
                    adk_core::run_store::RunFilter::default().queue(crate::durable::ATTENDED_QUEUE),
                )
                .await
            {
                Ok(records) => {
                    let session_key = session_id.to_string();
                    for record in records.iter().filter(|r| {
                        r.session_id.as_deref() == Some(session_key.as_str())
                            && !r.state.is_terminal()
                    }) {
                        // request_cancel 内部已吞错 warn（旁路面语义）
                        durable.request_cancel(&record.run_id).await;
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        session = %session_id,
                        error = %e.message,
                        "cancel 补落查询 attended 行失败（本地无活跃 run，无 durable 可标记）"
                    );
                }
            }
        }
        Ok(fired)
    }

    /// guard 执行期续租任务（F-5 修复）：按 lease_ttl/3 周期 renew 会话 guard
    /// ——「互斥域」本义恢复，run 时长不再受 guard TTL 硬上限（上限由
    /// runLimits 承担）；他节点 takeover 门① 在 run 进行中恒被未过期 guard
    /// 拒绝（原地消除 F-5 的「guard TTL 过后 60s durable 心跳成防双跑唯一
    /// 防线」退化——执行节点存活期间 guard 恒新鲜）。stale（已释放/易主）即
    /// 退出——互斥域已让渡，跑面安全网为 durable fencing 与心跳 stale 检测；
    /// 存储故障下拍重试（ttl 头寸覆盖数拍）。pub 供集成测试消费（生产由
    /// run/resume_run 内部接线）。
    pub fn spawn_guard_renewal(
        &self,
        session_id: Uuid,
        owner: Uuid,
        generation: i64,
    ) -> LeaseRenewal {
        let ttl = self.deps().lease_ttl;
        let interval = (ttl / 3).max(Duration::from_millis(50));
        let leases = Arc::clone(&self.deps().leases);
        let creds = crate::deps::SessionLeaseGuard {
            session_id,
            owner,
            generation,
        };
        let token = tokio_util::sync::CancellationToken::new();
        let stop = token.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await; // interval 首拍立即返回，跳过
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = ticker.tick() => match leases.renew(&creds, ttl).await {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::warn!(
                                session = %session_id,
                                "guard 续租失联（已释放/易主）——互斥域让渡；跑面安全网为 durable fencing 与心跳 stale 检测"
                            );
                            return;
                        }
                        Err(e) => {
                            // 瞬时存储错误：ttl 头寸覆盖数拍，下拍重试
                            tracing::warn!(session = %session_id, error = %e, "guard 续租失败（下拍重试）");
                        }
                    }
                }
            }
        });
        LeaseRenewal { stop: Some(token) }
    }

    /// 心跳 lost 旗标消费 watcher（F-3 修复）：`cancel_requested`（跨节点取消经
    /// request_cancel 落库——307 未送达/客户端不跟随的形态）或 stale epoch（租约
    /// 被他节点接管）时本地 interrupt 收流——跨节点取消对存活 run 生效，本节点
    /// 不再把已取消/已易主的 run 跑完。100ms 轮询（AtomicBool 读，成本可忽略）；
    /// 端到端生效延迟 = 心跳见旗标（≤ttl/3）+ 本轮询。语义同 cancel() 内联段
    ///（dashmap 锁内判定 + interrupt），但不落 request_cancel（stale 形态该写会
    /// 污染新主的行——取消语义只属于用户面）。run 收尾显式 cancel；带
    /// lease_ttl+60s 生存上限（run 任务 panic 残留时自灭，不永久轮询）。
    fn spawn_lost_watcher(
        &self,
        session_id: Uuid,
        heartbeat: &crate::durable::HeartbeatHandle,
    ) -> tokio_util::sync::CancellationToken {
        let stop = tokio_util::sync::CancellationToken::new();
        let task_stop = stop.clone();
        let lost = heartbeat.lost_flag();
        let runtimes = self.runtime_table();
        let lifetime_cap = self.deps().lease_ttl + Duration::from_secs(60);
        let started = std::time::Instant::now();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_stop.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        if !lost.load(std::sync::atomic::Ordering::SeqCst) {
                            continue;
                        }
                        let fired = runtimes
                            .with_mut(session_id, |rt| {
                                if !rt.is_busy() || rt.cancelled {
                                    return false;
                                }
                                if rt.runner.interrupt(&session_id.to_string()) {
                                    rt.cancelled = true;
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        // 命中即收流退出；runtime 已撤（run 收尾清场）亦退出；
                        // interrupt 未命中（竞态毫秒窗）下拍重试直至生存上限
                        if fired || runtimes.get(session_id).is_none() {
                            return;
                        }
                        if started.elapsed() >= lifetime_cap {
                            tracing::warn!(
                                session = %session_id,
                                "lost watcher 生存上限到期退出（run 任务异常残留形态）"
                            );
                            return;
                        }
                    }
                }
            }
        });
        stop
    }

    /// 接管续跑（HA H2，恢复 worker 消费面）：已 claim 的 attended durable run
    /// 在本节点恢复执行——guard acquire（takeover 门①正式仲裁）→ 装配 → 框架
    /// 恢复语义（`recover_unanswered_calls` 从 ActionLedger 补答中断 worker 留下
    /// 的未答调用：开始无结果答 outcome_unknown、已完成答账本记录——**恢复期间
    /// 没有任何工具二次执行**）→ 空 user turn 续跑（模型见完整对话含补答结果）
    /// → durable finish 收口。SSE 经恢复 worker 的 bus sink 全节点可达（原节点
    /// 连接与重连客户端都能收到——客户端无感迁移）。
    ///
    /// 前置：调用方已完成本地注册表登记与 durable claim（单赢家 fencing）。
    /// guard 冲突（F-2 TOCTOU 窗：hold 观测 is_held=false 与 acquire 之间被周期
    /// 接管扫描短暂持有）**不放弃 claim**——内部回 `hold_until_guard_release`
    /// （claim 心跳续租，零增量 attempt）直至可抢；等待超限显式收口 Cancelled
    /// （F-1：裸放弃会被框架 claim 的 EXHAUST 分支静默判死——attempt≥
    /// max_attempts 的过期租约行直接转 Failed 终态，无 SSE 无终态行无日志）。
    #[allow(clippy::too_many_arguments)]
    pub async fn resume_run(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        durable: &crate::durable::AttendedDurable,
        claimed: adk_core::run_store::ClaimedRun,
        input: &RunInput,
        sink: &mut dyn EventSink,
    ) -> AppResult<()> {
        // ① 会话互斥 guard（与在线 run 同域同 TTL——[ha].session_lease_ttl_secs）。
        // 冲突（None）回持有等待重试——见方法文档（F-1/F-2 收口：裸放弃会在
        // attempt≥max 时被框架 EXHAUST 静默判死）。
        let mut guard = Some(loop {
            match self
                .deps()
                .leases
                .acquire(session_id, owner_user_id, self.deps().lease_ttl)
                .await?
            {
                Some(g) => break g,
                None => {
                    tracing::info!(
                        session = %session_id,
                        durable_run_id = %claimed.record.run_id,
                        "guard 冲突（接管扫描窗/活跃持有），回持有等待（claim 心跳续租零 attempt 损耗）"
                    );
                    if !durable
                        .hold_until_guard_release(
                            self.deps().leases.as_ref(),
                            &claimed,
                            session_id,
                            self.deps().lease_ttl + Duration::from_secs(60),
                        )
                        .await
                    {
                        // 等待超限：claim 已被 hold_until_guard_release 收口
                        // Cancelled（显式终态，F-1）——本节点退出续跑。
                        return Err(AppError::Conflict(
                            "会话 guard 长持不放，durable 行已收口 Cancelled".into(),
                        ));
                    }
                }
            }
        });
        // ①' claim 租约心跳前置（O4，R3 同族收口）：resume_run 的 claim 已在
        //    resume_one 发生（租约 ttl 起算）——guard 持有等待期由 hold_until_
        //    guard_release 续租，但**装配窗无续租**：assemble 可含模型解析/上
        //    下文装配秒级-更长耗时，超 ttl 即租约过期，他节点恢复面可再 claim
        //   （attempt+1；attempt=max 的行随后被框架 EXHAUST 静默判死）。心跳
        //    先于 assemble spawn 覆盖装配窗（在线 run ②' begin 后立即 spawn
        //    同口径——在线路径本就无此窗）；装配失败路径显式 stop（防 stale
        //    噪音退出）。
        let heartbeat = durable.spawn_heartbeat(&claimed);
        // ② 装配（在线同构路径；失败=判死不留复活面——恢复装配失败重试大概率
        //    同因复败，retryable:false 防续跑循环）
        let asm = match self
            .assemble(
                tenant_id,
                team_id,
                owner_user_id,
                session_id,
                input,
                &mut guard,
            )
            .await
        {
            Ok(a) => a,
            Err(e) => {
                heartbeat.stop();
                if let Some(g) = guard.take() {
                    let _ = self.deps().leases.release(g).await;
                }
                let message = ErrorEnvelope::from(&e).message;
                durable
                    .finish(
                        &claimed,
                        adk_core::run_store::RunOutcome::Failed {
                            error: format!("恢复装配失败：{message}"),
                            retryable: false,
                            backoff: None,
                        },
                    )
                    .await;
                return Err(e);
            }
        };
        // ③ 进展前 checkpoint + runtime 登记（cancel 面寻址）。心跳已于 ①'
        //    前置 spawn（O4：覆盖装配窗——claim 租约续期，续跑时长可能超 ttl/3）
        durable
            .checkpoint_session(&claimed, session_id, &input.run_id)
            .await;
        self.runtimes().with_mut(session_id, |rt| {
            rt.attended_run_id = Some(claimed.record.run_id.clone())
        });
        // ③' guard 执行期续租（F-5，在线 run ②'' 同款——owner 取 guard 自带
        //    凭据，集群节点身份覆写下才不会续租恒 stale；Drop 兜底覆盖 ④
        //    identity_of 的 `?` 提前退出路径）
        let mut renewal = guard
            .as_ref()
            .map(|g| self.spawn_guard_renewal(session_id, g.owner, g.generation));
        // ④ 框架恢复语义：补答未答工具调用（开始无结果答 outcome_unknown、已完
        //    成答账本记录——零二次执行）。补答失败不阻断（以空补答续跑，模型侧
        //    感知未知结果）。
        let identity = identity_of(tenant_id, owner_user_id, session_id)?;
        match asm
            .runner
            .recover_unanswered_calls(identity.user_id.as_ref(), identity.session_id.as_ref())
            .await
        {
            Ok(n) if n > 0 => {
                tracing::info!(session = %session_id, recovered = n, "恢复面补答未答工具调用");
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(
                    session = %session_id,
                    code = %e.code,
                    message = %e.message,
                    "补答失败（以空补答续跑）"
                );
            }
        }
        // ⑤ 续跑 turn 构造。F-4：D0/D1 崩溃窗（enqueue→claim→装配→pump 首拍，
        // 含 precompact 可达秒级）用户行尚未落库——空 turn 续跑会让模型永远看
        // 不到用户消息（对空气作答、transcript 无该行）。检测：durable 行入队
        // 时刻起会话事件无 user 行 = 用户行未落 → 从复原的 input.messages 补发
        // 用户 turn（Runner 随 pump 正常落行，模型上下文与回放双面恢复）；有
        // user 行（D2 执行中接管形态）→ 空 turn 续跑不变。会话读取失败按未落
        // 处理（缺失是主缺陷，重复由时间窗收窄——persist_user_turn_on_failure
        // 查重同口径）；纯空文本消息不补发（空 user turn 语义不变）。
        let empty_turn = Content {
            role: "user".into(),
            parts: Vec::new(),
        };
        let has_text = input.messages.iter().any(|m| !m.text.trim().is_empty());
        let resume_turn = if !has_text {
            empty_turn
        } else {
            let enqueued_at = claimed.record.created_at;
            let user_row_persisted = match self.deps().sessions.get_for_identity(&identity).await {
                Ok(snap) => snap
                    .events()
                    .all()
                    .iter()
                    .any(|ev| ev.author == "user" && ev.timestamp >= enqueued_at),
                Err(_) => false,
            };
            if user_row_persisted {
                empty_turn
            } else {
                tracing::info!(
                    session = %session_id,
                    durable_run_id = %claimed.record.run_id,
                    "入队起会话无 user 行（前泵崩溃窗），从 durable 输入补发用户 turn（F-4）"
                );
                Content {
                    role: "user".into(),
                    parts: input
                        .messages
                        .iter()
                        .filter(|m| !m.text.trim().is_empty())
                        .map(|m| adk_core::Part::Text {
                            text: m.text.clone(),
                        })
                        .collect(),
                }
            }
        };
        // pump 期 lost 旗标消费 watcher（F-3，在线 run_locked 同款）：取消/易主
        // 旗标即本地 interrupt 收流。
        let lost_watcher = self.spawn_lost_watcher(session_id, &heartbeat);
        let run_started_at = chrono::Utc::now();
        let breakdown = self
            .measure_breakdown(&identity, &resume_turn, &asm.team_tools)
            .await;
        let outcome = self
            .pump(
                &identity,
                session_id,
                input,
                resume_turn,
                asm.window,
                asm.runner,
                asm.run_config,
                breakdown,
                sink,
                run_started_at,
            )
            .await;
        heartbeat.stop();
        lost_watcher.cancel();
        let was_cancelled = self
            .runtimes()
            .get(session_id)
            .map(|rt| rt.cancelled)
            .unwrap_or(false);
        if !matches!(outcome, PumpOutcome::Held) {
            self.clear_pending_approvals(tenant_id, session_id, &input.run_id, run_started_at)
                .await;
        }
        // ⑥ durable 终态：lost（心跳见取消请求/租约被他节点接管）或本地取消 →
        //    Cancelled——stale epoch 时 finish 被 fencing 拒绝（旧主不覆盖新主，
        //    正是 fencing 语义）；否则在线同款映射（挂起/中断 → Cancelled）。
        let durable_outcome = if heartbeat.lost() || was_cancelled {
            adk_core::run_store::RunOutcome::Cancelled
        } else {
            match &outcome {
                PumpOutcome::Completed => adk_core::run_store::RunOutcome::Completed(
                    serde_json::json!({ "run_id": input.run_id }),
                ),
                PumpOutcome::Failed { err, .. } => adk_core::run_store::RunOutcome::Failed {
                    error: ErrorEnvelope::from(err).message,
                    retryable: false,
                    backoff: None,
                },
                _ => adk_core::run_store::RunOutcome::Cancelled,
            }
        };
        durable.finish(&claimed, durable_outcome).await;
        // ⑦ 终态 SSE 三臂（在线同构；Failed 已由 pump 内下发 RunError——不重复）
        let res = match outcome {
            PumpOutcome::Completed if !was_cancelled => self
                .emit(
                    session_id,
                    sink,
                    wire::SseEvent::RunFinished {
                        run_id: input.run_id.clone(),
                    },
                    row_lifecycle(EventKind::RUN_FINISHED, &input.run_id, None),
                )
                .await
                .map(|_| ()),
            PumpOutcome::Failed { err, notified } if !was_cancelled => {
                if !notified {
                    let mut envelope = ErrorEnvelope::from(&err);
                    envelope.trace_id = input.trace_id.clone();
                    let _ = self
                        .emit(
                            session_id,
                            sink,
                            wire::SseEvent::RunError {
                                run_id: input.run_id.clone(),
                                envelope: envelope.clone(),
                            },
                            row_lifecycle(
                                EventKind::RUN_ERROR,
                                &input.run_id,
                                Some(envelope.message),
                            ),
                        )
                        .await;
                }
                Err(err)
            }
            _ => {
                let reason = if was_cancelled {
                    "用户取消".to_string()
                } else {
                    "上游中断".to_string()
                };
                self.emit(
                    session_id,
                    sink,
                    wire::SseEvent::RunInterrupted {
                        run_id: input.run_id.clone(),
                        reason: reason.clone(),
                    },
                    row_lifecycle(EventKind::RUN_INTERRUPTED, &input.run_id, Some(reason)),
                )
                .await
                .map(|_| ())
            }
        };
        // ⑧ 租约清理（run() ④ 同款：先停 guard 续租再释放；未登记就地释放/
        //    已登记随条目释放）
        if let Some(r) = renewal.as_mut() {
            r.stop();
        }
        if let Some(g) = guard.take() {
            let _ = self.deps().leases.release(g).await;
        } else if let Some(g) = self.runtimes().remove(session_id).and_then(|rt| rt.lease) {
            let _ = self.deps().leases.release(g).await;
        }
        res
    }

    /// 审批回填（REST approve/deny → 窄 ApprovalStore；桥在 run 内轮询取用）。
    pub async fn approve(
        &self,
        _tenant_id: Uuid,
        request_id: Uuid,
        decision: ApprovalDecision,
    ) -> AppResult<bool> {
        let store = self
            .deps()
            .approvals
            .clone()
            .ok_or_else(|| AppError::Invalid("审批未启用".into()))?;
        store.decide(request_id, decision).await
    }

    /// 测试与诊断入口：进程内会话表快照（仅读；引用不跨 await 由调用方保证）。
    pub fn session_table(&self) -> &SessionTable {
        self.runtimes()
    }
}

impl AgentDeps {
    /// 落库便捷入口（transcript 批量接口的单条包装）。
    pub async fn transcript_append(
        &self,
        session_id: Uuid,
        row: transcript::NewSessionEvent,
    ) -> AppResult<()> {
        self.transcript.append(session_id, &mut vec![row]).await
    }
}

/// 子代理四工具注入（subagent P3 Task 4）：框架 `SubagentTools::new(host).tools()`
/// 四工具（start_subagent/subagent_status/message_subagent/cancel_subagent——名称
/// 以框架常量为准）经独立 registry（with_name("subagent")）push 进
/// runtime_toolsets。host=None = kill switch（零注入）。pub 供测试断言与装配侧
/// 复用（goal 链走 LlmAgentBuilder `.tool()` 形态，见 server-core
/// production_goal_runner_factory——同一 SubagentTools 源）。
///
/// 审批门控（G2）：`approvals` 携带具备策略裁决能力的 store（生产
/// `ApprovalGateImpl`）时四工具一律包 `tools::gating::GatedTool`（Subagent 域）——
/// 三档策略统一裁决，Ask 走框架 `tool_confirmation` 事件流挂起（goal worker
/// AwaitingApproval/parked 唤醒链自动生效，拒绝以明确工具错误回模型）。
pub fn push_subagent_toolsets(
    run_config: &mut adk_core::RunConfig,
    host: Option<Arc<dyn adk_core::SubagentHost>>,
    approvals: Option<Arc<dyn tools::ApprovalStore>>,
) {
    let Some(host) = host else {
        return;
    };
    let mut reg = tools::ToolRegistry::new().with_name("subagent");
    let gate = approvals.and_then(|s| s.policy_gate());
    let tools_list = adk_agent::subagents::SubagentTools::new(host).tools();
    for t in tools::gating::wrap_tools(tools_list, gate, tools::gating::GatingDomain::Subagent) {
        reg.register(t);
    }
    run_config
        .runtime_toolsets
        .push(adk_core::RuntimeToolset::new(Arc::new(reg)));
}
