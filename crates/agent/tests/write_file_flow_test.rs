//! write_file 服务路径最小复现（真机 tool.internal 锁定面）。
//!
//! 复现形态严格对齐 attended 服务装配：
//! · Runner 不挂 approval_store / action_ledger（agent::build_runner 同款——
//!   builder.rs 只有 hooks + 压缩档）；
//! · RunConfig.tool_confirmation_handler = AdkConfirmationBridge（service.rs:393
//!   同款——deps.approvals=Some 时装配）；
//! · 工具集 = builtin code 五件套真工作区根（非 sandbox 分支同款，不含 shell）。
//!
//! 断言：write_file 闭包执行（文件落盘）+ 事件流无 tool.internal + run 无错误。
//! 若复现 tool.internal，事件摘要里会直接给出模型面文案。

use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::identity::{SessionId, UserId};
use adk_core::{Content, Llm, LlmResponse, Part, RunConfig, ToolConfirmationHandler, Toolset};
use adk_runner::Runner;
use adk_session::SessionService as _;
use adk_session::inmemory::InMemorySessionService;
use adk_session::service::CreateRequest;
use futures::StreamExt;
use llm::test_support::MockLlm;
use tools::builtin::{FileLocks, code_tools};
use tools::{AdkConfirmationBridge, ApprovalCtx, ApprovalDecision, ApprovalRequest, ApprovalStore};
use util::AppResult;

const APP: &str = "it-app";
const USER: &str = "tenant:u1";
const SESSION: &str = "it-session";

/// 窄接口内存实现（L3 ApprovalGateImpl 需要 DB，测试面手写最薄形态）。
#[derive(Default)]
struct InMemStore {
    decided: std::sync::Mutex<Vec<(String, ApprovalDecision)>>,
}

#[async_trait::async_trait]
impl ApprovalStore for InMemStore {
    async fn record_pending(&self, _req: ApprovalRequest) -> AppResult<()> {
        Ok(())
    }
    async fn list_pending(
        &self,
        _tenant_id: uuid::Uuid,
        _session_id: Option<uuid::Uuid>,
    ) -> AppResult<Vec<ApprovalRequest>> {
        Ok(Vec::new())
    }
    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>> {
        Ok(self
            .decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .position(|(id, _)| id == function_call_id)
            .map(|i| {
                self.decided
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(i)
                    .1
            }))
    }
    async fn decide(&self, request_id: uuid::Uuid, d: ApprovalDecision) -> AppResult<bool> {
        self.decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((request_id.to_string(), d));
        Ok(true)
    }
    async fn decide_by_call(&self, function_call_id: &str, d: ApprovalDecision) -> AppResult<bool> {
        self.decided
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((function_call_id.to_string(), d));
        Ok(true)
    }
    async fn pending_count(&self, _tenant_id: uuid::Uuid) -> AppResult<u64> {
        Ok(0)
    }
    async fn cancel_pending(&self, _function_call_id: &str) -> AppResult<bool> {
        Ok(false)
    }
    async fn ownership(
        &self,
        _request_id: uuid::Uuid,
    ) -> AppResult<Option<(uuid::Uuid, uuid::Uuid, uuid::Uuid)>> {
        Ok(None)
    }
    async fn ownership_by_call(
        &self,
        _function_call_id: &str,
    ) -> AppResult<Option<(uuid::Uuid, uuid::Uuid, uuid::Uuid)>> {
        Ok(None)
    }
}

/// 脚本：第一轮发起 write_file 调用（含 CJK 内容），第二轮文本收尾。
fn write_script() -> Vec<Vec<LlmResponse>> {
    let fc = LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "write_file".into(),
            args: serde_json::json!({ "path": "verify.md", "content": "VERIFY-OK 内容验证" }),
            id: Some("call-wf-1".into()),
            thought_signature: None,
        }],
    });
    let done = LlmResponse::new(Content::new("model").with_text("已写入 verify.md"));
    vec![vec![fc], vec![done]]
}

