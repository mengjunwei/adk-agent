//! web_fetch 工具壳行为测试（假抓取器与捕获型 ctx，不触网）——管线本体在
//! server-core WebFetchBridge（该侧内嵌 #[cfg(test)] 覆盖校验/SSRF/预白名单）。
use std::sync::{Arc, Mutex};

use adk_core::{EventActions, ToolContext};
use tools::OutputGovernor;
use tools::builtin::{WebFetchOutput, WebFetcher, web_fetch_tool};
use util::redact::Redactor;

/// 记录调用参数的假抓取器（session_id/url/prompt 透传断言）。
struct RecordingFetcher {
    calls: Mutex<Vec<(String, String, String)>>,
}

impl RecordingFetcher {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait]
impl WebFetcher for RecordingFetcher {
    async fn fetch(
        &self,
        _tenant_id: &str,
        session_id: &str,
        url: &str,
        prompt: &str,
    ) -> util::AppResult<WebFetchOutput> {
        self.calls.lock().unwrap_or_else(|p| p.into_inner()).push((
            session_id.to_string(),
            url.to_string(),
            prompt.to_string(),
        ));
        Ok(WebFetchOutput {
            url: url.to_string(),
            final_url: format!("{url}#final"),
            status: 200,
            result: "答案正文".to_string(),
            cache_hit: true,
            redirects: vec![tools::builtin::RedirectHop {
                url: "https://example.com/redirected".into(),
                status: 301,
            }],
            truncated: false,
        })
    }
}

/// 拒绝式假抓取器（Err 透传断言）。
struct FailingFetcher;

#[async_trait::async_trait]
impl WebFetcher for FailingFetcher {
    async fn fetch(
        &self,
        _tenant_id: &str,
        _session_id: &str,
        _url: &str,
        _prompt: &str,
    ) -> util::AppResult<WebFetchOutput> {
        Err(util::AppError::Invalid(
            "[webfetch_egress_blocked] 测试拦截".into(),
        ))
    }
}

/// 捕获 set_actions 的测试替身（形态同 tests/misc_test.rs）。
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
        "call-wf"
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

fn tool_with(f: Arc<dyn WebFetcher>) -> Arc<dyn adk_core::Tool> {
    web_fetch_tool(f, Arc::new(OutputGovernor::new(64, Redactor::new())))
}

#[tokio::test]
async fn web_fetch_passes_args_and_shapes_output() {
    let fetcher = Arc::new(RecordingFetcher::new());
    let tool = tool_with(fetcher.clone());
    assert_eq!(tool.name(), "web_fetch");
    assert!(
        tool.description().contains("markdown"),
        "描述含 markdown 转换口径：{}",
        tool.description()
    );
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    let Ok(out) = tool
        .execute(
            ctx,
            serde_json::json!({"url": "https://example.com/", "prompt": "这篇讲了什么"}),
        )
        .await
    else {
        panic!("正常抓取应成功");
    };
    // 参数透传（session_id 会话锚随行——item178：收尾小模型三级解析双锚）
    let calls = fetcher.calls.lock().unwrap_or_else(|p| p.into_inner());
    match calls.as_slice() {
        [(session_id, url, prompt)] => {
            assert_eq!(session_id, "s", "session_id 必须取自工具上下文");
            assert_eq!(url, "https://example.com/");
            assert_eq!(prompt, "这篇讲了什么");
        }
        other => panic!("应恰好一次调用，实际 {other:?}"),
    }
    // 输出面字段
    assert_eq!(out["url"], "https://example.com/");
    assert_eq!(out["finalUrl"], "https://example.com/#final");
    assert_eq!(out["status"], 200);
    assert_eq!(out["cacheHit"], true);
    assert_eq!(out["redirects"][0]["status"], 301, "重定向跳记录透传");
    assert_eq!(out["truncated"], false);
    assert!(out["result"].as_str().is_some(), "result 为字符串");
}

#[tokio::test]
async fn web_fetch_rejects_empty_args_as_invalid_arguments() {
    // 两层防线：缺 key → FunctionTool schema 严格校验先行拒绝（tool.invalid_input，
    // code.rs:131-140 同源）；有 key 但空白 → 本层 err::input_err（tool.invalid_arguments）
    let tool = tool_with(Arc::new(RecordingFetcher::new()));
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    // ① 缺 key：schema required 拒绝
    for args in [
        serde_json::json!({"prompt": "p"}),
        serde_json::json!({"url": "https://example.com/"}),
    ] {
        let Err(err) = tool.execute(ctx.clone(), args).await else {
            panic!("缺 key 必须拒绝");
        };
        let msg = err.to_string();
        assert!(
            msg.contains("required property") || msg.contains("invalid"),
            "缺 key → schema 严格校验：{msg}"
        );
    }
    // ② key 在但空白：handler 收口 tool.invalid_arguments
    for args in [
        serde_json::json!({"url": "  ", "prompt": "p"}),
        serde_json::json!({"url": "https://example.com/", "prompt": ""}),
    ] {
        let Err(err) = tool.execute(ctx.clone(), args).await else {
            panic!("空值必须拒绝");
        };
        let msg = err.to_string();
        assert!(
            msg.contains("url 为空") || msg.contains("prompt 为空"),
            "空白值 → handler invalid_arguments：{msg}"
        );
    }
}

#[tokio::test]
async fn web_fetch_maps_fetcher_error_to_tool_error() {
    let tool = tool_with(Arc::new(FailingFetcher));
    let ctx: Arc<dyn ToolContext> = Arc::new(CaptureCtx::new());
    let Err(err) = tool
        .execute(
            ctx,
            serde_json::json!({"url": "https://169.254.169.254/", "prompt": "p"}),
        )
        .await
    else {
        panic!("桥层 Err 必须透传为工具错误");
    };
    assert!(
        err.to_string().contains("webfetch_egress_blocked"),
        "错误码随消息透传：{err}"
    );
}
