//! adk Event ↔ session_events 行的序列化映射（设计 §2.2 落库形态、§4.1 SSE↔kind 表）。
//!
//! 约定：`Event.id = "{session_id}:{ordinal}"`（ordinal 寻址稳定合成，rewind 按 id 解析）。
//! 正文进 `text`（>64KB 由 transcript 外置），其余元数据进 `meta`（JSON）。
use adk_core::{Content, Event, EventActions, FinishReason, LlmResponse, Part, UsageMetadata};
use serde::{Deserialize, Serialize};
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
    /// 非文本 part（Thinking/InlineData/FunctionCall/FunctionResponse…）随行保存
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
