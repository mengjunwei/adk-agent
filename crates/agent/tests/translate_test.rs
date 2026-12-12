//! Event → SseEvent / 落库映射测试（不触网）。
//!
//! §4.1 映射表语义的离线校验：partial→增量不落库、终态→落库全文 + 补发 effective
//! 增量 SSE（审查 I1）、工具调用/审批/用量各归其位。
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::TextDelta { .. })))
    );
    assert!(outs.iter().all(|o| o.row.is_none()), "partial 不落库");
}

#[test]
fn final_text_supplements_delta_and_keeps_full_row() {
    // 非流式模型形态：终态前无 partial 前置 → push 原样返回全文 → 补发 TextDelta 全文
    //（审查 I1："终态不重发"的前提——增量已发过全文——对非流式不成立）
    let ev = event(
        Content::new("model").with_text("完整回答"),
        EventActions::default(),
    );
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    assert!(
        outs.iter().any(|o| o
            .row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::MESSAGE)
            .unwrap_or(false)),
        "终态文本落 MESSAGE 行"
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
    // SSE 补发全文：客户端拼接 == 落库全文
    let joined: String = outs
        .iter()
        .filter_map(|o| match o.sse.as_ref() {
            Some(SseEvent::TextDelta { delta }) => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(joined, "完整回答", "终态补发 Delta 拼接 == 落库全文");
}

#[test]
fn streamed_final_supplements_only_suffix() {
    // 流式形态：partial("你好") 已发前缀，终态全文"你好，我是助手"仅补发后缀
    let mut resp = LlmResponse::new(Content::new("model").with_text("你好"));
    resp.partial = true;
    resp.turn_complete = false;
    let ev_partial = Event {
        llm_response: resp,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    // 终态事件带 Runner 的 content_complete 标记（EventTextDeltas 剥前缀的前提）
    let mut resp_final = LlmResponse::new(Content::new("model").with_text("你好，我是助手"));
    resp_final.provider_metadata = Some(serde_json::json!({ "content_complete": true }));
    let ev_final = Event {
        llm_response: resp_final,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let mut outs = plan(&ev_partial, "run-1", &mut deltas, 128_000, None);
    outs.extend(plan(&ev_final, "run-1", &mut deltas, 128_000, None));
    let joined: String = outs
        .iter()
        .filter_map(|o| match o.sse.as_ref() {
            Some(SseEvent::TextDelta { delta }) => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(joined, "你好，我是助手", "客户端拼接 == 全文");
    let row = outs
        .iter()
        .find_map(|o| {
            o.row
                .as_ref()
                .filter(|r| r.kind == transcript::EventKind::MESSAGE)
        })
        .unwrap_or_else(|| panic!("终态必落 MESSAGE 行"));
    assert_eq!(
        row.text.as_deref(),
        Some("你好，我是助手"),
        "MESSAGE 行存原始全文"
    );
}

#[test]
fn final_delta_empty_when_suffix_fully_emitted() {
    // 后缀已发完：partial("你好") + 终态全文"你好" → 终态不补发 SSE，仅落库
    let mut resp = LlmResponse::new(Content::new("model").with_text("你好"));
    resp.partial = true;
    resp.turn_complete = false;
    let ev_partial = Event {
        llm_response: resp,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut resp_final = LlmResponse::new(Content::new("model").with_text("你好"));
    resp_final.provider_metadata = Some(serde_json::json!({ "content_complete": true }));
    let ev_final = Event {
        llm_response: resp_final,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let mut outs = plan(&ev_partial, "run-1", &mut deltas, 128_000, None);
    outs.extend(plan(&ev_final, "run-1", &mut deltas, 128_000, None));
    let final_deltas = outs[1..]
        .iter()
        .filter(|o| {
            o.sse
                .as_ref()
                .is_some_and(|s| matches!(s, SseEvent::TextDelta { .. }))
        })
        .count();
    assert_eq!(final_deltas, 0, "后缀已发完时终态不补发");
    assert!(
        outs.iter().any(|o| o
            .row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::MESSAGE)
            .unwrap_or(false)),
        "MESSAGE 行仍落全文"
    );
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::ThinkingDelta { .. })))
    );
    assert!(outs.iter().all(|o| o.row.is_none()));

    // 终态 thinking → THINKING 行全文 + 补发 ThinkingDelta（非流式形态 effective 即全文）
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
    let outs = plan(&ev_final, "run-1", &mut deltas, 128_000, None);
    assert!(
        outs.iter().any(|o| o
            .row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::THINKING)
            .unwrap_or(false)),
        "终态 thinking 落 THINKING 行"
    );
    let think_row = outs
        .iter()
        .find_map(|o| {
            o.row
                .as_ref()
                .filter(|r| r.kind == transcript::EventKind::THINKING)
        })
        .unwrap_or_else(|| panic!("THINKING 行必产"));
    assert_eq!(think_row.text.as_deref(), Some("完整推理"));
    let joined: String = outs
        .iter()
        .filter_map(|o| match o.sse.as_ref() {
            Some(SseEvent::ThinkingDelta { delta }) => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        joined, "完整推理",
        "终态补发 ThinkingDelta 拼接 == 落库全文"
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    let finished = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ToolCallFinished {
            call_id, is_error, ..
        }) => call_id.as_str() == "call-1" && *is_error,
        _ => false,
    });
    assert!(finished, "工具结果下发 ToolCallFinished 且 is_error=true");
    // response 原值随事件下发（实时态工具卡结构化渲染——与落库 meta.response 同源）
    let response_hit = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ToolCallFinished { response, .. }) => {
            response["error"] == "exit 1" && response["stdout"] == ""
        }
        _ => false,
    });
    assert!(response_hit, "ToolCallFinished 必须携带 response 原值");
    assert!(outs.iter().any(|o| {
        o.row
            .as_ref()
            .map(|r| r.kind == transcript::EventKind::TOOL_RESULT)
            .unwrap_or(false)
    }));
}

