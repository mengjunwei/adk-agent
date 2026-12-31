//! 子代理回读端点（subagent P3 Task 5）：launches+adk_runs 事实源的只读派生回读。
//!
//! - `GET /api/sessions/{session_id}/subagents` → `Vec<SubagentSnapshot>`；
//!   SubagentRecord 状态/result/budget 每请求经 `SubagentRecord::from_runs` 现算
//!   （无第二份可漂移状态——subagent 域存储裁定）；`subagent_snapshot` 映射函数
//!   单一源落本模块（server-core `BusSubagentSink` 同源消费——server-core 依赖
//!   http-api 方向合法，REST 回读与 SSE 推送两处映射不复制双写）。
//!
//! 鉴权照既有会话路由模板：`sessions::ensure_access`（属主本人/管理员/
//! session:manage_any/授权读；跨租户资源不可见 → 404 防探测既有口径）。
//! 子代理域未装配（`Inner.subagents = None`：SubagentSection.enabled=false 或
//! 装配降级）时端点兜底 404——能力缺席与资源缺席同形，不暴露内部装配状态。
use axum::extract::{Path, State};
use axum::response::Response;
use std::sync::Arc;
use uuid::Uuid;

use subagent::LaunchStore;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{AppState, Auth};

/// 子代理域运行时挂点（server-core 装配直填；测试经 `AppState::set_subagents` 注入）。
#[derive(Clone)]
pub struct SubagentRuntime {
    /// 五方法宿主（list 派生入口——scope 三元组过滤 + from_runs 现算）。
    pub host: Arc<dyn adk_core::SubagentHost>,
    /// launch 登记存储（快照映射的 notify_parent/parent_session_id 补源——
    /// SubagentRecord 无此二源）。
    pub launches: Arc<LaunchStore>,
    /// transcript 读取面（后端联动批 5：子会话工具事件统计派生——toolCount/
    /// currentTool/diffStats 数据源；None = 快照统计降级为 None）。
    pub transcript: Option<Arc<transcript::TranscriptStore>>,
}

