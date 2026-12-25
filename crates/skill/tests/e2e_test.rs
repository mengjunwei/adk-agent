//! skill 域端到端集成测试（skill 计划 Task 6）：管理面 → 物化写穿 → 工具集装配
//! → 渐进披露激活 → 资源穿越防护三链收官。
//!
//! - 链一 `e2e_install_activate_load_resource_guard`：admin create（allowed-tools
//!   引用快照工具，禁用态安装）→ set_enabled(true) 写穿 → build_skill_toolset
//!   装配 → 三核心工具 → 工具面 list_skills 列出 → load_skill 激活（state_delta
//!   经 FakeCtx 往返，runtime_test 同款形态）→ 快照工具 alpha 浮现 →
//!   load_skill_resource 请求 `../escape` → 框架穿越防护拒绝（锁定源码
//!   progressive.rs:589-623 行为端到端实证——validate_resource_path 词法组件
//!   检查 ParentDir 即拒，错误形态 "resource path must be a relative path ..."）
//! - 链二 `e2e_disable_removes_surface`：set_enabled(false)（先行后删）→
//!   reconcile → 重建 toolset → 空索引 None 路径（三工具随面消失）
//! - 链三 `e2e_reconcile_converges_across_restart`：手删物化文件模拟"另一节点
//!   写库、本节点未物化"（DB 单源 + 物化缓存漂移）→ 重建服务实例（重启语义）
//!   → reconcile → 文件恢复（内容级对账）+ toolset 恢复完整（cluster 多节点
//!   收敛语义实证）
//!
//! 夹具：临时文件 SQLite + db-migration 真迁移 + tempfile 物化根（admin_test/
//! runtime_test 同款口径：内存库在 db-core 读写双池下每连接独立会拿空库）。
//! 上下文假实现形态对标框架 progressive.rs 内测 TestContext（state 往返 +
//! actions Mutex）。断言形态纪律：panic! 宏 / unwrap_or_else(panic!) /
//! match Err 臂，禁 unwrap/expect。
use adk_core::{CallbackContext, Content, EventActions, ReadonlyContext, State, Tool, ToolContext};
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
        "mock platform tool for skill e2e tests"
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
    let file = parent.join("adk-skill-e2e.db");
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

/// 基础夹具：真 sqlite + 真迁移 + tempfile 物化根（guard 保活）+ 空管理服务。
/// 返回（db 句柄——链三重启语义重建服务实例复用，服务，物化根 TempDir——
/// drop 即清理整棵物化树与夹具 DB 文件，租户 id）。
/// 夹具：(写连接, 服务, 物化根, 租户, 团队, 属主)。
async fn base_setup() -> (
    db_core::Database,
    SkillAdminService,
    tempfile::TempDir,
    Uuid,
    Uuid,
    Uuid,
) {
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("物化临时目录创建失败: {e}"));
    let db = connect_db(root.path()).await;
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let svc = SkillAdminService::new(
        db.clone(),
        SkillSection::default(),
        root.path().to_path_buf(),
        None,
    );
    (db, svc, root, tenant, team, owner)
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
        "---\nname: {name}\ndescription: Demo skill for e2e tests\nallowed-tools:\n{tools}\n---\nBody of {name}.\n"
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
    let mut names: Vec<String> = tools
        .iter()
        .map(|t| t.name().to_string())
        .collect::<Vec<_>>();
    names.sort();
    names
}

// ============ 链一：安装 → enable → 装配 → list → 激活浮现 → 资源穿越防护 ============

