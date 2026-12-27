//! get_context_remaining 自查工具（best-practices §3.6 层 1，P0）。
//!
//! measured / fallback 双态：种子在位读 session state（与面板同口径 provider
//! 真值）；种子缺席退字符估算并标注 estimated。数据源 = ToolContext::session()
//! 的 state + 会话历史 + 注入的窗口提供者。
use std::sync::Arc;

use adk_core::{
    CallbackContext, Content, EventActions, ReadonlyContext, Session, State, ToolContext,
};

/// 可构造状态（measured 态注入 usage 种子——agent window.rs usage_seed_value
/// 同源形状 {"total","window","run_id","at"}）。
#[derive(Debug, Default)]
struct MapState {
    map: std::collections::HashMap<String, serde_json::Value>,
}

impl State for MapState {
    fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.map.get(key).cloned()
    }
    fn set(&mut self, _key: String, _value: serde_json::Value) {}
    fn all(&self) -> std::collections::HashMap<String, serde_json::Value> {
        self.map.clone()
    }
}

#[derive(Debug)]
struct FakeSession {
    history: Vec<Content>,
    state: MapState,
}

impl FakeSession {
    fn with_history(history: Vec<Content>) -> Self {
        Self {
            history,
            state: MapState {
                map: Default::default(),
            },
        }
    }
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
        &self.state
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
            session: FakeSession::with_history(history),
        }
    }
    /// 注入 usage 种子（measured 态夹具）。
    fn with_seed(history: Vec<Content>, total: i64, window: u64) -> Self {
        let mut session = FakeSession::with_history(history);
        session.state.map.insert(
            SEED_KEY.to_string(),
            serde_json::json!({
                "total": total,
                "window": window,
                "run_id": "run-x",
                "at": 1_700_000_000_i64,
            }),
        );
        Self { session }
    }
}

/// 测试种子键（与 agent crate window.rs USAGE_SEED_KEY 同值——builtin-tools
/// 不依赖 agent，装配侧传参单一事实源，测试侧同值复刻）。
const SEED_KEY: &str = "ctx_usage_seed";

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
async fn measured_reads_seed_from_session_state() {
    // 种子在位 → measured 口径：used = 种子 total、window = 种子 window（与
    // SSE context_usage / 面板同源同值），不依赖会话历史估算。
    let tool = tools::builtin::context_usage_tool(fixed_window(128_000), 3, SEED_KEY);
    let ctx = Arc::new(ProbeCtx::with_seed(vec![], 42_620, 200_000));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["available"], true);
    assert_eq!(out["source"], "measured", "种子在位必须走 measured 口径");
    assert_eq!(out["used_tokens"], 42_620);
    assert_eq!(
        out["window_tokens"], 200_000,
        "种子 window 优先（面板同源）"
    );
    assert_eq!(out["remaining_tokens"], 157_380);
    assert_eq!(out["near_limit"], false);
    assert!(out["hint"].is_null(), "远低于提示线不带 hint");
}

#[tokio::test]
async fn measured_flags_near_limit_at_ninety_percent() {
    // used ≥ 9/10 窗口 → near_limit=true + 收尾指引（与面板 used/window 同基准）。
    let tool = tools::builtin::context_usage_tool(fixed_window(128_000), 3, SEED_KEY);
    let ctx = Arc::new(ProbeCtx::with_seed(vec![], 190_000, 200_000));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["near_limit"], true);
    assert_eq!(out["remaining_tokens"], 10_000);
    assert!(out["hint"].as_str().is_some(), "近闸必须携带收尾指引");
}

#[tokio::test]
async fn measured_remaining_clamps_to_zero_when_over_window() {
    // 异常超窗（压缩后 provider 迟报等）→ remaining 不为负 + 近闸。
    let tool = tools::builtin::context_usage_tool(fixed_window(128_000), 3, SEED_KEY);
    let ctx = Arc::new(ProbeCtx::with_seed(vec![], 300_000, 200_000));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["remaining_tokens"], 0);
    assert_eq!(out["near_limit"], true);
}

#[tokio::test]
async fn measured_rejects_non_positive_seed_total() {
    // total ≤ 0（异常种子）不进 measured——退 fallback 估算，防污染口径。
    let tool = tools::builtin::context_usage_tool(fixed_window(128_000), 3, SEED_KEY);
    let ctx = Arc::new(ProbeCtx::with_seed(
        vec![Content::new("model").with_text("a".repeat(300))],
        0,
        200_000,
    ));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["source"], "estimated");
}

#[tokio::test]
async fn fallback_estimates_when_seed_absent() {
    // 种子缺席（新会话首轮前）→ estimated：300 字符 / 3 = 100 tokens 估算，
    // 远低于治理线阈值；source=estimated 明示估算口径。
    let tool = tools::builtin::context_usage_tool(fixed_window(128_000), 3, SEED_KEY);
    let ctx = Arc::new(ProbeCtx::with_history(vec![
        Content::new("model").with_text("a".repeat(300)),
    ]));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["available"], true);
    assert_eq!(out["source"], "estimated", "种子缺席必须显式标注估算口径");
    assert_eq!(out["used_tokens"], 100);
    assert_eq!(out["window_tokens"], 128_000);
    let threshold = out["threshold_tokens"]
        .as_u64()
        .unwrap_or_else(|| panic!("fallback 须含 threshold_tokens"));
    assert!(
        (threshold as f64 - 128_000f64 * 0.8).abs() < 1.0,
        "阈值 = 窗口 × 默认分率（0.8，与预压缩治理线同源）：{threshold}"
    );
    assert_eq!(out["remaining_tokens"].as_u64(), Some(threshold - 100));
    assert_eq!(out["near_limit"], false, "远低于提示线");
}

#[tokio::test]
async fn fallback_flags_near_limit_when_over_threshold() {
    // 900_000 字符 / 3 = 300_000 tokens ≥ 阈值 102_400 → 近闸 + 剩余归零。
    let tool = tools::builtin::context_usage_tool(fixed_window(128_000), 3, SEED_KEY);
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
    let tool = tools::builtin::context_usage_tool(Arc::new(|| None), 3, SEED_KEY);
    let ctx = Arc::new(ProbeCtx::with_history(vec![]));
    let out = tool
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("执行不应失败: {e}"));
    assert_eq!(out["available"], false, "窗口提供者缺位时显式声明不可用");
}
