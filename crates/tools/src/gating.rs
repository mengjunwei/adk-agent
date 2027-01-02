//! 统一策略审批包装层（最严审批门控包 G1/G2/G3）：MCP 全工具、子代理四工具与
//! `write_file`/`edit_file` 共用的策略包装（策略唯一源 =
//! `session_approval_policy` + `resolve_approval_policy` + `adjudicate_for_with_policy`，
//! 由 L3 `ApprovalGateImpl` 经 [`PolicyGate`] 接口反转注入，本模块不发明第二套规则）。
//!
//! 档位契约（与 shell/web_fetch 现行口径一致；四档审批扩展后五值白名单）：
//! - `auto_approve`：显式 Deny 规则恒拒先行；未被规则拦截的 Ask 免卡直放并落审计
//!   `{label}.auto_approved` / `policy_ref=policy:auto_approve`；显式 Allow 规则命中
//!   亦直放（审计 `{label}.allowed` / `policy_ref=rule`）。全工具域自动放行，沙箱保留。
//! - `full_access`（四档扩展，高危档）：与 auto_approve 同为全域自动放行
//!   （审计 `policy_ref=policy:full_access`）——审批面全域直放；shell 执行面沙箱卸除
//!   由 server-core 执行层承接（本包装不感知执行面），显式 Deny 规则恒拒不变。
//! - `accept_edits`（四档扩展）：仅 [`GatingDomain::FileWrite`]（write_file/edit_file）
//!   自动放行（审计 `policy_ref=policy:accept_edits`）；Mcp/Subagent 域照
//!   `ask_when_needed` 行为（显式 Allow/Deny 规则仍生效，其余挂卡）。
//! - `ask_when_needed`：显式 Deny 恒拒；显式 Allow（命名空间前缀规则或本工具精确参数
//!   指纹规则）直放；其余挂框架 `tool_confirmation` 确认卡（经 [`crate::hold_or_take_decision`]
//!   非阻塞停靠 → 框架 Held + 确认事件 → goal `AwaitingApproval`/parked 或 attended
//!   SSE `approval_requested` 唤醒恢复，严禁自造第二套阻塞等待）。
//! - `always_confirm`：显式 Deny 恒拒；显式 Allow 在裁决层已降级 Ask，本层不消费
//!   standing 前缀规则 → 每次必挂卡，不被任何 Allow 直放（遗留档，不映射 Composer 四档）。
//! - 档位谓词单一源 `wire::dto::{policy_auto_all, policy_auto_file_writes}`——
//!   本层与 server-core shell/URL/动作包装共读，防档位语义分裂。
//!
//! 规则命名空间与指纹隔离：裁决主体 `subject` 恒以域前缀开头
//! （`mcp+tool:` / `subagent+tool:` / `file+write:` + 工具名 + `:` + 参数 JSON），
//! 且 `tool` 恒为工具实名（MCP 带 `mcp__{slug}__` 前缀）：
//! - 普通 shell 规则（`ls`/`git`/`rm` 等词首）不会误命中 `mcp+tool:...` 等主体——跨域零串味；
//! - 显式 Deny/Allow 命名空间规则（既有 `shell_rules` pattern 前缀机制）可按
//!   `mcp+tool:mcp__fs__delete:` 等精确前缀编写，Deny 全策略恒拒；
//! - `approval_rules` 指纹 Allow 同时锁定 `tool == 工具实名` 且
//!   `fingerprint == sha256(subject)`（完整参数指纹，改一字节参数即失效）——
//!   不同 MCP server / 不同文件内容 / 不同子代理参数之间绝不误放；
//! - **不复用 shell standing 词级前缀放行**：standing 面向纯 shell 词法
//!   （`plain_shell_words` 不含 `{`/`"`，且 remember 只取 `preview.command`），对结构化
//!   JSON 参数既无意义又有部分前缀误放风险；本层不调用 `standing_allow`，只认显式规则
//!   与精确参数指纹，符合最严档「明确接受弹卡多」口径。
//!
//! 审批卡参数预览安全：[`redacted_preview`] 先经 `Redactor` 递归脱敏字符串值再序列化，
//! 按 2048 字符截断并附截断提示；`ToolConfirmationRequest.args` 同样使用脱敏后 JSON
//! 值（框架恢复重入取原 FunctionCall 的 `held.args` 执行，`resume_mismatch` 只校验
//! `acting.agent.id` 与 `origin`，不比对 request.args——已核对 llm_agent/governance），
//! 防密钥经 `inbox_by_session` / transcript `APPROVAL_REQUESTED` meta 入卡或落库。
use std::sync::Arc;

