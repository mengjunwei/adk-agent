//! todo 清单工具（write_todos / update_todo）：长任务的计划清单——模型开列
//! 步骤、随做随更，用户在界面上看到进度而非黑盒。借鉴 harness §7.6 的
//! TodoList 语义（id/content/activeForm/status 四字段），但**不共用其内存实现**：
//! 本层把清单写进 session state（`EventActions.state_delta["todos"]`——runner
//! 即时应用、session-store 事件重放天然持久化，重启不丢），界面与后续面板
//! 直接从会话状态读。
use std::sync::Arc;

use adk_core::{EventActions, Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};

/// 清单在 session state 里的键。
pub const TODOS_STATE_KEY: &str = "todos";

/// 单条待办（模型可见字段与 harness §7.6 对齐：activeForm = 进行时展示文案）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TodoItemInput {
    /// What to do.
    pub content: String,
    /// Present-continuous form shown while the item is in progress.
    #[serde(default)]
    pub active_form: Option<String>,
    /// pending / in_progress / completed（缺省 pending）。
    #[serde(default)]
    pub status: Option<String>,
    /// 优先级（建议 high/medium/low；原样透传进清单展示徽标）。
    #[serde(default)]
    pub priority: Option<String>,
    /// Stable id within the list（缺省自动编号）。
    #[serde(default)]
    pub id: Option<String>,
}

/// write_todos 参数：整表写入/替换。
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct WriteTodosArgs {
    /// The full todo list (replaces any existing list).
    pub items: Vec<TodoItemInput>,
}

/// update_todo 参数：按 id 改单项（字段只改给出的）。
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTodoArgs {
    /// The id of the todo item to update.
    pub id: String,
    /// New content（可选）。
    #[serde(default)]
    pub content: Option<String>,
    /// New activeForm（可选）。
    #[serde(default)]
    pub active_form: Option<String>,
    /// New status: pending / in_progress / completed（可选）。
    #[serde(default)]
    pub status: Option<String>,
    /// New priority（可选）。
    #[serde(default)]
    pub priority: Option<String>,
}

/// 状态词表收口。
fn norm_status(s: Option<&str>) -> adk_core::Result<&'static str> {
    match s.map(str::trim) {
        None | Some("") | Some("pending") => Ok("pending"),
        Some("in_progress") => Ok("in_progress"),
        Some("completed") => Ok("completed"),
        Some(other) => Err(crate::builtin::err::input_err(format!(
            "status 仅支持 pending/in_progress/completed，收到：{other}"
        ))),
    }
}

/// 从会话状态读清单（无清单返回空表）。
fn read_list(state: Option<&dyn adk_core::State>) -> (Vec<Value>, u64) {
    let Some(raw) = state.and_then(|s| s.get(TODOS_STATE_KEY)) else {
        return (Vec::new(), 0);
    };
    let items = raw
        .get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let revision = raw.get("revision").and_then(|v| v.as_u64()).unwrap_or(0);
    (items, revision)
}

/// 清单落 state（state_delta → runner 即时应用 → 事件重放持久化）。
fn write_list(ctx: &Arc<dyn ToolContext>, items: &[Value], revision: u64) {
    let mut actions = EventActions::default();
    actions.state_delta.insert(
        TODOS_STATE_KEY.to_string(),
        json!({ "items": items, "revision": revision }),
    );
    ctx.set_actions(actions);
}

