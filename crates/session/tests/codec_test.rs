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

// ---------------------------------------------------------------------------
// item 282 C-3：RowMeta inline_data.data base64 字符串化 + 双读兼容
// ---------------------------------------------------------------------------

fn sample_png_bytes() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0xFF, 0xFE, 0x7F, 0x80, 0x01,
    ]
}

fn image_part_with_bytes(bytes: Vec<u8>) -> Part {
    Part::InlineData {
        mime_type: "image/png".into(),
        data: bytes,
        uri: Some("adk-attachment://file-1".into()),
        annotations: Some(serde_json::json!({
            "fileId": "file-1",
            "mime": "image/png",
            "size": 14
        })),
    }
}

fn screenshot_response_part(bytes: Vec<u8>) -> Part {
    Part::FunctionResponse {
        function_response: adk_core::FunctionResponseData {
            name: "screenshot".into(),
            response: serde_json::json!({"ok": true, "width": 1, "height": 1}),
            inline_data: vec![adk_core::InlineDataPart {
                mime_type: "image/png".into(),
                data: bytes,
                uri: None,
                annotations: None,
            }],
            file_data: vec![adk_core::FileDataPart {
                mime_type: "application/pdf".into(),
                file_uri: "gs://bucket/report.pdf".into(),
                annotations: None,
            }],
        },
        id: Some("call-shot-1".into()),
        annotations: None,
    }
}

fn event_with_parts(role: &str, parts: Vec<Part>) -> Event {
    let mut ev = text_event("sid:1", role, "");
    ev.llm_response.content = Some(Content {
        role: role.into(),
        parts,
    });
    ev
}

fn row_event(meta: serde_json::Value) -> transcript::SessionEventRecord {
    row_of(Some(meta), None)
}

/// 写路径（用户上传附件面）：InlineData.data（含 `uri=adk-attachment://` + fileId 注锚）
/// 落库为 base64 字符串（非数字数组）；读回字节/元数据等价，用户消息回放同源重建。
#[test]
fn user_attachment_inline_data_roundtrip_base64_restores_history() {
    let bytes = sample_png_bytes();
    let part = image_part_with_bytes(bytes.clone());
    let ev = event_with_parts("user", vec![part.clone()]);
    let row = codec::event_to_row(&ev, "");
    assert_eq!(row.kind, transcript::EventKind::MESSAGE);
    assert_eq!(row.role, Some(transcript::EventRole::USER));
    let meta = row.meta.clone().unwrap_or_else(|| panic!("meta 应存在"));
    let part_json = meta
        .get("parts")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .unwrap_or_else(|| panic!("meta.parts[0] 应存在"));
    let data = part_json
        .get("data")
        .unwrap_or_else(|| panic!("data 应存在"));
    assert!(
        data.is_string(),
        "新行 inline_data.data 必须是 base64 字符串，实际：{data}"
    );
    assert_eq!(
        data.as_str(),
        Some("iVBORw0KGgoA//5/gAE="),
        "标准 base64（带 padding）锁定：前 4 字节 iVBORw== 形态"
    );
    assert_eq!(
        data.as_str().map(str::len),
        Some(20),
        "base64 长度 = 4*ceil(14/3)"
    );
    // 其余字段保持 adk-core 原键形
    assert_eq!(
        part_json.get("mime_type").and_then(|v| v.as_str()),
        Some("image/png")
    );
    assert_eq!(
        part_json.get("uri").and_then(|v| v.as_str()),
        Some("adk-attachment://file-1")
    );
    assert_eq!(
        part_json
            .get("annotations")
            .and_then(|a| a.get("fileId"))
            .and_then(|v| v.as_str()),
        Some("file-1")
    );

    let back = codec::row_to_event(&row_event(meta))
        .unwrap_or_else(|e| panic!("row_to_event 失败: {e}"))
        .unwrap_or_else(|| panic!("codec 行必须还原为事件"));
    let content = back
        .llm_response
        .content
        .as_ref()
        .unwrap_or_else(|| panic!("content 应存在"));
    assert_eq!(
        content.role, "user",
        "用户消息回放同源重建（role=user，用户附件 InlineData 经 row_to_event 历史等价）"
    );
    assert_eq!(
        content.parts,
        vec![part],
        "用户附件 InlineData 读回与原值逐字段等价（字节/uri/annotations.fileId/size）"
    );
}