use adk_core::audit_log::{AuditDecision, AuditRecordKind, AuditTrail};
use adk_core::{
    BatchGroup, EventActions, ReadonlyContext, Tool, ToolContext, ToolEffect, ToolOrigin, Toolset,
};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    ApprovalDecision, ApprovalRequest, ApprovalStore, hold_or_take_decision, identity_from_ctx,
};

/// 审批预览长度上限（字符数，约 2KB；超限截断并追加明确提示）。
pub const PREVIEW_MAX_CHARS: usize = 2048;

/// MCP 工具裁决主体命名空间前缀。
pub const NS_MCP: &str = "mcp+tool";
/// 子代理四工具裁决主体命名空间前缀。
pub const NS_SUBAGENT: &str = "subagent+tool";
/// 文件写工具裁决主体命名空间前缀。
pub const NS_FILE_WRITE: &str = "file+write";

/// 三域审批拒绝错误码（MCP / 子代理 / 文件写）——审批拒绝回执语义识别单一源，
/// 供 `agent` 审批错误回调与 PlatformHooks 识别（拒绝码不覆盖、不通用化）。
pub const GATING_DENIED_CODES: [&str; 3] = [
    "tool.mcp.denied",
    "tool.subagent.denied",
    "tool.file_write.denied",
];

/// 判断错误码是否为三域审批拒绝码。
pub fn is_gating_denied_code(code: &str) -> bool {
    GATING_DENIED_CODES.contains(&code)
}

/// 若 `subject` 属于 G1/G2/G3 非 shell 命名空间裁决主体，返回其命名空间标签——
/// `approval` 裁决层据此把命名空间主体分流到带 `:` 边界的专用规则匹配器，
/// 严禁走 shell 命令的裸 `strip_prefix`（L1 修复：`pattern="m"`/`"f"` 不得误命中）。
pub fn namespace_of_subject(subject: &str) -> Option<&'static str> {
    if subject.starts_with("mcp+tool:") {
        Some(NS_MCP)
    } else if subject.starts_with("subagent+tool:") {
        Some(NS_SUBAGENT)
    } else if subject.starts_with("file+write:") {
        Some(NS_FILE_WRITE)
    } else {
        None
    }
}

/// 三档策略门裁决结果（与 `approval::Verdict` 同构，避免 L2 `tools` 反向依赖 L3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyVerdict {
    Allow,
    Deny(String),
    Ask,
}

/// 策略门窄接口（接口反转：L2 `tools` 定义、L3 `approval::ApprovalGateImpl` 实现）。
/// 只暴露三档策略与三层裁决入口，不另建规则模型。
#[async_trait::async_trait]
pub trait PolicyGate: Send + Sync {
    /// 会话审批策略（`session_approval_policy` 单源：sessions.settings 经
    /// `wire::dto::resolve_approval_policy` 解析）。
    async fn session_policy(&self, session_id: Uuid) -> String;
    /// 绑定租户/会话/用户的三层裁决（`adjudicate_for_with_policy` 单源）。
    async fn adjudicate_for_policy(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        tool: &str,
        subject: &str,
        policy: &str,
    ) -> util::AppResult<PolicyVerdict>;
    /// 窄审批存储视图（`hold_or_take_decision` 登记 pending / 消费决定用）。
    fn approval_store(&self) -> Arc<dyn ApprovalStore>;
}

