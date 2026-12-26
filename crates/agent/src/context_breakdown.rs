//! 上下文占用七桶分解（容量面板数据源，随 SSE `context_usage` 的 breakdown
//! 字段下发）。
//!
//! 口径与参照实现（context_breakdown 模块）一致：**占比按字符数（UTF-8 字节，
//! 与序列化体积、token 估算 chars_per_token 口径同源）请求前本地测量**，与
//! token 占用（used/window，provider usage）是两套并存口径；fail-open——
//! 分解是纯展示数据，任何一桶测量失败该桶记 0，不影响 run 主流程。
//!
//! 分桶映射（本项目结构 → 参照口径七桶；source key 与参照实现同款，前端
//! 按 source 映射文案）：
//! - `system_prompt`：compose_instruction 产物 − 工具指导段（含 BEHAVIOR_GUIDE /
//!   TOOL_RESULT_PRESENTATION / environment / SUBAGENT_HINTS 零头——分隔符
//!   与附加段归本桶，保证守恒式 system + tool == composed 全文长度）
//! - `tool_prompt`：BASE_INSTRUCTION 的工具纪律两节（Don't Waste Calls /
//!   Tool Discipline；裁剪版无 Shell Commands/File Downloads 节——prompts.rs
//!   裁剪注释锚定），BASE 是编译期常量 → OnceLock 缓存
//! - `meta_user_context`：恒 0（本项目无 volatile system 段；桶位保留对齐
//!   前端七桶文案——board 通知注入随 user turn 归 messages 桶）
//! - `skills`：skill 渐进披露指令块字符数（装配段经
//!   `adk_skill::build_skill_system_instruction` 同参测量传入；skill 域关闭 = 0；
//!   skill 正文按需 load_skill 进对话后自然计入 messages 桶）
//! - `system_tool_schemas` / `mcp_tool_schemas`：工具面 `declaration()` 序列化
//!   字节，按 `mcp__` 前缀分流（命名契约 mcp crate naming.rs 锚定）。
//!   请求前无 invocation ctx——用测量替身上下文（带会话 state 视图）枚举，
//!   与框架逐请求工具面同源（skill 激活态业务工具可正确解析）
//! - `messages`：会话事件历史**请求投影**字符（压缩边界前旧原文/tool_confirmation
//!   挂起提示/分支进度事件剔除、压缩摘要计入——对齐框架请求投影，见
//!   `projected_history_chars`）+ 本轮 user turn（board 注入后）
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;

use adk_core::{Content, Event, Part, ReadonlyContext, State, Toolset};
use wire::dto::ContextBreakdownItem;

pub const SRC_SYSTEM_PROMPT: &str = "system_prompt";
pub const SRC_META_USER_CONTEXT: &str = "meta_user_context";
pub const SRC_SKILLS: &str = "skills";
pub const SRC_TOOL_PROMPT: &str = "tool_prompt";
pub const SRC_SYSTEM_TOOL_SCHEMAS: &str = "system_tool_schemas";
pub const SRC_MCP_TOOL_SCHEMAS: &str = "mcp_tool_schemas";
pub const SRC_MESSAGES: &str = "messages";

/// BASE_INSTRUCTION 中的工具纪律小节标题（按此切段计入 tool_prompt 桶）。
const TOOL_SECTION_HEADS: [&str; 2] = ["## Don't Waste Calls", "## Tool Discipline"];

/// 工具指导段字符数（BASE_INSTRUCTION 是编译期常量，段落边界稳定 → OnceLock 缓存）。
pub fn tool_prompt_chars() -> usize {
    static CHARS: OnceLock<usize> = OnceLock::new();
    *CHARS.get_or_init(|| {
        let text = crate::prompts::BASE_INSTRUCTION;
        let mut total = 0usize;
        for head in TOOL_SECTION_HEADS {
            if let Some(start) = text.find(head) {
                let section = &text[start..];
                // 段落 = 标题行起，到下一个「行首 ## 」（或文末）为止
                let end = section[head.len()..]
                    .find("\n## ")
                    .map(|p| head.len() + p + 1)
                    .unwrap_or(section.len());
                total += section[..end].len();
            }
        }
        total
    })
}

