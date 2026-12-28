//! Event → wire::SseEvent + transcript 行的翻译（§4.1 映射表）。
//!
//! 增量语义：`EventTextDeltas::push(&event) -> Cow<Event>`（adk-core 3.0.0 event_stream.rs）
//! ——partial 事件的 parts 即增量，终态事件返回"仅新增后缀"的副本；此前无 partial 前置
//! （非流式模型）时终态原样返回全文。终态文本落库存**原始全文**（会话历史完整性），
//! SSE 侧把 push 换算出的 effective 非空部分**补发** TextDelta/ThinkingDelta（后缀或
//! 全文）——"终态不重发"的前提（增量已发过全文）对非流式模型不成立（审查 I1）。
use std::sync::OnceLock;

use adk_core::{Event, EventTextDeltas};
use base64::Engine as _;
use transcript::{EventKind, EventRole, NewSessionEvent};
use util::ErrorEnvelope;
use wire::SseEvent;

/// 审批预览治理器（翻译层专用 500 字窗；静态复用免逐事件重建，审查 M10）。
fn preview_governor() -> &'static tools::OutputGovernor {
    static GOVERNOR: OnceLock<tools::OutputGovernor> = OnceLock::new();
    GOVERNOR.get_or_init(|| tools::OutputGovernor::new(500, util::redact::Redactor::new()))
}

/// 一条翻译产出：可选 SSE 事件 + 可选落库行（partial 只产 SSE、终态正文只产行）。
pub struct Outbound {
    /// None = 本次产出仅落库、无 SSE 下发（终态全文不重发）。
    pub sse: Option<SseEvent>,
    /// None = partial 增量不落库。
    pub row: Option<NewSessionEvent>,
}

/// run 生命周期行（agent 层显式产生，不经 Event 翻译）。
pub fn row_lifecycle(kind: i16, run_id: &str, text: Option<String>) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role: Some(EventRole::SYSTEM),
        agent_path: String::new(),
        text,
        content_ref: None,
        content_digest: None,
        meta: Some(serde_json::json!({ "runId": run_id })),
        input_tokens: None,
        output_tokens: None,
    }
}

/// 错误事件（统一走 llm::adk_error_envelope 唯一映射出口）。
pub fn sse_of_error(err: &adk_core::AdkError, run_id: &str, trace_id: &str) -> SseEvent {
    let envelope: ErrorEnvelope = llm::adk_error_envelope(err, trace_id);
    SseEvent::RunError {
        run_id: run_id.to_string(),
        envelope,
    }
}