pub fn write_todos_tool() -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "write_todos",
            // 使用面描述对齐 Claude Code 的 TodoWrite「When to Use」：何时开清单 /
            // 新请求换新单 / 单条 in_progress / 完成即标 / 纯问答不开——此前仅一句
            // 「multi-step task」，模型（真机 GLM）很少主动开清单
            "Create or replace the shared todo list. Use it for work that takes 3 or more steps, \
             or when the user gives several tasks at once; skip it for a single straightforward \
             step or a purely conversational or informational reply. When a new request needs its \
             own plan, write a fresh list for it instead of extending the previous one. Lay out \
             the plan before you start, then keep statuses current with update_todo (pending / \
             in_progress / completed). Keep exactly one item in_progress at a time, and mark each \
             item completed as soon as it is done rather than in a batch. The list is shown to the \
             user as your plan of attack.",
            move |_ctx: Arc<dyn ToolContext>, args: Value| async move {
                let parsed: WriteTodosArgs = serde_json::from_value(args)
                    .map_err(|e| crate::builtin::err::input_err(format!("参数不合法：{e}")))?;
                if parsed.items.is_empty() {
                    return Err(crate::builtin::err::input_err(
                        "items 不能为空（清空清单请留至少一项）",
                    ));
                }
                let mut items = Vec::with_capacity(parsed.items.len());
                let mut seen = std::collections::HashSet::new();
                for (i, it) in parsed.items.iter().enumerate() {
                    let content = it.content.trim();
                    if content.is_empty() {
                        return Err(crate::builtin::err::input_err(format!(
                            "第 {} 项 content 为空",
                            i + 1
                        )));
                    }
                    let id = it
                        .id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("t{}", i + 1));
                    if !seen.insert(id.clone()) {
                        return Err(crate::builtin::err::input_err(format!("id 重复：{id}")));
                    }
                    let status = norm_status(it.status.as_deref())?;
                    let mut item = json!({ "id": id, "content": content, "status": status });
                    if let Some(form) = it
                        .active_form
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        item["activeForm"] = json!(form);
                    }
                    if let Some(p) = it
                        .priority
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        item["priority"] = json!(p);
                    }
                    items.push(item);
                }
                let (_prev, revision) = read_list(_ctx.state());
                let revision = revision + 1;
                write_list(&_ctx, &items, revision);
                Ok(json!({ "items": items, "revision": revision }))
            },
        )
        .with_effect(ToolEffect::NonIdempotent)
        .with_parameters_schema::<WriteTodosArgs>(),
    )
}

pub fn update_todo_tool() -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "update_todo",
            "Update one todo item by id: change its status, content or activeForm. Mark an \
item in_progress when you start it and completed when it is done. Fails if the id is not \
in the current list (create the list first with write_todos).",
            move |_ctx: Arc<dyn ToolContext>, args: Value| async move {
                let parsed: UpdateTodoArgs = serde_json::from_value(args)
                    .map_err(|e| crate::builtin::err::input_err(format!("参数不合法：{e}")))?;
                let id = parsed.id.trim();
                if id.is_empty() {
                    return Err(crate::builtin::err::input_err("id 为空"));
                }
                let (items, revision) = read_list(_ctx.state());
                if items.is_empty() {
                    return Err(crate::builtin::err::input_err(
                        "当前没有清单——先用 write_todos 创建",
                    ));
                }
                let mut items = items;
                let mut found = false;
                for item in &mut items {
                    if item.get("id").and_then(|v| v.as_str()) != Some(id) {
                        continue;
                    }
                    found = true;
                    if let Some(content) = parsed
                        .content
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        item["content"] = json!(content);
                    }
                    if let Some(form) = parsed
                        .active_form
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        item["activeForm"] = json!(form);
                    }
                    if parsed.status.is_some() {
                        item["status"] = json!(norm_status(parsed.status.as_deref())?);
                    }
                    if let Some(p) = parsed
                        .priority
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        item["priority"] = json!(p);
                    }
                }
                if !found {
                    return Err(crate::builtin::err::input_err(format!("未找到 id：{id}")));
                }
                let revision = revision + 1;
                write_list(&_ctx, &items, revision);
                Ok(json!({ "items": items, "revision": revision }))
            },
        )
        .with_effect(ToolEffect::NonIdempotent)
        .with_parameters_schema::<UpdateTodoArgs>(),
    )
}
