//! shell / ask_user / env_probe 行为测试（假执行器与捕获型 ctx，不触网）。
use std::sync::{Arc, Mutex};

use adk_core::{EventActions, ToolContext};
use builtin_tools::{ShellExecutor, ShellOutput, ask_user_tool, env_probe_tool, shell_tool};
use tools::OutputGovernor;
use util_redact::Redactor;

struct FakeShell;
#[async_trait::async_trait]
impl ShellExecutor for FakeShell {
    async fn exec(
        &self,
        command: &str,
        _cwd: Option<&str>,
        _t: std::time::Duration,
    ) -> util::AppResult<ShellOutput> {
        Ok(ShellOutput {
            stdout: format!("ran:{command}"),
            stderr: String::new(),
            exit_code: 0,
            timed_out: false,
        })
    }
}

/// 捕获 set_actions 的测试替身（形态同 crates/tools/tests/registry_test.rs）。
struct CaptureCtx {
    content: adk_core::Content,
    actions: Mutex<EventActions>,
}

impl CaptureCtx {
    fn new() -> Self {
        Self {
            content: adk_core::Content::new("user"),
            actions: Mutex::new(EventActions::default()),
        }
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for CaptureCtx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn app_name(&self) -> &str {
        "a"
    }
    fn session_id(&self) -> &str {
        "s"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &adk_core::Content {
        &self.content
    }
}
#[async_trait::async_trait]
impl adk_core::CallbackContext for CaptureCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}
#[async_trait::async_trait]
impl ToolContext for CaptureCtx {
    fn function_call_id(&self) -> &str {
        "call-9"
    }
    fn actions(&self) -> EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
    fn set_actions(&self, a: EventActions) {
        *self.actions.lock().unwrap_or_else(|p| p.into_inner()) = a;
    }
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}

#[tokio::test]
async fn shell_goes_through_executor_and_governor() {
    let tool = shell_tool(
        Arc::new(FakeShell),
        Arc::new(OutputGovernor::new(64, Redactor::new())),
    );
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    let out = tool
        .execute(ctx, serde_json::json!({"command": "echo hi"}))
        .await;
    let rendered = out.map(|v| v.to_string()).unwrap_or_default();
    assert!(
        rendered.contains("ran:echo hi"),
        "经注入的执行器执行：{rendered}"
    );
}

#[tokio::test]
async fn ask_user_sets_tool_confirmation_action() {
    let tool = ask_user_tool();
    let ctx = Arc::new(CaptureCtx::new());
    let out = tool
        .execute(ctx.clone(), serde_json::json!({"question": "确认删除？"}))
        .await;
    assert!(out.is_ok(), "ask_user 执行成功：{:?}", out.err());
    let actions = ctx.actions();
    let req = match actions.tool_confirmation {
        Some(r) => r,
        None => panic!("未挂 tool_confirmation"),
    };
    assert_eq!(req.function_call_id.as_deref(), Some("call-9"));
    assert!(
        req.args.to_string().contains("确认删除"),
        "问题进入确认请求：{}",
        req.args
    );
}

#[tokio::test]
async fn env_probe_reports_platform() {
    let tool = env_probe_tool();
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or(serde_json::json!({}));
    let s = out.to_string();
    assert!(
        s.contains("os") && s.contains("arch"),
        "输出含平台信息：{s}"
    );
    assert!(!s.to_lowercase().contains("secret"), "不透出敏感 env");
}
