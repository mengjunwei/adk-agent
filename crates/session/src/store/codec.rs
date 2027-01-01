//! adk Event ↔ session_events 行的序列化映射（设计 §2.2 落库形态、§4.1 SSE↔kind 表）。
//!
//! 约定：`Event.id = "{session_id}:{ordinal}"`（ordinal 寻址稳定合成，rewind 按 id 解析）。
//! 正文进 `text`（>64KB 由 transcript 外置），其余元数据进 `meta`（JSON）。
use adk_core::{Content, Event, EventActions, FinishReason, LlmResponse, Part, UsageMetadata};
use base64::Engine as _;
use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use transcript::{EventKind, EventRole, NewSessionEvent};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 合成 event_id。
pub fn event_id(session_id: Uuid, ordinal: i64) -> String {
    format!("{session_id}:{ordinal}")
}

/// 解析 event_id → (session_id, ordinal)。
pub fn parse_event_id(id: &str) -> AppResult<(Uuid, i64)> {
    let (s, o) = id
        .rsplit_once(':')
        .ok_or_else(|| AppError::Invalid(format!("非法 event_id：{id}")))?;
    let sid = Uuid::parse_str(s).map_err(|_| AppError::Invalid("event_id 会话段非法".into()))?;
    let ord: i64 = o
        .parse()
        .map_err(|_| AppError::Invalid("event_id 序号段非法".into()))?;
    Ok((sid, ord))
}

/// 落库元数据（除正文外的完整 Event 信息）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowMeta {
    pub id: String,
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub invocation_id: String,
    pub branch: String,
    pub author: String,
    pub actions: EventActions,
    /// 非文本 part（Thinking/InlineData/FunctionCall/FunctionResponse…）随行保存。
    ///
    /// `inline_data.data` 落库形态（item 282 C-3）：写路径把 `Part::InlineData.data`
    /// 与 `FunctionResponse.inline_data[].data` 编为标准 base64（带 padding）字符串，
    /// 取代 adk-core `Vec<u8>` 默认的 JSON 数字数组（实测 3.63× → 1.33×，约省 2.7×）；
    /// 读路径双读兼容——存量行的数字数组与新行的 base64 字符串同源还原为同一 `Part`。
    #[serde(
        serialize_with = "serialize_parts",
        deserialize_with = "deserialize_parts"
    )]
    pub parts: Vec<Part>,
    pub usage: Option<UsageMetadata>,
    /// finish_reason 以 serde JSON 存取（镜像 adk-core FinishReason derive
    /// Serialize/Deserialize）；早期版本曾存 Debug 字符串——unit variant 的 Debug 输出
    /// 恰与 serde 名一致，存量数据读回无缝兼容。
    pub finish_reason: Option<serde_json::Value>,
    pub partial: bool,
    pub turn_complete: bool,
    pub llm_request: Option<String>,
    pub long_running_tool_ids: Vec<String>,
    pub provider_metadata: std::collections::HashMap<String, String>,
}

/// `inline_data` 落库体积治理（item 282 C-3）——`inline_data.data` 的 base64 编解码面。
///
/// 背景：`RowMeta` 整列落 `session_events.meta`（内联 JSON，仅 `text` >64KB 外置），
/// adk-core `Part::InlineData.data: Vec<u8>` / `InlineDataPart.data: Vec<u8>` 默认 serde
/// 为 JSON 数字数组，实测膨胀 3.11×–3.76×（均值 3.63×）；编为 base64 仅 1.33×。
///
/// 写路径（`serialize_parts`）：逐 part 精确构造 JSON——只改写 InlineData 形态的
/// `data` 字段（顶层 `{mime_type,data,…}` 与 `functionResponse.inline_data[].data`），
/// 其余 part 走 adk-core 原 serde（FunctionCall.args 等任意 JSON 不误伤）。
/// 读路径（`deserialize_parts`）：把 base64 字符串解回 u8 数字数组后交 adk-core
/// untagged `Part` 反序列化；存量数字数组原样通过（双读兼容，存量行不回溯）。
///
/// 协议边界：纯内部存储面（`meta` 列），wire DTO / SSE / PROTOCOL_VERSION 零改动；
/// 不删 `inline_data`（多轮视觉历史 / resume / fork 需重建模型上下文）。
const INLINE_DATA_B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// 单条 inline_data 的落库 JSON（与 adk-core `InlineData`/`InlineDataPart` serde 形态
/// 同键：`mime_type`/`data`/`uri`?/`annotations`?，仅 `data` 为 base64 字符串）。
fn inline_data_to_json(
    mime_type: &str,
    data: &[u8],
    uri: Option<&str>,
    annotations: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut obj = serde_json::Map::with_capacity(4);
    obj.insert(
        "mime_type".to_string(),
        serde_json::Value::String(mime_type.to_string()),
    );
    obj.insert(
        "data".to_string(),
        serde_json::Value::String(INLINE_DATA_B64.encode(data)),
    );
    if let Some(uri) = uri {
        obj.insert(
            "uri".to_string(),
            serde_json::Value::String(uri.to_string()),
        );
    }
    if let Some(annotations) = annotations {
        obj.insert("annotations".to_string(), annotations.clone());
    }
    serde_json::Value::Object(obj)
}