/// 受门控工具域（决定命名空间前缀与拒绝错误码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatingDomain {
    Mcp,
    Subagent,
    FileWrite,
}

impl GatingDomain {
    pub fn namespace(self) -> &'static str {
        match self {
            Self::Mcp => NS_MCP,
            Self::Subagent => NS_SUBAGENT,
            Self::FileWrite => NS_FILE_WRITE,
        }
    }

    fn denied_err_code(self) -> &'static str {
        match self {
            Self::Mcp => GATING_DENIED_CODES[0],
            Self::Subagent => GATING_DENIED_CODES[1],
            Self::FileWrite => GATING_DENIED_CODES[2],
        }
    }

    /// 裁决主体（喂给 `adjudicate_for_with_policy` 的 `cmd` 参数）：域命名空间 +
    /// 工具实名 + 完整参数 JSON——shell 规则与指纹规则均不与 shell 命令串混用。
    pub fn subject(self, tool: &str, args: &Value) -> String {
        let json = serde_json::to_string(args).unwrap_or_default();
        format!("{}:{tool}:{json}", self.namespace())
    }
}

/// 敏感参数 key 名识别（M1 修复：正则只认 `sk-`/bearer 等前缀，通用密码/token 明文会漏）。
/// key 小写后精确命中敏感名单，或按常见复合后缀（如 `accessToken`/`refresh_token`/
/// `client_secret`/`dbPassword`）命中，视为敏感字段。
pub fn is_sensitive_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase().replace('-', "_");
    const EXACT: [&str; 15] = [
        "password",
        "passwd",
        "pwd",
        "token",
        "secret",
        "api_key",
        "apikey",
        "authorization",
        "auth",
        "credential",
        "credentials",
        "private_key",
        "access_key",
        "secret_key",
        "secretkey",
    ];
    if EXACT.contains(&k.as_str()) {
        return true;
    }
    const SUFFIXES: [&str; 9] = [
        "password",
        "passwd",
        "token",
        "secret",
        "api_key",
        "apikey",
        "private_key",
        "access_key",
        "credential",
    ];
    SUFFIXES.iter().any(|s| k.ends_with(s))
}

/// 递归脱敏 JSON（保证返回仍是合法 JSON 值结构）：敏感 key 名下的字符串值整体替换为
/// `[REDACTED]`，其余字符串值跑 `Redactor` 正则；非字符串值继续递归。
pub fn redact_value(value: &Value, redactor: &util::redact::Redactor) -> Value {
    match value {
        Value::String(s) => Value::String(redactor.redact(s)),
        Value::Array(arr) => Value::Array(arr.iter().map(|v| redact_value(v, redactor)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    if is_sensitive_key(k) && v.is_string() {
                        (k.clone(), Value::String("[REDACTED]".to_string()))
                    } else {
                        (k.clone(), redact_value(v, redactor))
                    }
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn truncate_chars(s: &str, max_chars: usize, notice: &str) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}{notice}")
}

/// 审批卡参数预览：Redactor 脱敏 + 2048 字符（~2KB）上限 + 截断提示。
pub fn redacted_preview(args: &Value) -> String {
    let redactor = util::redact::Redactor::new();
    let redacted = redact_value(args, &redactor);
    let raw = serde_json::to_string(&redacted).unwrap_or_default();
    let safe = redactor.redact(&raw);
    truncate_chars(
        &safe,
        PREVIEW_MAX_CHARS,
        "\n...[truncated: preview exceeds 2KB (2048 chars) limit]",
    )
}

/// 审计 command 展示串（脱敏且限长，避免大参数撑爆审计 ext）。
fn safe_subject_for_audit(subject: &str) -> String {
    let redactor = util::redact::Redactor::new();
    let safe = redactor.redact(subject);
    truncate_chars(&safe, PREVIEW_MAX_CHARS, "\n...[truncated]")
}

/// 审批拒绝错误（B2 修复）：`ErrorCategory::Forbidden`（框架 `is_rejection()=true` →
/// 原生 `tool_error_response` 在 `expose_tool_error_messages=false` 下也附带拒绝原因文本），
/// 且 `RetryHint.should_retry=false`（对齐框架拒绝不可重试语义，不诱导模型重试）。
fn deny_err(code: &'static str, message: &str) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::Forbidden,
        code,
        message.to_string(),
    )
    .with_retry(adk_core::RetryHint {
        should_retry: false,
        ..Default::default()
    })
}

fn tool_err(code: &'static str, message: &str) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::Unavailable,
        code,
        message.to_string(),
    )
}

