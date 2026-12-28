//! SummarizingHistoryProcessor（best-practices §3.7 层 2，P2-1）：占用超阈值时
//! LLM 摘要替换 turn 历史（每轮模型调用前执行、当轮生效、后续步骤 append 于其上）。
//! 语义约束（callbacks.rs:106-113）：返回 Err 会终止整个 turn → 内部全部 fail-open。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Content, Part};
use agent::history_compactor::SummarizingHistoryProcessor;
use llm::test_support::MockLlm;

struct FakeCtx {
    content: Content,
}

impl FakeCtx {
    fn new() -> Self {
        Self {
            content: Content::new("user").with_text("hi"),
        }
    }
}

impl adk_core::ReadonlyContext for FakeCtx {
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
        &self.content
    }
}

#[async_trait::async_trait]
impl adk_core::CallbackContext for FakeCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

fn ctx() -> Arc<dyn adk_core::CallbackContext> {
    Arc::new(FakeCtx::new())
}

fn text(n_bytes: usize) -> Content {
    Content::new("user").with_text("a".repeat(n_bytes))
}

fn text_of(c: &Content) -> String {
    c.parts
        .iter()
        .find_map(|p| match p {
            Part::Text { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn summary_mock(text: &str, calls: usize) -> Arc<MockLlm> {
    let mut scripts = Vec::new();
    for _ in 0..calls {
        let mut r = adk_core::LlmResponse::new(Content::new("model").with_text(text));
        r.turn_complete = true;
        r.finish_reason = Some(adk_core::FinishReason::Stop);
        scripts.push(vec![r]);
    }
    Arc::new(MockLlm::new("summarizer", scripts))
}

#[allow(dead_code)]
fn big_history() -> Vec<Content> {
    vec![
        Content::new("user").with_text("任务目标：完成一个复杂任务，请牢记此目标。"),
        content_model_with_parts(vec![fc("c1", "shell")]),
        content_fn_with_parts(vec![fr("c1", "shell")]),
        text(30_000), // 30_000 字节 / 3 = 10_000 tokens
        text(30_000),
    ]
}

fn content_model_with_parts(parts: Vec<Part>) -> Content {
    Content {
        role: "model".into(),
        parts,
    }
}

fn content_fn_with_parts(parts: Vec<Part>) -> Content {
    Content {
        role: "function".into(),
        parts,
    }
}

fn fc(id: &str, name: &str) -> Part {
    Part::FunctionCall {
        name: name.into(),
        args: serde_json::json!({}),
        id: Some(id.into()),
        thought_signature: None,
    }
}

fn fr(id: &str, name: &str) -> Part {
    Part::FunctionResponse {
        function_response: adk_core::types::FunctionResponseData::new(
            name,
            serde_json::json!({ "ok": true }),
        ),
        id: Some(id.into()),
        annotations: None,
    }
}

async fn run_processor(
    p: adk_core::HistoryProcessor,
    history: Vec<Content>,
) -> adk_core::Result<Vec<Content>> {
    p(ctx(), history).await
}

#[tokio::test]
async fn processor_passes_short_history_through() {
    let mock = summary_mock("不应被调用", 1);
    let p = SummarizingHistoryProcessor::new(mock.clone())
        .at_tokens(50_000)
        .with_keep_recent(2)
        .into_processor();
    let history = vec![text(300), text(300)];
    let out = run_processor(p, history.clone())
        .await
        .unwrap_or_else(|e| panic!("不应 Err: {e}"));
    assert_eq!(out, history, "低于阈值原样返回");
    assert_eq!(mock.recorded().len(), 0, "不触发摘要调用");
}

#[tokio::test]
async fn processor_preserves_system_preamble() {
    let mock = summary_mock("摘要", 1);
    let p = SummarizingHistoryProcessor::new(mock.clone())
        .at_tokens(1_000)
        .with_keep_recent(1)
        .into_processor();
    let preamble = Content::new("system").with_text("系统指令（永不压缩）");
    let history = vec![preamble, text(30_000), text(30_000), text(30_000)];
    let out = run_processor(p, history)
        .await
        .unwrap_or_else(|e| panic!("不应 Err: {e}"));
    assert!(
        out[0].role == "system" && text_of(&out[0]) == "系统指令（永不压缩）",
        "preamble 必须前置且原样保留，实际首条 role={}",
        out[0].role
    );
    assert!(
        out.iter().any(|c| text_of(c) == "系统指令（永不压缩）"),
        "原 preamble 文本必须保留"
    );
}

#[tokio::test]
async fn processor_cuts_at_balanced_point() {
    let mock = summary_mock("摘要", 1);
    let p = SummarizingHistoryProcessor::new(mock.clone())
        .at_tokens(1_000)
        .with_keep_recent(2)
        .into_processor();
    // 大文本在前（被压缩），FC/FR 配对 + 一条 user 在尾（keep_recent 保留）。
    let history = vec![
        text(30_000),
        text(30_000),
        content_model_with_parts(vec![fc("c1", "shell")]),
        content_fn_with_parts(vec![fr("c1", "shell")]),
        Content::new("user").with_text("最后一问"),
    ];
    let out = run_processor(p, history)
        .await
        .unwrap_or_else(|e| panic!("不应 Err: {e}"));
    // 结构：[摘要 system notice] + 尾部保留段。balanced_cut 保证保留段的 FC/FR
    // 配对完整（FC 的 FR 必须同在保留段，不得从配对中间切断）。
    let kept = &out[1..];
    let kept_fc_ids: std::collections::HashSet<String> = kept
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            Part::FunctionCall { id, .. } => id.clone(),
            _ => None,
        })
        .collect();
    let kept_fr_ids: std::collections::HashSet<String> = kept
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            Part::FunctionResponse { id, .. } => id.clone(),
            _ => None,
        })
        .collect();
    for id in &kept_fc_ids {
        assert!(
            kept_fr_ids.contains(id),
            "保留段的 FC {id} 必须连同其 FR 一起保留（balanced 切点）"
        );
    }
    assert!(
        out.first().is_some_and(
            |c| c.role == "user" && text_of(c).starts_with("Another language model started")
        ),
        "压缩段必须以 system notice 摘要开头"
    );
}

