//! 并发策略（设计 §4.2 工具执行模型）：只读并发、副作用串行。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Tool, ToolContext, ToolEffect};
use futures::future::join_all;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConcurrencyPolicy {
    /// 默认：只读并发（effect==ReadOnly 且 is_concurrency_safe），其余串行。
    #[default]
    Auto,
    /// 全部串行（调试/沙箱单写者场景）。
    ForceSerial,
}

pub type ToolCall = (Arc<dyn Tool>, Arc<dyn ToolContext>, Value);
pub type ToolCallResult = adk_core::Result<Value>;

/// 按策略执行一批工具调用，返回与输入同序的结果；单次超时由 runner 侧
/// `tool_timeout` 控制，这里只做并发分组与结果收集。
pub async fn execute_all(
    calls: Vec<ToolCall>,
    policy: ConcurrencyPolicy,
    _per_call_timeout: Duration,
) -> Vec<ToolCallResult> {
    let mut out: Vec<Option<ToolCallResult>> = (0..calls.len()).map(|_| None).collect();
    let mut serial: Vec<(usize, ToolCall)> = Vec::new();
    let mut parallel: Vec<(usize, ToolCall)> = Vec::new();
    for (i, call) in calls.into_iter().enumerate() {
        let (tool, _, _) = &call;
        let readonly = tool.effect() == ToolEffect::ReadOnly && tool.is_concurrency_safe();
        if readonly && policy == ConcurrencyPolicy::Auto {
            parallel.push((i, call));
        } else {
            serial.push((i, call));
        }
    }
    // 只读并发
    let futures = parallel
        .into_iter()
        .map(|(i, (tool, ctx, args))| async move { (i, tool.execute(ctx, args).await) });
    for (i, r) in join_all(futures).await {
        out[i] = Some(r);
    }
    // 副作用串行（保持输入顺序）
    for (i, (tool, ctx, args)) in serial {
        out[i] = Some(tool.execute(ctx, args).await);
    }
    out.into_iter()
        .map(|r| {
            r.unwrap_or_else(|| {
                Err(adk_core::AdkError::new(
                    adk_core::ErrorComponent::Tool,
                    adk_core::ErrorCategory::Internal,
                    "tool.execution.missing",
                    "Tool execution result is missing",
                ))
            })
        })
        .collect()
}