fn input_err(message: &str) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::InvalidInput,
        "tool.invalid_arguments",
        message.to_string(),
    )
}

/// 审计记录（旁路语义：trail 缺席跳过、记录失败仅 Warn 不阻断已裁决的放行/拒绝；
/// 骨架与 server-core `audit_tool_verdict` 对齐）。
#[allow(clippy::too_many_arguments)]
async fn audit_verdict(
    ctx: &dyn ToolContext,
    trail: Option<AuditTrail>,
    kind: AuditRecordKind,
    action: &str,
    decision: AuditDecision,
    policy_ref: &str,
    tool: &str,
    subject_safe: &str,
    reason: Option<&str>,
) {
    let Some(trail) = trail else { return };
    let mut draft = adk_core::audit_log::AuditRecordDraft::new(kind, action)
        .actor(adk_core::audit_log::AuditActor::for_context(ctx))
        .args_digest(trail.digest(&serde_json::json!({ "command": subject_safe })))
        .decision(decision)
        .policy_ref(policy_ref)
        .ext("tool", Value::String(tool.to_string()))
        .ext("command", Value::String(subject_safe.to_string()))
        .ext(
            "functionCallId",
            Value::String(ctx.function_call_id().to_string()),
        )
        .ext("sessionId", Value::String(ctx.session_id().to_string()));
    if let Some(r) = reason {
        draft = draft.ext("reason", Value::String(r.to_string()));
    }
    if let Err(e) = trail.record(draft).await {
        tracing::warn!(error = %e, action = %action, "gating 裁决审计记录失败（不阻断裁决）");
    }
}

/// 三档策略审批包装工具（`name`/`declaration`/`origin` 等声明面全量转发 inner——
/// 不转发会让模型收到无 parameters 声明发空参卡死；`origin` 与声明摘要跨 run 确定性
/// 保证 resume_mismatch 校验通过）。
pub struct GatedTool {
    inner: Arc<dyn Tool>,
    gate: Arc<dyn PolicyGate>,
    domain: GatingDomain,
}

impl GatedTool {
    pub fn new(inner: Arc<dyn Tool>, gate: Arc<dyn PolicyGate>, domain: GatingDomain) -> Self {
        Self {
            inner,
            gate,
            domain,
        }
    }
}

/// 批量包装一组工具（`gate=None` 仅供无审批门的纯单测宿主桩形态；生产恒传 `Some`）。
pub fn wrap_tools(
    tools: Vec<Arc<dyn Tool>>,
    gate: Option<Arc<dyn PolicyGate>>,
    domain: GatingDomain,
) -> Vec<Arc<dyn Tool>> {
    tools
        .into_iter()
        .map(|t| match &gate {
            Some(g) => Arc::new(GatedTool::new(t, g.clone(), domain)) as Arc<dyn Tool>,
            None => t,
        })
        .collect()
}