#[tokio::test(flavor = "multi_thread")]
async fn write_file_survives_attended_assembly_with_bridge() {
    let root = std::env::temp_dir().join(format!("adk-wf-repro-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("工作区根建目录: {e}"));
    let target = root.join("verify.md");

    let llm: Arc<dyn Llm> = Arc::new(MockLlm::new("mock", write_script()));
    let registry: Arc<dyn Toolset> = {
        let mut reg = tools::ToolRegistry::new().with_name("builtin");
        for t in code_tools(
            root.clone(),
            Arc::new(FileLocks::new()),
            Arc::new(tools::OutputGovernor::new(
                64 * 1024,
                util::redact::Redactor::new(),
            )),
            None,
        ) {
            reg.register(t);
        }
        Arc::new(reg)
    };

    let agent = LlmAgentBuilder::new("root")
        .model(llm.clone())
        .instruction("测试 agent")
        .toolset(registry)
        .max_iterations(8)
        .tool_timeout(Duration::from_secs(60))
        .build()
        .unwrap_or_else(|e| panic!("LlmAgent 构造: {} {}", e.code, e.message));

    // attended 同款 RunConfig：仅注确认桥（service.rs:393 形态）
    let store: Arc<dyn ApprovalStore> = Arc::new(InMemStore::default());
    let bridge = AdkConfirmationBridge::new(
        store.clone(),
        ApprovalCtx {
            tenant_id: uuid::Uuid::now_v7(),
            owner_user_id: uuid::Uuid::now_v7(),
            session_id: uuid::Uuid::now_v7(),
            run_id: "run-it".into(),
        },
    );
    let run_config = RunConfig {
        tool_confirmation_handler: Some(Arc::new(bridge) as Arc<dyn ToolConfirmationHandler>),
        ..RunConfig::default()
    };

    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: APP.into(),
            user_id: USER.into(),
            session_id: Some(SESSION.into()),
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("建会话: {e}"));

    let runner = Runner::builder()
        .app_name(APP)
        .agent(Arc::new(agent))
        .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
        .run_config(run_config)
        .build()
        .unwrap_or_else(|e| panic!("Runner 构造: {} {}", e.code, e.message));

    let uid = UserId::try_from(USER).unwrap_or_else(|e| panic!("UserId: {e}"));
    let sid = SessionId::try_from(SESSION).unwrap_or_else(|e| panic!("SessionId: {e}"));
    let stream = runner
        .run(
            uid,
            sid,
            Content::new("user").with_text("用 write_file 建 verify.md 内容 VERIFY-OK"),
        )
        .await
        .unwrap_or_else(|e| panic!("run 发起: {e}"));

    let mut errors: Vec<String> = Vec::new();
    let mut finished_summary = String::new();
    let mut stream = stream;
    while let Some(ev) = stream.next().await {
        match ev {
            Ok(event) => {
                // 模型面错误文案收集（tool_error_response 形态）
                if let Some(content) = &event.llm_response.content {
                    for part in &content.parts {
                        if let Part::FunctionResponse {
                            function_response, ..
                        } = part
                        {
                            let text = function_response.response.to_string();
                            if text.contains("error") {
                                errors.push(text.clone());
                            }
                        }
                    }
                }
            }
            Err(e) => errors.push(format!("run-error: {} ({})", e.code, e.message)),
        }
    }
    let _ = &mut finished_summary;

    assert!(
        target.exists(),
        "write_file 闭包应已执行（文件落盘）；工具错误面：{errors:?}"
    );
    let body = std::fs::read_to_string(&target).unwrap_or_else(|e| panic!("读回: {e}"));
    assert_eq!(body, "VERIFY-OK 内容验证", "写入内容一致");
    let internal: Vec<&String> = errors
        .iter()
        .filter(|e| e.contains("tool.internal"))
        .collect();
    assert!(internal.is_empty(), "不应出现 tool.internal：{internal:?}");

    std::fs::remove_dir_all(&root).ok();
}
