//! SkillToolset 组装集成测试：tenant 索引装载 / PlatformToolRegistry 快照解析 /
//! 渐进披露激活端到端 / Permissive 容忍未知工具。
//!
//! 夹具：临时文件 SQLite + db-migration 真迁移 + tempfile 物化目录（admin_test
//! 同款口径：内存库在 db-core 读写双池下每连接独立会拿空库）。
//!
//! 上下文假实现形态对标框架 progressive.rs 内测 TestContext（state 往返 +
//! actions Mutex）：load_skill 激活记录写 `ctx.actions().state_delta`，测试
//! 把该值灌回新假 ctx 的 state 后再调 `tools(ctx)` 复现"下一模型轮浮现"语义。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律
//! unwrap_or_else(|e| panic!("...: {e}")) 或 is_err()/matches! 形态透出。
use adk_core::{
    CallbackContext, Content, EventActions, ReadonlyContext, State, Tool, ToolContext, ToolRegistry,
};
use serde_json::Value;
use skill::{
    PlatformToolRegistry, SkillAdminService, SkillInput, SkillSection, build_skill_toolset,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

// ============ 工具假实现（MockTool 名字表） ============

struct MockTool {
    tool_name: &'static str,
}

#[async_trait::async_trait]
impl Tool for MockTool {
    fn name(&self) -> &str {
        self.tool_name
    }
    fn description(&self) -> &str {
        "mock platform tool for skill snapshot tests"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(Value::Null)
    }
}

// ============ 上下文假实现（对标框架 TestContext 形态） ============

#[derive(Default)]
struct FakeState {
    values: HashMap<String, Value>,
}

impl State for FakeState {
    fn get(&self, key: &str) -> Option<Value> {
        self.values.get(key).cloned()
    }
    fn set(&mut self, key: String, value: Value) {
        self.values.insert(key, value);
    }
    fn all(&self) -> HashMap<String, Value> {
        self.values.clone()
    }
}

/// agent_name 假实现固定 "fake-agent"——激活 state 键随之固定，可预测。
const FAKE_AGENT: &str = "fake-agent";

struct FakeCtx {
    state: FakeState,
    actions: Mutex<EventActions>,
    user_content: Content,
}

impl FakeCtx {
    fn new() -> Self {
        Self {
            state: FakeState::default(),
            actions: Mutex::new(EventActions::default()),
            user_content: Content::new("user").with_text("test"),
        }
    }
    /// 携带预置 state 构造（模拟激活记录经 session state 进入下一轮）。
    fn with_state(key: String, value: Value) -> Self {
        let mut state = FakeState::default();
        state.set(key, value);
        Self {
            state,
            actions: Mutex::new(EventActions::default()),
            user_content: Content::new("user").with_text("test"),
        }
    }
    fn actions_snapshot(&self) -> EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl ReadonlyContext for FakeCtx {
    fn invocation_id(&self) -> &str {
        "invocation"
    }
    fn agent_name(&self) -> &str {
        FAKE_AGENT
    }
    fn user_id(&self) -> &str {
        "user"
    }
    fn app_name(&self) -> &str {
        "app"
    }
    fn session_id(&self) -> &str {
        "session"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.user_content
    }
    fn state(&self) -> Option<&dyn State> {
        Some(&self.state)
    }
}

#[async_trait::async_trait]
impl CallbackContext for FakeCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl ToolContext for FakeCtx {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> EventActions {
        self.actions_snapshot()
    }
    fn set_actions(&self, actions: EventActions) {
        let mut guard = self
            .actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = actions;
    }
    async fn search_memory(&self, _query: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(Vec::new())
    }
}

// ============ 夹具 ============

/// 临时文件 SQLite + 真迁移（skills 表 DDL 就绪）。
/// DB 文件落 `parent`（夹具 TempDir 根）内随 guard drop 自动清理——测试进程
/// 退出时若连接池句柄仍占用（Windows unlink 语义），该单文件由 tempfile
/// 静默放弃删除，其余物化树不受影响。
async fn connect_db(parent: &std::path::Path) -> db_core::Database {
    let file = parent.join("adk-skill-runtime.db");
    // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠并以 sqlite:/// 引导绝对路径
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    db
}

/// 服务夹具：预置 contents 中每个 (slug, content) skill，返回
/// （服务，物化根 TempDir——drop 即清理整棵物化树与夹具 DB 文件，团队 id——
/// skill 行按团队归属，工具集装载同口径）。
async fn setup_with_skills(
    contents: &[(&str, &str)],
) -> (SkillAdminService, tempfile::TempDir, Uuid) {
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("物化临时目录创建失败: {e}"));
    let db = connect_db(root.path()).await;
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let svc = SkillAdminService::new(db, SkillSection::default(), root.path().to_path_buf(), None);
    for (slug, content) in contents {
        svc.create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: (*slug).into(),

                display_name: (*slug).to_string(),
                content: (*content).into(),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("预置 skill {slug} 失败: {e}"));
    }
    (svc, root, team)
}

