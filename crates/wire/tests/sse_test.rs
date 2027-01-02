use wire::sse::SseEvent;

/// 事件 type 名定稿清单（设计 §4.1 定稿 13 种 + 协议 v2 增补 goal_updated）。
const ALL_TYPES: [&str; 14] = [
    "run_started",
    "run_finished",
    "run_error",
    "run_interrupted",
    "text_delta",
    "thinking_delta",
    "tool_call_started",
    "tool_call_finished",
    "approval_requested",
    "context_usage",
    "context_compacted",
    "artifact_created",
    "steer_accepted",
    "goal_updated",
];

#[test]
fn all_fourteen_variants_use_snake_case_tag() {
    let samples: Vec<SseEvent> = vec![
        SseEvent::RunStarted { run_id: "r".into() },
        SseEvent::RunFinished { run_id: "r".into() },
        SseEvent::RunError {
            run_id: "r".into(),
            envelope: util::ErrorEnvelope {
                code: 1,
                message: "m".into(),
                detail: None,
                trace_id: "t".into(),
            },
        },
        SseEvent::RunInterrupted {
            run_id: "r".into(),
            reason: "shutdown".into(),
        },
        SseEvent::TextDelta { delta: "a".into() },
        SseEvent::ThinkingDelta { delta: "b".into() },
        SseEvent::ToolCallStarted {
            call_id: "c".into(),
            tool: "read_file".into(),
        },
        SseEvent::ToolCallFinished {
            call_id: "c".into(),
            tool: "read_file".into(),
            is_error: false,
            summary: "ok".into(),
            response: serde_json::json!({ "bytes": 1289 }),
        },
        SseEvent::ApprovalRequested {
            run_id: "r".into(),
            function_call_id: "call-1".into(),
            tool: "shell".into(),
            preview: "rm -rf /tmp/x".into(),
            suggestions: Vec::new(),
        },
        SseEvent::ContextUsage {
            used: 100,
            window: 1000,
            breakdown: Vec::new(),
        },
        SseEvent::ContextCompacted {
            used_before: 950,
            used_after: 300,
        },
        SseEvent::ArtifactCreated {
            object_key: "k".into(),
            digest: "d".into(),
            filename: "k".into(),
            mime: "application/octet-stream".into(),
            size: 1,
            file_id: "f".into(),
            origin: 0,
        },
        SseEvent::SteerAccepted {
            note: "已加入下一轮".into(),
        },
        SseEvent::GoalUpdated {
            goal: goal_fixture("active"),
        },
    ];
    for s in &samples {
        let j = serde_json::to_value(s).unwrap_or_default();
        let tag = j["type"].as_str().unwrap_or_default().to_string();
        assert!(ALL_TYPES.contains(&tag.as_str()), "未知事件 tag: {tag}");
    }
    assert_eq!(samples.len(), 14);
}