#[tokio::test]
async fn e2e_install_activate_load_resource_guard() {
    let (_db, svc, root, tenant, team, owner) = base_setup().await;
    let content = skill_with_tools("guard-demo", &["alpha"]);

    // ① admin create：allowed-tools 引用快照工具 alpha，禁用态安装（不写物化文件）
    let id = svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "guard-demo".into(),

                display_name: "guard-demo".to_string(),
                content: content.clone(),
                enabled: false,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    assert!(
        !svc.materialized_path(team, id).exists(),
        "禁用态安装不应写物化文件"
    );

    // ② enable：写穿链（期望文件出现方向——先文件后行）
    svc.set_enabled(tenant, id, true)
        .await
        .unwrap_or_else(|e| panic!("enable 失败: {e}"));
    let path = svc.materialized_path(team, id);
    assert!(path.exists(), "启用后物化文件应存在：{}", path.display());

    // ③ build_skill_toolset（Task 5 装配形态）→ 三核心工具
    let out = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("装载失败: {e}"));
    let toolset = out.unwrap_or_else(|| panic!("非空租户应返回 Some(toolset)"));
    let ctx1 = Arc::new(FakeCtx::new());
    let tools = toolset
        .tools(ctx1.clone())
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

    // ④ 工具面 list_skills 列出 guard-demo
    let list = tool_by_name(&tools, "list_skills");
    let listed = list
        .execute(ctx1.clone(), serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("list_skills 不应报错: {e}"));
    let arr = listed
        .as_array()
        .unwrap_or_else(|| panic!("list_skills 应返回数组，实际：{listed}"));
    assert!(
        arr.iter().any(|s| s["name"] == "guard-demo"),
        "list_skills 应列出 guard-demo，实际：{arr:?}"
    );

    // ⑤ load_skill 激活 → 激活记录经 actions().state_delta 产出，灌回新 ctx 的
    //    state 复现"下一模型轮"（runtime_test 同款形态）→ 快照工具 alpha 浮现
    let load = tool_by_name(&tools, "load_skill");
    let loaded = load
        .execute(
            ctx1.clone(),
            serde_json::json!({"skill_name": "guard-demo"}),
        )
        .await
        .unwrap_or_else(|e| panic!("load_skill 激活不应失败: {e}"));
    assert_eq!(loaded["skillName"], "guard-demo", "激活回包应携带 skill 名");
    let key = adk_skill::SkillToolset::activation_state_key(FAKE_AGENT);
    let activation = ctx1
        .actions_snapshot()
        .state_delta
        .get(&key)
        .cloned()
        .unwrap_or_else(|| panic!("激活后 state_delta 应含键 {key}"));
    let ctx2 = Arc::new(FakeCtx::with_state(key, activation));
    let activated = toolset
        .tools(ctx2.clone())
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

    // ⑥ 资源穿越防护：`../escape` 首组件即 ParentDir，框架 validate_resource_path
    //    （progressive.rs:605-621）词法检查即拒——resource_path（:589-603）同链
    //    兜 symlink 后的 canonicalize 前缀核对；此处端到端实证错误形态
    let res = tool_by_name(&activated, "load_skill_resource");
    let outcome = res
        .execute(
            ctx2,
            serde_json::json!({"skill_name": "guard-demo", "file_path": "../escape"}),
        )
        .await;
    let err = match outcome {
        Err(e) => e,
        Ok(v) => panic!("穿越路径 ../escape 应被框架防护拒绝，实际成功回包：{v}"),
    };
    assert!(
        err.message.contains("resource path"),
        "拒绝错误应为资源路径校验形态（resource path ...），实际：{}",
        err.message
    );
}

// ============ 链二：disable → reconcile → 重建 toolset 收面 ============