#[async_trait::async_trait]
impl Tool for GatedTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn declaration(&self) -> Value {
        self.inner.declaration()
    }
    fn enhanced_description(&self) -> String {
        self.inner.enhanced_description()
    }
    fn is_long_running(&self) -> bool {
        self.inner.is_long_running()
    }
    fn is_builtin(&self) -> bool {
        self.inner.is_builtin()
    }
    fn parameters_schema(&self) -> Option<Value> {
        self.inner.parameters_schema()
    }
    fn response_schema(&self) -> Option<Value> {
        self.inner.response_schema()
    }
    fn annotations(&self) -> Option<&Value> {
        self.inner.annotations()
    }
    fn origin(&self) -> &str {
        self.inner.origin()
    }
    fn required_scopes(&self) -> &[&str] {
        self.inner.required_scopes()
    }
    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }
    fn effect(&self) -> ToolEffect {
        self.inner.effect()
    }
    fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
        self.inner.timeout_override()
    }
    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }
    fn batch_group(&self) -> Option<BatchGroup> {
        self.inner.batch_group()
    }
    fn is_agent_delegation(&self) -> bool {
        self.inner.is_agent_delegation()
    }
    fn egress(&self, args: &Value) -> adk_core::egress::ToolEgress {
        self.inner.egress(args)
    }
    fn approval_evidence(&self, args: &Value) -> Vec<adk_core::Evidence> {
        self.inner.approval_evidence(args)
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        let audit_trail = ctx.run_config().and_then(|c| c.audit.clone());
        let label = self.inner.name().to_string();
        let err_code = self.domain.denied_err_code();

        // 文件写空 path 早拦：参数缺失直接 invalid_arguments，不弹空预览卡
        if self.domain == GatingDomain::FileWrite
            && !args
                .get("path")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(input_err("Invalid arguments: non-empty 'path' is required"));
        }

        let (tenant_id, session_id, user_id) = match (
            Uuid::parse_str(ctx.app_name()),
            Uuid::parse_str(ctx.session_id()),
            Uuid::parse_str(ctx.user_id()),
        ) {
            (Ok(t), Ok(s), Ok(u)) => (t, s, u),
            _ => {
                return Err(tool_err(
                    err_code,
                    "Invalid tenant, session or user identity; approval adjudication unavailable",
                ));
            }
        };

        let subject = self.domain.subject(&label, &args);
        let subject_safe = safe_subject_for_audit(&subject);
        let preview = redacted_preview(&args);
        let policy = self.gate.session_policy(session_id).await;

        match self
            .gate
            .adjudicate_for_policy(tenant_id, session_id, user_id, &label, &subject, &policy)
            .await
        {
            Ok(PolicyVerdict::Allow) => {
                audit_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    AuditRecordKind::ToolCall,
                    &format!("{label}.allowed"),
                    AuditDecision::Allowed,
                    "rule",
                    &label,
                    &subject_safe,
                    None,
                )
                .await;
                self.inner.execute(ctx, args).await
            }
            Ok(PolicyVerdict::Deny(reason)) => {
                audit_verdict(
                    ctx.as_ref(),
                    audit_trail.clone(),
                    AuditRecordKind::ToolCall,
                    &format!("{label}.denied"),
                    AuditDecision::Denied,
                    "rule",
                    &label,
                    &subject_safe,
                    Some(&reason),
                )
                .await;
                Err(deny_err(
                    err_code,
                    &format!("Tool '{label}' rejected by rule: {reason}"),
                ))
            }
            Ok(PolicyVerdict::Ask) => {
                // 档位自动放行分流（四档审批扩展；谓词单一源 wire::dto——全域档
                // auto_approve/full_access 放行全部域，accept_edits 仅放行文件写域，
                // 其余档挂卡。审计照落 {label}.auto_approved——审批旁路≠审计旁路）：
                let tier_auto = if self.domain == GatingDomain::FileWrite {
                    wire::dto::policy_auto_file_writes(&policy)
                } else {
                    wire::dto::policy_auto_all(&policy)
                };
                if tier_auto {
                    audit_verdict(
                        ctx.as_ref(),
                        audit_trail.clone(),
                        AuditRecordKind::ToolCall,
                        &format!("{label}.auto_approved"),
                        AuditDecision::Allowed,
                        &format!("policy:{policy}"),
                        &label,
                        &subject_safe,
                        None,
                    )
                    .await;
                    return self.inner.execute(ctx, args).await;
                }
                // ask_when_needed / always_confirm / accept_edits 非文件写域：框架事件流
                // 确认挂卡（非阻塞——
                // B1 修复：本包装从不内联调用 handler.decide，挂起只依赖
                // hold_or_take_decision 的窄 pending + 原生 inbox + ctx actions.tool_confirmation
                // 契约，与 handler 是否配置无关。goal/scheduler/子代理子 run 的生产
                // RunConfig tool_confirmation_handler 恒为 None，必须照常挂卡而非报
                // "Approval not enabled" 继续跑 run。真实登记失败由下方 `?` 按 store Err 上抛）。
                let call_id = ctx.function_call_id().to_string();
                let request = adk_core::ToolConfirmationRequest {
                    tool_name: label.clone(),
                    function_call_id: Some(call_id.clone()),
                    // 卡面/收件箱预览参数：脱敏后的 JSON 值（恢复执行取原 FunctionCall
                    // 的 held.args，不消费本字段——密钥不落 adk_pending/transcript meta）
                    args: redact_value(&args, &util::redact::Redactor::new()),
                    acting: Some(Box::new(ctx.acting_context().clone())),
                    origin: Some(ToolOrigin::of(self)),
                    evidence: Vec::new(),
                };
                let (tenant, owner, session) = identity_from_ctx(ctx.as_ref())?;
                let pending = ApprovalRequest {
                    request_id: Uuid::now_v7(),
                    tenant_id: tenant,
                    owner_user_id: owner,
                    session_id: session,
                    run_id: crate::approval::pending_run_id(ctx.as_ref()),
                    function_call_id: call_id,
                    tool: label.clone(),
                    preview,
                    created_at: chrono::Utc::now(),
                };
                let store = self.gate.approval_store();
                match hold_or_take_decision(
                    store,
                    ctx.as_ref(),
                    pending,
                    request,
                    |a: EventActions| ctx.set_actions(a),
                )
                .await?
                {
                    Some(ApprovalDecision::Approve { .. }) => {
                        audit_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            AuditRecordKind::Approval,
                            &label,
                            AuditDecision::Approved,
                            "confirmation",
                            &label,
                            &subject_safe,
                            None,
                        )
                        .await;
                        self.inner.execute(ctx, args).await
                    }
                    Some(ApprovalDecision::Deny { reason }) => {
                        audit_verdict(
                            ctx.as_ref(),
                            audit_trail.clone(),
                            AuditRecordKind::Approval,
                            &label,
                            AuditDecision::Rejected,
                            "confirmation",
                            &label,
                            &subject_safe,
                            Some(&reason),
                        )
                        .await;
                        Err(deny_err(
                            err_code,
                            &format!("Tool '{label}' denied by operator: {reason}"),
                        ))
                    }
                    None => Ok(adk_core::confirmation_pending_response(format!(
                        "Tool '{label}' awaiting approval"
                    ))),
                }
            }
            Err(e) => Err(tool_err(
                err_code,
                &format!("Approval adjudication failed for tool '{label}': {e}"),
            )),
        }
    }
}