/// 平台静态工具面快照（alpha/beta 两工具）。
fn snapshot_registry() -> Arc<PlatformToolRegistry> {
    let mut snapshot: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    snapshot.insert("alpha".into(), Arc::new(MockTool { tool_name: "alpha" }));
    snapshot.insert("beta".into(), Arc::new(MockTool { tool_name: "beta" }));
    Arc::new(PlatformToolRegistry::new(snapshot))
}

/// 声明 allowed-tools 的 skill 内容样例。
fn skill_with_tools(name: &str, allowed: &[&str]) -> String {
    let tools = allowed
        .iter()
        .map(|t| format!("  - {t}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "---\nname: {name}\ndescription: Demo skill for runtime tests\nallowed-tools:\n{tools}\n---\nBody of {name}.\n"
    )
}

/// 从工具面按名取工具。
fn tool_by_name(tools: &[Arc<dyn Tool>], name: &str) -> Arc<dyn Tool> {
    tools
        .iter()
        .find(|t| t.name() == name)
        .cloned()
        .unwrap_or_else(|| panic!("工具 {name} 应在工具面中"))
}

/// 工具面名单（排序）。
fn tool_names(tools: &[Arc<dyn Tool>]) -> Vec<String> {
    let mut names = tools
        .iter()
        .map(|t| t.name().to_string())
        .collect::<Vec<_>>();
    names.sort();
    names
}

// ============ 测试 ============

/// 空 tenant（零 skill）→ Ok(None)：零 skill 零工具面，不空挂三工具。
#[tokio::test]
async fn empty_tenant_returns_none() {
    let (_svc, root, team) = setup_with_skills(&[]).await;
    let out = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("空租户装载不应报错: {e}"));
    assert!(
        out.is_none(),
        "零 skill 租户应返回 None，实际：{:?}",
        out.is_some()
    );
}

/// 非空 tenant → Some(toolset)，tools(ctx) 含三核心工具名。
#[tokio::test]
async fn nonempty_tenant_builds_toolset_with_three_tools() {
    let (_svc, root, team) = setup_with_skills(&[(
        "alpha-loader",
        &skill_with_tools("alpha-loader", &["alpha"]),
    )])
    .await;
    let out = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("非空租户装载不应报错: {e}"));
    let toolset = out.unwrap_or_else(|| panic!("非空租户应返回 Some(toolset)"));
    let ctx = Arc::new(FakeCtx::new());
    let tools = toolset
        .tools(ctx)
        .await
        .unwrap_or_else(|e| panic!("tools 不应报错: {e}"));
    assert_eq!(
        tool_names(&tools),
        vec![
            "list_skills".to_string(),
            "load_skill".to_string(),
            "load_skill_resource".to_string(),
        ],
        "未激活时应恰有三核心工具"
    );
}

/// PlatformToolRegistry 快照解析：命中 Some / 未命中 None / available_tools 排序全列。
#[test]
fn registry_resolves_snapshot_tools() {
    let registry = snapshot_registry();
    let alpha = registry
        .resolve("alpha")
        .unwrap_or_else(|| panic!("快照内 alpha 应可解析"));
    assert_eq!(alpha.name(), "alpha");
    assert!(registry.resolve("gamma").is_none(), "快照外 gamma 不应解析");
    assert_eq!(
        registry.available_tools(),
        vec!["alpha".to_string(), "beta".to_string()],
        "available_tools 应排序全列快照键"
    );
}