/// 单个 part 的字符数（UTF-8 字节口径：文本按 len、二进制按 data 字节数、
/// JSON 载荷按序列化字节——与 token 估算的"序列化体积"口径同源）。
fn part_char_cost(part: &Part) -> usize {
    match part {
        Part::Thinking {
            thinking,
            signature,
        } => thinking.len() + signature.as_ref().map(|s| s.len()).unwrap_or(0),
        Part::Text { text } => text.len(),
        Part::InlineData {
            mime_type, data, ..
        } => mime_type.len() + data.len(),
        Part::FileData {
            mime_type,
            file_uri,
            ..
        } => mime_type.len() + file_uri.len(),
        Part::FunctionCall { name, args, .. } => name.len() + args.to_string().len(),
        Part::FunctionResponse {
            function_response, ..
        } => function_response.name.len() + function_response.response.to_string().len(),
        Part::ServerToolCall { server_tool_call } => server_tool_call.to_string().len(),
        Part::ServerToolResponse {
            server_tool_response,
        } => server_tool_response.to_string().len(),
        Part::EmbeddedResource { resource } => serde_json::to_string(resource)
            .map(|s| s.len())
            .unwrap_or(0),
    }
}

/// 单条 Content 的字符数（parts 求和）。
fn content_chars(c: &Content) -> usize {
    c.parts.iter().map(part_char_cost).sum()
}

/// 单条会话事件的字符数（llm_response.content 全 parts——工具调用 args 与
/// 工具结果 response 都在 parts 内，与请求投影同源）。
fn event_chars(e: &Event) -> usize {
    e.llm_response
        .content
        .as_ref()
        .map(content_chars)
        .unwrap_or(0)
}

/// messages 桶的历史投影字符（口径对齐框架请求投影——adk-runner context.rs
/// :146-262 的剔除逻辑在测量侧复刻；全量求和会把压缩边界前旧原文/挂起提示/
/// 分支进度事件计入，已不占请求上下文，压缩过的长会话恒高估且随压缩次数放大）：
/// 1. 压缩事件本身不计（其 `compacted_content` 摘要才是请求历史的开头——单独
///    计入，见下）；
/// 2. 流式 partial 事件不计（终态事件承载完整响应，持久化会话本无 partial——防御）；
/// 3. tool_confirmation 挂起提示不计（给调用方的通知，非模型轮）；
/// 4. 压缩边界前事件不计（`timestamp <= 最近 compaction.end_timestamp`——旧原文
///    物理保留但已被摘要替代）；
/// 5. 非本分支事件不计（`event_belongs_to_branch`——测量视角是根 run branch=""，
///    空分支匹配一切，调用保留与框架同形）；
/// 6. tool-branch 进度事件不计（fork 工具在其分支发布的中间态——调用方拿到的是
///    响应本体）。
///
/// 残留（登记不修）：压缩边界后保留事件里的 thinking part 未按框架投影剔除
/// （context.rs compacted_at 分支）——影响窗口极窄（边界与摘要事件之间），
/// 字符量级可忽略。
fn projected_history_chars(events: &[Event]) -> usize {
    // 倒序取最近一次压缩：边界 + 摘要字符（框架 context.rs:154-187 同款扫描——
    // 摘要以 compacted_content 开头进请求历史，是占上下文的）
    let latest = events
        .iter()
        .rev()
        .find_map(|e| e.actions.compaction.as_ref());
    let boundary = latest.map(|c| c.end_timestamp);
    let summary_chars = latest
        .map(|c| content_chars(&c.compacted_content))
        .unwrap_or(0);
    let call_ids = adk_core::history::function_call_ids(events);
    let kept: usize = events
        .iter()
        .filter(|e| {
            if e.actions.compaction.is_some()
                || e.llm_response.partial
                || e.actions.tool_confirmation.is_some()
            {
                return false;
            }
            if let Some(b) = boundary
                && e.timestamp <= b
            {
                return false;
            }
            if !adk_core::event_belongs_to_branch("", &e.branch) {
                return false;
            }
            if adk_core::history::is_tool_branch_event("", &e.branch, &call_ids) {
                return false;
            }
            true
        })
        .map(event_chars)
        .sum();
    summary_chars + kept
}

/// 会话 state 只读视图（测量替身用：一次 get 装载的快照）。
struct StateView {
    map: HashMap<String, serde_json::Value>,
}

impl State for StateView {
    fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.map.get(key).cloned()
    }
    fn set(&mut self, _key: String, _value: serde_json::Value) {}
    fn all(&self) -> HashMap<String, serde_json::Value> {
        self.map.clone()
    }
}