#[test]
fn confirmation_pending_result_is_not_an_error() {
    // C2 修复回归：确认挂起响应（confirmation_pending_response 形态——"error" 键
    // 承载等待原因）不是工具失败。原实现按"带 error 键"判 is_error=true，前端工具
    // 卡误报 failed，与随后到达的审批卡自相矛盾。
    let ev = Event {
        llm_response: LlmResponse::new(Content {
            role: "function".into(),
            parts: vec![Part::FunctionResponse {
                function_response: adk_core::FunctionResponseData::new(
                    "shell",
                    adk_core::confirmation_pending_response("Tool 'shell' 等待审批确认"),
                ),
                id: Some("call-hold".into()),
                annotations: None,
            }],
        }),
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    let finished = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ToolCallFinished {
            call_id, is_error, ..
        }) => call_id.as_str() == "call-hold" && !*is_error,
        _ => false,
    });
    assert!(finished, "挂起结果下发 ToolCallFinished 且 is_error=false");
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    // 终审 F1：事件携带审批寻址统一键 functionCallId（与桥登记/REST 回填同键）
    let carried = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ApprovalRequested {
            function_call_id, ..
        }) => function_call_id == "call-9",
        _ => false,
    });
    assert!(carried, "ApprovalRequested 携带 function_call_id=call-9");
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
    // 落库 meta 同步携带 functionCallId（终审 F1：回放/检索可关联审批寻址键）
    let meta_call = row
        .meta
        .as_ref()
        .and_then(|m| m.get("functionCallId"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    assert_eq!(meta_call, "call-9", "落库 meta 携带 functionCallId");
}

#[test]
fn tool_confirmation_without_call_id_falls_back_to_anon() {
    // function_call_id=None（Gemini 类无 id 模型）：事件回落 anon-{uuid}，与桥
    // AdkConfirmationBridge 同规则（两 UUID 独立生成不对齐——仅展示关联，放行
    // 依赖桥侧登记键，超时 Deny 兜底）
    let actions = EventActions {
        tool_confirmation: Some(adk_core::ToolConfirmationRequest {
            tool_name: "shell".into(),
            function_call_id: None,
            args: serde_json::json!({ "command": "ls" }),
            acting: None,
            origin: None,
            evidence: vec![],
        }),
        ..EventActions::default()
    };
    let ev = event(Content::new("model").with_text(""), actions);
    let mut deltas = EventTextDeltas::default();
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    let call_id = outs.iter().find_map(|o| match o.sse.as_ref() {
        Some(SseEvent::ApprovalRequested {
            function_call_id, ..
        }) => Some(function_call_id.clone()),
        _ => None,
    });
    let call_id = call_id.unwrap_or_else(|| panic!("审批事件必产"));
    assert!(
        call_id.starts_with("anon-"),
        "None 回落 anon- 前缀（与桥同规则）：{call_id}"
    );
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    let usage_hit = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ContextUsage {
            used,
            window,
            breakdown,
        }) => *used == 15 && *window == 128_000 && breakdown.is_empty(),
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

    // breakdown 传递（容量面板）：Some 时事件携带七桶快照；None 时事件恒带空数组
    let with_bd = vec![wire::dto::ContextBreakdownItem {
        source: "messages".into(),
        chars: 420,
    }];
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, Some(&with_bd));
    let bd_hit = outs.iter().any(|o| match o.sse.as_ref() {
        Some(SseEvent::ContextUsage { breakdown, .. }) => {
            breakdown.len() == 1 && breakdown[0].source == "messages" && breakdown[0].chars == 420
        }
        _ => false,
    });
    assert!(bd_hit, "breakdown 随 context_usage 帧下发");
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
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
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
    // Outbound 的 Option 组合语义：partial 只产 SSE 不落库（row 全 None）；
    // 终态产 row 落库（sse/row 双 Option 各司其职）
    let mut resp = LlmResponse::new(Content::new("model").with_text("增量"));
    resp.partial = true;
    resp.turn_complete = false;
    let ev = Event {
        llm_response: resp,
        ..event(Content::new("model").with_text(""), EventActions::default())
    };
    let mut deltas = EventTextDeltas::default();
    let outs: Vec<Outbound> = plan(&ev, "run-1", &mut deltas, 128_000, None);
    assert!(outs.iter().all(|o| o.row.is_none()), "partial 增量不落库");
    assert!(
        outs.iter()
            .any(|o| matches!(o.sse, Some(SseEvent::TextDelta { .. }))),
        "partial 增量下发 SSE"
    );
}