/// 单个 `Part` → 落库 JSON（InlineData/FunctionResponse 的 inline 字节 base64 字符串化，
/// 其余 part 原样 serde）。键形与 adk-core `Part` serde 权威形态一一对应
/// （`Part::FunctionResponse` 带 `rename_all = "camelCase"` → `functionResponse` 键；
/// `FunctionResponseData`/`InlineDataPart` 无 rename → snake_case 键）。
fn part_to_meta_json(part: &Part) -> serde_json::Result<serde_json::Value> {
    match part {
        Part::InlineData {
            mime_type,
            data,
            uri,
            annotations,
        } => Ok(inline_data_to_json(
            mime_type,
            data,
            uri.as_deref(),
            annotations.as_ref(),
        )),
        Part::FunctionResponse {
            function_response,
            id,
            annotations,
        } => {
            let mut fr = serde_json::Map::with_capacity(4);
            fr.insert(
                "name".to_string(),
                serde_json::Value::String(function_response.name.clone()),
            );
            fr.insert("response".to_string(), function_response.response.clone());
            if !function_response.inline_data.is_empty() {
                let items = function_response
                    .inline_data
                    .iter()
                    .map(|d| {
                        inline_data_to_json(
                            &d.mime_type,
                            &d.data,
                            d.uri.as_deref(),
                            d.annotations.as_ref(),
                        )
                    })
                    .collect();
                fr.insert("inline_data".to_string(), serde_json::Value::Array(items));
            }
            if !function_response.file_data.is_empty() {
                fr.insert(
                    "file_data".to_string(),
                    serde_json::to_value(&function_response.file_data)?,
                );
            }
            let mut obj = serde_json::Map::with_capacity(3);
            obj.insert(
                "functionResponse".to_string(),
                serde_json::Value::Object(fr),
            );
            if let Some(id) = id {
                obj.insert("id".to_string(), serde_json::Value::String(id.clone()));
            }
            if let Some(annotations) = annotations {
                obj.insert("annotations".to_string(), annotations.clone());
            }
            Ok(serde_json::Value::Object(obj))
        }
        other => serde_json::to_value(other),
    }
}

/// `RowMeta.parts` 写路径序列化（`#[serde(serialize_with)]`）。
fn serialize_parts<S: Serializer>(parts: &[Part], serializer: S) -> Result<S::Ok, S::Error> {
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        out.push(part_to_meta_json(part).map_err(S::Error::custom)?);
    }
    serde_json::Value::Array(out).serialize(serializer)
}

/// 把单条 part 的落库 JSON 归一化为 adk-core `Part` 反序列化可吃的数字数组形态：
/// 新行 base64 字符串 → 解码回 u8 数字数组；存量行数字数组/其它形态原样留给 serde 校验。
fn normalize_part_json(part: &mut serde_json::Value) -> Result<(), String> {
    let Some(obj) = part.as_object_mut() else {
        return Ok(());
    };
    // Part::InlineData（untagged 顶层形态）：{mime_type, data, uri?, annotations?}
    if obj.contains_key("mime_type")
        && let Some(data) = obj.get_mut("data")
    {
        decode_inline_data_field(data)?;
    }
    // Part::FunctionResponse（camelCase）：functionResponse.inline_data[].data
    if let Some(items) = obj
        .get_mut("functionResponse")
        .and_then(|v| v.as_object_mut())
        .and_then(|fr| fr.get_mut("inline_data"))
        .and_then(|v| v.as_array_mut())
    {
        for item in items {
            if let Some(data) = item.as_object_mut().and_then(|o| o.get_mut("data")) {
                decode_inline_data_field(data)?;
            }
        }
    }
    Ok(())
}

/// `data` 字段：字符串按 base64 解码回 u8 数字数组；非字符串（存量数字数组等）不动。
fn decode_inline_data_field(data: &mut serde_json::Value) -> Result<(), String> {
    let serde_json::Value::String(encoded) = data else {
        return Ok(());
    };
    let bytes = INLINE_DATA_B64
        .decode(encoded.as_str())
        .map_err(|e| format!("inline_data.data base64 解码失败: {e}"))?;
    *data = serde_json::Value::Array(bytes.into_iter().map(serde_json::Value::from).collect());
    Ok(())
}

