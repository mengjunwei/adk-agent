//! LoopGuard 循环守卫（借鉴 adk-harness §7.13 语义）：每轮模型调用前检查本回合的
//! 工具调用窗口，检测重复循环（同名同参连续调用 / 冗余调用堆积）——命中即终止
//! 本回合。挂点是 [`adk_core::HistoryProcessor`]（官方语义：「An error ends the
//! turn with that error」，与 compactor 同通道、多处理器链式共存）。
//!
//! 判定算法对齐 adk-harness observe.rs 的 LoopGuard：窗口默认最近 20 次调用、
//! 3 连同或 6 冗余即循环；「同」用 [`adk_core::tool_call_fingerprint`]（规范
//! JSON 指纹，参数一致才算同），冗余判定用 adk-eval 的 [`TraceAnalyzer`]。
//! 上游命中动作是「收紧 ReadOnly + 结束回合」；我们先只做后者（mode 收紧面留
//! 后续批次），错误信息给人可读的原因。
use std::pin::Pin;
use std::sync::Arc;

use adk_core::{
    AdkError, CallbackContext, Content, ErrorCategory, ErrorComponent, HistoryProcessor, Part,
    Result,
};
use adk_eval::{ToolCallRecord, TraceAnalyzer, TracePattern};

/// 循环判定参数（上游默认值原样：最近 20 次调用内 3 连同 / 6 冗余即循环）。
#[derive(Clone, Copy, Debug)]
pub struct LoopGuard {
    /// 检查的最近工具调用数。
    pub window: usize,
    /// 连续同指纹调用的循环阈值。
    pub max_identical_calls: usize,
    /// 冗余调用（总数 - 有效数）的循环阈值。
    pub max_redundant: usize,
}

impl Default for LoopGuard {
    fn default() -> Self {
        // 比上游默认（3 连同 / 6 冗余）放宽一档——真机反馈上游阈值对正常多步
        // 任务偏敏感（重复模式 6 冗余即误伤），这里 4 连同 / 10 冗余
        Self {
            window: 20,
            max_identical_calls: 4,
            max_redundant: 10,
        }
    }
}

impl LoopGuard {
    /// 包装为 HistoryProcessor（与 compactor 同挂点；错误即终止本回合）。
    pub fn into_processor(self) -> HistoryProcessor {
        Box::new(
            move |_ctx: Arc<dyn CallbackContext>, history: Vec<Content>| {
                let guard = self;
                Box::pin(async move {
                    match guard.check(&history) {
                        Ok(()) => Ok(history),
                        Err(reason) => Err(AdkError::new(
                            ErrorComponent::Agent,
                            ErrorCategory::Unavailable,
                            "agent.loop_guard_stopped",
                            reason,
                        )),
                    }
                }) as Pin<Box<dyn Future<Output = Result<Vec<Content>>> + Send>>
            },
        )
    }

    /// 检查历史尾部窗口的工具调用；Err(原因) = 判定为循环。
    pub fn check(&self, history: &[Content]) -> std::result::Result<(), String> {
        let calls: Vec<(String, serde_json::Value)> = history
            .iter()
            .flat_map(|c| c.parts.iter())
            .filter_map(|p| match p {
                Part::FunctionCall { name, args, .. } => Some((name.clone(), args.clone())),
                _ => None,
            })
            .collect();
        let start = calls.len().saturating_sub(self.window.max(1));
        // 指纹进 name（上游同款）：参数不一致的同名调用不算「同」
        let records: Vec<ToolCallRecord> = calls[start..]
            .iter()
            .map(|(name, args)| ToolCallRecord {
                name: adk_core::tool_call_fingerprint(name, args),
                args: args.clone(),
            })
            .collect();
        let analysis = TraceAnalyzer::new().analyze_tool_calls(&records);
        // 上游口径：RedundantCall 模式里最大的 occurrence_count+1 = 最长连同段
        let identical = analysis
            .diagnostics
            .iter()
            .filter(|d| matches!(d.pattern_type, TracePattern::RedundantCall))
            .map(|d| d.occurrence_count + 1)
            .max()
            .unwrap_or(usize::from(!records.is_empty()));
        let redundant = analysis
            .total_tool_calls
            .saturating_sub(analysis.useful_tool_calls);
        if identical >= self.max_identical_calls.max(2) || redundant >= self.max_redundant.max(1) {
            // 技术细节只进日志（排查面），用户文案不带计数黑话
            tracing::warn!(
                identical,
                redundant,
                window = records.len().min(self.window),
                "loop guard 终止回合"
            );
            return Err(
                "本轮已自动停止：AI 陷入了重复操作。你可以换个方式描述任务，\
                 或把任务拆小一点继续。"
                    .to_string(),
            );
        }
        Ok(())
    }
}
