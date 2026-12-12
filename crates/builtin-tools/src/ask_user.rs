//! ask_user 工具：经 ToolContext::set_actions 挂 tool_confirmation，进入审批回路。
//!
//! C2 修复（挂起生命周期）：工具挂确认事件 actions 的同时**自行登记审批等待表**
//! （注入窄接口 `tools::ApprovalStore`）——等待表条目是 REST approve/ask-answer
//! 回填的寻址事实源；此前条目只由 `AdkConfirmationBridge` 在 governed resume 被
//! 询问时登记，而本项目确认策略恒 Never（builder.rs），桥从不被询问 → 等待表无
//! 条目 → 前端回填落 4101。工具同时承担 resume 重入的决定消费：新一轮 run 的
//! RESUME HELD CALLS 段重新 dispatch 本工具（框架镜像 llm_agent.rs:4154-4196），
//! 经 `tools::hold_or_take_decision` 取走已回填决定。
//!
//! 文本通道全链图（goal P2 Task 3，ask 回填与生命周期/审批档交汇的最终形态）：
//! REST approve note / ask-answer answer → 窄决定 `Approve { answer }` 写审批域
//! 等待表（Task 1 决定面 + 双视图镜像桥）→ goal worker wake 后恢复轮重派 held
//! call（框架恢复扫描 llm_agent.rs:520-527）→ 本工具重入 hold_or_take_decision
//! 窄视图取走决定 → **用户文本作为 FunctionResponse 注入**（恢复轮模型从历史
//! 接续）→ ScriptedLlm 式后续脚本消费文本产出。文本与决定同一原子写、同一恢复
//! 轮消费，不引入第二套注入通道。无决定重派时工具再走挂起分支（held again），
//! 与首挂形态一致。
//!
//! 确认请求携带 acting（ctx.acting_context）与 origin（ToolOrigin::of(self)）：
//! 框架 resume 校验（镜像 governance.rs `resume_mismatch`）要求 hold 记录发起
//! agent 与工具声明摘要，缺任一即拒绝恢复（"does not record which agent/tool"）。
//! FunctionTool 闭包拿不到自身 `ToolOrigin`，故以自定义 Tool 实现替代。
use std::sync::Arc;

use adk_core::{Tool, ToolConfirmationRequest, ToolContext, ToolOrigin};
use serde_json::{Value, json};
use tools::{ApprovalRequest, ApprovalStore, confirmation_actions, hold_or_take_decision};

/// ask_user 工具：向用户提问并等待确认（触发审批回路）。
pub struct AskUserTool {
    approvals: Option<Arc<dyn ApprovalStore>>,
}

impl AskUserTool {
    pub fn new(approvals: Option<Arc<dyn ApprovalStore>>) -> Self {
        Self { approvals }
    }
}

#[async_trait::async_trait]
impl Tool for AskUserTool {
    fn name(&self) -> &str {
        "ask_user"
    }

    fn description(&self) -> &str {
        // 对标 CC AskUserQuestion decision guidance（对比文档 G10）：仅在答案
        // 改变下一步行动时才问——防模型把可自查的决策推给用户（真机高频坏习惯）
        "Ask the user a question and wait for their confirmation (triggers the approval \
flow). Only ask when the answer would change what you do next — resolve everything you \
can yourself first. For a question with preset choices, pass `questions`: a JSON array \
string of {\"question\", \"header?\", \"options\": [{\"label\", \"description?\"}], \
\"allow_free_text?\"} objects — the UI renders radio options plus a free-text note."
    }