/// `RowMeta.parts` 读路径反序列化（`#[serde(deserialize_with)]`）：双读兼容。
fn deserialize_parts<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Part>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(items) = value else {
        return Err(D::Error::custom("RowMeta.parts 不是数组"));
    };
    let mut normalized = Vec::with_capacity(items.len());
    for mut item in items {
        normalize_part_json(&mut item).map_err(D::Error::custom)?;
        normalized.push(item);
    }
    serde_json::from_value(serde_json::Value::Array(normalized)).map_err(D::Error::custom)
}

/// 原始 `meta["parts"]` JSON → `Part` 列表（双读兼容：存量数字数组与新行 base64 字符串
/// 同源等价）；畸形元素跳过（不阻断整条）。绕过 `RowMeta` 结构体、直读 `meta.parts`
/// JSON 的消费方（如 subagent fork 的未闭合尾部配对判定）必须经本函数，不得直接
/// `serde_json::from_value::<Part>`——否则新行 base64 形态解析失败会被误判为缺应答。
pub fn parts_from_meta_json(parts: &serde_json::Value) -> Vec<Part> {
    parts
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let mut v = item.clone();
                    normalize_part_json(&mut v).ok()?;
                    serde_json::from_value::<Part>(v).ok()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 事件种类判定（§4.1 映射表；run 生命周期事件由 agent 层显式构造，不经本函数）。
pub fn kind_of(ev: &Event) -> i16 {
    if ev.actions.tool_confirmation.is_some() {
        return EventKind::APPROVAL_REQUESTED;
    }
    if ev.actions.compaction.is_some() {
        return EventKind::COMPACTED;
    }
    if ev.actions.steering.is_some() {
        return EventKind::STEER;
    }
    if !ev.tool_results().is_empty() {
        return EventKind::TOOL_RESULT;
    }
    if !ev.tool_calls().is_empty() {
        return EventKind::TOOL_CALL;
    }
    let parts = ev
        .llm_response
        .content
        .as_ref()
        .map(|c| c.parts.as_slice())
        .unwrap_or(&[]);
    if parts.iter().any(|p| matches!(p, Part::Thinking { .. })) {
        return EventKind::THINKING;
    }
    if parts.is_empty() && ev.llm_response.usage_metadata.is_some() {
        return EventKind::USAGE;
    }
    EventKind::MESSAGE
}

/// 角色映射（content.role / 事件种类 → EventRole）。
///
/// 工具结果事件宿主 Content 在框架里常带 `"function"`（或被标 `"model"`）：必须映射为
/// `EventRole::TOOL` 而非 ASSISTANT，否则读侧还原成 `role:"model"` 后 convert 层
/// （只从 user/function/tool 提取 FunctionResponse）会丢弃工具结果并产出空 assistant 壳。
pub fn role_of(ev: &Event) -> Option<i16> {
    let kind = kind_of(ev);
    let has_fr = ev.llm_response.content.as_ref().is_some_and(|c| {
        c.parts
            .iter()
            .any(|p| matches!(p, Part::FunctionResponse { .. }))
    });
    if kind == EventKind::TOOL_RESULT || has_fr {
        return Some(EventRole::TOOL);
    }
    let role = ev
        .llm_response
        .content
        .as_ref()
        .map(|c| c.role.as_str())
        .unwrap_or(match kind {
            EventKind::TOOL_RESULT => "tool",
            EventKind::RUN_STARTED
            | EventKind::RUN_FINISHED
            | EventKind::RUN_ERROR
            | EventKind::RUN_INTERRUPTED
            | EventKind::USAGE
            | EventKind::COMPACTED => "system",
            _ => "model",
        });
    Some(match role {
        "user" => EventRole::USER,
        "tool" | "function" => EventRole::TOOL,
        "system" => EventRole::SYSTEM,
        _ => EventRole::ASSISTANT,
    })
}

/// Event → 写入 DTO（正文拼接进 text，其余进 meta）。
pub fn event_to_row(ev: &Event, agent_path: &str) -> NewSessionEvent {
    let mut text_parts: Vec<String> = Vec::new();
    let mut other_parts: Vec<Part> = Vec::new();
    if let Some(c) = &ev.llm_response.content {
        for p in &c.parts {
            match p {
                Part::Text { text } => text_parts.push(text.clone()),
                other => other_parts.push(other.clone()),
            }
        }
    }
    let meta = RowMeta {
        id: ev.id.clone(),
        timestamp: ev.timestamp,
        invocation_id: ev.invocation_id.clone(),
        branch: ev.branch.clone(),
        author: ev.author.clone(),
        actions: ev.actions.clone(),
        parts: other_parts,
        usage: ev.llm_response.usage_metadata.clone(),
        finish_reason: ev
            .llm_response
            .finish_reason
            .and_then(|f| serde_json::to_value(f).ok()),
        partial: ev.llm_response.partial,
        turn_complete: ev.llm_response.turn_complete,
        llm_request: ev.llm_request.clone(),
        long_running_tool_ids: ev.long_running_tool_ids.clone(),
        provider_metadata: ev.provider_metadata.clone(),
    };
    let text = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join("\n"))
    };
    NewSessionEvent {
        kind: kind_of(ev),
        role: role_of(ev),
        agent_path: agent_path.to_string(),
        text,
        content_ref: None,
        content_digest: None,
        meta: serde_json::to_value(&meta).ok(),
        input_tokens: ev
            .llm_response
            .usage_metadata
            .as_ref()
            .map(|u| u.prompt_token_count),
        output_tokens: ev
            .llm_response
            .usage_metadata
            .as_ref()
            .map(|u| u.candidates_token_count),
    }
}

