//! shell / ask_user / env_probe 行为测试（假执行器与捕获型 ctx，不触网）。
use std::sync::{Arc, Mutex};

use adk_core::{EventActions, ToolContext};
use tools::OutputGovernor;
use tools::builtin::{ShellExecutor, ShellOutput, ask_user_tool, env_probe_tool, shell_tool};
use util::redact::Redactor;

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

/// item229 P2 路径虚拟化（item178 C2 消）：cwd=虚拟锚、pid 宿主真值撤除。
#[tokio::test]
async fn env_probe_reports_anchor_and_drops_pid() {
    let tool = env_probe_tool();
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or(serde_json::json!({}));
    let s = out.to_string();
    assert!(
        s.contains(tools::path_anchor::WORKSPACE_ANCHOR),
        "cwd 应为虚拟锚形态: {s}"
    );
    assert!(!s.contains("pid"), "pid 宿主真值应撤除: {s}");
    assert!(
        !s.contains(&std::process::id().to_string()),
        "宿主 pid 数值不得残留: {s}"
    );
}

struct BigShell;
#[async_trait::async_trait]
impl ShellExecutor for BigShell {
    async fn exec(
        &self,
        _command: &str,
        _cwd: Option<&str>,
        _t: std::time::Duration,
    ) -> util::AppResult<ShellOutput> {
        Ok(ShellOutput {
            stdout: format!(
                "BEGIN\n{}\nBIG-STDOUT-TAIL-MARKER",
                "line output data\n".repeat(6000)
            ),
            stderr: String::new(),
            exit_code: 0,
            timed_out: false,
        })
    }
}

struct InvalidCwdShell;
#[async_trait::async_trait]
impl ShellExecutor for InvalidCwdShell {
    async fn exec(
        &self,
        _command: &str,
        _cwd: Option<&str>,
        _t: std::time::Duration,
    ) -> util::AppResult<ShellOutput> {
        Err(util::AppError::Invalid(
            "cwd 越出允许的工作区根范围，拒绝执行".into(),
        ))
    }
}

#[tokio::test]
async fn shell_large_output_saved_whole_via_store_and_invalid_cwd_maps_invalid_input() {
    // ③b shell 链：截断阈值前全文落盘 + 回执 truncated/saved_path/saved_bytes
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let store = tools::ToolResultStore::new(
        ws.path().to_path_buf(),
        Arc::new(OutputGovernor::new(64 * 1024, Redactor::new())),
    );
    let tool = tools::builtin::shell_tool_with_results(
        Arc::new(BigShell),
        Arc::new(OutputGovernor::new(64 * 1024, Redactor::new())),
        Some(store),
    );
    assert!(
        tool.description().contains("workspace root"),
        "工具描述与缺省 cwd 口径一致（workspace root）: {}",
        tool.description()
    );
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    let out = tool
        .execute(ctx, serde_json::json!({"command": "make big"}))
        .await
        .unwrap_or_else(|e| panic!("shell 大输出执行失败: {e}"));
    assert_eq!(out["truncated"], serde_json::json!(true));
    let saved_path = out["saved_path"].as_str().unwrap_or_default().to_string();
    assert!(!saved_path.is_empty(), "回执含 saved_path: {out}");
    let inline = out["stdout"].as_str().unwrap_or_default();
    assert!(inline.contains(saved_path.as_str()) && inline.contains("...[truncated]"));
    assert!(out["saved_bytes"].as_u64().unwrap_or(0) > 0);
    // 工作区内 read_file 同口径读回完整全文（含尾部标记）
    let disk = std::fs::read_to_string(ws.path().join(&saved_path))
        .unwrap_or_else(|e| panic!("按 saved_path 读回失败: {e}"));
    assert!(
        disk.contains("BIG-STDOUT-TAIL-MARKER"),
        "落盘文件含完整尾部"
    );
    assert_eq!(disk.len() as u64, out["saved_bytes"].as_u64().unwrap_or(0));

    // ① 执行器 AppError::Invalid（cwd 越界）映射为 tool.invalid_arguments（InvalidInput）
    let bad = tools::builtin::shell_tool_with_results(
        Arc::new(InvalidCwdShell),
        Arc::new(OutputGovernor::new(64, Redactor::new())),
        None,
    );
    let err = bad
        .execute(
            Arc::new(CaptureCtx::new()),
            serde_json::json!({"command": "ls", "cwd": "../outside"}),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("越界 cwd 必须报错"));
    assert_eq!(
        err.code, "tool.invalid_arguments",
        "Invalid 映射 input_err: {err:?}"
    );
}

/// item229 P2 评审 O-C 锁：会话锚表提供器在场时，大结果治理行内文本按会话锚表
/// 出口改写（MCP 大结果面覆盖；宿主真值零出面）。
#[tokio::test]
async fn govern_text_rewrites_via_session_anchor_table() {
    let ws = std::env::temp_dir().join("p2-gov-probe");
    std::fs::create_dir_all(&ws).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let store = tools::ToolResultStore::new(
        ws.clone(),
        Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util::redact::Redactor::new(),
        )),
    );
    let table_ws = ws.clone();
    let host_file = table_ws
        .clone()
        .join("worktrees")
        .join("p")
        .join("s")
        .join("out.txt");
    let store = store.with_anchor_tables(Arc::new(move |sid: &str| {
        (sid == "s-anchor").then(|| {
            vec![(
                table_ws.join("worktrees\\p\\s"),
                tools::path_anchor::WORKSPACE_ANCHOR.to_string(),
            )]
        })
    }));
    let g = store
        .govern_text(
            "s-anchor",
            "mcp_tool",
            &format!("result at {} done", host_file.display()),
            "txt",
        )
        .await;
    assert!(
        g.text.contains(tools::path_anchor::WORKSPACE_ANCHOR) && !g.text.contains("C:"),
        "行内文本应锚化: {:?}",
        g.text
    );
    // 会话不在锚表内：原文透传（无锚零改写）
    let g2 = store
        .govern_text("s-other", "mcp_tool", "plain content no paths", "txt")
        .await;
    assert_eq!(g2.text, "plain content no paths");
    let _ = std::fs::remove_dir_all(&ws);
}

/// item229 P2 评审 定点3 锁：回执路径 relative-or-skip（strip 失败不回退宿主
/// 绝对形态——设计 §五.3④ 原文）。
#[tokio::test]
async fn tool_results_receipt_never_absolute() {
    let ws = std::env::temp_dir().join("p2-rel-probe");
    std::fs::create_dir_all(&ws).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let store = tools::ToolResultStore::new(
        ws.clone(),
        Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util::redact::Redactor::new(),
        )),
    );
    // 大文本触发落盘（超 64Ki 阈值——with_limits 调小阈值避免大内存）
    let store = store.with_limits(64, 1024 * 1024, 10, 1024 * 1024);
    let big = "x".repeat(2000);
    let g = store.govern_text("s-rel", "mcp_tool", &big, "txt").await;
    let path = g
        .saved_path
        .unwrap_or_else(|| panic!("应已落盘: {:?}", g.text));
    assert!(
        !std::path::Path::new(&path).is_absolute(),
        "回执路径必须工作区相对: {path}"
    );
    let _ = std::fs::remove_dir_all(&ws);
}