/// 写路径：FunctionResponse.inline_data[].data 同样 base64 字符串化；file_data 等原样保留。
#[test]
fn function_response_inline_data_roundtrip_base64() {
    let bytes = sample_png_bytes();
    let part = screenshot_response_part(bytes);
    let ev = event_with_parts("function", vec![part.clone()]);
    let row = codec::event_to_row(&ev, "");
    assert_eq!(row.kind, transcript::EventKind::TOOL_RESULT);
    let meta = row.meta.clone().unwrap_or_else(|| panic!("meta 应存在"));
    let fr = meta
        .get("parts")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|p| p.get("functionResponse"))
        .unwrap_or_else(|| panic!("functionResponse 键应存在（camelCase）"));
    let data = fr
        .get("inline_data")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|d| d.get("data"))
        .unwrap_or_else(|| panic!("inline_data[0].data 应存在"));
    assert!(
        data.is_string(),
        "functionResponse.inline_data.data 必须是 base64 字符串，实际：{data}"
    );
    assert_eq!(data.as_str(), Some("iVBORw0KGgoA//5/gAE="));
    assert_eq!(
        fr.get("inline_data")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|d| d.get("mime_type"))
            .and_then(|v| v.as_str()),
        Some("image/png")
    );
    assert!(
        fr.get("file_data").and_then(|v| v.as_array()).is_some(),
        "file_data 原样保留"
    );
    assert_eq!(
        fr.get("response").and_then(|r| r.get("ok")),
        Some(&serde_json::json!(true)),
        "轻量 response 原样保留"
    );

    let mut r = row_event(meta);
    r.kind = row.kind;
    r.role = row.role;
    let back = codec::row_to_event(&r)
        .unwrap_or_else(|e| panic!("row_to_event 失败: {e}"))
        .unwrap_or_else(|| panic!("codec 行必须还原为事件"));
    let parts = back
        .llm_response
        .content
        .as_ref()
        .map(|c| c.parts.clone())
        .unwrap_or_default();
    assert_eq!(parts, vec![part], "FunctionResponse 读回与原值等价");
}