/// GET：当前会话的全部子代理快照（登记序 created_at 升序——host.list 语义）。
pub async fn list_session_subagents(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(session_id): Path<Uuid>,
) -> Response {
    let Some(rt) = state.subagents.clone() else {
        return subagents_disabled_fallback();
    };
    let sctx = match crate::context::load_session_ctx(&state, &p, session_id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_read() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    // scope 三元组 = 调用者 adk 身份（identity_of 口径：app=租户 UUID 串/user/会话
    // ——host.list 按 launches 行归属四键过滤，异 scope 行一律不可见）
    let scope = adk_core::SubagentScope::new(
        sctx.tenant_id.to_string(),
        p.user_id.to_string(),
        session_id.to_string(),
    );
    let records = match rt.host.list(&scope).await {
        Ok(records) => records,
        Err(error) => {
            // adk 错误经 upstream 同款映射收敛（AppError 出口——Global Constraints）
            return error_response(
                util::AppError::Upstream(format!(
                    "subagent list 失败：{} {}",
                    error.code, error.message
                )),
                &new_trace_id(),
            );
        }
    };
    // 每 record 补 launch 行（notify_parent/parent_session_id 快照源）；行缺失/重建
    // 失败按单条跳过——登记先行是派生面不变式，缺失属内部一致性损坏，不 500 拖垮
    // 整列表
    let mut out = Vec::with_capacity(records.len());
    for record in &records {
        let row = rt.launches.get(&record.id).await.ok().flatten();
        let Some(row) = row else {
            tracing::warn!(subagent = %record.id, "launch 登记行缺失，回读单条跳过");
            continue;
        };
        let Ok(launch) = subagent::row_to_launch(&row) else {
            tracing::warn!(subagent = %record.id, "launch 行重建失败，回读单条跳过");
            continue;
        };
        // 子会话工具事件统计（后端联动批 5）：query 缺席降级 None——快照其余
        // 字段不受影响
        let stats = match rt.transcript.as_ref() {
            Some(t) => subagent_tool_stats(t, record).await,
            None => None,
        };
        out.push(subagent_snapshot(record, &launch, stats));
    }
    ok_json(out)
}

/// `SubagentRecord`+launch → wire 快照映射（subagent P3 Task 4 落 server-core、
/// Task 5 移入本模块单一源——REST 回读与 BusSubagentSink 两消费方同源防漂移）；
/// result/error 经 board envelope clip 1024B——SSE/REST 不透原文；时间 RFC3339。
pub fn subagent_snapshot(
    record: &adk_core::SubagentRecord,
    launch: &adk_core::SubagentLaunch,
    stats: Option<SubagentToolStats>,
) -> wire::SubagentSnapshot {
    wire::SubagentSnapshot {
        id: record.id.clone(),
        name: record.name.clone(),
        agent: record.target.clone(),
        status: record.status.as_str().to_string(),
        // 启动方式透出（fork Task 4）："fresh" | "fork"——BusSubagentSink 与
        // REST GET 两消费方经本单一映射源自动生效
        mode: launch.mode.as_str().to_string(),
        session_id: record.session_id.clone(),
        parent_session_id: launch.parent.session_id.clone(),
        depth: record.depth,
        runs: record.runs,
        task: record.task.clone(),
        result_preview: record
            .result
            .as_ref()
            .map(|r| board::envelope::clip_preview(r)),
        error_preview: record
            .error
            .as_ref()
            .map(|e| board::envelope::clip_preview(e)),
        // 子会话工具统计（后端联动批 5：None = 查询缺席/无事件——卡片三字段
        // 缺席渲染）
        tool_count: stats.as_ref().map(|s| s.tool_count),
        current_tool: stats.as_ref().and_then(|s| s.current_tool.clone()),
        diff_stats: stats.as_ref().map(|s| wire::SubagentDiffStats {
            files: s.diff_files,
            additions: s.diff_additions,
            deletions: s.diff_deletions,
        }),
        notify_parent: launch.notify_parent,
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
    }
}

/// 子会话工具统计（后端联动批 5，参照实现 ChildAgentCard 头部三字段的数据源）：
/// `subagent-{id}` 剥前缀取业务会话 UUID → session_events 游标循环拉全 → 双形态
/// 行统计：
/// - 业务行（TOOL_CALL meta 带 callId / TOOL_RESULT meta 带 callId）；
/// - codec 行（meta 带 actions——FunctionCall/FunctionResponse parts 逐个计数，
///   与前端 replayRows 同口径）。
pub async fn subagent_tool_stats(
    t: &transcript::TranscriptStore,
    record: &adk_core::SubagentRecord,
) -> Option<SubagentToolStats> {
    // 子会话业务会话 id（adk 形态 subagent-{uuid} 剥前缀——session-store 解析同口径）
    let uuid = record.session_id.strip_prefix("subagent-")?;
    let session = Uuid::parse_str(uuid).ok()?;
    // 游标循环拉全（评审 I-2）：read 语义为「ordinal > after 升序 limit」——原固定
    // after=0、limit=1000 的头部取窗，长任务事件总数超窗后截断在头部，尾部事件的
    // 在途工具配对态不可见 → currentTool 恒 None、toolCount/diffStats 低计。统计
    // 语义（计数+call/result 配对）必须全量；子会话行数量级可控（工具密集任务至
    // 多数千行），逐页累计成本可接受。单页 1000（REST 回放同粒度），页数上限
    // 1000 页（百万行）纯防御游标异常死循环——现实子会话远不可达。
    const PAGE: u64 = 1000;
    let mut events = Vec::new();
    let mut cursor: i64 = 0;
    for _ in 0..1000 {
        let rows = t.read(session, cursor, PAGE).await.ok()?;
        let reached_end = rows.len() < usize::try_from(PAGE).unwrap_or(usize::MAX);
        if let Some(last) = rows.last() {
            cursor = last.ordinal;
        }
        events.extend(rows);
        if reached_end {
            break;
        }
    }
    Some(derive_subagent_tool_stats(&events))
}

/// 事件行 → 工具统计（纯函数，测试直构锁定口径）。
#[must_use]
pub fn derive_subagent_tool_stats(events: &[transcript::SessionEvent]) -> SubagentToolStats {
    let mut stats = SubagentToolStats::default();
    // (callId, (工具名, args 摘要)) 按事件序（currentTool 取「最后一个未配对」
    // ——HashMap 无序不能用）；settled 是已配对完成集
    let mut calls: Vec<(String, (String, String))> = Vec::new();
    let mut settled = std::collections::HashSet::new();
    // 写文件工具 path 集（diffStats 文件数去重）
    let mut files = std::collections::HashSet::new();

    for ev in events {
        let meta = match ev.meta.as_ref() {
            Some(m @ serde_json::Value::Object(_)) => m,
            _ => continue,
        };
        let is_codec = meta.get("actions").is_some();
        match ev.kind {
            transcript::EventKind::TOOL_CALL => {
                if is_codec {
                    // codec 行：meta.parts 的 FunctionCall part 逐个计数——真实序列化
                    // 形态（item 282 C-2）：Part::FunctionCall untagged → {name, args,
                    // id?}（id 仅 OpenAI 系供应商有，Gemini 缺失时回退工具名配对，
                    // 与 translate.rs / 前端 replayRows 同口径）。
                    if let Some(parts) = meta.get("parts").and_then(|v| v.as_array()) {
                        for p in parts {
                            let Some(name) = p.get("name").and_then(|v| v.as_str()) else {
                                continue;
                            };
                            let call_id = p
                                .get("id")
                                .and_then(|v| v.as_str())
                                .or_else(|| p.get("callId").and_then(|v| v.as_str()))
                                .unwrap_or(name)
                                .to_string();
                            // args 为 JSON 对象/数组时序列化成 JSON 串（current_tool_label
                            // 按 JSON 解析提取 command/path/file_path/question）；字符串
                            // 原样；缺失/null 为空串。
                            let args = match p.get("args") {
                                Some(serde_json::Value::String(t)) => t.clone(),
                                Some(serde_json::Value::Null) | None => p
                                    .get("argsText")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                                Some(other) => other.to_string(),
                            };
                            stats.tool_count += 1;
                            calls.push((call_id, (name.to_string(), args)));
                        }
                    }
                } else if let Some(call_id) = meta.get("callId").and_then(|v| v.as_str()) {
                    // 业务行：text=工具名，meta.args 摘要
                    stats.tool_count += 1;
                    let args = match meta.get("args") {
                        Some(serde_json::Value::String(t)) => t.clone(),
                        Some(other) => other.to_string(),
                        None => String::new(),
                    };
                    calls.push((
                        call_id.to_string(),
                        (ev.text.clone().unwrap_or_default(), args),
                    ));
                }
            }
            transcript::EventKind::TOOL_RESULT => {
                if is_codec {
                    // codec 行：真实形态 Part::FunctionResponse（camelCase 外层键
                    // functionResponse，内层 {name, response}，同级 id?）——item 282 C-2。
                    // 无 id 的 Gemini 形态以 functionResponse.name 回退配对。
                    if let Some(parts) = meta.get("parts").and_then(|v| v.as_array()) {
                        for p in parts {
                            let (call_id, response) =
                                match p.get("functionResponse").filter(|v| v.is_object()) {
                                    Some(fr) => (
                                        p.get("id")
                                            .and_then(|v| v.as_str())
                                            .or_else(|| fr.get("name").and_then(|v| v.as_str()))
                                            .or_else(|| p.get("callId").and_then(|v| v.as_str())),
                                        fr.get("response"),
                                    ),
                                    None => (
                                        p.get("callId").and_then(|v| v.as_str()),
                                        p.get("response"),
                                    ),
                                };
                            if let Some(call_id) = call_id {
                                settled.insert(call_id.to_string());
                                // 写文件工具完成 → diff 统计（response.diff 文本）
                                if let Some(resp) = response {
                                    accumulate_diff(resp, &mut stats, &mut files);
                                }
                            }
                        }
                    }
                } else if let Some(call_id) = meta.get("callId").and_then(|v| v.as_str()) {
                    settled.insert(call_id.to_string());
                    if let Some(resp) = meta.get("response") {
                        accumulate_diff(resp, &mut stats, &mut files);
                    }
                }
            }
            _ => {}
        }
    }

    // currentTool：倒序找最后一个未配对 call（在途工具——"name: 参数摘要"）
    stats.current_tool = calls
        .iter()
        .rev()
        .find(|(id, _)| !settled.contains(id))
        .map(|(_, (name, args))| current_tool_label(name, args));
    if stats.current_tool.as_deref().is_some_and(str::is_empty) {
        stats.current_tool = None;
    }
    // 无写文件产出时 diff 三元组保持 Default 零值（前端 None 判定走 map 源）
    stats.diff_files = u64::try_from(files.len()).unwrap_or(u64::MAX);
    stats
}

/// 子会话工具统计派生产物（tool_count/current_tool/diff 三元组的中间形态）。
#[derive(Debug, Default, Clone)]
pub struct SubagentToolStats {
    pub tool_count: u64,
    pub current_tool: Option<String>,
    pub diff_files: u64,
    pub diff_additions: u64,
    pub diff_deletions: u64,
}

/// currentTool 呈现（参照实现同款："name: 参数前 40 字…"——args 的 command/path
/// 键优先，其余 JSON 串截断；空 args 只回工具名）。
fn current_tool_label(name: &str, args: &str) -> String {
    let detail = serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| {
            for key in ["command", "path", "file_path", "question"] {
                if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
                    return Some(s.to_string());
                }
            }
            None
        })
        .unwrap_or_else(|| args.to_string());
    if detail.is_empty() {
        return name.to_string();
    }
    let clip: String = detail.chars().take(40).collect();
    format!("{name}: {clip}…")
}