/// 激活浮现端到端：load_skill execute → 激活记录进 state_delta → 灌回 state 后
/// tools(ctx) 追加声明且快照在册的 alpha。
#[tokio::test]
async fn skill_load_activates_declared_tool() {
    let (_svc, root, team) = setup_with_skills(&[(
        "alpha-loader",
        &skill_with_tools("alpha-loader", &["alpha"]),
    )])
    .await;
    let out = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("装载不应报错: {e}"));
    let toolset = out.unwrap_or_else(|| panic!("非空租户应返回 Some(toolset)"));

    let ctx1 = Arc::new(FakeCtx::new());
    let tools = toolset
        .tools(ctx1.clone())
        .await
        .unwrap_or_else(|e| panic!("tools 不应报错: {e}"));
    let load = tool_by_name(&tools, "load_skill");
    let loaded = load
        .execute(
            ctx1.clone(),
            serde_json::json!({"skill_name": "alpha-loader"}),
        )
        .await
        .unwrap_or_else(|e| panic!("load_skill 激活不应失败: {e}"));
    assert_eq!(
        loaded["skillName"], "alpha-loader",
        "激活回包应携带 skill 名"
    );

    // 激活记录经 actions().state_delta 产出（框架语义），灌回新 ctx 的 state
    // 复现"下一模型轮"。
    let key = adk_skill::SkillToolset::activation_state_key(FAKE_AGENT);
    let delta = ctx1.actions_snapshot().state_delta;
    let activation = delta
        .get(&key)
        .cloned()
        .unwrap_or_else(|| panic!("激活后 state_delta 应含键 {key}"));
    let ctx2 = Arc::new(FakeCtx::with_state(key, activation));
    let activated = toolset
        .tools(ctx2)
        .await
        .unwrap_or_else(|e| panic!("激活后 tools 不应报错: {e}"));
    assert_eq!(
        tool_names(&activated),
        vec![
            "alpha".to_string(),
            "list_skills".to_string(),
            "load_skill".to_string(),
            "load_skill_resource".to_string(),
        ],
        "激活后应浮现快照内声明工具 alpha"
    );
}

/// Permissive 容忍：声明快照外工具的 skill 仍可激活，未知工具不追加进工具面。
#[tokio::test]
async fn validation_permissive_tolerates_unknown_tool() {
    let (_svc, root, team) = setup_with_skills(&[(
        "unknown-decl",
        &skill_with_tools("unknown-decl", &["not-in-snapshot"]),
    )])
    .await;
    let out = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("装载不应报错: {e}"));
    let toolset = out.unwrap_or_else(|| panic!("非空租户应返回 Some(toolset)"));

    let ctx1 = Arc::new(FakeCtx::new());
    let tools = toolset
        .tools(ctx1.clone())
        .await
        .unwrap_or_else(|e| panic!("tools 不应报错: {e}"));
    let load = tool_by_name(&tools, "load_skill");
    let loaded = load
        .execute(
            ctx1.clone(),
            serde_json::json!({"skill_name": "unknown-decl"}),
        )
        .await
        .unwrap_or_else(|e| panic!("Permissive 下声明未知工具的 skill 激活不应被拒: {e}"));
    assert_eq!(loaded["skillName"], "unknown-decl", "激活应成功");

    let key = adk_skill::SkillToolset::activation_state_key(FAKE_AGENT);
    let activation = ctx1
        .actions_snapshot()
        .state_delta
        .get(&key)
        .cloned()
        .unwrap_or_else(|| panic!("激活后 state_delta 应含键 {key}"));
    let ctx2 = Arc::new(FakeCtx::with_state(key, activation));
    let activated = toolset
        .tools(ctx2)
        .await
        .unwrap_or_else(|e| panic!("激活后 tools 不应报错: {e}"));
    assert_eq!(
        tool_names(&activated),
        vec![
            "list_skills".to_string(),
            "load_skill".to_string(),
            "load_skill_resource".to_string(),
        ],
        "未知工具不追加——工具面仍恰为三核心"
    );
}