/// item 329 UX P-A：ArtifactCreated.origin 加字段（非破坏，不 bump
/// PROTOCOL_VERSION——同枚举 filename/mime/size/file_id 先例同款）。
/// 两形态断言：新服务端事件带 origin（数值直传）；旧服务端事件 JSON 缺席
/// origin → serde default 兜 0（存量行不回填口径，前端全量呈现兜底）。
#[test]
fn artifact_created_origin_additive_field_two_forms() {
    // 有形态：origin 数值直传（数值契约——2=vision 编辑产物、3=workspace 抄送、
    // 4=框架桥；语义常量单源在 attachments::artifact ORIGIN_*，wire 只锁数值面）
    let with_origin = SseEvent::ArtifactCreated {
        object_key: "k".into(),
        digest: "d".into(),
        filename: "a.png".into(),
        mime: "image/png".into(),
        size: 8,
        file_id: "f".into(),
        origin: 3,
    };
    let j = serde_json::to_value(&with_origin).unwrap_or_default();
    assert_eq!(j["type"], "artifact_created");
    assert_eq!(j["origin"], 3, "origin 有形态：数值直传");
    assert_eq!(j["fileId"], "f", "既有 camelCase 面不变");

    // 无形态：旧服务端 JSON 缺 origin → serde default 兜 0（ORIGIN_UNKNOWN）
    let legacy: SseEvent = serde_json::from_value(serde_json::json!({
        "type": "artifact_created",
        "objectKey": "k",
        "digest": "d",
        "filename": "a.png",
        "mime": "image/png",
        "size": 8,
        "fileId": "f",
    }))
    .unwrap_or_else(|e| panic!("无 origin 的旧形态应可反序列化: {e}"));
    match legacy {
        SseEvent::ArtifactCreated { origin, .. } => {
            assert_eq!(origin, 0, "origin 无形态：缺席兜 0（存量不回填口径）");
        }
        other => panic!("应为 ArtifactCreated，实际 {other:?}"),
    }
    // 红线反向断言：加字段非加变体，PROTOCOL_VERSION 锁 v8 不 bump
    assert_eq!(wire::PROTOCOL_VERSION, 8u32, "加字段不 bump 协议版本");
}

/// goal 快照夹具（与 goal_protocol_test 同形态；status 传五态 snake_case 串）。
fn goal_fixture(status: &str) -> wire::dto::GoalSnapshot {
    wire::dto::GoalSnapshot {
        goal_id: "g-1".into(),
        session_id: "s-1".into(),
        objective: "整理仓库目录".into(),
        status: status.into(),
        pause_reason: None,
        token_budget: None,
        tokens_used: 0,
        run_seq: 0,
        consecutive_empty_runs: 0,
        time_used_seconds: 0,
        created_at: "2026-12-06T00:00:00Z".into(),
        updated_at: "2026-12-06T00:00:00Z".into(),
    }
}

#[test]
fn context_usage_serializes_camel_case_fields() {
    let e = SseEvent::ContextUsage {
        used: 950,
        window: 1000,
        breakdown: vec![
            wire::dto::ContextBreakdownItem {
                source: "messages".into(),
                chars: 42_000,
            },
            wire::dto::ContextBreakdownItem {
                source: "system_prompt".into(),
                chars: 6_800,
            },
        ],
    };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert_eq!(j["type"], "context_usage");
    assert_eq!(j["used"], 950);
    assert_eq!(j["window"], 1000);
    // breakdown 条目形状 {source, chars}（前端容量面板分项行数据源）
    assert_eq!(j["breakdown"][0]["source"], "messages");
    assert_eq!(j["breakdown"][0]["chars"], 42_000);
    let back: SseEvent = serde_json::from_value(j).unwrap_or(SseEvent::TextDelta {
        delta: String::new(),
    });
    assert!(matches!(back, SseEvent::ContextUsage { .. }));
}

#[test]
fn context_usage_empty_breakdown_means_unmeasured() {
    // 空 breakdown = 本 run 未测量（测量缺席/失败 fail-open；旧会话回放）——
    // 前端据此只显总量条；序列化恒为数组（无 null 歧义）
    let e = SseEvent::ContextUsage {
        used: 10,
        window: 1000,
        breakdown: Vec::new(),
    };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert!(j["breakdown"].is_array(), "breakdown 恒为数组");
    assert_eq!(j["breakdown"].as_array().map(Vec::len), Some(0));
}

#[test]
fn approval_requested_carries_function_call_id() {
    // 终审 F1：审批寻址统一键 functionCallId（桥登记/事件/REST 回填同键），
    // serde camelCase 字段名定稿（前端以该键寻址 approve，不再以 runId 假寻址）
    let e = SseEvent::ApprovalRequested {
        run_id: "r-1".into(),
        function_call_id: "call_abc".into(),
        tool: "shell".into(),
        preview: "ls".into(),
        suggestions: Vec::new(),
    };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert_eq!(j["type"], "approval_requested");
    assert_eq!(j["runId"], "r-1");
    assert_eq!(j["functionCallId"], "call_abc");
    let back: SseEvent = serde_json::from_value(j).unwrap_or(SseEvent::TextDelta {
        delta: String::new(),
    });
    assert!(matches!(back, SseEvent::ApprovalRequested { .. }));
}