/// 单事件翻译：返回零或多条 SSE + 落库行。
///
/// `breakdown`：容量面板七桶分解（run 前请求前测量，整个 run 恒定快照——
/// 逐帧随 context_usage 重复携带同一快照，前端幂等覆盖；None = 未测量形态，
/// 事件只带空数组）。展示数据不落库（USAGE 行 meta 仍只有 token 三分项）。
pub fn plan(
    event: &Event,
    run_id: &str,
    deltas: &mut EventTextDeltas,
    window: u64,
    breakdown: Option<&[wire::dto::ContextBreakdownItem]>,
) -> Vec<Outbound> {
    let mut out = Vec::new();
    let is_partial = event.llm_response.partial;

    // ① 文本/思考（partial 走增量 SSE；终态落库原始全文 + 补发 effective 增量 SSE）。
    // 仅处理模型输出：user 事件（steering 注入的 user turn）文本经 Runner codec 行
    // 持久化，混入此处会以 TextDelta 下发并落 MESSAGE 行（role=ASSISTANT）污染正文流
    // push 同时维护适配器状态（终态"替换式"文本的后缀剥离仍由其负责）
    let pushed = deltas.push(event);
    let effective: &Event = &pushed;
    let is_model_output = event.author != "user";
    // 停靠占位事件文本抑制（真机 UI 测试实证）：tool_confirmation 事件的 text 是
    // 框架生成的停靠占位句（"Tool confirmation required..."——goal worker 同款
    // 前缀过滤的结构化形态），经 TextDelta/MESSAGE 行下发会以助手消息气泡呈现
    // （审批卡下方出现占位句）。审批卡面已由 SSE approval_requested 帧承担——
    // 该事件文本整体抑制（delta 不发、正文行不落）
    let is_hold_placeholder = event.actions.tool_confirmation.is_some();
    let mut text_chunks: Vec<String> = Vec::new();
    let mut think_chunks: Vec<String> = Vec::new();
    if is_partial && is_model_output && !is_hold_placeholder {
        // partial 事件 push 返回 Borrowed 自身，parts 即增量
        collect_text(effective, &mut text_chunks, &mut think_chunks);
        for t in text_chunks {
            out.push(Outbound {
                sse: Some(SseEvent::TextDelta { delta: t }),
                row: None,
            });
        }
        for t in think_chunks {
            out.push(Outbound {
                sse: Some(SseEvent::ThinkingDelta { delta: t }),
                row: None,
            });
        }
    } else if is_model_output && !is_hold_placeholder {
        // 终态：正文用原始事件全文落库（历史完整性）；SSE 用 push 换算出的 effective
        // 补发——非流式模型（无 partial 前置）effective 即全文，流式为未发后缀，后缀
        // 已发完（空）则不补发（审查 I1：客户端拼接正文 == 落库全文）
        let mut sse_text: Vec<String> = Vec::new();
        let mut sse_think: Vec<String> = Vec::new();
        collect_text(effective, &mut sse_text, &mut sse_think);
        for t in sse_text {
            out.push(Outbound {
                sse: Some(SseEvent::TextDelta { delta: t }),
                row: None,
            });
        }
        for t in sse_think {
            out.push(Outbound {
                sse: Some(SseEvent::ThinkingDelta { delta: t }),
                row: None,
            });
        }
        collect_text(event, &mut text_chunks, &mut think_chunks);
        // 落库正文按 parts 原序拼接、不加分隔（流式累积事件的 parts=[已发前缀, 未发后缀]，
        // 加换行会破坏"客户端 SSE 拼接 == 落库全文"的收敛关系，审查 I1）
        if !text_chunks.is_empty() {
            out.push(Outbound {
                sse: None,
                row: Some(row_text(
                    EventKind::MESSAGE,
                    &text_chunks.concat(),
                    Some(EventRole::ASSISTANT),
                )),
            });
        }
        if !think_chunks.is_empty() {
            out.push(Outbound {
                sse: None,
                row: Some(row_text(
                    EventKind::THINKING,
                    &think_chunks.concat(),
                    Some(EventRole::ASSISTANT),
                )),
            });
        }
    }

    // ② 工具调用/结果
    for call in effective.tool_calls() {
        // 3.0.0 的 call_id 为 Option（Gemini 类无 id），回退工具名做关联
        let call_id = call.call_id.unwrap_or(call.name).to_string();
        out.push(Outbound {
            sse: Some(SseEvent::ToolCallStarted {
                call_id: call_id.clone(),
                tool: call.name.to_string(),
            }),
            row: Some(row_json(
                EventKind::TOOL_CALL,
                call.name,
                serde_json::json!({ "callId": call_id, "args": call.args }),
            )),
        });
    }
    // 工具结果图像视图（item 186 期B B1）：FunctionResponse.inline_data 的首图
    // → (mime, base64)——回填进 SSE/落库副本的 `base64` 字段供前端工具卡渲染
    //（screenshotImageOf 数据源，O6 数据源不变）。**模型可见面不经过此回填**：
    // 框架 Content 里的 FunctionResponse part 保持轻量 response + inline_data，
    // provider convert 原生承载图像（Anthropic ToolResult Image 块 / OpenAI
    // with_images 展开），base64 文本永不进模型上下文（B4 消除的核心）。
    let mut tool_images: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    if let Some(content) = &effective.llm_response.content {
        for part in &content.parts {
            let adk_core::Part::FunctionResponse {
                id,
                function_response,
                ..
            } = part
            else {
                continue;
            };
            let Some(img) = function_response
                .inline_data
                .iter()
                .find(|d| d.mime_type.to_ascii_lowercase().starts_with("image/"))
            else {
                continue;
            };
            let key = id.clone().unwrap_or_else(|| function_response.name.clone());
            let b64 = base64::engine::general_purpose::STANDARD.encode(&img.data);
            tool_images.insert(key, (img.mime_type.clone(), b64));
        }
    }
    for res in effective.tool_results() {
        let result_id = res.call_id.unwrap_or(res.name).to_string();
        // is_error 由 response 形态判定：带非 null "error" 键视为失败；确认挂起响应
        // （confirmation_pending_response 同形态，镜像 governance.rs:3455——"error"
        // 键承载等待原因）不是工具失败，而是审批回路的挂起中间态（C2 修复：原实现
        // 前端工具卡误报 failed，与随后到达的审批卡自相矛盾）
        let is_error = res
            .response
            .get("error")
            .map(|v| !v.is_null())
            .unwrap_or(false)
            && !adk_core::is_confirmation_pending(res.response);
        // 前端可见面回填（SSE 帧与落库 meta.response 同源同形）：screenshot 等多模态
        // 工具的轻量 JSON + base64 视图——工具卡图片渲染数据源不变（模型可见面分离，
        // 见上方 tool_images 注释）。无图结果原值透传零改动。
        let ui_response = match tool_images
            .get(&result_id)
            .or_else(|| tool_images.get(res.name))
        {
            Some((mime, b64)) => {
                let mut v = res.response.clone();
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("base64".into(), serde_json::Value::String(b64.clone()));
                    obj.entry("mimeType")
                        .or_insert_with(|| serde_json::Value::String(mime.clone()));
                }
                v
            }
            None => res.response.clone(),
        };
        out.push(Outbound {
            sse: Some(SseEvent::ToolCallFinished {
                call_id: result_id.clone(),
                tool: res.name.to_string(),
                is_error,
                summary: summarize(res.response),
                // response 原值随事件下发（实时态工具卡结构化渲染——diff 视图/
                // exit 码/screenshot；与落库 meta.response 同源原值）
                response: ui_response.clone(),
            }),
            row: Some(row_json(
                EventKind::TOOL_RESULT,
                res.name,
                serde_json::json!({ "callId": result_id, "response": ui_response, "isError": is_error }),
            )),
        });
    }

    // ③ 审批确认（与 REST approve 组成回路）
    if let Some(req) = &effective.actions.tool_confirmation {
        let preview = preview_governor().govern(&req.args.to_string());
        // 审批寻址统一键（终审 F1）：桥登记 pending / SSE 事件 / REST approve 回填
        // 同用 function_call_id 寻址。None（Gemini 类无 id 模型）回落 anon-{uuid}，
        // 与桥 AdkConfirmationBridge 同规则——两侧独立生成无法对齐，该回落值仅作
        // 事件/落库关联展示，真实放行依赖桥侧登记键（超时 Deny 兜底）。
        let call_id = req
            .function_call_id
            .clone()
            .unwrap_or_else(|| format!("anon-{}", uuid::Uuid::now_v7()));
        // 「总是允许」前缀建议（后端联动批 1，offered-only 下发面）：shell 审批从
        // args.command 现算（词级前 2 词/前 1 词两档 + runs_scripts 警示标志）；
        // 其余工具恒空数组（前缀规则是 shell 专属语义）。生成与 approve 落库复核
        // 同源 tools::suggestion（前端建议面板只呈现不下裁决）。
        let suggestions: Vec<wire::dto::ApprovalSuggestion> = if req.tool_name == "shell" {
            tools::suggestion::suggest_rules(
                req.args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            )
            .into_iter()
            // tools::RuleSuggestion → wire DTO 字段同形映射（wire 纯协议 crate
            // 不反向依赖 tools——两 struct 同 tokens/runs_scripts 字段，转换零损耗）
            .map(|s| wire::dto::ApprovalSuggestion {
                tokens: s.tokens,
                runs_scripts: s.runs_scripts,
            })
            .collect()
        } else {
            Vec::new()
        };
        out.push(Outbound {
            sse: Some(SseEvent::ApprovalRequested {
                run_id: run_id.to_string(),
                function_call_id: call_id.clone(),
                tool: req.tool_name.clone(),
                preview,
                suggestions,
            }),
            row: Some(row_json(
                EventKind::APPROVAL_REQUESTED,
                &req.tool_name,
                serde_json::json!({ "functionCallId": call_id, "args": req.args.clone() }),
            )),
        });
    }

    // ④ 压缩 / steer
    if let Some(cmp) = &effective.actions.compaction {
        // 3.0.0 的事件无"压缩前用量"字段，用摘要内容的 token 估算作 used_after 展示值
        let used_after = adk_core::intra_compaction::estimate_content_tokens(
            std::slice::from_ref(&cmp.compacted_content),
            4,
        );
        out.push(Outbound {
            sse: Some(SseEvent::ContextCompacted {
                used_before: used_after,
                used_after,
            }),
            row: Some(row_json(
                EventKind::COMPACTED,
                "compaction",
                serde_json::json!({}),
            )),
        });
    }
    if let Some(marker) = &effective.actions.steering {
        out.push(Outbound {
            sse: Some(SseEvent::SteerAccepted {
                note: format!("steer {} 已注入", marker.steer_id),
            }),
            row: Some(row_text(EventKind::STEER, "steer", Some(EventRole::USER))),
        });
    }

    // ⑤ 用量
    if let Some(u) = &effective.llm_response.usage_metadata {
        out.push(Outbound {
            sse: Some(SseEvent::ContextUsage {
                used: u.total_token_count.max(0) as u64,
                window,
                breakdown: breakdown.unwrap_or(&[]).to_vec(),
            }),
            row: Some(NewSessionEvent {
                kind: EventKind::USAGE,
                role: Some(EventRole::SYSTEM),
                agent_path: String::new(),
                text: None,
                content_ref: None,
                content_digest: None,
                meta: Some(serde_json::json!({
                    "prompt": u.prompt_token_count,
                    "candidates": u.candidates_token_count,
                    "total": u.total_token_count,
                    // 窗口随行持久化（容量面板回放恢复——审计 P2"重进会话用量不恢复"
                    // 根因之一：前端回放只读 USAGE 行 meta，window 缺失则圆环无处可算）
                    "window": window,
                })),
                input_tokens: Some(u.prompt_token_count),
                output_tokens: Some(u.candidates_token_count),
            }),
        });
    }

    out
}