/// 双读兼容：同一事件的新行 base64 与存量行 number[] 经 row_to_event 还原结果完全等价。
#[test]
fn row_to_event_dual_reads_legacy_number_array_and_base64() {
    let image = image_part_with_bytes(sample_png_bytes());
    let response = screenshot_response_part(sample_png_bytes());
    let original_parts = vec![image.clone(), response.clone()];
    let ev = event_with_parts("model", original_parts.clone());

    // 新行（base64）：event_to_row 写路径产物
    let row = codec::event_to_row(&ev, "");
    let new_meta = row.meta.clone().unwrap_or_else(|| panic!("meta 应存在"));

    // 存量行（number[]）：复刻旧序列化形态——把两处 data 换回 u8 数字数组
    let to_number_array = |bytes: &[u8]| -> serde_json::Value {
        serde_json::Value::Array(bytes.iter().map(|b| serde_json::Value::from(*b)).collect())
    };
    let mut legacy_meta = new_meta.clone();
    let parts = legacy_meta
        .get_mut("parts")
        .and_then(|v| v.as_array_mut())
        .unwrap_or_else(|| panic!("parts 应为数组"));
    assert_eq!(parts.len(), 2);
    assert!(
        parts[0]
            .get("data")
            .is_some_and(serde_json::Value::is_string)
    );
    *parts[0]
        .get_mut("data")
        .unwrap_or_else(|| panic!("data 应存在")) = to_number_array(&sample_png_bytes());
    *parts[1]
        .get_mut("functionResponse")
        .and_then(|fr| fr.get_mut("inline_data"))
        .and_then(|v| v.as_array_mut())
        .and_then(|a| a.first_mut())
        .and_then(|d| d.get_mut("data"))
        .unwrap_or_else(|| panic!("inline_data[0].data 应存在")) =
        to_number_array(&sample_png_bytes());
    assert!(
        legacy_meta["parts"][0]["data"].is_array(),
        "对照组：存量形态 data 是数字数组"
    );

    let back_new = codec::row_to_event(&row_event(new_meta.clone()))
        .unwrap_or_else(|e| panic!("新行 row_to_event 失败: {e}"))
        .unwrap_or_else(|| panic!("新行必须还原"));
    let back_legacy = codec::row_to_event(&row_event(legacy_meta))
        .unwrap_or_else(|e| panic!("存量行 row_to_event 失败: {e}"))
        .unwrap_or_else(|| panic!("存量行必须还原"));
    assert_eq!(
        back_new.llm_response.content, back_legacy.llm_response.content,
        "新旧两种 data 形态 row_to_event 还原同源等价"
    );
    assert_eq!(
        back_new
            .llm_response
            .content
            .as_ref()
            .map(|c| c.parts.clone())
            .unwrap_or_default(),
        original_parts,
        "还原 parts 与原始 Event 逐字段等价"
    );
}

/// 体积收益锁：同一图片字节，base64 形态落库 parts JSON ≤ ~1.33× 原始字节，
/// 数字数组形态 ≥ 3× 原始字节，相对数字数组省 ≥ 2.5×（实测口径 ~2.7×）。
#[test]
fn inline_data_base64_saves_volume_vs_number_array() {
    // 64 KiB 典型二进制分布（0..=255 循环，PNG 压缩流近似均匀字节）
    let raw: Vec<u8> = (0..=255u8).cycle().take(64 * 1024).collect();
    let part = Part::InlineData {
        mime_type: "image/png".into(),
        data: raw.clone(),
        uri: None,
        annotations: None,
    };
    let ev = event_with_parts("user", vec![part.clone()]);
    let row = codec::event_to_row(&ev, "");
    let meta = row.meta.clone().unwrap_or_else(|| panic!("meta 应存在"));

    let new_parts_json = serde_json::to_string(&meta["parts"]).unwrap_or_else(|e| panic!("{e}"));
    // 对照：adk-core Part 默认 serde = 数字数组（旧落库形态）
    let legacy_parts_json = serde_json::to_string(&vec![part]).unwrap_or_else(|e| panic!("{e}"));

    let data_str = meta["parts"][0]
        .get("data")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("data 应为字符串"));
    let expected_b64_len = raw.len().div_ceil(3) * 4;
    assert_eq!(
        data_str.len(),
        expected_b64_len,
        "base64 长度 = 4*ceil(n/3)"
    );
    let b64_json_bytes = expected_b64_len + 2; // JSON 引号
    let raw_len = raw.len() as f64;
    assert!(
        new_parts_json.len() <= raw_len as usize * 4 / 3 + 96,
        "base64 parts JSON 应 ≈1.33× 原始字节（实测 {} vs raw {raw_len}）",
        new_parts_json.len()
    );
    assert!(
        legacy_parts_json.len() >= raw.len() * 3,
        "数字数组 parts JSON 应 ≥3× 原始字节（实测 {}）",
        legacy_parts_json.len()
    );
    assert!(
        b64_json_bytes * 2 < legacy_parts_json.len(),
        "仅 data 字段的 base64 亦应 < 旧形态一半（{b64_json_bytes} vs {}）",
        legacy_parts_json.len()
    );
    let savings = legacy_parts_json.len() as f64 / new_parts_json.len() as f64;
    assert!(
        savings >= 2.5,
        "相对数字数组应省 ≥2.5×（实测 {savings:.3}×）"
    );
    // 整行 meta 也必须是 base64 形态（序列化面全覆盖，非仅 parts 局部）
    assert!(
        !serde_json::to_string(&meta)
            .unwrap_or_else(|e| panic!("{e}"))
            .contains("\"data\":[")
    );
}

