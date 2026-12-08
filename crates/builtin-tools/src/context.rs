//! get_context_remaining 自查工具（best-practices §3.6 层 1，P0）。
//!
//! 模型可自查"剩余上下文预算"，近闸时引导收敛收尾。**measured / fallback 双态
//! 同口径**（容量面板一致性）：
//! - measured（首选）：读 session state 的 usage 种子（`usage_seed_key`——agent
//!   crate `window.rs USAGE_SEED_KEY`，pump 出口把 provider `total_token_count`
//!   经 append_event state_delta 持久化，重启后重放进 state）。`source:
//!   "measured"`，used/window 与 SSE `context_usage` 事件（UsageBar/容量面板）
//!   同源同值——模型据此回答用户"上下文还有多少"不再与面板矛盾。
//! - fallback（种子缺席——新会话首轮前）：字符估算（conversation_history 全量
//!   bytes/chars_per_token，与压缩器同口径），`source: "estimated"`——明显虚高
//!   倾向（thinking 不重发但全算 / JSON 序列化开销 / 中文 UTF-8 字节），模型
//!   应视其为保守上界。
//!
//! 窗口经 `WindowProvider` 注入（serve 装配时绑定当前默认模型）；种子自带
//! window 时优先种子（与面板展示窗口同源）。会话历史经 `ToolContext::session()`
//! （runner 运行时暴露）。
use std::sync::Arc;

use adk_core::intra_compaction::{
    DEFAULT_CONTEXT_WINDOW_FRACTION, estimate_content_tokens,
};
use adk_core::{Tool, ToolContext};
use adk_tool::FunctionTool;
use serde_json::{Value, json};

/// 窗口提供者：返回当前生效模型的 context_window（tokens）；None=暂不可知。
pub type WindowProvider = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// 近闸提示线：占用达到基准的 9/10 即引导收尾。基准两态不同源（`remaining`
/// 相对各自的基准计算，输出自洽）：
/// - measured 基准 = 窗口（used/window 与面板同口径，90% 引导）
/// - fallback 基准 = 治理线（窗口 × DEFAULT_CONTEXT_WINDOW_FRACTION，0.8——
///   估算虚高倾向下相对治理线早引导是对的）
const NEAR_LIMIT_NUM: u64 = 9;
const NEAR_LIMIT_DEN: u64 = 10;

/// 近闸收尾指引文案（context_test 锁定存在性）。
pub const NEAR_LIMIT_HINT: &str = "Context budget is nearly exhausted. Wrap up the current task now; avoid large outputs and new tool calls.";

/// 构造自查工具。`usage_seed_key`：session state 里的 usage 种子键（装配侧传
/// agent crate `window.rs USAGE_SEED_KEY`——builtin-tools 不依赖 agent crate，
/// 键值经参数单一事实源传递）。
pub fn context_usage_tool(
    window_of: WindowProvider,
    chars_per_token: u32,
    usage_seed_key: &'static str,
) -> Arc<dyn Tool> {
    Arc::new(FunctionTool::new(
        "get_context_remaining",
        "Check the remaining context budget (tokens) for this session. The reading comes from the last real provider usage report when available (source=measured, matches what the user's context panel shows); before the first model response of a fresh session it falls back to a character-based estimate (source=estimated, conservative upper bound). When near_limit=true, wrap up the current task.",
        move |ctx: Arc<dyn ToolContext>, _args: Value| {
            let window_of = Arc::clone(&window_of);
            async move {
                let Some(window) = window_of() else {
                    return Ok(json!({ "available": false }));
                };
                // measured：session state 的 usage 种子（{"total","window","run_id","at"}）
                let seed = ctx
                    .session()
                    .and_then(|s| s.state().get(usage_seed_key));
                let seed_total = seed
                    .as_ref()
                    .and_then(|v| v.get("total").and_then(|t| t.as_i64()))
                    .filter(|t| *t > 0);
                let seed_window = seed
                    .as_ref()
                    .and_then(|v| v.get("window").and_then(|w| w.as_u64()));
                match seed_total {
                    Some(total) => {
                        // 种子自带 window 优先（与面板展示窗口同源）；缺席退注入窗口
                        let win = seed_window.filter(|w| *w > 0).unwrap_or(window);
                        let used = total as u64;
                        let remaining = win.saturating_sub(used);
                        let near_limit = used.saturating_mul(NEAR_LIMIT_DEN)
                            >= win.saturating_mul(NEAR_LIMIT_NUM);
                        let hint = near_limit.then_some(NEAR_LIMIT_HINT);
                        Ok(json!({
                            "available": true,
                            "source": "measured",
                            "used_tokens": used,
                            "window_tokens": win,
                            "remaining_tokens": remaining,
                            "near_limit": near_limit,
                            "hint": hint,
                        }))
                    }
                    None => {
                        // fallback：字符估算（与压缩器同口径 chars_per_token），
                        // 阈值同 run 前预压缩治理线（窗口 × 默认分率）
                        let threshold =
                            (window as f64 * DEFAULT_CONTEXT_WINDOW_FRACTION) as u64;
                        let history = ctx
                            .session()
                            .map(|s| s.conversation_history())
                            .unwrap_or_default();
                        let estimated = estimate_content_tokens(&history, chars_per_token);
                        let remaining = threshold.saturating_sub(estimated);
                        let near_limit = estimated.saturating_mul(NEAR_LIMIT_DEN)
                            >= threshold.saturating_mul(NEAR_LIMIT_NUM);
                        let hint = near_limit.then_some(NEAR_LIMIT_HINT);
                        Ok(json!({
                            "available": true,
                            "source": "estimated",
                            "used_tokens": estimated,
                            "window_tokens": window,
                            "threshold_tokens": threshold,
                            "remaining_tokens": remaining,
                            "near_limit": near_limit,
                            "hint": hint,
                        }))
                    }
                }
            }
        },
    ))
}