/// 整工具集包装视图（G1 MCP 工具集全接）：inner 产出的**每一个**工具都包进
/// [`GatedTool`]，无按名单放行的透传分支（插件/团队 MCP 不管命名如何均 100% 过门）。
pub struct GatedToolset {
    inner: Arc<dyn Toolset>,
    gate: Arc<dyn PolicyGate>,
    domain: GatingDomain,
}

impl GatedToolset {
    pub fn new(inner: Arc<dyn Toolset>, gate: Arc<dyn PolicyGate>, domain: GatingDomain) -> Self {
        Self {
            inner,
            gate,
            domain,
        }
    }

    /// MCP 工具集门控包装便捷构造（域恒为 [`GatingDomain::Mcp`]）。
    pub fn mcp(inner: Arc<dyn Toolset>, gate: Arc<dyn PolicyGate>) -> Self {
        Self::new(inner, gate, GatingDomain::Mcp)
    }
}

#[async_trait::async_trait]
impl Toolset for GatedToolset {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn tools(&self, ctx: Arc<dyn ReadonlyContext>) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        let tools = self.inner.tools(ctx).await?;
        Ok(tools
            .into_iter()
            .map(|t| Arc::new(GatedTool::new(t, self.gate.clone(), self.domain)) as Arc<dyn Tool>)
            .collect())
    }

    async fn process_llm_request(
        &self,
        ctx: Arc<dyn ReadonlyContext>,
        request: &mut adk_core::LlmRequest,
    ) -> adk_core::Result<()> {
        self.inner.process_llm_request(ctx, request).await
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sensitive_key_values_masked_for_common_password_and_token_shapes() {
        let args = json!({
            "password": "supersecret123",
            "apiKey": "my-generic-token-abcdef",
            "nested": { "accessToken": "plain-refresh-value", "note": "keep-visible" },
            "tokenCount": 42
        });
        let redacted = redact_value(&args, &util::redact::Redactor::new());
        assert_eq!(redacted["password"], json!("[REDACTED]"));
        assert_eq!(redacted["apiKey"], json!("[REDACTED]"));
        assert_eq!(redacted["nested"]["accessToken"], json!("[REDACTED]"));
        assert_eq!(redacted["nested"]["note"], json!("keep-visible"));
        assert_eq!(redacted["tokenCount"], json!(42));
        let preview = redacted_preview(&args);
        assert!(
            !preview.contains("supersecret123") && !preview.contains("my-generic-token-abcdef")
        );
        assert_eq!(namespace_of_subject("mcp+tool:x:{}"), Some(NS_MCP));
        assert_eq!(namespace_of_subject("git status"), None);
        assert!(is_gating_denied_code("tool.mcp.denied"));
        assert!(!is_gating_denied_code("tool.shell.denied"));
    }

    #[test]
    fn subject_namespace_isolated_from_shell_words() {
        let args = json!({"path": "src/main.rs", "content": "hello"});
        for domain in [
            GatingDomain::Mcp,
            GatingDomain::Subagent,
            GatingDomain::FileWrite,
        ] {
            let s = domain.subject("some_tool", &args);
            assert!(s.starts_with(domain.namespace()));
            assert!(s.starts_with(&format!("{}:some_tool:", domain.namespace())));
            // 含 JSON 花括号/引号：shell standing 纯词法（plain_shell_words）永不命中，
            // 也不以 git/ls/cat/cargo 等沙箱白名单首词开头
            assert!(!s.starts_with("git "));
            assert!(!s.starts_with("cat "));
            assert!(s.contains('{'));
        }
    }

    #[test]
    fn preview_redacts_secrets_and_caps_at_2kb() {
        let secret = "sk-liveABCDEFGHIJKLMNOP123456";
        let args = json!({
            "token": "Bearer abcdefghijklmnop1234567890",
            "api_key": secret,
            "aaa_note": format!("raw token {secret}"),
            "blob": "x".repeat(10_000),
        });
        let p = redacted_preview(&args);
        assert!(!p.contains(secret), "预览不得含明文密钥：{p}");
        assert!(p.contains("[REDACTED]"), "敏感 key 值应为 [REDACTED]：{p}");
        assert!(
            p.contains("***"),
            "非敏感 key 内嵌密钥应含 Redactor 掩码：{p}"
        );
        assert!(p.contains("[truncated"), "超限应带截断提示：{p}");
        assert!(
            p.chars().count() <= PREVIEW_MAX_CHARS + 64,
            "预览长度应受 2KB 上限约束，实际 {}",
            p.chars().count()
        );
    }

    #[test]
    fn redact_value_keeps_valid_json_structure() {
        let args = json!({ "nested": { "list": ["sk-test1234567890", 42] } });
        let redacted = redact_value(&args, &util::redact::Redactor::new());
        assert!(redacted.is_object());
        assert_eq!(redacted["nested"]["list"][1], json!(42));
        let s = redacted["nested"]["list"][0].as_str().unwrap_or_default();
        assert!(!s.contains("1234567890"), "叶子字符串应脱敏：{s}");
    }
}
