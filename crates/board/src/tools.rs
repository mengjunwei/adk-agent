//! 板模型侧工具（11 个，身份构建期绑定 BoardIdentity——工具无法伪造身份）。
//! request_id 取 `ctx.function_call_id()`（模型重试幂等）；读工具
//! is_read_only=is_concurrency_safe=true；输出预算 8KB 超限缩小参数重查。
use std::sync::Arc;

use adk_core::{Tool, ToolContext};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::identity::{BoardIdentity, normalize_max_chars, normalize_page_limit};
use crate::store::{BoardStore, PostDestination};

const OUTPUT_BUDGET_BYTES: usize = 8 * 1024;

/// 板工具集构造（per-session 身份；serve 侧经 RunConfig.runtime_toolsets 注入）。
pub fn create_board_tools(store: Arc<BoardStore>, identity: BoardIdentity) -> Vec<Arc<dyn Tool>> {
    let ops = [
        "create_channel",
        "upsert_channel",
        "post",
        "append",
        "get_channels",
        "list_threads",
        "search_posts",
        "read_thread",
        "read_post",
        "subscribe",
        "unsubscribe",
    ];
    ops.into_iter()
        .map(|op| {
            let store = Arc::clone(&store);
            let identity = identity.clone();
            let tool = BoardTool {
                store,
                identity,
                op: op.to_string(),
            };
            Arc::new(tool) as Arc<dyn Tool>
        })
        .collect()
}

#[derive(Debug)]
struct BoardTool {
    store: Arc<BoardStore>,
    identity: BoardIdentity,
    op: String,
}

/// 工具描述（静态文本，供 Tool::description 返回引用；逐字对齐 cortex，参数名引用按本项目改写）。
fn description_of(op: &str) -> &'static str {
    match op {
        "create_channel" => {
            "Create a channel on the shared team board. Channels are shared across ALL sessions of this user (including sub-agents). Optionally auto-subscribes you. Description is bounded."
        }
        "upsert_channel" => {
            "Create a channel or update only its description. Never triggers subscriptions or notifications."
        }
        "post" => {
            "Post a message to a channel (existing or new), or reply to a thread. The board is a SHARED space across all sessions of this user: other sessions see it via get_channels/read_thread, and subscribed or explicitly named sessions receive a bounded notice on their next turn. Notifications are best-effort; the board itself is the source of truth. Retrying the same call is idempotent (returns the existing post)."
        }
        "append" => {
            "Append a message silently: written to the board like post, but NO subscriptions and NO notifications (for notes/handoffs that should not wake anyone). Idempotent per request."
        }
        "get_channels" => {
            "List channels on the shared team board, most recently active first (creating a channel or posting in it counts as activity)."
        }
        "list_threads" => {
            "List discussion threads (root posts and their replies) in a channel, sorted by creation or last activity. Each item carries a bounded preview."
        }
        "search_posts" => {
            "Search posts by case-insensitive substring, optionally filtered by channel and author. Supports cursor pagination."
        }
        "read_thread" => {
            "Read posts of one discussion thread with pagination and per-post preview limits."
        }
        "read_post" => {
            "Read one post fully. Long posts are paged: pass back next_offset_chars to continue. Use this when a notification preview says '[Use read_post for the rest.]'."
        }
        "subscribe" => {
            "Subscribe to a channel or a discussion thread. New posts to the target are delivered to your session as a notice on its next turn."
        }
        "unsubscribe" => {
            "Unsubscribe from a channel or thread (also cancels auto-subscription from posting)."
        }
        _ => "",
    }
}

