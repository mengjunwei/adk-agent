//! get_context_remaining 自查工具（best-practices §3.6 层 1，P0）。
//!
//! 模型可自查"剩余上下文"，近闸时引导收尾；数据源 = ToolContext::session()
//! 的会话历史 + estimate_content_tokens（adk pub 估算器）+ 注入的窗口提供者。
use std::sync::Arc;

use adk_core::{
    CallbackContext, Content, EventActions, ReadonlyContext, Session, State, ToolContext,
};

/// 空状态（工具 P0 不读 state 种子，仅会话历史估算）。
struct EmptyState;

impl State for EmptyState {
    fn get(&self, _key: &str) -> Option<serde_json::Value> {
        None
    }
    fn set(&mut self, _key: String, _value: serde_json::Value) {}
    fn all(&self) -> std::collections::HashMap<String, serde_json::Value> {
        Default::default()
    }
}

#[derive(Debug)]
struct FakeSession {
    history: Vec<Content>,
}

impl Session for FakeSession {
    fn id(&self) -> &str {
        "s"
    }
    fn app_name(&self) -> &str {
        "a"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn state(&self) -> &dyn State {
        &EmptyState
    }
    fn conversation_history(&self) -> Vec<Content> {
        self.history.clone()
    }
}

#[derive(Debug)]
struct ProbeCtx {
    session: FakeSession,
}

impl ProbeCtx {
    fn with_history(history: Vec<Content>) -> Self {
        Self {
            session: FakeSession { history },
        }
    }
}

impl ReadonlyContext for ProbeCtx {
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
    fn user_content(&self) -> &Content {
        static USER_TEXT: &str = "hi";
        // Content 不便静态构造；user_content 不参与被测路径，借用一个常量串的
        // 稳定地址即可。这里用 OnceLock 兜底保证引用有效。
        static C: std::sync::OnceLock<Content> = std::sync::OnceLock::new();
        C.get_or_init(|| Content::new("user").with_text(USER_TEXT))
    }
}

#[async_trait::async_trait]
impl CallbackContext for ProbeCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl ToolContext for ProbeCtx {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> EventActions {
        EventActions::default()
    }
    fn set_actions(&self, _actions: EventActions) {}
    async fn search_memory(&self, _query: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
    fn session(&self) -> Option<&dyn Session> {
        Some(&self.session)
    }
}

fn fixed_window(tokens: u64) -> Arc<dyn Fn() -> Option<u64> + Send + Sync> {
    Arc::new(move || Some(tokens))
}

#[tokio::test]
async fn reports_usage_below_threshold() {
    let tool = builtin_tools::context_usage_tool(fixed_window(128_000), 3);
    // 两条 300 字符文本 = 600 字符 / 3 = 200 tokens 估算，远低于阈值。
    let ctx = Arc::new(ProbeCtx::with_history(vec![
        Content::new("model").with_text("a".repeat(300)),
        Content::new("model").with_text("a".repeat(300)),
    ]));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["available"], true);
    assert_eq!(out["estimated_tokens"], 200);
    assert_eq!(out["window_tokens"], 128_000);
    let threshold = out["threshold_tokens"]
        .as_u64()
        .unwrap_or_else(|| panic!("须含 threshold_tokens"));
    assert!(
        (threshold as f64 - 128_000f64 * 0.8).abs() < 1.0,
        "阈值 = 窗口 × 默认分率（0.8）：{threshold}"
    );
    assert_eq!(
        out["remaining_tokens"].as_u64(),
        Some(threshold - 200),
        "剩余 = 阈值 - 估算"
    );
    assert_eq!(out["near_limit"], false, "远低于 90% 提示线");
}

#[tokio::test]
async fn flags_near_limit_when_over_threshold() {
    let tool = builtin_tools::context_usage_tool(fixed_window(128_000), 3);
    // 900_000 字符 / 3 = 300_000 tokens ≥ 阈值 102_400 → 近闸 + 剩余归零。
    let ctx = Arc::new(ProbeCtx::with_history(vec![
        Content::new("model").with_text("a".repeat(900_000)),
    ]));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["near_limit"], true, "超阈值必须置近闸引导收尾");
    assert_eq!(out["remaining_tokens"].as_u64(), Some(0), "剩余不允许负数");
    assert!(out["hint"].as_str().is_some(), "近闸时必须携带收尾指引文案");
}

#[tokio::test]
async fn reports_unavailable_without_window() {
    let tool = builtin_tools::context_usage_tool(Arc::new(|| None), 3);
    let ctx = Arc::new(ProbeCtx::with_history(vec![]));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["available"], false, "窗口提供者缺位时显式声明不可用");
}