    /// 参数声明（schema 缺席时模型发空调用——question 落空串挂起无意义审批卡，
    /// 与 code.rs 参数 schema 段注同源同修；自定义 Tool 手写 schema，等价
    /// FunctionTool::with_parameters_schema 的声明面，不挂 ArgumentCheck——
    /// 挂起语义下空 question 仍以占位形态放行）。questions 入口（终验 D-1）：
    /// 前端 radio 结构化选项卡的唯一数据源——schema 未声明则模型按 schema 传参
    /// 只会给 question，结构化选项卡结构性不可达。
    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "The question to ask the user.",
                },
                "questions": {
                    "type": "string",
                    "description": "Optional. JSON array string of question objects for structured choices: [{\"question\": \"...\", \"header\": \"...\", \"options\": [{\"label\": \"...\", \"description\": \"...\"}], \"allow_free_text\": true}]. Provide this when the user should pick from preset options.",
                },
            },
            "required": ["question"],
        }))
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        let question = args
            .get("question")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        // questions 结构化入参透传（终验 D-1）：schema 声明+execute 转发缺一则
        // 选项卡数据结构性不可达——preview/确认 args 原样携带，前端 askCard
        // 双形态解析消费（questions JSON 串数组优先，单 question 回落）
        let mut payload = json!({ "question": question });
        if let Some(q) = args.get("questions") {
            payload["questions"] = q.clone();
        }
        let request = ToolConfirmationRequest {
            tool_name: self.name().to_string(),
            function_call_id: Some(ctx.function_call_id().to_string()),
            args: payload.clone(),
            // resume 校验（governance.rs resume_mismatch）的发起 agent 记录
            acting: Some(Box::new(ctx.acting_context().clone())),
            // resume 校验的工具发布者 + 声明摘要（本工具声明固定，跨 run 确定性）
            origin: Some(ToolOrigin::of(self)),
            evidence: Vec::new(),
        };
        match &self.approvals {
            Some(store) => {
                // 挂起或消费决定（resume 重入）——统一走事件流挂起入口
                let (tenant, owner, session) = tools::identity_from_ctx(ctx.as_ref())?;
                let pending = ApprovalRequest {
                    request_id: uuid::Uuid::now_v7(),
                    tenant_id: tenant,
                    owner_user_id: owner,
                    session_id: session,
                    run_id: ctx.invocation_id().to_string(),
                    function_call_id: ctx.function_call_id().to_string(),
                    tool: self.name().to_string(),
                    preview: payload.to_string(),
                    created_at: chrono::Utc::now(),
                };
                let store = Arc::clone(store);
                match hold_or_take_decision(
                    store,
                    ctx.as_ref(),
                    pending,
                    request,
                    |a| ctx.set_actions(a),
                )
                .await?
                {
                    // 文本注入（Task 3）：Some 非空白 = 用户答案原样进
                    // FunctionResponse（恢复轮模型从历史接续——无人值守 ask 回填的
                    // 落地形态）；None / 空白串 = 纯批准占位（空白串与 REST approve
                    // note 空白串→None 口径对齐——Task 2 审查带账的消费端统一）
                    Some(tools::ApprovalDecision::Approve { answer }) => {
                        let reply = match answer {
                            Some(text) if !text.trim().is_empty() => text,
                            _ => "The user has confirmed".to_string(),
                        };
                        Ok(json!({
                            "status": "ok",
                            "answer": reply,
                            "question": question,
                        }))
                    }
                    Some(tools::ApprovalDecision::Deny { reason }) => Err(adk_core::AdkError::new(
                        adk_core::ErrorComponent::Tool,
                        adk_core::ErrorCategory::Unavailable,
                        "tool.ask_user.denied",
                        format!("The user declined to answer: {reason}"),
                    )),
                    // 已挂起：框架持有调用等待决定，工具以 pending 响应收尾
                    None => Ok(adk_core::confirmation_pending_response(
                        "Tool 'ask_user' is waiting for the user's reply",
                    )),
                }
            }
            None => {
                // 审批域缺席：仅挂事件 actions（框架挂起流照走，无回填通道）
                ctx.set_actions(confirmation_actions(request));
                Ok(json!({ "status": "pending", "question": question }))
            }
        }
    }
}

/// 装配便捷入口（保留原函数名：lib.rs build_registry 与测试共用）。
pub fn ask_user_tool(approvals: Option<Arc<dyn ApprovalStore>>) -> Arc<dyn Tool> {
    Arc::new(AskUserTool::new(approvals))
}