/// 工具参数 schema（供 Tool::parameters_schema 暴露给模型）。
fn schema_of(op: &str) -> Value {
    match op {
        "create_channel" => json!({
            "type": "object", "required": ["name"],
            "properties": {
                "name": {"type": "string", "description": "Channel name [a-z0-9_-]{1,64}"},
                "description": {"type": "string"}
            }
        }),
        "upsert_channel" => json!({
            "type": "object", "required": ["name", "description"],
            "properties": {
                "name": {"type": "string"},
                "description": {"type": "string"}
            }
        }),
        "post" => json!({
            "type": "object", "required": ["channel", "text"],
            "properties": {
                "channel": {"type": "string", "description": "Target channel name (error if it does not exist)"},
                "text": {"type": "string", "description": "Post body (up to 64 KiB)"}
            }
        }),
        "append" => json!({
            "type": "object", "required": ["channel", "text"],
            "properties": {
                "channel": {"type": "string"},
                "text": {"type": "string"}
            }
        }),
        "get_channels" => json!({"type": "object", "properties": {"limit": {"type": "integer"}}}),
        "list_threads" => json!({"type": "object", "properties": {"limit": {"type": "integer"}}}),
        "search_posts" => json!({
            "type": "object", "required": ["query"],
            "properties": {
                "query": {"type": "string"},
                "channel": {"type": "string"},
                "cursor_seq": {"type": "integer"},
                "limit": {"type": "integer"}
            }
        }),
        "read_thread" => json!({
            "type": "object", "required": ["root"],
            "properties": {"root": {"type": "string", "description": "Thread root post id"}}
        }),
        "read_post" => json!({
            "type": "object", "required": ["id"],
            "properties": {
                "id": {"type": "string", "description": "Post id"},
                "offset_chars": {"type": "integer"},
                "max_chars": {"type": "integer"}
            }
        }),
        "subscribe" => json!({
            "type": "object", "required": ["target_kind", "target"],
            "properties": {
                "target_kind": {"type": "string", "enum": ["channel", "thread"]},
                "target": {"type": "string"}
            }
        }),
        "unsubscribe" => json!({
            "type": "object", "required": ["target_kind", "target"],
            "properties": {
                "target_kind": {"type": "string", "enum": ["channel", "thread"]},
                "target": {"type": "string"}
            }
        }),
        _ => json!({"type": "object", "properties": {}}),
    }
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(|v| v.as_str()).map(Into::into)
}

fn arg_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key).and_then(|v| v.as_u64()).map(|v| v as u32)
}

fn target_kind(s: &str) -> Option<i16> {
    match s {
        "channel" => Some(0),
        "thread" => Some(1),
        _ => None,
    }
}

/// BoardError → adk 工具错误（Tool 组件；权限归 InvalidInput 语义上抛）。
fn adk_board_err(e: crate::error::BoardError) -> adk_core::AdkError {
    let (category, message) = match &e {
        crate::error::BoardError::Invalid(m) => (adk_core::ErrorCategory::InvalidInput, m.clone()),
        crate::error::BoardError::PermissionDenied { action, resource } => (
            adk_core::ErrorCategory::InvalidInput,
            format!("board permission denied: {action} on {resource}"),
        ),
        crate::error::BoardError::Storage(m) => (adk_core::ErrorCategory::Internal, m.clone()),
    };
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        category,
        "board.tool_error",
        message,
    )
}

#[async_trait::async_trait]
impl Tool for BoardTool {
    fn name(&self) -> &str {
        &self.op
    }

    fn description(&self) -> &str {
        description_of(&self.op)
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(schema_of(&self.op))
    }

