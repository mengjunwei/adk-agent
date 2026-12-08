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

/// 记录调用参数的假执行器（供 cwd/timeout 透传断言）。
struct RecordingShell {
    calls: Mutex<Vec<(String, Option<String>, u64)>>, // (command, cwd, timeout_ms)
}

#[async_trait::async_trait]
impl ShellExecutor for RecordingShell {
    async fn exec(
        &self,
        command: &str,
        cwd: Option<&str>,
        t: std::time::Duration,
    ) -> util::AppResult<ShellOutput> {
        self.calls.lock().unwrap_or_else(|p| p.into_inner()).push((
            command.to_string(),
            cwd.map(|s| s.to_string()),
            t.as_millis() as u64,
        ));
        Ok(ShellOutput {
            stdout: format!("ran:{command}"),
            stderr: String::new(),
            exit_code: 0,
            timed_out: false,
        })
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
async fn shell_passes_cwd_and_timeout_to_executor() {
    let shell = Arc::new(RecordingShell {
        calls: Mutex::new(Vec::new()),
    });
    let tool = shell_tool(
        shell.clone(),
        Arc::new(OutputGovernor::new(64, Redactor::new())),
    );
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    let out = tool
        .execute(
            ctx,
            serde_json::json!({"command": "echo hi", "cwd": "sub/dir", "timeout_sec": 5}),
        )
        .await;
    assert!(out.is_ok(), "shell 执行成功：{:?}", out.err());
    let calls = shell.calls.lock().unwrap_or_else(|p| p.into_inner());
    match calls.as_slice() {
        [(cmd, cwd, ms)] => {
            assert_eq!(cmd, "echo hi", "命令透传：{cmd}");
            assert_eq!(cwd.as_deref(), Some("sub/dir"), "cwd 透传：{cwd:?}");
            assert_eq!(*ms, 5000, "timeout 透传：{ms}ms");
        }
        other => panic!("应恰好一次调用，实际 {other:?}"),
    }
}

#[tokio::test]
async fn shell_rejects_empty_command_with_invalid_arguments() {
    // 空命令=输入缺失非服务不可用：错误码对齐 err.rs 口径 tool.invalid_arguments
    // （原直达执行层报 tool.shell.failed + Unavailable 语义失真——登记项收口）
    let tool = shell_tool(
        Arc::new(FakeShell),
        Arc::new(OutputGovernor::new(64, Redactor::new())),
    );
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    for args in [
        serde_json::json!({}),                 // 模型空调用（真机 meta args={} 形态）
        serde_json::json!({"command": ""}),    // 空串
        serde_json::json!({"command": "   "}), // 纯空白
    ] {
        let err = match tool.execute(ctx.clone(), args).await {
            Err(e) => e,
            Ok(v) => panic!("空命令必须被拒绝，实际成功：{v}"),
        };
        assert_eq!(err.code, "tool.invalid_arguments", "拒绝码：{}", err.code);
    }
}

#[tokio::test]
async fn ask_user_sets_tool_confirmation_action() {
    // None = 审批域缺席的降级形态：仍挂 tool_confirmation（框架挂起流照走），
    // 无等待表登记（审批域装配侧覆盖完整闭环，run_flow_test C2 端到端）
    let tool = ask_user_tool(None);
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
