//! SummarizingHistoryProcessor（best-practices §3.7 层 2，P2-1）：占用超阈值时
//! LLM 摘要替换 turn 历史。挂 `LlmAgentBuilder::history_processor`（每轮模型调用
//! 前执行、当轮生效、后续步骤 append 于其上；执行序在 runner compactor 之前，
//! llm_agent.rs:4507 → 4534——主动压完阈值判定自然不触发）。
//!
//! 语义约束（callbacks.rs:106-113）：返回 Err 会终止整个 turn → 内部全部 fail-open
//!（摘要非空 + FinishReason==Stop/None + 严格更短三者全过才替换，任何不满足
//! 返回原历史）。签名无 model（callbacks.rs:106），摘要 LLM 从构造注入。
use std::sync::Arc;

use adk_core::intra_compaction::{
    compaction_summary, estimate_content_tokens, render_part_for_summary,
};
use adk_core::{CallbackContext, Content, FinishReason, HistoryProcessor, Llm, LlmRequest, Part};
use futures::StreamExt;

/// 默认摘要 prompt 模板（须含 {conversation_history}；逐字取自 cortex COMPACT_PROMPT）。
const DEFAULT_PROMPT: &str = "\
You are performing a CONTEXT CHECKPOINT COMPACTION. Create a handoff summary for another LLM that will resume the task.

Include:
- Current progress and key decisions made
- Important context, constraints, or user preferences
- What remains to be done (clear next steps)
- Pitfalls: anything tried that didn't work, so the next agent does not retry failed approaches
- Any critical data, examples, or references needed to continue

Be concise, structured, and focused on helping the next LLM seamlessly continue the work.

{conversation_history}";

pub struct SummarizingHistoryProcessor {
    summary_llm: Arc<dyn Llm>,
    threshold_tokens: u64,
    chars_per_token: u32,
    keep_recent: usize,
    prompt_template: String,
}

impl SummarizingHistoryProcessor {
    pub fn new(summary_llm: Arc<dyn Llm>) -> Self {
        Self {
            summary_llm,
            threshold_tokens: 30_000,
            chars_per_token: 3, // 项目口径（best-practices §3.2）：中文保守估算
            keep_recent: 4,
            prompt_template: DEFAULT_PROMPT.into(),
        }
    }

    /// 触发阈值（估算 tokens）。必须低于 runner 阈值（0.8×窗口）才有存在意义，
    /// 否则形同虚设（双压缩叠加白耗一次摘要调用）。
    pub fn at_tokens(mut self, t: u64) -> Self {
        self.threshold_tokens = t;
        self
    }

    /// 原样保留的近期条数（对标 runner overlap_event_count）。
    pub fn with_keep_recent(mut self, n: usize) -> Self {
        self.keep_recent = n;
        self
    }

    pub fn with_prompt_template(mut self, t: impl Into<String>) -> Self {
        self.prompt_template = t.into();
        self
    }

    /// 产出可挂 `LlmAgentBuilder::history_processor` 的闭包。
    pub fn into_processor(self) -> HistoryProcessor {
        let this = Arc::new(self);
        Box::new(
            move |ctx: Arc<dyn CallbackContext>, history: Vec<Content>| {
                let this = Arc::clone(&this);
                Box::pin(async move { compact_history(&this, ctx, history).await })
            },
        )
    }
}

fn render_history(contents: &[Content]) -> String {
    let mut out = String::new();
    for c in contents {
        out.push('[');
        out.push_str(&c.role);
        out.push_str("] ");
        for part in &c.parts {
            if let Some(t) = render_part_for_summary(part) {
                out.push_str(&t);
                out.push('\n');
            }
        }
    }
    out
}

fn extract_text(resp: &adk_core::LlmResponse) -> Option<String> {
    resp.content.as_ref().and_then(|c| {
        c.parts.iter().find_map(|p| match p {
            Part::Text { text } => Some(text.clone()),
            _ => None,
        })
    })
}

async fn compact_history(
    p: &SummarizingHistoryProcessor,
    ctx: Arc<dyn CallbackContext>,
    history: Vec<Content>,
) -> adk_core::Result<Vec<Content>> {
    let _ = ctx; // 预留：层 3 compact_requested 通道（P2-2）
    // ① 头部 system preamble 永不压缩（对齐 runner 口径 llm_agent.rs:4534-4538）。
    let split = history
        .iter()
        .position(|c| c.role != "system")
        .unwrap_or(history.len());
    let (preamble, rest) = history.split_at(split);

    // ② 低于阈值原样返回（不调摘要 LLM）。
    let estimated = estimate_content_tokens(rest, p.chars_per_token);
    if estimated <= p.threshold_tokens || rest.len() <= p.keep_recent {
        return Ok(history);
    }

    // ③ 切点：balanced 保证 FC/FR 不分离，再钳制不越过待确认调用。
    let target = rest.len().saturating_sub(p.keep_recent);
    let cut = adk_core::history::balanced_content_cut(rest, target);
    let cut = cut.min(adk_core::history::held_call_content_limit(rest, target));
    if cut == 0 {
        return Ok(history);
    }
    let (old, kept) = rest.split_at(cut);

    // ④ 摘要调用（单条 user 消息）。
    let prompt = p
        .prompt_template
        .replace("{conversation_history}", &render_history(old));
    let req = LlmRequest::new(
        p.summary_llm.name(),
        vec![Content::new("user").with_text(prompt)],
    );
    let Ok(mut stream) = p.summary_llm.generate_content(req, false).await else {
        return Ok(history); // fail-open
    };
    let mut final_text: Option<String> = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(resp) => {
                if resp.partial {
                    continue;
                }
                // finish_reason 非 Stop 视为不可靠摘要（LlmEventSummarizer 同口径）。
                if matches!(resp.finish_reason, Some(f) if f != FinishReason::Stop) {
                    return Ok(history);
                }
                final_text = extract_text(&resp);
            }
            Err(_) => return Ok(history), // fail-open：Err 会终止整个 turn，严禁上抛
        }
    }
    let Some(text) = final_text.filter(|t| !t.trim().is_empty()) else {
        return Ok(history);
    };

    // ⑤ 摘要必须严格更短（字符口径）才替换，否则放弃。
    let old_chars: usize = old
        .iter()
        .map(|c| {
            c.parts
                .iter()
                .filter_map(render_part_for_summary)
                .map(|t| t.len())
                .sum::<usize>()
        })
        .sum();
    if text.len() >= old_chars {
        return Ok(history);
    }

    // ⑥ 替换 = 摘要引导行（cortex COMPACT_SUMMARY_PREFIX 逐字，user-role）+ 保留段；
    // preamble 前置。摘要语言由摘要 LLM 按会话语言自主（模板不限定）。
    let mut out = Vec::with_capacity(preamble.len() + 1 + kept.len());
    out.extend_from_slice(preamble);
    out.push(Content::new("user").with_text(format!(
        "{}\n{text}",
        crate::prompts::COMPACT_SUMMARY_PREFIX
    )));
    out.extend_from_slice(kept);
    Ok(out)
}
