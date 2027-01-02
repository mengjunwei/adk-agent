//! 审批域窄接口（接口反转，同 audit 模式）：本层定义、L3 `approval` 域实现。
//! adk 侧的宽接口 `adk_core::ApprovalStore`（11 方法，镜像 governance.rs:1036）由 L3 直接实现；
//! 本层只保留 run 生命周期真正需要的窄面，避免 L2 反向依赖 L3。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    EventActions, ToolConfirmationDecision, ToolConfirmationHandler, ToolConfirmationRequest,
};
use serde::{Deserialize, Serialize};
use util::AppResult;
use uuid::Uuid;

/// 审批决定（窄侧；`Deny` 携带原因，adk 侧 `ToolConfirmationDecision::Deny` 无原因字段）。
///
/// `Approve` 的 `answer` 是文本载体（goal P2 Task 1）：`None` = 纯批准（shell 等
/// 工具忽略文本，占位语义不变）；`Some` = ask_user 的答案文本——无人值守 ask 回填
/// 的决定通道单面收敛形态（REST approve note / ask-answer answer 都收敛为本变体，
/// 文本与决定同一原子写、同一恢复轮消费）。文本只经窄视图与 `ToolApproval.message`
/// 承载（adk 侧 `ToolConfirmationDecision` 无文本字段，`to_adk` 忽略 answer）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve {
        /// ask_user 的答案文本；None = 纯批准
        answer: Option<String>,
    },
    Deny {
        reason: String,
    },
}

/// 待审批记录（wire::ApprovalDecision 的服务端内核形态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub request_id: Uuid,
    pub tenant_id: Uuid,
    pub session_id: Uuid,
    /// 等待项属主（会话属主 owner_user_id，Task 13 装配链路带入）——approve/ask-answer
    /// 端点归属过滤的事实源：owner==user 或 admin 才可回填，其余一律 4101 幂等
    /// 不泄露存在性（§4.1）。
    pub owner_user_id: Uuid,
    pub run_id: String,
    pub function_call_id: String,
    pub tool: String,
    /// 工具参数预览（已脱敏，供前端展示）
    pub preview: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// 窄审批存储：L3 `approval::ApprovalGateImpl` 实现（计划 4 消费点）。