/// 测量替身上下文（ReadonlyContext）：请求前无 invocation ctx，工具面枚举
/// （`Toolset::tools(ctx)`）需要替身——身份三元组 + 会话 state 视图。state
/// 视图使 skill 激活态业务工具可被正确解析（SkillToolset resolve 读
/// `skill:active:` 键），与框架逐请求工具面同源。
pub(crate) struct MeasureCtx {
    app_name: String,
    user_id: String,
    session_id: String,
    state: Option<StateView>,
    turn: Content,
}

impl ReadonlyContext for MeasureCtx {
    fn invocation_id(&self) -> &str {
        "breakdown-measure"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        &self.user_id
    }
    fn app_name(&self) -> &str {
        &self.app_name
    }
    fn session_id(&self) -> &str {
        &self.session_id
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.turn
    }
    fn state(&self) -> Option<&dyn State> {
        self.state.as_ref().map(|s| s as &dyn State)
    }
}

/// 请求前七桶分解的**统一装配入口**（legacy `service::measure_breakdown` 与 native
/// `native_kernel::executor` 共用同源——两处各自拼 `BreakdownInputs` 会漂移）。
///
/// 会话快照一次装载：state 视图供工具面按 skill 激活态枚举 + 事件历史投影
/// `messages` 桶；读取失败按空会话继续（新会话首轮同形态，breakdown 缺历史只少
/// messages）。fail-open：逐桶 best-effort，绝不影响 run 主流程。
pub(crate) async fn measure_for_attempt(
    deps: &crate::deps::AgentDeps,
    identity: &adk_core::AdkIdentity,
    user_turn: &Content,
    team_tools: &crate::deps::TeamTools,
) -> Vec<ContextBreakdownItem> {
    use adk_session::SessionService as _;
    let snapshot = deps.sessions.get_for_identity(identity).await.ok();
    let state_view = snapshot
        .as_ref()
        .map(|s| adk_session::State::all(s.state()));
    let history_events = snapshot
        .as_ref()
        .map(|s| s.events().all())
        .unwrap_or_default();
    measure(BreakdownInputs {
        base_instruction: crate::prompts::assemble_base_instruction(deps.subagent.get().is_some()),
        skill_prompt_chars: team_tools.skill_prompt_chars,
        tools: team_tools.toolset.clone(),
        app_name: identity.app_name.as_ref().to_string(),
        user_id: identity.user_id.as_ref().to_string(),
        session_id: identity.session_id.as_ref().to_string(),
        state_view,
        history_events,
        user_turn: user_turn.clone(),
    })
    .await
}

/// 分解测量输入（service 层组装；字段语义见模块头注分桶映射）。
pub(crate) struct BreakdownInputs {
    /// 装配层基础指令（BASE [+ SUBAGENT_HINTS]，prompts::assemble_base_instruction
    /// 产出——与 build_context 同源）
    pub base_instruction: String,
    /// skill 渐进披露指令块字符数（装配段测量传入；skill 域关闭 = 0）
    pub skill_prompt_chars: u64,
    /// 聚合工具集（builtin + mcp + skill member）
    pub tools: Arc<dyn Toolset>,
    pub app_name: String,
    pub user_id: String,
    pub session_id: String,
    /// 会话 state 快照（None = 会话读取失败，工具面按未激活态枚举）
    pub state_view: Option<HashMap<String, serde_json::Value>>,
    /// 会话事件历史（本轮 user turn 之前——run_with_config 未调用，无重复计）
    pub history_events: Vec<Event>,
    /// 本轮 user turn（board 通知注入后）
    pub user_turn: Content,
}

