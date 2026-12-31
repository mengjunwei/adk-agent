//! DF-5 回归锁：attended-native run 的终态模型输出在 `session_events` 中
//! **只落框架 Runner 的 codec 行（meta=RowMeta）**，不得再叠加 translate 泵的
//! 业务行副本（旧行为：每 run 2 条 assistant MESSAGE 行；>64KB 大文本时 2 条
//! 同 digest 同 content_ref 行；工具调用/结果同样双行）。
//!
//! 根因（DF-5 定位结论）：框架 Runner 在 yield 事件前已把每条非 partial 事件经
//! `FencedSessionService → DbSessionService::append_event`（codec::event_to_row）
//! 持久化为 codec 行；executor 泵流随后调用 `translate::plan` 又为同一事件写
//! 业务行（meta=None）。与 provider usage 尾帧无关——纯文本/工具事件同样双写。
//! 修复：translate 不再为模型输出事件（MESSAGE/THINKING/TOOL_CALL/TOOL_RESULT）
//! 产业务行；回放 UI 经双形态解析读 codec 行（apps/web replayRows），USAGE/
//! APPROVAL_REQUESTED 等业务语义行保留。
//!
//! 全部离线（ScriptedLlm + 临时 SQLite + memory pubsub）。
#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{OnConflict, UsageMetadata};
use adk_model::ScriptedResponse;
use harness::*;
use uuid::Uuid;

/// 跑一次 solo native 完整 run，读回该会话全部 transcript 行后清理夹具。
async fn run_once(
    toolset: Arc<dyn adk_core::Toolset>,
    scripts: Vec<ScriptedResponse>,
    text: &str,
) -> (Uuid, Vec<transcript::SessionEvent>) {
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let (_llm, models) = scripted_provider(scripts);
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    let mut rx = fx
        .bus_for_node()
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    let input = run_input("df5-biz", text);
    let sub = node
        .control
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    let events = collect_until_terminal(&mut rx, Duration::from_secs(15)).await;
    assert_eq!(
        events.iter().filter(|e| is_terminal_ev(e)).count(),
        1,
        "终态帧必须恰 1 个：{events:?}"
    );
    let rec = stores
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(rec.state, adk_core::RunState::Completed);

    let rows = fx
        .transcript_reader()
        .read(session, 0, 500)
        .await
        .unwrap_or_else(|e| panic!("transcript read: {e}"));
    if let Some(w) = node.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
    (session, rows)
}

/// 终态文本 + usage（= provider usage 尾帧被 with_terminal_usage 合并后的终态
/// 事件形态）：assistant MESSAGE 行恰 1 条（codec 行），USAGE 业务行仍恰 1 条。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_terminal_text_yields_single_assistant_message_row() {
    let text = "DF5_USAGE_TERMINAL_OK";
    let script = ScriptedResponse::text(text).with_usage(UsageMetadata {
        prompt_token_count: 15,
        candidates_token_count: 5,
        total_token_count: 20,
        ..Default::default()
    });
    let (_session, rows) =
        run_once(build_registry(Vec::new()), vec![script], "df5 usage prompt").await;

    let assistant_rows: Vec<_> = rows
        .iter()
        .filter(|r| {
            r.kind == transcript::EventKind::MESSAGE
                && r.role == Some(transcript::EventRole::ASSISTANT)
        })
        .collect();
    assert_eq!(
        assistant_rows.len(),
        1,
        "DF-5：assistant MESSAGE 行必须恰 1 条（codec 行），实际 ordinals={:?}",
        assistant_rows
            .iter()
            .map(|r| (r.ordinal, r.meta.is_some()))
            .collect::<Vec<_>>()
    );
    let row = assistant_rows[0];
    assert_eq!(row.text.as_deref(), Some(text), "codec 行正文为终态全文");
    let meta = row
        .meta
        .as_ref()
        .unwrap_or_else(|| panic!("必须保留 codec 行 meta"));
    assert!(
        meta.get("invocation_id").is_some() && meta.get("actions").is_some(),
        "保留的是 Runner codec RowMeta 形态：{meta}"
    );

    let usage_rows: Vec<_> = rows
        .iter()
        .filter(|r| r.kind == transcript::EventKind::USAGE)
        .collect();
    assert_eq!(usage_rows.len(), 1, "USAGE 业务行恰 1 条（可回放恢复用量）");
    let umeta = usage_rows[0]
        .meta
        .as_ref()
        .unwrap_or_else(|| panic!("USAGE 行带 meta"));
    assert_eq!(umeta["total"], 20, "usage 尾帧合并后的 total 落库");
    assert_eq!(umeta["window"], 128_000, "窗口随 USAGE 行持久化");
}

