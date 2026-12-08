//! ask_user resume 消费决定面测试（goal P2 Task 3）：`Approve { answer }` 文本
//! 注入工具结果、`None` 纯批准占位回归、`Deny` 拒绝错误回归——恢复轮重入的
//! 决定消费语义锁定（窄 store 取走决定 → FunctionResponse 携带用户文本 →
//! 模型从历史接续，文本注入 = 无人值守 ask 回填的落地形态）。
//!
//! mock 窄 store：本 crate 为 L2 工具层，不依赖 approval 域（L3 实现）——消费
//! 语义只依赖 `tools::ApprovalStore` 窄契约。决定面统一（Task 1）的域内行为
//! （镜像桥/take_approval override）由 approval/tests/decision_plane_test 锁定，
//! 本文件只锁 ask_user 的消费端形态。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_else / is_ok，禁 unwrap/expect。
use std::sync::{Arc, Mutex};

use adk_core::{Content, EventActions, ToolContext};
use builtin_tools::ask_user_tool;
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};
use util::AppResult;
use uuid::Uuid;

/// 测试身份三元组（identity_from_ctx 要求 UUID 字符串——装配口径 identity.rs：
/// app_name=tenant、user_id=会话属主、session_id=会话 UUID 字符串形式）。
const TENANT: &str = "55555555-5555-5555-5555-555555555555";
const OWNER: &str = "66666666-6666-6666-6666-666666666666";
const SESSION: &str = "77777777-7777-7777-7777-777777777777";

/// 预置决定的 mock 窄 store：`take_decision` 取走预置决定（resume 重入形态——
/// 决定已由 REST/域内回填，工具重入取走消费）。
struct DecidedStore {
    decided: Mutex<Option<ApprovalDecision>>,
}

impl DecidedStore {
    fn with(decision: ApprovalDecision) -> Arc<Self> {
        Arc::new(Self {
            decided: Mutex::new(Some(decision)),
        })
    }
}

#[async_trait::async_trait]
impl ApprovalStore for DecidedStore {
    async fn record_pending(&self, _req: ApprovalRequest) -> AppResult<()> {
        Ok(())
    }

    async fn list_pending(
        &self,
        _tenant_id: Uuid,
        _session_id: Option<Uuid>,
    ) -> AppResult<Vec<ApprovalRequest>> {
        Ok(vec![])
    }

    async fn take_decision(&self, _function_call_id: &str) -> AppResult<Option<ApprovalDecision>> {
        Ok(self
            .decided
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take())
    }

    async fn decide(&self, _request_id: Uuid, _decision: ApprovalDecision) -> AppResult<bool> {
        Ok(false)
    }

    async fn decide_by_call(
        &self,
        _function_call_id: &str,
        _decision: ApprovalDecision,
    ) -> AppResult<bool> {
        Ok(false)
    }

    async fn pending_count(&self, _tenant_id: Uuid) -> AppResult<u64> {
        Ok(0)
    }

    async fn cancel_pending(&self, _function_call_id: &str) -> AppResult<bool> {
        Ok(false)
    }

    async fn ownership(&self, _request_id: Uuid) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        Ok(None)
    }

    async fn ownership_by_call(
        &self,
        _function_call_id: &str,
    ) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        Ok(None)
    }
}

/// resume 重入形态 ctx：UUID 身份三元组（identity_from_ctx 可解析）+ 固定
/// call_id + 捕获 set_actions（决定消费后不应再挂确认 actions）。
struct ResumeCtx {
    content: Content,
    actions: Mutex<EventActions>,
}

impl ResumeCtx {
    fn new() -> Self {
        Self {
            content: Content::new("user"),
            actions: Mutex::new(EventActions::default()),
        }
    }