/// 请求前测量分解（fail-open：逐桶 best-effort，失败记 0 不上抛——纯展示
/// 数据不得影响 run 主流程）。返回七桶定序条目（前端按 chars 降序或固定
/// 文案序展示均可，顺序 here 对齐参照实现内部枚举序）。
pub(crate) async fn measure(inp: BreakdownInputs) -> Vec<ContextBreakdownItem> {
    // ── stable：compose 产物拆 system_prompt / tool_prompt ──
    let composed = crate::prompts::compose_instruction(&inp.base_instruction).await;
    let stable_chars = composed.len();
    let tool_chars = tool_prompt_chars().min(stable_chars);
    let system_chars = stable_chars - tool_chars;
    // ── skills：装配段测量的渐进披露指令块（skill 域关闭 = 0）──
    let skills_chars = inp.skill_prompt_chars;
    // ── 工具面：替身 ctx 枚举 + mcp__ 前缀分流（Err = 工具面缺席，双 0）──
    let ctx = Arc::new(MeasureCtx {
        app_name: inp.app_name,
        user_id: inp.user_id,
        session_id: inp.session_id,
        state: inp.state_view.map(|map| StateView { map }),
        turn: Content::new("user"),
    });
    let mut sys_tool_chars = 0usize;
    let mut mcp_tool_chars = 0usize;
    if let Ok(tools) = inp.tools.tools(ctx).await {
        for t in tools {
            let decl = t.declaration();
            let cost = decl.to_string().len();
            if t.name().starts_with("mcp__") {
                mcp_tool_chars += cost;
            } else {
                sys_tool_chars += cost;
            }
        }
    }
    // ── messages：历史投影（压缩边界/分支/确认剔除——口径对齐框架请求投影）
    //    + 本轮 user turn ──
    let history_chars = projected_history_chars(&inp.history_events);
    let turn_chars = content_chars(&inp.user_turn);

    vec![
        item(SRC_SYSTEM_PROMPT, system_chars as u64),
        item(SRC_META_USER_CONTEXT, 0),
        item(SRC_SKILLS, skills_chars),
        item(SRC_TOOL_PROMPT, tool_chars as u64),
        item(SRC_SYSTEM_TOOL_SCHEMAS, sys_tool_chars as u64),
        item(SRC_MCP_TOOL_SCHEMAS, mcp_tool_chars as u64),
        item(SRC_MESSAGES, (history_chars + turn_chars) as u64),
    ]
}