/// 抽取事件正文里的文本/思考块（非空才收）。
fn collect_text(event: &Event, texts: &mut Vec<String>, thinks: &mut Vec<String>) {
    if let Some(c) = &event.llm_response.content {
        for p in &c.parts {
            match p {
                adk_core::Part::Text { text } if !text.is_empty() => texts.push(text.clone()),
                adk_core::Part::Thinking { thinking, .. } if !thinking.is_empty() => {
                    thinks.push(thinking.clone())
                }
                _ => {}
            }
        }
    }
}

/// 文本落库行（MESSAGE/THINKING/STEER 等；正文存 text 列）。
pub fn row_text(kind: i16, text: &str, role: Option<i16>) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role,
        agent_path: String::new(),
        text: Some(text.to_string()),
        content_ref: None,
        content_digest: None,
        meta: None,
        input_tokens: None,
        output_tokens: None,
    }
}

fn row_json(kind: i16, name: &str, payload: serde_json::Value) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role: Some(EventRole::TOOL),
        agent_path: String::new(),
        text: Some(name.to_string()),
        content_ref: None,
        content_digest: None,
        meta: Some(payload),
        input_tokens: None,
        output_tokens: None,
    }
}

fn summarize(response: &serde_json::Value) -> String {
    let s = response.to_string();
    s.chars().take(200).collect()
}