#[tokio::test]
async fn e2e_disable_removes_surface() {
    let (_db, svc, root, tenant, team, owner) = base_setup().await;
    let content = skill_with_tools("temp-loader", &["alpha"]);
    let id = svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "temp-loader".into(),

                display_name: "temp-loader".to_string(),
                content: content.clone(),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));

    // 前置确认：装配面在（三核心工具）
    let out = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("装载失败: {e}"));
    assert!(out.is_some(), "启用态重建应有工具面");
    let ctx = Arc::new(FakeCtx::new());
    let tools = out
        .unwrap_or_else(|| panic!("前置面应存在"))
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
        "前置：三核心工具应在面"
    );

    // disable：先行后删（期望文件消失方向）
    svc.set_enabled(tenant, id, false)
        .await
        .unwrap_or_else(|e| panic!("disable 失败: {e}"));
    let path = svc.materialized_path(team, id);
    assert!(!path.exists(), "禁用后物化文件应删除：{}", path.display());

    // reconcile（计划链显式步骤：disable → reconcile → 重建）
    svc.reconcile()
        .await
        .unwrap_or_else(|e| panic!("reconcile 不应报错: {e}"));

    // 重建 toolset：空索引 None 路径——三工具随面消失（零 skill 零工具面，不空挂）
    let rebuilt = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("重建装载不应报错: {e}"));
    assert!(
        rebuilt.is_none(),
        "禁用后重建应走空索引 None 路径（工具面收空）"
    );
}

// ============ 链三：手删物化文件 → 重启对账 → toolset 恢复完整 ============

#[tokio::test]
async fn e2e_reconcile_converges_across_restart() {
    let (db, svc, root, tenant, team, owner) = base_setup().await;
    let content = skill_with_tools("conv-demo", &["alpha"]);
    let _id = svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "conv-demo".into(),

                display_name: "conv-demo".to_string(),
                content: content.clone(),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));

    // 手删物化文件：模拟"另一节点写库、本节点未物化"（DB 单源 + 物化缓存漂移）
    let conv_id = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list: {e}"))
        .into_iter()
        .find(|d| d.slug == "conv-demo")
        .and_then(|d| Uuid::parse_str(&d.id).ok())
        .unwrap_or_else(|| panic!("conv-demo row"));
    let path = svc.materialized_path(team, conv_id);
    std::fs::remove_file(&path).unwrap_or_else(|e| panic!("手删物化文件失败: {e}"));
    assert!(!path.exists(), "前置：手删后文件应不存在");

    // 重启语义：重建服务实例（同 db 同物化根——重启后新服务）→ 启动对账
    let restarted =
        SkillAdminService::new(db, SkillSection::default(), root.path().to_path_buf(), None);
    restarted
        .reconcile()
        .await
        .unwrap_or_else(|e| panic!("reconcile 不应报错: {e}"));

    // 内容级对账：文件恢复且逐字节等值 DB content
    assert!(path.exists(), "对账后物化文件应恢复：{}", path.display());
    let restored =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("恢复文件回读失败: {e}"));
    assert_eq!(restored, content, "对账重写应逐字节等值 DB content");

    // toolset 恢复完整：Some + 三核心工具 + list_skills 列出（cluster 多节点收敛语义实证）
    let out = build_skill_toolset(
        root.path(),
        team,
        snapshot_registry(),
        &SkillSection::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("重建装载不应报错: {e}"));
    let toolset = out.unwrap_or_else(|| panic!("对账后 toolset 应恢复完整"));
    let ctx = Arc::new(FakeCtx::new());
    let tools = toolset
        .tools(ctx.clone())
        .await
        .unwrap_or_else(|e| panic!("tools 不应报错: {e}"));
    assert_eq!(
        tool_names(&tools),
        vec![
            "list_skills".to_string(),
            "load_skill".to_string(),
            "load_skill_resource".to_string(),
        ],
        "对账后应恰有三核心工具"
    );
    let list = tool_by_name(&tools, "list_skills");
    let listed = list
        .execute(ctx, serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("list_skills 不应报错: {e}"));
    let arr = listed
        .as_array()
        .unwrap_or_else(|| panic!("list_skills 应返回数组，实际：{listed}"));
    assert!(
        arr.iter().any(|s| s["name"] == "conv-demo"),
        "对账后 list_skills 应列出 conv-demo，实际：{arr:?}"
    );
}