#[async_trait::async_trait]
pub trait ApprovalStore: Send + Sync {
    /// 按 `function_call_id` upsert（同 id 重复登记不产生第二条——桥重试/恢复场景幂等）。
    async fn record_pending(&self, req: ApprovalRequest) -> AppResult<()>;
    /// F2 批准事实传导登记（默认 no-op，仅原生审批门覆写）：批准动作落完决定面后、
    /// wake 派发恢复重入前登记 call_id → 批准决定——恢复重入的 wrapper take_decision
    /// 窄取空时（窄行清场窗口/竞态丢失）经此兜底取回批准事实并执行，不再再停靠。
    fn register_resume_grant(&self, _call_id: &str, _decision: &ApprovalDecision) {}
    /// 移除未消费的 resume grant（approve 链路后续失败回滚时调用；默认 no-op）。
    fn remove_resume_grant(&self, _call_id: &str) {}
    async fn list_pending(
        &self,
        tenant_id: Uuid,
        session_id: Option<Uuid>,
    ) -> AppResult<Vec<ApprovalRequest>>;
    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>>;
    async fn decide(&self, request_id: Uuid, decision: ApprovalDecision) -> AppResult<bool>;
    /// 按 `function_call_id` 回填决定（终审 F1：SSE approval_requested 携带的
    /// functionCallId 寻址——前端审批卡的真实放行入口）。语义 = REST 写回决定、
    /// 桥轮询 `take_decision` 取走（本方法只写不取，与 take_decision 的"取走"
    /// 区分）；与 `decide(request_id)` 的分工：本方法按 by_call 索引寻址（事件与
    /// 桥登记同键），decide 按 UUID 键寻址（旧路径回落）。查无/已决 → false，
    /// 调用方落 4101 幂等回执。
    async fn decide_by_call(
        &self,
        function_call_id: &str,
        decision: ApprovalDecision,
    ) -> AppResult<bool>;
    async fn pending_count(&self, tenant_id: Uuid) -> AppResult<u64>;
    /// run 结束/桥超时后清理 pending（防脏数据滞留）；返回是否确有清理项。
    async fn cancel_pending(&self, function_call_id: &str) -> AppResult<bool>;
    /// P2 D-P2-2 对账判据：某业务 run 的窄表审批行 `(总行数, 已决行数)`；
    /// `None` = 无窄面/该 run 无行（调用方回退框架 `has_decision` 判据）。
    /// 窄表行按 `(session_id, run_id=business run_id)` 过滤——同会话历史 run 的
    /// 已决残留不参与本 run 的唤醒判定。
    async fn run_rows_state(
        &self,
        _session_id: Uuid,
        _run_id: &str,
    ) -> AppResult<Option<(u64, u64)>> {
        Ok(None)
    }
    /// P2 D-P2-3 取消清场：删除该会话全部窄表审批行（未决/已决）、关闭 ask 文本通道、
    /// 收口本地原生收件箱 open 请求（withdraw）；返回删除的窄表行数。默认 no-op。
    async fn cancel_session_pending(&self, _session_id: Uuid) -> AppResult<u64> {
        Ok(0)
    }
    /// P3 R2-1 宽视图幽灵对账（单会话）：对本节点内存宽视图中挂在 `session_id` 上的
    /// open 请求与 `adk_pending`/`adk_decisions` 残留条目，与共享审批面对账——
    /// `framework_store`（共享框架 SQL ApprovalStore，`adk_core::ApprovalStore` 宽接口）
    /// 的 pending 已不含该指纹 **且** 业务窄表无未决行（已决或已消费/已清）时收口
    /// （withdraw 关单 + 清宽视图条目），使 `GET /approvals` 三节点视图一致。探测/
    /// 判定失败保守跳过该条目（fail-open，不误收活卡）。返回收口条数。默认 0。
    ///
    /// 调用方必须先用 [`Self::wide_view_sessions`] 枚举并按「native 队列确有该会话
    /// run 行」预过滤——goal/subagent 无人值守轮的 governed 停靠同驻本宽视图，其
    /// 框架面是 gate 内存态而非 native SQL 面，不经预过滤会被误收活卡。
    async fn reconcile_session_wide_view(
        &self,
        _session_id: Uuid,
        _framework_store: &dyn adk_core::ApprovalStore,
    ) -> AppResult<u64> {
        Ok(0)
    }
    /// P3 R2-1：本节点宽视图有 open/挂起条目的全部会话（供常驻对账循环按 native
    /// 会话预过滤后逐会话对账）。默认空。
    async fn wide_view_sessions(&self) -> Vec<Uuid> {
        Vec::new()
    }
    /// 等待项归属查询（Task 13 端点过滤）：None=等待项不存在；
    /// Some((tenant_id, owner_user_id, session_id))——跨租户/非属主一律按不存在
    /// 处理（4101），防枚举探测。
    async fn ownership(&self, request_id: Uuid) -> AppResult<Option<(Uuid, Uuid, Uuid)>>;
    /// 归属查询的 call 键形态（终审 F1：approve 双寻址的归属过滤——先按
    /// function_call_id 查 pending 归属，未命中再回落 `ownership(request_id)`；
    /// 过滤口径与 ownership 一致：跨租户/非属主一律按不存在处理不泄露存在性）。
    async fn ownership_by_call(
        &self,
        function_call_id: &str,
    ) -> AppResult<Option<(Uuid, Uuid, Uuid)>>;
    /// 停靠收件箱提交（原生 ApprovalService 对齐）：工具内确认登记窄 pending 后，
    /// 把停靠调用提交进 adk 原生收件箱（`ApprovalService::submit_call`）——REST
    /// decide 主路径走原生决策入口，决策落宽视图 store 且 apply 自动唤醒停靠的
    /// durable run。返回 false = 服务未装配（L3 未 init——调用方照常走窄面，行为
    /// 与原生化之前一致）。默认 false（测试替身/未实现方零改动）。
    async fn submit_inbox(&self, _call: adk_core::ApprovalCall) -> AppResult<bool> {
        Ok(false)
    }
    /// 原生服务视图（attended RunConfig 装配面用——`RunConfigBuilder::approval_service`
    /// 一并装 store，governed 停靠自动 submit_call 进收件箱）。默认 None（未装配）。
    fn native_service(&self) -> Option<Arc<dyn adk_core::ApprovalService>> {
        None
    }
    /// 三档策略审批门视图（MCP/子代理/文件写策略包装层经此取策略与裁决入口）。
    /// 默认 None（无策略裁决能力的测试替身）；生产 `ApprovalGateImpl` 覆盖返回 Some。
    fn policy_gate(&self) -> Option<Arc<dyn crate::gating::PolicyGate>> {
        None
    }
}