    fn is_read_only(&self) -> bool {
        matches!(
            self.op.as_str(),
            "get_channels" | "list_threads" | "search_posts" | "read_thread" | "read_post"
        )
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        let store = &self.store;
        let id = &self.identity;
        let out: Value = match self.op.as_str() {
            "create_channel" => {
                let name = arg_str(&args, "channel_name")
                    .or_else(|| arg_str(&args, "name"))
                    .unwrap_or_default();
                let desc = arg_str(&args, "description");
                let (board_id, created) = store
                    .create_channel(id, &name, desc.as_deref(), true)
                    .await
                    .map_err(adk_board_err)?;
                json!({ "board_id": board_id.to_string(), "name": name, "created": created })
            }
            "upsert_channel" => {
                let name = arg_str(&args, "name").unwrap_or_default();
                let desc = arg_str(&args, "description").unwrap_or_default();
                store
                    .upsert_channel(id, &name, &desc)
                    .await
                    .map_err(adk_board_err)?;
                json!({ "updated": true, "name": name })
            }
            "post" | "append" => {
                let channel = arg_str(&args, "channel").unwrap_or_default();
                let text = arg_str(&args, "text").unwrap_or_default();
                let request_id = ctx.function_call_id().to_string();
                let input = crate::store::PostIn {
                    identity: id.clone(),
                    destination: PostDestination::Channel(channel),
                    payload: text,
                    request_id,
                    named_targets: Vec::new(),
                };
                let meta = if self.op == "post" {
                    store.post(input).await
                } else {
                    store.append(input).await
                }
                .map_err(adk_board_err)?;
                json!({
                    "seq": meta.seq,
                    "id": meta.id.to_string(),
                    "channel": meta.channel,
                    "root": meta.root.to_string(),
                    "duplicated_request": meta.duplicated_request,
                })
            }
            "get_channels" => {
                let limit = normalize_page_limit(arg_u32(&args, "limit"));
                let names_only = args
                    .get("names_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                // 权限自省（codex 一手形态，预留位）：当前全部会话可写可订阅，
                // 只读会话概念引入后由此字段收敛
                let permissions = json!({ "can_post": true, "can_subscribe": true });
                if names_only {
                    let names = store
                        .list_channel_names(id.user_id)
                        .await
                        .map_err(adk_board_err)?;
                    return Ok(json!({ "names": names, "permissions": permissions }));
                }
                let channels = store
                    .list_channels(id.user_id, None, limit)
                    .await
                    .map_err(adk_board_err)?;
                json!({ "channels": channels, "permissions": permissions })
            }
            "list_threads" => {
                let limit = normalize_page_limit(arg_u32(&args, "limit"));
                let threads = store
                    .list_threads(id.user_id, limit)
                    .await
                    .map_err(adk_board_err)?;
                json!({ "threads": threads })
            }
            "search_posts" => {
                let query = arg_str(&args, "query").unwrap_or_default();
                let channel = arg_str(&args, "channel");
                let cursor = args.get("cursor_seq").and_then(|v| v.as_i64());
                let limit = normalize_page_limit(arg_u32(&args, "limit"));
                let rows = store
                    .search_posts(id.user_id, &query, channel.as_deref(), cursor, limit)
                    .await
                    .map_err(adk_board_err)?;
                json!({ "posts": rows })
            }
            "read_thread" => {
                let root = arg_str(&args, "root")
                    .and_then(|s| Uuid::parse_str(&s).ok())
                    .unwrap_or_else(Uuid::nil);
                let rows = store
                    .read_thread(id.user_id, root)
                    .await
                    .map_err(adk_board_err)?;
                json!({ "root": root.to_string(), "posts": rows })
            }
            "read_post" => {
                let pid = arg_str(&args, "id")
                    .and_then(|s| Uuid::parse_str(&s).ok())
                    .unwrap_or_else(Uuid::nil);
                let offset = arg_u32(&args, "offset_chars")
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                let max_chars = normalize_max_chars(arg_u32(&args, "max_chars"));
                let (slice, next) = store
                    .read_post(id.user_id, pid, offset, max_chars)
                    .await
                    .map_err(adk_board_err)?;
                json!({ "id": pid.to_string(), "text": slice, "next_offset_chars": next })
            }
            "subscribe" | "unsubscribe" => {
                let kind = args
                    .get("target_kind")
                    .and_then(|v| v.as_str())
                    .and_then(target_kind)
                    .unwrap_or(0);
                let target = arg_str(&args, "target").unwrap_or_default();
                let board_id = store.ensure_user_board(id).await.map_err(adk_board_err)?;
                // SubscriptionState（codex 一手形态）：last_message_id 为增量读起点
                let state = if self.op == "subscribe" {
                    store
                        .subscribe(id, board_id, kind, target.clone())
                        .await
                        .map_err(adk_board_err)?
                } else {
                    store
                        .unsubscribe(id, board_id, kind, target.clone())
                        .await
                        .map_err(adk_board_err)?
                };
                json!({
                    "op": self.op,
                    "target_kind": kind,
                    "target": target,
                    "subscribed": state.subscribed,
                    "last_message_id": state.last_message_id,
                    "hint": "For incremental reads, resume from cursor_seq >= last_message_id",
                })
            }
            other => unreachable!("未知板工具 op：{other}"),
        };
        // 输出预算守卫：超 8KB 截断 JSON 文本（按字符边界安全切，保 cursor 字段在尾部）
        let text = serde_json::to_string(&out).unwrap_or_else(|_| "{}".into());
        if text.len() <= OUTPUT_BUDGET_BYTES {
            Ok(out)
        } else {
            let mut cut = OUTPUT_BUDGET_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            Ok(json!({
                "truncated": true,
                "hint": "Output exceeded the budget and was truncated; retry with a smaller limit or pagination",
                "text_head": &text[..cut],
            }))
        }
    }
}
