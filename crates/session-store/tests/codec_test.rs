//! Event ↔ session_events 行的序列化往返测试（不落 DB）。
use adk_core::{Content, Event, EventActions, LlmResponse, Part};
use session_store::codec;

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
    .unwrap_or_else(|_| text_event("err", "user", ""));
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