/// 原始 meta.parts JSON 消费方（subagent fork）双读：base64 与数字数组均能还原 Part，
/// 畸形元素跳过不阻断同数组其它元素。
#[test]
fn parts_from_meta_json_dual_reads_base64_and_number_array() {
    let image = image_part_with_bytes(sample_png_bytes());
    let response = screenshot_response_part(sample_png_bytes());
    let ev = event_with_parts("model", vec![image.clone(), response.clone()]);
    let new_meta = codec::event_to_row(&ev, "")
        .meta
        .unwrap_or_else(|| panic!("meta 应存在"));
    let new_parts = new_meta
        .get("parts")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("parts 应存在"));
    assert_eq!(
        codec::parts_from_meta_json(&serde_json::Value::Array(new_parts.clone())),
        vec![image.clone(), response.clone()],
        "新行 base64 形态可解析（fork 尾部配对判定不退化）"
    );

    // 存量数字数组形态
    let mut legacy = new_parts.clone();
    let bytes_value = |b: &[u8]| {
        serde_json::Value::Array(b.iter().map(|x| serde_json::Value::from(*x)).collect())
    };
    *legacy[0]
        .get_mut("data")
        .unwrap_or_else(|| panic!("data 应存在")) = bytes_value(&sample_png_bytes());
    *legacy[1]
        .get_mut("functionResponse")
        .and_then(|fr| fr.get_mut("inline_data"))
        .and_then(|v| v.as_array_mut())
        .and_then(|a| a.first_mut())
        .and_then(|d| d.get_mut("data"))
        .unwrap_or_else(|| panic!("inline_data[0].data 应存在")) = bytes_value(&sample_png_bytes());
    assert_eq!(
        codec::parts_from_meta_json(&serde_json::Value::Array(legacy)),
        vec![image, response],
        "存量数字数组形态同样可解析"
    );

    // 畸形元素跳过、合法 sibling 保留
    let mixed = serde_json::json!([
        {"bogus": 1},
        serde_json::to_value(image_part_with_bytes(vec![1, 2, 3]))
            .unwrap_or_else(|e| panic!("{e}"))
    ]);
    let got = codec::parts_from_meta_json(&mixed);
    assert_eq!(got.len(), 1, "畸形元素被跳过");
    assert!(matches!(
        got.first(),
        Some(Part::InlineData { data, .. }) if data == &vec![1, 2, 3]
    ));
}

/// 损坏的 base64 不 panic：RowMeta 解析失败按业务行跳过（与畸形 meta 同口径）。
#[test]
fn corrupt_base64_inline_data_is_skipped_on_read() {
    let mut meta = serde_json::to_value(&codec::RowMeta {
        id: "sid:1".into(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv-1".into(),
        branch: String::new(),
        author: "user".into(),
        actions: EventActions::default(),
        parts: vec![],
        usage: None,
        finish_reason: None,
        partial: false,
        turn_complete: true,
        llm_request: None,
        long_running_tool_ids: vec![],
        provider_metadata: Default::default(),
    })
    .unwrap_or_else(|e| panic!("{e}"));
    *meta
        .get_mut("parts")
        .unwrap_or_else(|| panic!("parts 应存在")) = serde_json::json!([{
        "mime_type": "image/png",
        "data": "!!!not-base64!!!"
    }]);
    let res = codec::row_to_event(&row_event(meta));
    assert!(
        matches!(res, Ok(None)),
        "损坏 base64 解析失败按非 RowMeta 行跳过，不 panic、不阻断历史投影"
    );
}