/// 读出行 → Event（正文 + meta.parts 重组 Content）。
///
/// meta 非本 crate RowMeta 形态的行（agent 翻译层的业务行：run 生命周期/审批/用量/
/// MESSAGE 副本等）返回 `Ok(None)`，由调用方跳过——历史投影（SessionService::load/
/// get 的事件重建）只由 Runner codec 行负责，业务行与 codec 行并存时若把业务行
/// 还原为 author="" 的事件，会被 Runner 的历史投影当 other-agent 上下文（"[​] said:"
/// 包装）回灌 LLM 请求并累积垃圾（审查 C1）。业务行供 UI/审计消费，走
/// `transcript::TranscriptStore::read` 直读行，不经过本函数，行为不受影响。
pub fn row_to_event(row: &transcript::SessionEvent) -> AppResult<Option<Event>> {
    let meta: RowMeta = match &row.meta {
        Some(v) => match serde_json::from_value(v.clone()) {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!(
                    session_id = %row.session_id,
                    ordinal = row.ordinal,
                    error = %e,
                    "业务行 meta 非 RowMeta 形态，历史重建跳过该行"
                );
                return Ok(None);
            }
        },
        // 无 meta 的行只能是业务行（codec 写路径恒带 RowMeta meta）
        None => return Ok(None),
    };
    // 宿主 Content.role 对齐框架工具结果约定 `"function"`（openai/anthropic/deepseek/gemini
    // 等 convert 均识别）；携带 FunctionResponse 的历史存量行（含旧版误落 ASSISTANT 的
    // TOOL_RESULT 行）一并纠偏，防止跨轮次历史重建残留孤儿 tool_calls。
    let has_fr = meta
        .parts
        .iter()
        .any(|p| matches!(p, Part::FunctionResponse { .. }));
    let role = if row.kind == EventKind::TOOL_RESULT || has_fr {
        "function"
    } else {
        match row.role {
            Some(EventRole::USER) => "user",
            Some(EventRole::TOOL) => "function",
            Some(EventRole::SYSTEM) => "system",
            _ => "model",
        }
    };
    let mut parts = Vec::new();
    if let Some(t) = &row.text {
        parts.push(Part::Text { text: t.clone() });
    }
    parts.extend(meta.parts.iter().cloned());
    let content = Content {
        role: role.to_string(),
        parts,
    };
    let mut resp = LlmResponse::new(content);
    resp.usage_metadata = meta.usage;
    resp.partial = meta.partial;
    resp.turn_complete = meta.turn_complete;
    // finish_reason 往返恢复；未知名由 adk-core 反序列化回退 Other，解析失败（畸形数据）
    // debug 记录后按 None 处理，不阻断整条事件回放
    if let Some(v) = &meta.finish_reason {
        match serde_json::from_value::<FinishReason>(v.clone()) {
            Ok(f) => resp.finish_reason = Some(f),
            Err(e) => tracing::debug!("finish_reason 反序列化失败，按 None 处理：{e}"),
        }
    }
    Ok(Some(Event {
        // 权威 id 恒为 "{session_id}:{ordinal}" 合成（rewind 寻址契约），meta.id 仅存档
        id: event_id(row.session_id, row.ordinal),
        timestamp: meta.timestamp,
        invocation_id: meta.invocation_id,
        branch: meta.branch,
        author: meta.author,
        llm_response: resp,
        actions: meta.actions,
        long_running_tool_ids: meta.long_running_tool_ids,
        llm_request: meta.llm_request,
        provider_metadata: meta.provider_metadata,
    }))
}