    fn actions(&self) -> EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for ResumeCtx {
    fn invocation_id(&self) -> &str {
        "inv-ask-resume"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        OWNER
    }
    fn app_name(&self) -> &str {
        TENANT
    }
    fn session_id(&self) -> &str {
        SESSION
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.content
    }
}

#[async_trait::async_trait]
impl adk_core::CallbackContext for ResumeCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl ToolContext for ResumeCtx {
    fn function_call_id(&self) -> &str {
        "call-ask-resume-1"
    }
    fn actions(&self) -> EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn set_actions(&self, a: EventActions) {
        *self.actions.lock().unwrap_or_else(|e| e.into_inner()) = a;
    }
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}

/// resume 重入执行：预置决定的 store 进工具 → execute →（决定，输出）。
async fn execute_resume(
    store: Arc<dyn ApprovalStore>,
    question: &str,
) -> (adk_core::Result<serde_json::Value>, EventActions) {
    let tool = ask_user_tool(Some(store));
    let ctx = Arc::new(ResumeCtx::new());
    let out = tool
        .execute(ctx.clone(), serde_json::json!({ "question": question }))
        .await;
    (out, ctx.actions())
}

/// 文本注入主形态：`Approve { answer: Some }` → 用户文本原样进工具结果
/// （非占位），恢复轮模型经 FunctionResponse 从历史接续。
#[tokio::test]
async fn answer_text_injected_as_tool_result() {
    let store = DecidedStore::with(ApprovalDecision::Approve {
        answer: Some("周三 14:00".into()),
    });
    let (out, actions) = execute_resume(store, "周三几点开会？").await;
    let value = match out {
        Ok(v) => v,
        Err(e) => panic!("resume 消费不应报错：{} {}", e.code, e.message),
    };
    if value.get("answer").and_then(|v| v.as_str()) != Some("周三 14:00") {
        panic!("用户文本应原样注入工具结果（非占位），实际 {value}");
    }
    if value.get("status").and_then(|v| v.as_str()) != Some("ok") {
        panic!("status 应为 ok，实际 {value}");
    }
    if value.get("question").and_then(|v| v.as_str()) != Some("周三几点开会？") {
        panic!("问题应回带，实际 {value}");
    }
    // 决定取走即正常收尾：不再挂确认 actions（无二次 hold）
    if actions.tool_confirmation.is_some() {
        panic!("resume 消费不应再次挂确认 actions");
    }
}

/// 占位回归：`Approve { answer: None }` = 纯批准（shell 等工具形态），占位文案
/// 与 P1 语义一致。
#[tokio::test]
async fn approve_without_answer_keeps_placeholder() {
    let store = DecidedStore::with(ApprovalDecision::Approve { answer: None });
    let (out, _) = execute_resume(store, "确认继续？").await;
    let value = match out {
        Ok(v) => v,
        Err(e) => panic!("纯批准消费不应报错：{} {}", e.code, e.message),
    };
    if value.get("answer").and_then(|v| v.as_str()) != Some("The user has confirmed") {
        panic!("answer=None 应保持既有占位语义，实际 {value}");
    }
}

/// 空白答案口径统一（Task 2 审查带账的消费端落点）：ask-answer 停靠路径允许
/// `Some("")` 落库而 approve note 空白串已归一 None——本端消费空白串按纯批准
/// 占位处理，两入口口径对称（空文本 = 用户确认但未留文字，不向模型注入空串）。
#[tokio::test]
async fn blank_answer_treated_as_plain_approve() {
    let store = DecidedStore::with(ApprovalDecision::Approve {
        answer: Some("   ".into()),
    });
    let (out, _) = execute_resume(store, "确认继续？").await;
    let value = match out {
        Ok(v) => v,
        Err(e) => panic!("空白答案消费不应报错：{} {}", e.code, e.message),
    };
    if value.get("answer").and_then(|v| v.as_str()) != Some("The user has confirmed") {
        panic!("空白答案应按纯批准占位处理（与 approve note 口径对齐），实际 {value}");
    }
}

/// 拒绝回归：`Deny { reason }` → 既有错误码/文案不变（拒绝原因透传模型）。
#[tokio::test]
async fn deny_reason_error_unchanged() {
    let store = DecidedStore::with(ApprovalDecision::Deny {
        reason: "不想回答".into(),
    });
    let (out, actions) = execute_resume(store, "敏感问题？").await;
    let err = match out {
        Ok(v) => panic!("Deny 应走错误出口，实际 {v}"),
        Err(e) => e,
    };
    if err.code != "tool.ask_user.denied" {
        panic!("拒绝错误码应保持 tool.ask_user.denied，实际 {}", err.code);
    }
    if !err.message.contains("不想回答") {
        panic!("拒绝原因应透传错误文案，实际 {}", err.message);
    }
    if actions.tool_confirmation.is_some() {
        panic!("拒绝消费不应挂确认 actions");
    }
}

/// questions 结构化入参透传（终验 D-1）：schema 声明+execute 转发缺一则前端
/// radio 选项卡结构性不可达。挂起分支捕获 record_pending 的 preview，断言
/// questions 原样携带（SSE/等待表/落库三面同源于 request.args 序列化）。
struct CapturingStore {
    seen: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl ApprovalStore for CapturingStore {
    async fn record_pending(&self, req: ApprovalRequest) -> AppResult<()> {
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(req.preview);
        Ok(())
    }

    async fn list_pending(
        &self,
        _tenant_id: Uuid,
        _session_id: Option<Uuid>,
    ) -> AppResult<Vec<ApprovalRequest>> {
        Ok(vec![])
    }

    async fn take_decision(&self, _function_call_id: &str) -> AppResult<Option<ApprovalDecision>> {
        // 无预置决定 → 挂起分支（record_pending 已捕获 preview）
        Ok(None)
    }

    async fn decide(&self, _request_id: Uuid, _decision: ApprovalDecision) -> AppResult<bool> {
        Ok(false)
    }

    async fn decide_by_call(
        &self,
        _function_call_id: &str,
        _decision: ApprovalDecision,
    ) -> AppResult<bool> {
        Ok(false)
    }

    async fn pending_count(&self, _tenant_id: Uuid) -> AppResult<u64> {
        Ok(0)
    }

    async fn cancel_pending(&self, _function_call_id: &str) -> AppResult<bool> {
        Ok(false)
    }

    async fn ownership(&self, _request_id: Uuid) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        Ok(None)
    }