/// >64KB 大文本：单条 assistant MESSAGE 行、单条 content_ref 外置引用（同 digest
/// 对象只被引用一次——旧行为是 codec/业务两行同 digest 双引用）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_terminal_text_yields_single_message_row_and_single_content_ref() {
    let payload = "DF5_BIG_TEXT_".repeat(7_000); // ~98KB > INLINE_LIMIT(64KB)
    assert!(payload.len() > transcript::INLINE_LIMIT);
    let (session, rows) = run_once(
        build_registry(Vec::new()),
        vec![ScriptedResponse::text(payload.clone())],
        "df5 big prompt",
    )
    .await;

    let assistant_rows: Vec<_> = rows
        .iter()
        .filter(|r| {
            r.kind == transcript::EventKind::MESSAGE
                && r.role == Some(transcript::EventRole::ASSISTANT)
        })
        .collect();
    assert_eq!(
        assistant_rows.len(),
        1,
        "DF-5：大文本 assistant MESSAGE 行必须恰 1 条，实际 ordinals={:?}",
        assistant_rows.iter().map(|r| r.ordinal).collect::<Vec<_>>()
    );
    let row = assistant_rows[0];
    assert_eq!(
        row.text.as_deref(),
        Some(payload.as_str()),
        "外置行 hydrate 后逐字节等于模型终态全文"
    );
    let digest = row
        .content_digest
        .unwrap_or_else(|| panic!(">64KB 正文必须外置（content_digest 在场）"));
    let digest_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let expected_ref = format!("events/{session}/{digest_hex}.bin");
    assert_eq!(
        row.content_ref.as_deref(),
        Some(expected_ref.as_str()),
        "content_ref 指向内容寻址对象"
    );
    let same_digest_rows = rows
        .iter()
        .filter(|r| r.content_digest == Some(digest))
        .count();
    assert_eq!(
        same_digest_rows, 1,
        "同 digest 外置引用行必须恰 1 条（无 codec/业务双行）"
    );
}

/// 回显工具（工具轮回归锁用）：零副作用。
struct Df5EchoTool;

#[async_trait::async_trait]
impl adk_core::Tool for Df5EchoTool {
    fn name(&self) -> &str {
        "df5_echo"
    }
    fn description(&self) -> &str {
        "DF-5 回归锁回显工具"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        Ok(serde_json::json!({ "echo": args }))
    }
}

/// 工具轮：TOOL_CALL/TOOL_RESULT 也只落单条 codec 行（meta 带 actions/parts），
/// 终答 assistant MESSAGE 恰 1 条——同事件不得再有业务行副本。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_turn_yields_single_codec_rows_without_business_duplicates() {
    let toolset = build_registry(vec![Arc::new(Df5EchoTool)]);
    let (_session, rows) = run_once(
        toolset,
        vec![
            ScriptedResponse::function_call("df5_echo", serde_json::json!({ "v": 1 })),
            ScriptedResponse::text("DF5_TOOL_FINAL"),
        ],
        "df5 tool prompt",
    )
    .await;

    let calls: Vec<_> = rows
        .iter()
        .filter(|r| r.kind == transcript::EventKind::TOOL_CALL)
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "TOOL_CALL 行必须恰 1 条（codec 行），实际 ordinals={:?}",
        calls.iter().map(|r| r.ordinal).collect::<Vec<_>>()
    );
    let call_meta = calls[0]
        .meta
        .as_ref()
        .unwrap_or_else(|| panic!("TOOL_CALL codec 行带 RowMeta"));
    assert!(
        call_meta.get("actions").is_some() && call_meta.get("parts").is_some(),
        "TOOL_CALL 保留 codec RowMeta（parts 承载 FunctionCall）：{call_meta}"
    );

    let results: Vec<_> = rows
        .iter()
        .filter(|r| r.kind == transcript::EventKind::TOOL_RESULT)
        .collect();
    assert_eq!(
        results.len(),
        1,
        "TOOL_RESULT 行必须恰 1 条（codec 行），实际 ordinals={:?}",
        results.iter().map(|r| r.ordinal).collect::<Vec<_>>()
    );
    let res_meta = results[0]
        .meta
        .as_ref()
        .unwrap_or_else(|| panic!("TOOL_RESULT codec 行带 RowMeta"));
    assert!(
        res_meta.get("actions").is_some() && res_meta.get("parts").is_some(),
        "TOOL_RESULT 保留 codec RowMeta（parts 承载 FunctionResponse）：{res_meta}"
    );

    let assistant_rows: Vec<_> = rows
        .iter()
        .filter(|r| {
            r.kind == transcript::EventKind::MESSAGE
                && r.role == Some(transcript::EventRole::ASSISTANT)
        })
        .collect();
    assert_eq!(assistant_rows.len(), 1, "终答 assistant MESSAGE 行恰 1 条");
    assert_eq!(
        assistant_rows[0].text.as_deref(),
        Some("DF5_TOOL_FINAL"),
        "终答正文取 codec 行 text 列"
    );
}
