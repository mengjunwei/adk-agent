//! Event ↔ session_events 行的序列化往返测试（不落 DB）。
use adk_core::{Content, Event, EventActions, FinishReason, LlmResponse, Part};
use session::store::codec;

fn text_event(id: &str, role: &str, text: &str) -> Event {
    let content = Content::new(role).with_text(text);
    let resp = LlmResponse::new(content);
    Event {
        id: id.into(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv-1".into(),
        branch: String::new(),
        author: "user".into(),
        llm_response: resp,
        actions: EventActions::default(),
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

#[test]
fn event_id_roundtrip() {
    let sid = uuid::Uuid::now_v7();
    let id = codec::event_id(sid, 7);
    let (s, o) = codec::parse_event_id(&id).unwrap_or((uuid::Uuid::nil(), -1));
    assert_eq!(s, sid);
    assert_eq!(o, 7);
    assert!(codec::parse_event_id("bad").is_err());
}

#[test]
fn message_row_roundtrip_keeps_text_and_meta() {
    let ev = text_event("sid:1", "user", "你好，世界");
    let row = codec::event_to_row(&ev, "");
    assert_eq!(row.kind, transcript::EventKind::MESSAGE);
    assert_eq!(row.role, Some(transcript::EventRole::USER));
    assert_eq!(row.text.as_deref(), Some("你好，世界"));
    assert!(row.meta.is_some());

    // RowView 按实现直接用 transcript::SessionEventRecord 形状构造（brief 允许同步调整）
    let back = codec::row_to_event(&transcript::SessionEventRecord {
        session_id: uuid::Uuid::nil(),
        ordinal: 1,
        kind: row.kind,
        role: row.role,
        agent_path: String::new(),
        text: row.text.clone(),
        content_ref: None,
        content_digest: None,
        meta: row.meta.clone(),
        input_tokens: None,
        output_tokens: None,
        created_at: chrono::Utc::now(),
    })
    .unwrap_or_else(|e| panic!("row_to_event 失败: {e}"))
    .unwrap_or_else(|| panic!("codec 行必须还原为事件"));
    assert_eq!(back.id, "00000000-0000-0000-0000-000000000000:1");
    // Event 无 content_text()（镜像无此方法）：手工取 parts 中 Part::Text 拼接
    let plain = back
        .llm_response
        .content
        .as_ref()
        .map(|c| {
            c.parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    assert_eq!(plain, "你好，世界");
}

#[test]
fn tool_call_and_thinking_kinds() {
    let mut ev = text_event("a:1", "model", "");
    ev.llm_response.content = Some(Content {
        role: "model".into(),
        parts: vec![Part::Thinking {
            thinking: "推理".into(),
            signature: None,
        }],
    });
    assert_eq!(codec::kind_of(&ev), transcript::EventKind::THINKING);
    assert_eq!(codec::role_of(&ev), Some(transcript::EventRole::ASSISTANT));

    let mut ev2 = text_event("a:2", "model", "");
    let mut resp = LlmResponse::new(Content::new("model").with_text("call"));
    resp.content = Some(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "shell".into(),
            args: serde_json::json!({"cmd": "ls"}),
            id: Some("call-1".into()),
            thought_signature: None,
        }],
    });
    ev2.llm_response = resp;
    assert_eq!(codec::kind_of(&ev2), transcript::EventKind::TOOL_CALL);
}

/// 构造 transcript 读出行（指定 meta/text）。
fn row_of(meta: Option<serde_json::Value>, text: Option<String>) -> transcript::SessionEventRecord {
    transcript::SessionEventRecord {
        session_id: uuid::Uuid::nil(),
        ordinal: 1,
        kind: transcript::EventKind::MESSAGE,
        role: Some(transcript::EventRole::USER),
        agent_path: String::new(),
        text,
        content_ref: None,
        content_digest: None,
        meta,
        input_tokens: None,
        output_tokens: None,
        created_at: chrono::Utc::now(),
    }
}

/// finish_reason 往返：写入 serde JSON、读回恢复枚举（修复 Debug 字符串路径丢失）。
#[test]
fn finish_reason_roundtrip() {
    for (reason, name) in [
        (FinishReason::Stop, "Stop"),
        (FinishReason::MaxTokens, "MaxTokens"),
        (FinishReason::Safety, "Safety"),
    ] {
        let mut ev = text_event("sid:1", "model", "回答");
        ev.llm_response.finish_reason = Some(reason);
        let row = codec::event_to_row(&ev, "");
        let meta = row.meta.clone().unwrap_or_else(|| panic!("meta 应存在"));
        assert_eq!(
            meta.get("finish_reason"),
            Some(&serde_json::json!(name)),
            "meta.finish_reason 应为 serde JSON 名字"
        );

        let back = codec::row_to_event(&row_of(row.meta.clone(), row.text.clone()))
            .unwrap_or_else(|e| panic!("row_to_event 失败: {e}"))
            .unwrap_or_else(|| panic!("codec 行必须还原为事件"));
        assert_eq!(back.llm_response.finish_reason, Some(reason));
    }
}

/// 存量兼容：旧 Debug 字符串路径（finish_reason 存 "MaxTokens" 文本）读回同样恢复——
/// unit variant 的 Debug 输出恰与 serde 名一致。
#[test]
fn finish_reason_legacy_debug_string_compat() {
    let meta = serde_json::json!({
        "id": "sid:1",
        "timestamp": "2026-01-01T00:00:00Z",
        "invocation_id": "",
        "branch": "",
        "author": "model",
        "actions": serde_json::to_value(EventActions::default())
            .unwrap_or_else(|e| panic!("EventActions 序列化失败: {e}")),
        "parts": [],
        "usage": null,
        "finish_reason": "MaxTokens",
        "partial": false,
        "turn_complete": true,
        "llm_request": null,
        "long_running_tool_ids": [],
        "provider_metadata": {}
    });
    let back = codec::row_to_event(&row_of(Some(meta), Some("回答".into())))
        .unwrap_or_else(|e| panic!("旧数据解析失败: {e}"))
        .unwrap_or_else(|| panic!("codec 行必须还原为事件"));
    assert_eq!(
        back.llm_response.finish_reason,
        Some(FinishReason::MaxTokens)
    );
}

/// 业务行（agent 翻译层落库：meta 非 RowMeta 形态或无 meta）读路径跳过——历史投影
/// 只由 codec 行重建，防 author="" 事件被 Runner 当 other-agent 上下文回灌（审查 C1）。
#[test]
fn business_rows_are_skipped_on_read_path() {
    // 无 meta 行（row_text 形态：MESSAGE/STEER 业务行）
    let no_meta = row_of(None, Some("助手全文".into()));
    assert!(
        codec::row_to_event(&no_meta)
            .unwrap_or_else(|e| panic!("无 meta 行不应报错: {e}"))
            .is_none(),
        "无 meta 业务行跳过"
    );
    // 业务 meta 行（row_lifecycle 的 {"runId": ...} 形态）
    let lifecycle = row_of(
        Some(serde_json::json!({ "runId": "run-1" })),
        Some("开始".into()),
    );
    assert!(
        codec::row_to_event(&lifecycle)
            .unwrap_or_else(|e| panic!("业务 meta 行不应报错: {e}"))
            .is_none(),
        "run 生命周期业务行跳过"
    );
    // USAGE 业务行（{prompt, candidates, total}）
    let usage = row_of(
        Some(serde_json::json!({ "prompt": 10, "candidates": 5, "total": 15 })),
        None,
    );
    assert!(
        codec::row_to_event(&usage)
            .unwrap_or_else(|e| panic!("USAGE 行不应报错: {e}"))
            .is_none(),
        "USAGE 业务行跳过"
    );
}

#[test]
fn tool_result_with_function_or_model_role_maps_to_tool_and_roundtrips_as_function() {
    for host_role in ["function", "tool", "model"] {
        let mut ev = text_event("a:1", host_role, "");
        ev.llm_response.content = Some(Content {
            role: host_role.into(),
            parts: vec![Part::FunctionResponse {
                function_response: adk_core::types::FunctionResponseData::new(
                    "shell",
                    serde_json::json!({"stdout":"OK_MARKER"}),
                ),
                id: Some("call-fr-1".into()),
                annotations: None,
            }],
        });
        let row = codec::event_to_row(&ev, "");
        assert_eq!(row.kind, transcript::EventKind::TOOL_RESULT);
        assert_eq!(
            row.role,
            Some(transcript::EventRole::TOOL),
            "host role={host_role} 的工具结果必须落 EventRole::TOOL"
        );
        let mut r = row_of(row.meta.clone(), row.text.clone());
        r.kind = row.kind;
        r.role = row.role;
        let back = codec::row_to_event(&r)
            .unwrap_or_else(|e| panic!("row_to_event: {e}"))
            .unwrap_or_else(|| panic!("codec 行必须还原"));
        let c = back
            .llm_response
            .content
            .unwrap_or_else(|| panic!("content 存在"));
        assert_eq!(c.role, "function", "还原 FR 宿主 role 必须是 function");
        assert!(
            c.parts
                .iter()
                .any(|p| matches!(p, Part::FunctionResponse { .. }))
        );
    }
}

#[test]
fn legacy_tool_result_row_stored_as_assistant_is_healed_to_function_on_read() {
    // 复现旧库脏行：kind=TOOL_RESULT(3) 但 role=ASSISTANT(2)、meta.parts 带 FR
    let fr = Part::FunctionResponse {
        function_response: adk_core::types::FunctionResponseData::new(
            "shell",
            serde_json::json!({"stdout":"LEGACY_STDOUT"}),
        ),
        id: Some("call-legacy".into()),
        annotations: None,
    };
    let meta = serde_json::to_value(&codec::RowMeta {
        id: "legacy:1".into(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv-1".into(),
        branch: String::new(),
        author: "root".into(),
        actions: EventActions::default(),
        parts: vec![fr],
        usage: None,
        finish_reason: None,
        partial: false,
        turn_complete: false,
        llm_request: None,
        long_running_tool_ids: vec![],
        provider_metadata: Default::default(),
    })
    .unwrap_or_else(|e| panic!("meta 序列化: {e}"));
    let mut r = row_of(Some(meta), None);
    r.kind = transcript::EventKind::TOOL_RESULT;
    r.role = Some(transcript::EventRole::ASSISTANT);
    let back = codec::row_to_event(&r)
        .unwrap_or_else(|e| panic!("row_to_event: {e}"))
        .unwrap_or_else(|| panic!("必须还原"));
    assert_eq!(
        back.llm_response.content.as_ref().map(|c| c.role.as_str()),
        Some("function"),
        "存量 role=2 工具结果行读侧纠偏为 function，防 resume supersede 产孤儿 tool_calls"
    );
}
