//! Event → SseEvent / 落库映射测试（不触网）。
//!
//! §4.1 映射表语义冻结的离线校验：partial→增量不落库、终态→落库不重发、
//! 工具调用/审批/用量各归其位。
use adk_core::{Content, Event, EventActions, EventTextDeltas, LlmResponse, Part};
use agent::translate::{Outbound, plan};
use wire::SseEvent;

/// 全字段构造基础事件（Event 无私有字段，可用结构体字面量 + 更新语法）。
fn event(content: Content, actions: EventActions) -> Event {
    Event {
        id: "s:1".into(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv".into(),
        branch: String::new(),
        author: "model".into(),
        llm_response: LlmResponse::new(content),
        actions,
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

#[test]
fn partial_text_becomes_delta_without_row() {
    let mut resp = LlmResponse::new(Content::new("model").with_text("增量"));
    resp.partial = true;
    let ev = Event {
        llm_response: resp,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::TextDelta { .. })))
    );
    assert!(outs.iter().all(|o| o.row.is_none()), "partial 不落库");
}

#[test]
fn final_text_rows_message_without_sse_resend() {
    let ev = event(
        Content::new("model").with_text("完整回答"),
        EventActions::default(),
    );
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter().any(|o| o
            .row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::MESSAGE)
            .unwrap_or(false)),
        "终态文本落 MESSAGE 行"
    );
    assert!(
        outs.iter()
            .all(|o| !matches!(o.sse, Some(SseEvent::TextDelta { .. }))),
        "终态不重发全文"
    );
    // 落库行应为完整正文（会话历史），而非增量后缀
    let row = outs
        .iter()
        .find_map(|o| {
            o.row
                .as_ref()
                .filter(|r| r.kind == transcript::EventKind::MESSAGE)
        })
        .unwrap_or_else(|| panic!("MESSAGE 行必产"));
    assert_eq!(row.text.as_deref(), Some("完整回答"));
}

#[test]
fn thinking_delta_and_final_thinking_row() {
    // partial thinking → ThinkingDelta，不落库
    let mut resp = LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::Thinking {
            thinking: "推理片段".into(),
            signature: None,
        }],
    });
    resp.partial = true;
    let ev = Event {
        llm_response: resp,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::ThinkingDelta { .. })))
    );
    assert!(outs.iter().all(|o| o.row.is_none()));

    // 终态 thinking → THINKING 行，不重发
    let ev_final = event(
        Content {
            role: "model".into(),
            parts: vec![Part::Thinking {
                thinking: "完整推理".into(),
                signature: None,
            }],
        },
        EventActions::default(),
    );
    let outs = plan(&ev_final, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter().any(|o| o
            .row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::THINKING)
            .unwrap_or(false)),
        "终态 thinking 落 THINKING 行"
    );
}

#[test]
fn tool_call_maps_to_started_and_row() {
    let ev = Event {
        llm_response: LlmResponse::new(Content {
            role: "model".into(),
            parts: vec![Part::FunctionCall {
                name: "shell".into(),
                args: serde_json::json!({ "command": "ls" }),
                id: Some("call-1".into()),
                thought_signature: None,
            }],
        }),
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    let started = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ToolCallStarted { call_id, .. }) => call_id.as_str() == "call-1",
        _ => false,
    });
    assert!(started, "工具调用下发 ToolCallStarted");
    assert!(outs.iter().any(|o| {
        o.row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::TOOL_CALL)
            .unwrap_or(false)
    }));
}

#[test]
fn tool_result_maps_to_finished_with_error_flag() {
    let ev = Event {
        llm_response: LlmResponse::new(Content {
            role: "function".into(),
            parts: vec![Part::FunctionResponse {
                function_response: adk_core::FunctionResponseData::new(
                    "shell",
                    serde_json::json!({ "error": "exit 1", "stdout": "" }),
                ),
                id: Some("call-1".into()),
                annotations: None,
            }],
        }),
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    let finished = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ToolCallFinished {
            call_id, is_error, ..
        }) => call_id.as_str() == "call-1" && *is_error,
        _ => false,
    });
    assert!(finished, "工具结果下发 ToolCallFinished 且 is_error=true");
    assert!(outs.iter().any(|o| {
        o.row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::TOOL_RESULT)
            .unwrap_or(false)
    }));
}