#[test]
fn approval_requested_carries_shell_suggestions() {
    // 后端联动批 1（offered-only 下发面）：shell 审批事件携带前缀建议（前 2 词/
    // 前 1 词两档 + runs_scripts 警示标志）；ask_user 恒空数组（前缀规则是 shell
    // 专属语义）；非 plain 命令词法失格恒空。
    let mk_actions = |tool: &str, command: &str| EventActions {
        tool_confirmation: Some(adk_core::ToolConfirmationRequest {
            tool_name: tool.into(),
            function_call_id: Some("call-sug".into()),
            args: serde_json::json!({ "command": command }),
            acting: None,
            origin: None,
            evidence: vec![],
        }),
        ..EventActions::default()
    };
    let mut deltas = EventTextDeltas::default();
    // shell + plain 命令：两档建议，cargo test 带 runs_scripts 警示
    let ev = event(
        Content::new("model").with_text(""),
        mk_actions("shell", "cargo test --workspace"),
    );
    let outs = plan(&ev, "run-1", &mut deltas, 128_000, None);
    let sug = outs.iter().find_map(|o| match o.sse.as_ref() {
        Some(SseEvent::ApprovalRequested { suggestions, .. }) => Some(suggestions.clone()),
        _ => None,
    });
    let sug = sug.unwrap_or_else(|| panic!("shell 审批事件应携带 suggestions"));
    assert_eq!(sug.len(), 2, "前 2 词 + 前 1 词两档：{sug:?}");
    assert_eq!(sug[0].tokens, vec!["cargo", "test"]);
    assert_eq!(sug[1].tokens, vec!["cargo"]);
    assert!(sug[0].runs_scripts, "cargo test 是执行类（警示标志）");

    // ask_user：恒空数组
    let mut deltas2 = EventTextDeltas::default();
    let ev2 = event(
        Content::new("model").with_text(""),
        EventActions {
            tool_confirmation: Some(adk_core::ToolConfirmationRequest {
                tool_name: "ask_user".into(),
                function_call_id: Some("call-sug".into()),
                args: serde_json::json!({ "question": "几点开会？" }),
                acting: None,
                origin: None,
                evidence: vec![],
            }),
            ..EventActions::default()
        },
    );
    let outs2 = plan(&ev2, "run-1", &mut deltas2, 128_000, None);
    let sug2 = outs2.iter().find_map(|o| match o.sse.as_ref() {
        Some(SseEvent::ApprovalRequested { suggestions, .. }) => Some(suggestions.clone()),
        _ => None,
    });
    assert!(
        sug2.is_some_and(|s| s.is_empty()),
        "ask_user 审批建议恒空数组"
    );

    // shell + 非 plain 命令（含引号/元字符）：词法失格恒空（不可安全前缀化）
    let mut deltas3 = EventTextDeltas::default();
    let ev3 = event(
        Content::new("model").with_text(""),
        mk_actions("shell", "echo \"hi\" && ls"),
    );
    let outs3 = plan(&ev3, "run-1", &mut deltas3, 128_000, None);
    let sug3 = outs3.iter().find_map(|o| match o.sse.as_ref() {
        Some(SseEvent::ApprovalRequested { suggestions, .. }) => Some(suggestions.clone()),
        _ => None,
    });
    assert!(sug3.is_some_and(|s| s.is_empty()), "非 plain 命令建议恒空");
}