fn item(source: &str, chars: u64) -> ContextBreakdownItem {
    ContextBreakdownItem {
        source: source.to_string(),
        chars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::Tool;

    /// 单工具假工具集（schema 测量分流测试用）。
    struct FakeTool {
        name: &'static str,
    }
    #[async_trait::async_trait]
    impl Tool for FakeTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "fake tool for breakdown measurement"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn adk_core::ToolContext>,
            _args: serde_json::Value,
        ) -> adk_core::Result<serde_json::Value> {
            Ok(serde_json::json!({}))
        }
    }

    #[async_trait::async_trait]
    impl adk_core::Toolset for FakeToolset {
        fn name(&self) -> &str {
            "fake"
        }
        async fn tools(
            &self,
            _ctx: Arc<dyn ReadonlyContext>,
        ) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
            Ok(self
                .names
                .iter()
                .map(|n| Arc::new(FakeTool { name: n }) as Arc<dyn Tool>)
                .collect())
        }
    }

    struct FakeToolset {
        names: Vec<&'static str>,
    }

    #[tokio::test]
    async fn seven_buckets_present_and_conserved() {
        // 守恒式：system_prompt + tool_prompt == composed 全文长度（分隔符与
        // 附加段归 system_prompt 桶）；七桶全部在位。
        let base = crate::prompts::assemble_base_instruction(false);
        let composed = crate::prompts::compose_instruction(&base).await;
        let inp = BreakdownInputs {
            base_instruction: base,
            skill_prompt_chars: 1_234,
            tools: Arc::new(FakeToolset {
                names: vec!["read_file", "mcp__srv__act"],
            }),
            app_name: "a".into(),
            user_id: "u".into(),
            session_id: "s".into(),
            state_view: None,
            history_events: vec![],
            user_turn: Content::new("user").with_text("hello"),
        };
        let out = measure(inp).await;
        assert_eq!(out.len(), 7, "七桶全部在位");
        let get = |s: &str| {
            out.iter()
                .find(|i| i.source == s)
                .unwrap_or_else(|| panic!("缺桶 {s}"))
                .chars as usize
        };
        // 守恒：system + tool == composed 全文（含 TOOL_RESULT_PRESENTATION /
        // environment 附加段——归 system_prompt 桶）
        assert_eq!(
            get(SRC_SYSTEM_PROMPT) + get(SRC_TOOL_PROMPT),
            composed.len(),
            "stable 拆分守恒"
        );
        assert_eq!(get(SRC_TOOL_PROMPT), tool_prompt_chars());
        assert!(get(SRC_TOOL_PROMPT) > 0, "工具纪律两节应非空");
        assert!(
            get(SRC_TOOL_PROMPT) < composed.len(),
            "工具段是 composed 真子集"
        );
        assert_eq!(get(SRC_SKILLS), 1_234);
        assert_eq!(get(SRC_META_USER_CONTEXT), 0, "本项目无 volatile system 段");
        // mcp__ 前缀分流：非 mcp 工具入 system 桶、mcp 工具入 mcp 桶
        assert!(get(SRC_SYSTEM_TOOL_SCHEMAS) > 0);
        assert!(get(SRC_MCP_TOOL_SCHEMAS) > 0);
        // messages = 本轮 turn（空历史）
        assert_eq!(get(SRC_MESSAGES), "hello".len());
    }

    #[tokio::test]
    async fn messages_counts_history_plus_turn_without_double_count() {
        // 历史事件（含工具调用/结果 parts）+ 本轮 turn；content=None 事件计 0。
        let mut ev = Event::new("e1");
        ev.llm_response.content = Some(Content::new("model").with_text("abcd"));
        let mut ev2 = Event::new("e2");
        ev2.llm_response.content = Some(Content {
            role: "user".into(),
            parts: vec![Part::FunctionCall {
                name: "shell".into(),
                args: serde_json::json!({"cmd": "ls"}),
                id: None,
                thought_signature: None,
            }],
        });
        let empty = Event::new("e3"); // content=None（usage-seed 行形态）计 0
        let inp = BreakdownInputs {
            base_instruction: crate::prompts::BASE_INSTRUCTION.into(),
            skill_prompt_chars: 0,
            tools: Arc::new(FakeToolset { names: vec![] }),
            app_name: "a".into(),
            user_id: "u".into(),
            session_id: "s".into(),
            state_view: None,
            history_events: vec![ev, ev2, empty],
            user_turn: Content::new("user").with_text("xy"),
        };
        let out = measure(inp).await;
        let get = |s: &str| {
            out.iter()
                .find(|i| i.source == s)
                .unwrap_or_else(|| panic!("缺桶 {s}"))
                .chars as usize
        };
        let expected = "abcd".len()
            + "shell".len()
            + serde_json::json!({"cmd": "ls"}).to_string().len()
            + "xy".len();
        assert_eq!(get(SRC_MESSAGES), expected);
    }

    #[tokio::test]
    async fn messages_projection_excludes_compacted_and_branch_events() {
        // 投影口径（对齐框架请求投影）：压缩边界前旧原文不计（已不占上下文）、
        // 摘要 compacted_content 计入（请求历史开头）、tool_confirmation 挂起
        // 提示与 tool-branch 进度事件不计、边界后事件正常计入。
        let t0 = chrono::Utc::now();
        let t1 = t0 + chrono::Duration::milliseconds(10);
        let t2 = t0 + chrono::Duration::milliseconds(20);
        // 压缩边界前旧轮次（user 提问 + model 回答——压缩后不再占上下文）
        let mut old1 = Event::new("old1");
        old1.timestamp = t0;
        old1.llm_response.content = Some(Content::new("user").with_text("old-ask"));
        let mut old2 = Event::new("old2");
        old2.timestamp = t1;
        old2.llm_response.content = Some(Content::new("model").with_text("old-reply"));
        // 压缩摘要事件（span 覆盖 [t0, t1]——旧原文全部被替代；content=None）
        let mut comp = Event::new("comp");
        comp.timestamp = t2;
        comp.actions.compaction = Some(adk_core::EventCompaction {
            start_timestamp: t0,
            end_timestamp: t1,
            compacted_content: Content::new("model").with_text("the-summary"),
        });
        // 边界后新轮次（保留）+ tool_confirmation 挂起提示（剔除）
        let mut fresh = Event::new("fresh");
        fresh.timestamp = t2 + chrono::Duration::milliseconds(1);
        fresh.llm_response.content = Some(Content::new("model").with_text("fresh-turn"));
        let mut confirm = Event::new("confirm");
        confirm.timestamp = fresh.timestamp;
        // 带内容——若未按投影剔除，字符会混入 messages 桶（断言才有效力）
        confirm.llm_response.content = Some(Content::new("user").with_text("held-note"));
        confirm.actions.tool_confirmation = Some(
            serde_json::from_value(serde_json::json!({
                "toolName": "shell",
                "args": {}
            }))
            .unwrap_or_else(|e| panic!("ToolConfirmationRequest 反序列化: {e}")),
        );
        // fork 工具分支进度事件（branch=tool@call-id 且 call-id 在历史 call ids
        // 内——调用方拿到的是响应本体，进度事件不计）
        let mut fork_call = Event::new("fork-call");
        fork_call.timestamp = fresh.timestamp;
        fork_call.llm_response.content = Some(Content {
            role: "model".into(),
            parts: vec![Part::FunctionCall {
                name: "subagent".into(),
                args: serde_json::json!({}),
                id: Some("call-9".into()),
                thought_signature: None,
            }],
        });
        let mut progress = Event::new("progress");
        progress.timestamp = fresh.timestamp;
        progress.branch = "subagent@call-9".into();
        progress.llm_response.content = Some(Content::new("model").with_text("progress-note"));
        let inp = BreakdownInputs {
            base_instruction: crate::prompts::BASE_INSTRUCTION.into(),
            skill_prompt_chars: 0,
            tools: Arc::new(FakeToolset { names: vec![] }),
            app_name: "a".into(),
            user_id: "u".into(),
            session_id: "s".into(),
            state_view: None,
            history_events: vec![old1, old2, comp, fresh, confirm, fork_call, progress],
            user_turn: Content::new("user").with_text("now"),
        };
        let out = measure(inp).await;
        let get = |s: &str| {
            out.iter()
                .find(|i| i.source == s)
                .unwrap_or_else(|| panic!("缺桶 {s}"))
                .chars as usize
        };
        let expected = "the-summary".len()
            + "fresh-turn".len()
            + "subagent".len()
            + serde_json::json!({}).to_string().len()
            + "now".len();
        assert_eq!(
            get(SRC_MESSAGES),
            expected,
            "压缩前旧原文/挂起提示/进度事件不计，摘要+边界后事件+本轮计入"
        );
    }

    #[tokio::test]
    async fn toolset_failure_fails_open_with_zero_buckets() {
        // 工具面枚举失败（Err）→ 工具双桶记 0，其余桶照常（fail-open 语义）。
        struct ErrToolset;
        #[async_trait::async_trait]
        impl adk_core::Toolset for ErrToolset {
            fn name(&self) -> &str {
                "err"
            }
            async fn tools(
                &self,
                _ctx: Arc<dyn ReadonlyContext>,
            ) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
                Err(adk_core::AdkError::internal(
                    adk_core::ErrorComponent::Tool,
                    "toolset.enumerate",
                    "工具面枚举失败（测试注入）",
                ))
            }
        }
        let inp = BreakdownInputs {
            base_instruction: crate::prompts::BASE_INSTRUCTION.into(),
            skill_prompt_chars: 0,
            tools: Arc::new(ErrToolset),
            app_name: "a".into(),
            user_id: "u".into(),
            session_id: "s".into(),
            state_view: None,
            history_events: vec![],
            user_turn: Content::new("user").with_text("hi"),
        };
        let out = measure(inp).await;
        let get = |s: &str| {
            out.iter()
                .find(|i| i.source == s)
                .unwrap_or_else(|| panic!("缺桶 {s}"))
                .chars as usize
        };
        assert_eq!(get(SRC_SYSTEM_TOOL_SCHEMAS), 0);
        assert_eq!(get(SRC_MCP_TOOL_SCHEMAS), 0);
        assert!(get(SRC_SYSTEM_PROMPT) > 0, "其余桶不受影响");
        assert_eq!(get(SRC_MESSAGES), "hi".len());
    }

    #[test]
    fn tool_prompt_chars_measures_both_sections() {
        let n = tool_prompt_chars();
        assert!(n > 0, "工具纪律两节应非空");
        assert!(
            n < crate::prompts::BASE_INSTRUCTION.len(),
            "工具段应是 BASE 的真子集"
        );
        for head in TOOL_SECTION_HEADS {
            assert!(
                crate::prompts::BASE_INSTRUCTION.contains(head),
                "BASE_INSTRUCTION 应含小节 {head}"
            );
        }
    }

    #[test]
    fn state_view_roundtrip() {
        // state 视图：get 命中快照键（skill 激活态解析依赖面）。
        let mut map = HashMap::new();
        map.insert("skill:active:demo".to_string(), serde_json::json!({"v": 1}));
        let view = StateView { map };
        assert!(view.get("skill:active:demo").is_some());
        assert!(view.get("absent").is_none());
    }
}