#[test]
fn tool_call_finished_carries_response_payload() {
    // 追加任务（实时态工具卡结构化渲染）：response 原值随事件下发——与落库
    // meta.response 同源；camelCase 字段名（rename_all_fields）序列化形态锁定
    let e = SseEvent::ToolCallFinished {
        call_id: "c-2".into(),
        tool: "write_file".into(),
        is_error: false,
        summary: r#"{"bytes":1289,"diff":"@@ -0,0 +1,38 @@..."}"#.into(),
        response: serde_json::json!({ "bytes": 1289, "diff": "@@ -0,0 +1,38 @@" }),
    };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert_eq!(j["type"], "tool_call_finished");
    assert_eq!(j["response"]["bytes"], 1289);
    assert_eq!(j["response"]["diff"], "@@ -0,0 +1,38 @@");
    let back: SseEvent = serde_json::from_value(j).unwrap_or(SseEvent::TextDelta {
        delta: String::new(),
    });
    assert!(matches!(back, SseEvent::ToolCallFinished { .. }));
}

#[test]
fn run_error_carries_error_envelope() {
    let e = SseEvent::RunError {
        run_id: "r-9".into(),
        envelope: util::ErrorEnvelope {
            code: 6002,
            message: "LLM 上游异常".into(),
            detail: None,
            trace_id: "trace-9".into(),
        },
    };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert_eq!(j["runId"], "r-9");
    assert_eq!(j["envelope"]["code"], 6002);
    assert_eq!(j["envelope"]["traceId"], "trace-9");
}

#[test]
fn export_all_ts_writes_type_files() {
    let dir = std::env::temp_dir().join(format!("ts-export-{}", util_id_for_test()));
    let dir_str = dir.to_str().unwrap_or_default().to_string();
    let count = wire::export::export_all_ts(&dir_str).unwrap_or(0);
    assert!(count >= 20, "导出文件数不足: {count}");
    assert!(dir.join("SessionDto.ts").exists(), "SessionDto.ts 缺失");
    assert!(dir.join("SseEvent.ts").exists(), "SseEvent.ts 缺失");
    assert!(dir.join("Envelope.ts").exists(), "Envelope.ts 缺失");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 测试专用目录名后缀（避免并发测试互踩）。
fn util_id_for_test() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("{}", SEQ.fetch_add(1, Ordering::Relaxed))
}

#[test]
fn protocol_version_is_current() {
    // 断言随协议 bump 同步（v6→v7 组织与权限基座 Task 4.2 组织权限 DTO 组——
    // 历史漏改多次，更名 protocol_version_is_current 防止下次 bump 再漏改函数名）
    assert_eq!(wire::PROTOCOL_VERSION, 8u32);
}

#[test]
fn approval_resolved_serializes_camel_case() {
    // 后端联动批 6：审批/ask 等待项超时终态变体（协议 v5）
    let e = SseEvent::ApprovalResolved {
        function_call_id: "call-1".into(),
        tool: "shell".into(),
        outcome: "timeout".into(),
    };
    let j = serde_json::to_value(&e).unwrap_or_default();
    assert_eq!(j["type"], "approval_resolved");
    assert_eq!(j["functionCallId"], "call-1", "字段 camelCase");
    assert_eq!(j["outcome"], "timeout");
    // 前端消费面：反序列化回读同型
    let back: SseEvent = serde_json::from_value(j).unwrap_or(SseEvent::TextDelta {
        delta: String::new(),
    });
    assert!(
        matches!(back, SseEvent::ApprovalResolved { ref outcome, .. } if outcome == "timeout"),
        "回读同型：{back:?}"
    );
}