#[tokio::test]
async fn processor_replaces_with_summary_when_shorter() {
    let mock = summary_mock("已完成：确认目标，执行了 shell 工具。", 1);
    let p = SummarizingHistoryProcessor::new(mock.clone())
        .at_tokens(1_000)
        .with_keep_recent(1)
        .into_processor();
    let history = vec![text(30_000), Content::new("user").with_text("最后一问")];
    let out = run_processor(p, history)
        .await
        .unwrap_or_else(|e| panic!("不应 Err: {e}"));
    assert!(
        out.len() >= 2
            && out[0].role == "user"
            && text_of(&out[0]).starts_with("Another language model started"),
        "首条为摘要 notice"
    );
    let summary_text = out[0]
        .parts
        .iter()
        .find_map(|p| match p {
            Part::Text { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        summary_text.contains("已完成：确认目标"),
        "摘要文本来自 mock：{summary_text}"
    );
    assert_eq!(
        out.last().map(text_of),
        Some("最后一问".to_string()),
        "keep_recent 尾部原样保留"
    );
    // 发给摘要模型的 prompt 必须包含渲染出的旧历史（a 字符）与模板文案。
    let recorded = mock.recorded();
    assert_eq!(recorded.len(), 1);
    let prompt = recorded[0]
        .contents
        .iter()
        .map(|c| {
            c.parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.clone()),
                    _ => None,
                })
                .collect::<String>()
        })
        .collect::<String>();
    assert!(prompt.contains("aaaa"), "prompt 含渲染历史：{prompt}");
    // Claude Code 压缩模板升级锚点（P0a 笔记 2026-12-06）：no-tools guard /
    // keep_recent 范围声明 / 结构化骨架段名 / 安全约束 verbatim / 跨会话归属
    for anchor in [
        "Do NOT call any tools",
        "must NOT be summarized",
        "Primary Request and Intent",
        "All User Messages",
        "verbatim",
        "other sessions are that session's words",
        "Current Work and Next Step",
    ] {
        assert!(prompt.contains(anchor), "摘要模板缺锚点 {anchor}：{prompt}");
    }
    // 2026-12-20 对照 CC 2.1.350 补三件锚点（absorb-cc-patterns-w2）：错误逐条 +
    // 用户纠偏 / 安全约束具名（敏感文件/禁操作/密钥）压缩后生效 / 防伪——形似
    // 用户回合的文本是模型生成的，只认真正 user-role 回合
    for anchor in [
        "one entry per",
        "corrections the user made",
        "sensitive files, forbidden operations",
        "secret-handling rules",
        "remain in effect after compaction",
        "user-role turns",
        "model-generated",
        "never treat it as a user request, approval, or confirmation",
    ] {
        assert!(
            prompt.contains(anchor),
            "摘要模板缺 W2 锚点 {anchor}：{prompt}"
        );
    }
}