#[test]
fn tool_confirmation_maps_to_approval_requested() {
    // ToolConfirmationRequest 无 Default（crates.io 3.0.0），全字段构造
    let actions = EventActions {
        tool_confirmation: Some(adk_core::ToolConfirmationRequest {
            tool_name: "shell".into(),
            function_call_id: Some("call-9".into()),
            args: serde_json::json!({ "command": "rm -rf /tmp/x" }),
            acting: None,
            origin: None,
            evidence: vec![],
        }),
        ..EventActions::default()
    };
    let ev = event(Content::new("model").with_text(""), actions);
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::ApprovalRequested { .. })))
    );
    assert!(outs.iter().any(|o| {
        o.row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::APPROVAL_REQUESTED)
            .unwrap_or(false)
    }));
    // 审批行携带 tool_name 与 args
    let row = outs
        .iter()
        .find_map(|o| {
            o.row
                .as_ref()
                .filter(|r| r.kind == transcript::EventKind::APPROVAL_REQUESTED)
        })
        .unwrap_or_else(|| panic!("APPROVAL_REQUESTED 行必产"));
    assert_eq!(row.text.as_deref(), Some("shell"));
}

#[test]
fn compaction_and_usage_map_to_sse_and_rows() {
    // 压缩事件 → ContextCompacted SSE + COMPACTED 行
    let actions = EventActions {
        compaction: Some(adk_core::EventCompaction {
            start_timestamp: chrono::Utc::now(),
            end_timestamp: chrono::Utc::now(),
            compacted_content: Content::new("model").with_text("压缩摘要"),
        }),
        ..EventActions::default()
    };
    let ev = event(Content::new("model").with_text(""), actions);
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::ContextCompacted { .. })))
    );
    assert!(outs.iter().any(|o| {
        o.row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::COMPACTED)
            .unwrap_or(false)
    }));

    // usage → ContextUsage SSE + USAGE 行（含 token 列）
    let mut resp = LlmResponse::new(Content::new("model").with_text("x"));
    resp.usage_metadata = Some(adk_core::UsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 5,
        total_token_count: 15,
        ..Default::default()
    });
    let ev = Event {
        llm_response: resp,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    let usage_hit = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ContextUsage { used, window }) => *used == 15 && *window == 128_000,
        _ => false,
    });
    assert!(usage_hit, "usage 翻译为 ContextUsage 15/128000");
    let usage_row = outs
        .iter()
        .find_map(|o| {
            o.row
                .as_ref()
                .filter(|r| r.kind == transcript::EventKind::USAGE)
        })
        .unwrap_or_else(|| panic!("USAGE 行必产"));
    assert_eq!(usage_row.input_tokens, Some(10));
    assert_eq!(usage_row.output_tokens, Some(5));
}

#[test]
fn steering_action_maps_to_steer_accepted() {
    let actions = EventActions {
        steering: Some(adk_core::SteeringMarker {
            steer_id: "steer-7".into(),
            sequence: 1,
            sender: "owner".into(),
        }),
        ..EventActions::default()
    };
    let ev = event(Content::new("model").with_text(""), actions);
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::SteerAccepted { .. })))
    );
    assert!(outs.iter().any(|o| {
        o.row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::STEER)
            .unwrap_or(false)
    }));
}

#[test]
fn sse_of_error_uses_envelope_exit() {
    let err = adk_core::AdkError::new(
        adk_core::ErrorComponent::Model,
        adk_core::ErrorCategory::RateLimited,
        "model.openai.rate_limited",
        "上游限流",
    );
    let sse = agent::translate::sse_of_error(&err, "run-1", "trace-9");
    match sse {
        SseEvent::RunError { run_id, envelope } => {
            assert_eq!(run_id, "run-1");
            assert_eq!(
                envelope.code,
                util::ErrorCode::LLM_UPSTREAM,
                "Model 组件归 6002"
            );
            assert_eq!(envelope.trace_id, "trace-9");
        }
        other => panic!("错误应翻译为 RunError，实际 {other:?}"),
    }
}

#[test]
fn lifecycle_row_carries_run_id_meta() {
    let row = agent::translate::row_lifecycle(
        transcript::EventKind::RUN_STARTED,
        "run-1",
        Some("开始".into()),
    );
    assert_eq!(row.kind, transcript::EventKind::RUN_STARTED);
    assert_eq!(row.role, Some(transcript::EventRole::SYSTEM));
    assert_eq!(
        row.meta.and_then(|m| m["runId"].as_str().map(String::from)),
        Some("run-1".to_string())
    );
    assert_eq!(row.text.as_deref(), Some("开始"));
}

#[test]
fn outbound_option_semantics_hold() {
    // Outbound.sse 为 Option：终态文本只产 row、不产 SSE（brief 实现提示的推荐形态）
    let ev = event(
        Content::new("model").with_text("终文"),
        EventActions::default(),
    );
    let mut deltas = EventTextDeltas::default();
    let outs: Vec<Outbound> = plan(&ev, "run-1", &mut deltas, 128_000);
    assert!(
        outs.iter().all(|o| o.sse.is_none()),
        "纯终态文本不应产生 SSE"
    );
}