/// 写文件工具响应的 diff 统计累计（'+'/'-' 行计数排除 meta 行；path 去重集）。
fn accumulate_diff(
    response: &serde_json::Value,
    stats: &mut SubagentToolStats,
    files: &mut std::collections::HashSet<String>,
) {
    let Some(diff) = response.get("diff").and_then(|v| v.as_str()) else {
        return;
    };
    // 文件 path：response.path（批 4 扩展字段）优先，缺省不误计
    if let Some(path) = response.get("path").and_then(|v| v.as_str()) {
        files.insert(path.to_string());
    }
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            stats.diff_additions += 1;
        } else if line.starts_with('-') {
            stats.diff_deletions += 1;
        }
    }
}

/// 子代理域未装配兜底（Inner.subagents = None：enabled=false 或装配降级——404）。
fn subagents_disabled_fallback() -> Response {
    error_response(util::AppError::NotFound, &new_trace_id())
}

/// POST：取消单个子代理（形态重构批——前端活跃列表面板逐个停止的数据通道）。
/// `host.cancel` 对 queued/waiting run 直接终态、running run 打标由 worker 下一
/// checkpoint 收尾（DurableRunStore 既有语义）——回包是取消请求落账后的快照
/// 现算（running 态可能尚未翻转，前端以 SSE subagent_finished 终态推送收敛）。
/// 路径参数 launch_id 是子代理登记 id（快照 id 同值——非子会话 sessionId）。
pub async fn cancel_session_subagent(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path((session_id, launch_id)): Path<(Uuid, String)>,
) -> Response {
    let Some(rt) = state.subagents.clone() else {
        return subagents_disabled_fallback();
    };
    let sctx = match crate::context::load_session_ctx(&state, &p, session_id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if !sctx.can_read() {
        return error_response(util::AppError::Forbidden, &new_trace_id());
    }
    // scope 三元组与 list 同口径（调用者 adk 身份——host.cancel 按 launches 行
    // 归属四键寻址，异 scope 行不可达：subagent.not_found 错误面）
    let scope = adk_core::SubagentScope::new(
        sctx.tenant_id.to_string(),
        p.user_id.to_string(),
        session_id.to_string(),
    );
    let record = match rt.host.cancel(&scope, &launch_id).await {
        Ok(record) => record,
        Err(error) => {
            return error_response(
                util::AppError::Upstream(format!(
                    "subagent cancel 失败：{} {}",
                    error.code, error.message
                )),
                &new_trace_id(),
            );
        }
    };
    // 回包映射与 list 单条同源（launch 行补源 + stats——subagent_snapshot 单一
    // 映射函数）；登记行缺失/重建失败落 404（写面单条回包无处跳过——list 的
    // 单条跳过语义在单条回包面不可表达，登记先行不变式损坏属内部一致性损坏）
    let row = rt.launches.get(&record.id).await.ok().flatten();
    let Some(row) = row else {
        tracing::warn!(subagent = %record.id, "launch 登记行缺失，cancel 回包落 404");
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let Ok(launch) = subagent::row_to_launch(&row) else {
        tracing::warn!(subagent = %record.id, "launch 行重建失败，cancel 回包落 404");
        return error_response(util::AppError::NotFound, &new_trace_id());
    };
    let stats = match rt.transcript.as_ref() {
        Some(t) => subagent_tool_stats(t, &record).await,
        None => None,
    };
    ok_json(subagent_snapshot(&record, &launch, stats))
}