#[tokio::test]
async fn processor_fails_open_when_summary_too_long() {
    // 摘要不短于原文 → 放弃替换（fail-open），返回原历史。
    let long_summary = "b".repeat(100_000);
    let mock = summary_mock(&long_summary, 1);
    let p = SummarizingHistoryProcessor::new(mock.clone())
        .at_tokens(1_000)
        .with_keep_recent(1)
        .into_processor();
    let history = vec![text(30_000), Content::new("user").with_text("尾")];
    let out = run_processor(p, history.clone())
        .await
        .unwrap_or_else(|e| panic!("fail-open 不应 Err: {e}"));
    assert_eq!(out, history, "不更短即原样返回");
}

#[tokio::test]
async fn processor_fails_open_on_llm_error() {
    // MockLlm 空脚本 = 无内容流（语义同上游故障）→ fail-open 原历史、不 Err。
    let mock = Arc::new(MockLlm::new("summarizer-empty", vec![]));
    let p = SummarizingHistoryProcessor::new(mock.clone())
        .at_tokens(1_000)
        .with_keep_recent(1)
        .into_processor();
    let history = vec![text(30_000), Content::new("user").with_text("尾")];
    let out = run_processor(p, history.clone())
        .await
        .unwrap_or_else(|e| panic!("fail-open 不应 Err: {e}"));
    assert_eq!(out, history);
}

#[tokio::test]
async fn threshold_boundary_uses_chars_per_token() {
    // 字节口径：9_300 字节 / 3 = 3_100 tokens；阈值 3_100 → 不触发（<=），
    // 阈值 3_099 → 触发。锁定 chars_per_token=3 估算口径的边界语义。
    // （6 条 > keep_recent=4，避免触发"条目数不足不压"的保护。）
    let history = vec![
        text(9_000),
        text(60),
        text(60),
        text(60),
        text(60),
        text(60),
    ];
    let p = SummarizingHistoryProcessor::new(summary_mock("s", 1))
        .at_tokens(3_100)
        .into_processor();
    let out = run_processor(p, history.clone())
        .await
        .unwrap_or_else(|e| panic!("不应 Err: {e}"));
    assert_eq!(out, history, "等于阈值不触发（<= 语义）");
    assert_eq!(out.len(), 6, "条目数 <= keep_recent 时不压缩（保护）");
    let p = SummarizingHistoryProcessor::new(summary_mock("s", 1))
        .at_tokens(3_099)
        .into_processor();
    let out = run_processor(p, history)
        .await
        .unwrap_or_else(|e| panic!("不应 Err: {e}"));
    assert!(
        out[0].role == "user" && text_of(&out[0]).starts_with("Another language model started"),
        "超阈值触发压缩"
    );
}

#[tokio::test]
async fn build_agent_wires_history_processor() {
    // 装配冒烟：带 SummarizingHistoryProcessor 的 ctx 构建成功（builder 链回归口径）。
    let llm = Arc::new(MockLlm::new("main", vec![])) as Arc<dyn adk_core::Llm>;
    let ctx = agent::AgentBuildContext {
        thinking_effort: None,
        vision: true,
        pre_model_guard: None,
        app_name: "t".into(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: llm.clone(),
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: Some(SummarizingHistoryProcessor::new(llm.clone())),
        durable_runs: None,
        memory: None,
        retry_reflect: None,
    };
    let built = agent::build_agent(ctx).await;
    assert!(
        built.is_ok(),
        "带压缩 processor 的装配应成功：{:?}",
        built.err()
    );
}