/// adk → 窄侧决定映射（adk 侧无文本维度，Approve 一律 `answer: None` 纯批准）。
pub fn adk_decision(d: ToolConfirmationDecision) -> ApprovalDecision {
    match d {
        ToolConfirmationDecision::Approve => ApprovalDecision::Approve { answer: None },
        ToolConfirmationDecision::Deny => ApprovalDecision::Deny {
            reason: "Denied".into(),
        },
    }
}

/// 窄侧 → adk 决定映射（reason/answer 文本只留窄侧与 `ToolApproval.message` 承载，
/// adk 侧 `ToolConfirmationDecision` 无文本字段——answer 由决定面镜像桥写入
/// `ToolApproval.message`，不经本映射）。
pub fn to_adk(d: ApprovalDecision) -> ToolConfirmationDecision {
    match d {
        ApprovalDecision::Approve { .. } => ToolConfirmationDecision::Approve,
        ApprovalDecision::Deny { .. } => ToolConfirmationDecision::Deny,
    }
}

/// store 访问失败 → adk 错误（Agent 组件 Internal）。
/// 错误链保全律：message 保持 `to_string()`（用户面不变），原错误经 `with_source`
/// 挂链——细节可从 source 链/Debug 形态取回（session-store `app_err` 同款口径）。
fn store_err(e: util::AppError) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Agent,
        adk_core::ErrorCategory::Internal,
        "approval.store.failed",
        e.to_string(),
    )
    .with_source(e)
}

/// 审批上下文：桥构造时注入（record_pending/list_pending 的租户归属来源；
/// 替代此前 nil 占位——nil 记录会被生产 REST 回路的 list_pending(tenant) 漏掉）。
#[derive(Debug, Clone)]
pub struct ApprovalCtx {
    pub tenant_id: Uuid,
    /// 等待项属主（Task 13：agent 装配链路以会话属主 owner_user_id 注入，端点归属过滤事实源）
    pub owner_user_id: Uuid,
    pub session_id: Uuid,
    pub run_id: String,
}

/// 从工具执行上下文解析审批等待项的身份三元组 (tenant, owner, session)。
///
/// 装配口径（identity.rs）：app_name=tenant、user_id=会话属主、session_id=会话
/// UUID 的字符串形式——解析失败按非法请求拒绝（不进裁决/不登记，fail-closed）。
/// shell 审批包装（server-core）与 ask_user（builtin-tools）共用，等待项归属过滤
/// （http-api approve/ask-answer 的 ownership 判定）的事实源。
pub fn identity_from_ctx(ctx: &dyn adk_core::ToolContext) -> adk_core::Result<(Uuid, Uuid, Uuid)> {
    match (
        Uuid::parse_str(ctx.app_name()),
        Uuid::parse_str(ctx.user_id()),
        Uuid::parse_str(ctx.session_id()),
    ) {
        (Ok(t), Ok(u), Ok(s)) => Ok((t, u, s)),
        _ => Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Tool,
            adk_core::ErrorCategory::InvalidInput,
            "tool.approval.identity",
            "Invalid session/user identity strings; approval registration rejected".to_string(),
        )),
    }
}

