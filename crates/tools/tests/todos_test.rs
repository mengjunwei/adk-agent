//! write_todos / update_todo 行为测试（假 ctx，不触网）：清单落
//! state_delta["todos"]（runner 即时应用 + 事件重放持久化）、状态词表收口、
//! id 冲突/空值拒绝、update 按 id 增量改。
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use adk_core::{EventActions, ToolContext};
use serde_json::{Value, json};
use tools::builtin::todos::{update_todo_tool, write_todos_tool};

/// 内存 State 实现（update_todo 读清单用）。
struct MemState {
    map: Mutex<HashMap<String, Value>>,
}

impl adk_core::State for MemState {
    fn get(&self, key: &str) -> Option<Value> {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .cloned()
    }
    fn set(&mut self, key: String, value: Value) {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, value);
    }
    fn all(&self) -> HashMap<String, Value> {
        self.map.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// 捕获 actions + 可注入 state 的 ctx 桩。
struct StubCtx {
    content: adk_core::Content,
    actions: Mutex<EventActions>,
    state: Option<Arc<MemState>>,
}

impl StubCtx {
    fn with_state(state: Option<Arc<MemState>>) -> Arc<Self> {
        Arc::new(Self {
            content: adk_core::Content::new("user").with_text("hi"),
            actions: Mutex::new(EventActions::default()),
            state,
        })
    }
    fn delta_todos(&self) -> Value {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .state_delta
            .get("todos")
            .cloned()
            .unwrap_or(Value::Null)
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for StubCtx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn app_name(&self) -> &str {
        "a"
    }
    fn session_id(&self) -> &str {
        "s"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &adk_core::Content {
        &self.content
    }
    fn state(&self) -> Option<&dyn adk_core::State> {
        self.state.as_deref().map(|s| s as &dyn adk_core::State)
    }
}

#[async_trait::async_trait]
impl adk_core::CallbackContext for StubCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl ToolContext for StubCtx {
    fn function_call_id(&self) -> &str {
        "call-todo"
    }
    fn actions(&self) -> EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
    fn set_actions(&self, a: EventActions) {
        *self.actions.lock().unwrap_or_else(|p| p.into_inner()) = a;
    }
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}

#[tokio::test]
async fn write_todos_assigns_ids_and_deltas_state() {
    let tool = write_todos_tool();
    let ctx = StubCtx::with_state(None);
    let out = tool
        .execute(
            ctx.clone(),
            json!({ "items": [
                { "content": "读文档", "activeForm": "正在读文档" },
                { "content": "写报告", "status": "in_progress" },
            ]}),
        )
        .await
        .unwrap_or_else(|e| panic!("write_todos 失败：{e}"));
    assert_eq!(out["revision"], 1, "首版 revision=1");
    assert_eq!(out["items"][0]["id"], "t1", "缺省 id 自动编号");
    assert_eq!(out["items"][0]["activeForm"], "正在读文档");
    assert_eq!(out["items"][1]["status"], "in_progress");
    // state_delta 落清单（runner 即时应用 + 重放持久化的通道）
    let delta = ctx.delta_todos();
    assert_eq!(delta["revision"], 1);
    assert_eq!(
        delta["items"].as_array().map(Vec::len),
        Some(2),
        "delta 带全表"
    );
}

#[tokio::test]
async fn write_todos_rejects_bad_input() {
    let tool = write_todos_tool();
    let ctx = StubCtx::with_state(None);
    // 空 content
    let err = tool
        .execute(ctx.clone(), json!({ "items": [{ "content": "  " }] }))
        .await
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("content 为空"), "空 content 须拒：{err}");
    // id 重复
    let err = tool
        .execute(
            ctx.clone(),
            json!({ "items": [
                { "id": "a", "content": "x" },
                { "id": "a", "content": "y" },
            ]}),
        )
        .await
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("id 重复"), "重复 id 须拒：{err}");
    // 非法 status
    let err = tool
        .execute(
            ctx,
            json!({ "items": [{ "content": "x", "status": "doing" }] }),
        )
        .await
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("status 仅支持"), "非法 status 须拒：{err}");
}

#[tokio::test]
async fn update_todo_patches_item_by_id() {
    // 预置清单进 state（update 走读-改-写）
    let state = Arc::new(MemState {
        map: Mutex::new(HashMap::from([(
            "todos".to_string(),
            json!({
                "items": [
                    { "id": "t1", "content": "读文档", "status": "pending" },
                    { "id": "t2", "content": "写报告", "status": "pending" },
                ],
                "revision": 1,
            }),
        )])),
    });
    let tool = update_todo_tool();
    let ctx = StubCtx::with_state(Some(state));
    let out = tool
        .execute(
            ctx.clone(),
            json!({ "id": "t1", "status": "in_progress", "activeForm": "正在读文档" }),
        )
        .await
        .unwrap_or_else(|e| panic!("update_todo 失败：{e}"));
    assert_eq!(out["revision"], 2, "revision 递增");
    assert_eq!(out["items"][0]["status"], "in_progress");
    assert_eq!(out["items"][0]["activeForm"], "正在读文档");
    assert_eq!(out["items"][0]["content"], "读文档", "未给出的字段不动");
    assert_eq!(out["items"][1]["status"], "pending", "其他项不动");
    let delta = ctx.delta_todos();
    assert_eq!(
        delta["items"][0]["status"], "in_progress",
        "delta 含改后全表"
    );
}

#[test]
fn write_todos_description_states_when_to_use() {
    // 使用面描述锚点（Claude Code TodoWrite「When to Use」借鉴）：何时开清单 /
    // 新请求换新单 / 单条 in_progress / 完成即标 / 纯问答不开
    let tool = write_todos_tool();
    let desc = tool.description();
    for anchor in [
        "3 or more",
        "several tasks at once",
        "fresh list",
        "exactly one item in_progress",
        "rather than in a batch",
        "purely conversational",
    ] {
        assert!(
            desc.contains(anchor),
            "write_todos 描述缺锚点 {anchor}：{desc}"
        );
    }
}

#[tokio::test]
async fn update_todo_without_list_or_unknown_id_errors() {
    let tool = update_todo_tool();
    // 无清单
    let ctx = StubCtx::with_state(None);
    let err = tool
        .execute(ctx, json!({ "id": "t1", "status": "completed" }))
        .await
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("write_todos"), "无清单须指引先创建：{err}");
    // 未知 id
    let state = Arc::new(MemState {
        map: Mutex::new(HashMap::from([(
            "todos".to_string(),
            json!({ "items": [{ "id": "t1", "content": "x", "status": "pending" }], "revision": 1 }),
        )])),
    });
    let ctx = StubCtx::with_state(Some(state));
    let err = tool
        .execute(ctx, json!({ "id": "nope", "status": "completed" }))
        .await
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("未找到 id"), "未知 id 须拒：{err}");
}