    async fn ownership_by_call(
        &self,
        _function_call_id: &str,
    ) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        Ok(None)
    }
}

#[tokio::test]
async fn questions_payload_forwarded_into_preview() {
    // schema 声明面：questions 入口在位（模型按 schema 传参的可达性前提）
    let tool = ask_user_tool(None);
    let schema = tool
        .parameters_schema()
        .unwrap_or_else(|| panic!("schema 应在位"));
    if schema
        .get("properties")
        .and_then(|p| p.get("questions"))
        .is_none()
    {
        panic!("schema 应声明 questions 入口（D-1：缺声明则模型只传 question）");
    }
    // 透传面：questions JSON 串原样进 preview（前端 askCard 双形态解析数据源）
    let store = Arc::new(CapturingStore {
        seen: Mutex::new(None),
    });
    let questions = r#"[{"question":"篇幅偏好？","options":[{"label":"标准版","description":"12-15 页"}],"allow_free_text":true}]"#;
    let tool = ask_user_tool(Some(store.clone() as Arc<dyn ApprovalStore>));
    let ctx = Arc::new(ResumeCtx::new());
    let out = tool
        .execute(
            ctx,
            serde_json::json!({ "question": "篇幅偏好？", "questions": questions }),
        )
        .await;
    match out {
        Ok(v) => {
            // 挂起形态 = confirmation_pending_response（error 文案 + status 标记）
            if v.get("status").and_then(|s| s.as_str()) != Some("confirmation_pending") {
                panic!("无决定应挂起 confirmation_pending，实际 {v}");
            }
        }
        Err(e) => panic!("挂起分支不应报错：{} {}", e.code, e.message),
    }
    let seen = store
        .seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let preview = match seen {
        Some(p) => p,
        None => panic!("挂起分支应登记等待表（preview 可捕获）"),
    };
    // 语义比较（preview 是 JSON 串——questions 值的引号经序列化转义，子串匹配不适用）
    let parsed: serde_json::Value = serde_json::from_str(&preview)
        .unwrap_or_else(|e| panic!("preview 应为合法 JSON：{e}，实际 {preview}"));
    if parsed.get("questions").and_then(|q| q.as_str()) != Some(questions) {
        panic!("preview 应携带 questions 原值，实际 {parsed}");
    }
}