/// 窄审批等待项的 `run_id` 写点口径（item338 UX336 §4 W-1）：durable run id 优先
///（`RunConfig.durable_run_id`——goal worker worker.rs:747 / native executor
/// executor.rs:1652 均注入，= `adk_runs.run_id` 裸 UUID），无 durable run 上下文
///（无 run 承载的交互形态）回落 `invocation_id`（`inv-<uuid>`——历史行为）。
///
/// 两 ID 空间不相交（`inv-` 前缀 vs 裸 UUID）——混写会令窄决定落库后的停靠唤醒
///（approval 门 decide_by_call→wake_parked_run）恒 `RUN_NOT_FOUND` 漏醒。全部
/// 内联工具写点（shell/url/action/GatedTool/ask_user）统一经此取值。
pub fn pending_run_id(ctx: &dyn adk_core::ToolContext) -> String {
    ctx.run_config()
        .and_then(|c| c.durable_run_id.clone())
        .unwrap_or_else(|| ctx.invocation_id().to_string())
}

/// 工具内确认的统一事件流挂起入口（C1 修复：shell 审批包装与 ask_user 共用）。
///
/// 语义对齐框架确认流（镜像 governance.rs `confirm_tool_call` 的工具内形态 +
/// llm_agent.rs:3754-3785 的 actions 消费）：
/// ① 先查等待表已回填决定（resume 重入/早到回填场景）——有决定原样返回，调用方
///    直接消费（Approve 执行 / Deny 拒绝），本轮不挂起；
/// ② 无决定：按窄接口登记 pending（REST approve 回填的寻址事实源，同 call_id
///    upsert 幂等）+ `set_actions(confirmation_actions)` 挂确认事件 actions——
///    框架把调用置 Held、发确认事件并以挂起结束 run（SSE `approval_requested`
///    由翻译层在确认事件上产生），返回 `None` 表调用方应以 pending 响应收尾。
///
/// 原生收件箱对齐（②b）：登记窄 pending 后把停靠调用提交进 adk 原生收件箱
/// （`submit_inbox` → ApprovalService::submit_call）——收件箱是 REST 决策主路径的
/// 寻址面与 durable run 决策唤醒的事实源；服务未装配（返回 false）时行为与
/// 原生化之前完全一致（窄面单轨）。run_id 不携带（工具层拿不到 durable run id）：
/// 决策 apply 经会话内 Waiting 停靠轮的 checkpoint 指纹扫描兜底唤醒，与原生
/// "a later run parked on the call" 语义同款。
///
/// 红线：本函数不阻塞等待决定（决定轮询由框架 resume 重入承担——新一轮 run 的
/// RESUME HELD CALLS 段重新 dispatch 同一 call，工具再次进入本函数取决定）。
pub async fn hold_or_take_decision(
    store: Arc<dyn ApprovalStore>,
    ctx: &dyn adk_core::ToolContext,
    pending: ApprovalRequest,
    request: ToolConfirmationRequest,
    set_actions: impl FnOnce(EventActions),
) -> adk_core::Result<Option<ApprovalDecision>> {
    let call_id = pending.function_call_id.clone();
    // ① resume/早到回填：决定已在等待表（REST approve 写回、工具未消费）→ 直接消费
    if let Some(decision) = store.take_decision(&call_id).await.map_err(store_err)? {
        return Ok(Some(decision));
    }
    // ② 登记 pending（upsert 幂等；同 call_id 已决条目由 store 保留语义兜底）
    store
        .record_pending(pending.clone())
        .await
        .map_err(store_err)?;
    // ②b 原生收件箱提交（submit_call：宽 pending 登记 + 收件箱请求卡片）——
    // 失败不阻断窄面停靠（收件箱缺席只降级 REST 决策路径，窄面照常闭环）
    let inbox_call = adk_core::ApprovalCall {
        // scope 口径 = identity 装配（app_name=tenant、user_id=会话属主、
        // session_id=会话 UUID）——与 governed path 的 gate.scope 同源
        scope: adk_core::ApprovalScope::new(
            pending.tenant_id.to_string(),
            pending.owner_user_id.to_string(),
            pending.session_id.to_string(),
        ),
        request: request.clone(),
        reason: format!("Tool '{}' requires user approval", pending.tool),
        agent_name: ctx.agent_name().to_string(),
        invocation_id: ctx.invocation_id().to_string(),
        run_id: None,
        acting: request.acting.clone().map(|acting| *acting),
    };
    match store.submit_inbox(inbox_call).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(
                tool.name = %pending.tool,
                "原生审批服务未装配，停靠走窄面单轨"
            );
        }
        Err(e) => {
            tracing::warn!(
                tool.name = %pending.tool,
                error = %e,
                "原生收件箱提交失败（不阻断窄面停靠）"
            );
        }
    }
    // ③ 挂确认事件 actions：框架据此 Held + 发确认事件 + 挂起收尾（原始请求原样
    //    上屏——function_call_id/args/acting/evidence 全保留，翻译层 SSE 与 resume
    //    扫描同键）
    set_actions(crate::ask_user::confirmation_actions(request));
    Ok(None)
}

/// 审批桥：把 `ToolConfirmationHandler::decide` 接到窄 `ApprovalStore`。
///
/// 回路（设计 §4.1/§5）：工具触发确认 → 桥 record_pending（upsert 幂等）+ 落
/// APPROVAL_REQUESTED + SSE `approval_requested` → REST approve 写回 store →
/// 桥轮询 `take_decision` 取到即返回（决定注入下一轮
/// `RunConfig::tool_confirmation_decisions`）。
///
/// **不自设超时、不自动拒绝**（`docs/approval-timeout-semantics.md`）：本方法
/// 一直等到决定到达；框架侧 `RunConfig::tool_confirmation_timeout` 到点后 drop
/// 本 future，且在 `approval_store` 在场 + `deny_on_confirmation_timeout=false`
/// （默认）时把调用转 **held**（spec 3.3 §7.3），run 以等待收尾。等待行（record_pending）
/// 在整个等待期与挂起后都保留——它是 REST approve 回填的寻址事实源，绝不因超时
/// cancel（cancel 会把挂起调用变成无法回填的孤儿）。
pub struct AdkConfirmationBridge {
    store: Arc<dyn ApprovalStore>,
    ctx: ApprovalCtx,
    poll_interval: Duration,
}

impl AdkConfirmationBridge {
    pub fn new(store: Arc<dyn ApprovalStore>, ctx: ApprovalCtx) -> Self {
        Self {
            store,
            ctx,
            // 50ms 固定间隔下每秒 20 次 store 往返——L3 实现的 take 查询需低成本
            // （主键点查）；长等待部署可用 with_poll_interval 调大间隔。
            poll_interval: Duration::from_millis(50),
        }
    }
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }
}

impl std::fmt::Debug for AdkConfirmationBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdkConfirmationBridge")
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl ToolConfirmationHandler for AdkConfirmationBridge {
    async fn decide(
        &self,
        request: &ToolConfirmationRequest,
    ) -> adk_core::Result<ToolConfirmationDecision> {
        let call_id = request
            .function_call_id
            .clone()
            .unwrap_or_else(|| format!("anon-{}", Uuid::now_v7()));
        // 登记 pending（upsert 幂等）：REST approve 回路的查询来源（SSE approval_requested
        // 与 APPROVAL_REQUESTED 落库由 run 侧翻译层在收到该确认事件时完成）。
        let pending = ApprovalRequest {
            request_id: Uuid::now_v7(),
            tenant_id: self.ctx.tenant_id,
            owner_user_id: self.ctx.owner_user_id,
            session_id: self.ctx.session_id,
            run_id: self.ctx.run_id.clone(),
            function_call_id: call_id.clone(),
            tool: request.tool_name.clone(),
            preview: serde_json::to_string(&request.args).unwrap_or_default(),
            created_at: chrono::Utc::now(),
        };
        self.store
            .record_pending(pending)
            .await
            .map_err(store_err)?;
        // 无内建 deadline：一直轮询到决定到达。框架 `tool_confirmation_timeout` 到点
        // 会 drop 本 future 并把调用转 held（approval_store 在场 + 默认不 deny_on_-
        // confirmation_timeout——spec 3.3 §7.3）；等待行保留供 REST 回填，绝不超时 Deny。
        loop {
            match self.store.take_decision(&call_id).await {
                Ok(Some(d)) => return Ok(to_adk(d)),
                Ok(None) => tokio::time::sleep(self.poll_interval).await,
                Err(e) => return Err(store_err(e)),
            }
        }
    }
}
