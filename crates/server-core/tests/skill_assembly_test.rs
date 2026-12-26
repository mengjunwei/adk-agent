//! skill 装配接线测试（二期 skill P2 Task 5）：kill switch 三断面（enabled=false
//! 零装配——admin 服务不建/工具集不进 CombinedToolset/capabilities 不带）/
//! enabled 三接线（admin 就绪 + reconcile 幂等 + capabilities 上报 + 工具集
//! member）/ 物化根不可创建 panic + 对账写失败 panic（配置级故障纪律同一 panic
//! 出口，build_schedule_store 同款）/ 空租户形态（零 skill 无 member 但
//! capabilities 仍上报——能力位表态"域开启"非"有 skill"）/ install 后重装载
//! 路径（重建函数验证——热重建触发挂后续接线，deviations ⑥）/ build Err 仍上报
//! 能力位（T5 评审 I-2 裁决锁定——warn 忽略 member 不进而 caps_ready 不变）。
//!
//! 可达面裁定：CombinedToolset.members 与 DomainServices 均 pub(crate)（集成测试
//! 不可见），工具集 member 追加与 capabilities 上报同点同源（build_domain_services
//! skill 装配段一次判定），capabilities 经 /health 是装配完成的可观测出口——
//! member 直断以函数级 build_skill_toolset 断言 + serve 链 capabilities 断言组合
//! 覆盖（goal_assembly_test 同款形态）。
//!
//! env 纪律：本文件 serve 链仅依赖 ADK_MASTER_KEY（各用例同值，经 SERVE_LOCK 串行
//! 后无并行 race）；ADK_DATA_DIR 由各 serve 用例经 set_temp_data_dir 指到独立临时
//! 目录——P4 默认翻转后 serve_solo 恒装配 native runs 池，未设 env 会落 ./data 固定
//! 路径，并行 serve 用例冷建同一 `adk-runs.db` 双池撞锁（SQLITE_BUSY，与
//! goal/subagent/serve 三文件同构，评审 H-1 同类补修）。
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect。
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use adk_core::{CallbackContext, Content, EventActions, ReadonlyContext, State, Tool, ToolContext};
use config::{AppConfig, DatabaseSection, SkillSection};
use sea_orm::{ActiveModelTrait, Set};
use serde_json::{Value, json};
use skill::{PlatformToolRegistry, SkillAdminService, SkillInput, build_skill_toolset};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 夹具辅助（goal_assembly_test / skill runtime_test 形态对标）
// ---------------------------------------------------------------------------

fn temp_dsn(tag: &str) -> String {
    let dir = std::env::temp_dir().join(format!("adk-skill-asm-{tag}-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    format!(
        "sqlite://{}/data.db?mode=rwc",
        dir.display().to_string().replace('\\', "/")
    )
}

/// 临时物化根（temp_dir + 随机段，不依赖 tempfile crate——goal 夹具同款口径）。
fn temp_root(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("adk-skill-asm-root-{tag}-{}", Uuid::now_v7()))
}

fn solo_cfg(dsn: String, skill: SkillSection) -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.server.listen = "127.0.0.1:0".into();
    cfg.database = Some(DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    });
    cfg.skill = skill;
    cfg
}

fn skill_enabled_section(root: &std::path::Path) -> SkillSection {
    SkillSection {
        enabled: true,
        materialize_dir: Some(root.to_string_lossy().to_string()),
        ..SkillSection::default()
    }
}

async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .ok()
        .unwrap_or_else(|| panic!("连接失败"));
    let req = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
    tokio::io::AsyncWriteExt::write_all(&mut stream, req.as_bytes())
        .await
        .ok();
    let mut buf = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut buf)
        .await
        .ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

/// 版式拷贝 goal_assembly_test 的 env 惯例（edition 2024 起 env 变更为 unsafe）。
#[allow(unsafe_code)]
fn set_env(k: &str, v: &str) {
    // SAFETY：经 SERVE_LOCK 串行后无并发读取同键
    unsafe { std::env::set_var(k, v) }
}

/// run store 数据目录指到临时位置（ADK_DATA_DIR 未设时 native 池落 ./data 固定
/// 路径——测试 cwd 产物不入仓库目录，goal/subagent/serve 三文件同款惯例）。
#[allow(unsafe_code)]
fn set_temp_data_dir() {
    let dir = std::env::temp_dir().join(format!("adk-skill-data-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).ok();
    set_env("ADK_DATA_DIR", &dir.to_string_lossy());
}

/// serve 全链用例进程内串行锁（配合各自独立的临时 ADK_DATA_DIR：串行域 =
/// env 写入 → serve → join 收尾，杜绝 env 竞争与同库双池；`disabled_section_zero_
/// assembly` 的函数级段与 `materialize/reconcile/toolset_member` 直连面自带独立
/// 临时库，不入锁也不受影响）。
static SERVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 造 tenants 父行（serve 链 default_tenant 取首行——预置 skill 行租户锚点）。
async fn seed_tenant(db: &db_core::Database) -> Uuid {
    let tenant = Uuid::now_v7();
    let row = db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(None),
        name: Set("skill-asm-t".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),

        status: Set(1),
    };
    row.insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("造租户行失败: {e}"));
    tenant
}

/// 造组织三元组父行（tenants + users + teams）：skill 行自组织基座迁移起挂团队
///（team_id / owner_user_id NOT NULL FK），`SkillAdminService::create` 需要真实
/// 父行。返回 (tenant, owner, team)。
async fn seed_org(db: &db_core::Database) -> (Uuid, Uuid, Uuid) {
    let (tenant, owner, team) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let now = chrono::Utc::now();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        created_by: Set(None),
        name: Set(format!("skill-asm-t-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造租户行失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("skill-asm-u-{owner}"))),
        password_hash: Set("x".into()),
        display_name: Set("skill-asm-owner".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造用户行失败: {e}"));
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造团队行失败: {e}"));
    (tenant, owner, team)
}

/// 先行连接 + 真迁移（skills 表 DDL 就绪）。Arc 包装对齐装配函数族签名
///（assemble_skill 收 `&Arc<Database>`——assemble_subagent_for_serve 同款形态）。
async fn connect_db(dsn: &str) -> Arc<db_core::Database> {
    let db = db_core::Database::connect(&DatabaseSection {
        backend: "sqlite".into(),
        dsn: dsn.to_string(),
    })
    .await
    .unwrap_or_else(|e| panic!("测试库连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    Arc::new(db)
}

/// 声明 allowed-tools 的 skill 内容样例。
fn skill_with_tools(name: &str, allowed: &[&str]) -> String {
    let tools = allowed
        .iter()
        .map(|t| format!("  - {t}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "---\nname: {name}\ndescription: Demo skill for assembly tests\nallowed-tools:\n{tools}\n---\nBody of {name}.\n"
    )
}

// ---------------------------------------------------------------------------
// 工具/上下文假实现（skill runtime_test 形态对标）
// ---------------------------------------------------------------------------

struct MockTool {
    tool_name: &'static str,
}

#[async_trait::async_trait]
impl Tool for MockTool {
    fn name(&self) -> &str {
        self.tool_name
    }
    fn description(&self) -> &str {
        "mock platform tool for skill assembly tests"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(Value::Null)
    }
}

/// 平台静态工具面快照（alpha/beta 两工具）。
fn snapshot_registry() -> Arc<PlatformToolRegistry> {
    let mut snapshot: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    snapshot.insert("alpha".into(), Arc::new(MockTool { tool_name: "alpha" }));
    snapshot.insert("beta".into(), Arc::new(MockTool { tool_name: "beta" }));
    Arc::new(PlatformToolRegistry::new(snapshot))
}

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
}

#[async_trait::async_trait]
impl ReadonlyContext for FakeCtx {
    fn invocation_id(&self) -> &str {
        "invocation"
    }
    fn agent_name(&self) -> &str {
        "fake-agent"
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
        self.actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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

// ---------------------------------------------------------------------------
// 用例 1：disabled → 零装配（assemble None + capabilities 不带 skill）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn disabled_section_zero_assembly() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    // 函数级：kill switch 关 → Ok(None)（admin 服务不建、物化根不落盘）
    let db = connect_db(&temp_dsn("disabled-fn")).await;
    let section = SkillSection {
        enabled: false,
        ..SkillSection::default()
    };
    let assembled = server_core::assemble_skill(&section, &db, None)
        .await
        .unwrap_or_else(|e| panic!("disabled 装配不应报错: {e}"));
    assert!(
        assembled.is_none(),
        "enabled=false 应零装配，实际：{:?}",
        assembled.is_some()
    );
    drop(db);

    // serve 链：capabilities 不带 skill、恒开能力保持（三断面可观测出口——
    // admin/工具集 member 与 capabilities 同点同源判定，装配段单点短路）
    let cfg = solo_cfg(temp_dsn("disabled-serve"), SkillSection::default());
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains("\"skill\""),
        "disabled 时 capabilities 不带 skill：{body}"
    );
    assert!(
        body.contains("\"agent\"") && body.contains("\"auth\""),
        "恒开能力保持：{body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(handle.addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成");
}

// ---------------------------------------------------------------------------
// 用例 2：enabled → 三接线（admin 就绪 + reconcile 幂等 + capabilities 上报 +
// 工具集 member）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enabled_section_wires_all_three() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    // serve 链：先行连库造租户行 + 预置 1 个启用 skill（同文件 DSN——serve 与
    // 先行连接共库，default_tenant 取首租户行与预置行同租户）
    let dsn = temp_dsn("enabled-serve");
    let db = connect_db(&dsn).await;
    let (tenant, owner, team) = seed_org(&db).await;
    let root = temp_root("enabled-serve");
    let preservice = SkillAdminService::new(
        db.as_ref().clone(),
        skill_enabled_section(&root),
        root.clone(),
        None,
    );
    let slug = "serve-demo";
    preservice
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: slug.into(),

                display_name: slug.to_string(),
                content: skill_with_tools(slug, &[]),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("预置 serve skill 失败: {e}"));
    drop(preservice);
    drop(db);

    let cfg = solo_cfg(dsn, skill_enabled_section(&root));
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("enabled 装配 serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"skill\""),
        "enabled 时 capabilities 上报 skill：{body}"
    );
    // 管理面路由挂载：无 token → 401（Auth 鉴权先于挂点检查——路由存在即可证；
    // 组织基座起管理面在团队域路径下）
    let (skills_status, skills_body) = http_get(
        handle.addr,
        "/api/teams/00000000-0000-0000-0000-000000000000/skills",
    )
    .await;
    assert_eq!(
        skills_status, 401,
        "管理路由应挂载（鉴权先行）：{skills_body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(handle.addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成");

    // 函数级（独立库 + 独立物化根）：admin 就绪 + reconcile 幂等 + 工具集 member
    let db2 = connect_db(&temp_dsn("enabled-fn")).await;
    let root2 = temp_root("enabled-fn");
    let section2 = skill_enabled_section(&root2);
    let assembly = server_core::assemble_skill(&section2, &db2, None)
        .await
        .unwrap_or_else(|e| panic!("enabled 函数级装配不应报错: {e}"));
    let assembly = assembly.unwrap_or_else(|| panic!("enabled 装配应返回 Some(assembly)"));
    let (fn_tenant, fn_owner, fn_team) = seed_org(&db2).await;
    let fn_slug = "fn-demo";
    let fn_id = assembly
        .admin
        .create(
            fn_tenant,
            fn_team,
            fn_owner,
            SkillInput {
                slug: fn_slug.into(),

                display_name: fn_slug.to_string(),
                content: skill_with_tools(fn_slug, &[]),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("函数级预置 skill 失败: {e}"));
    // 启动对账幂等：首次（补物化）后二次调用零变化（物化文件内容稳定）
    assembly
        .admin
        .reconcile()
        .await
        .unwrap_or_else(|e| panic!("首次 reconcile 不应报错: {e}"));
    let path = root2
        .join(fn_team.to_string())
        .join(fn_id.to_string())
        .join("SKILL.md");
    let first = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("物化文件读取失败: {e}"));
    assembly
        .admin
        .reconcile()
        .await
        .unwrap_or_else(|e| panic!("二次 reconcile 不应报错: {e}"));
    let second = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("物化文件读取失败: {e}"));
    assert_eq!(first, second, "reconcile 幂等：二次调用物化内容零变化");
    // 工具集 member：build_skill_toolset → Some → tools(ctx) 恰含三核心工具
    let toolset = build_skill_toolset(&root2, fn_team, snapshot_registry(), &section2)
        .await
        .unwrap_or_else(|e| panic!("工具集装载不应报错: {e}"));
    let toolset = toolset.unwrap_or_else(|| panic!("非空租户应返回 Some(toolset)"));
    let tools = toolset
        .tools(Arc::new(FakeCtx::new()))
        .await
        .unwrap_or_else(|e| panic!("tools 不应报错: {e}"));
    assert_eq!(
        tool_names(&tools),
        vec![
            "list_skills".to_string(),
            "load_skill".to_string(),
            "load_skill_resource".to_string(),
        ],
        "member 工具集未激活时应恰有三核心工具"
    );
}

// ---------------------------------------------------------------------------
// 用例 3：物化根不可创建 → 装配 panic（kill switch 开启而物化目录不可用是
// 配置级故障——T5 评审 I-1 口径修正：本用例实际触发的 panic 点是装配期
// create_dir_all；对账中途写失败的直败场景由用例 3b 单独锁定）
// ---------------------------------------------------------------------------

/// Windows 目录只读属性不阻止在其中创建文件——"目录不可用"的跨平台模拟采用
/// 文件占位：物化根路径预放同名普通文件，装配期 create_dir_all 必败 → panic
///（"skill 物化根"出口——与 reconcile 写失败同路由至装配 panic，配置级故障
/// 同一出口；reconcile 中途失败的独立触发面见用例 3b）。
#[tokio::test]
#[should_panic(expected = "skill 物化根")]
async fn materialize_root_uncreatable_panics() {
    let db = connect_db(&temp_dsn("panic")).await;
    let root = temp_root("panic");
    // 占位文件：物化根路径被普通文件占用（目录不可创建 = 不可写面）
    std::fs::write(&root, "occupied").unwrap_or_else(|e| panic!("占位文件写入失败: {e}"));
    let section = skill_enabled_section(&root);
    let _ = server_core::assemble_skill(&section, &db, None).await;
}

// ---------------------------------------------------------------------------
// 用例 3b：对账中途写失败 → 装配 panic（reconcile 直败场景——T5 评审 I-1
// 补充覆盖：启用行物化重写路径的 create_dir_all 失败，非用例 3 的装配期
// create_dir_all）
// ---------------------------------------------------------------------------

/// 漂移注入：租户物化目录替换为同名普通文件 → reconcile 内容级对账判启用行
/// drifted → write_file 的 create_dir_all 必败 → Err → 装配段 panic（"skill
/// 启动对账失败"出口）。同库二次连接（重启语义）+ assemble_skill 直调。
#[tokio::test]
#[should_panic(expected = "skill 启动对账失败")]
async fn reconcile_write_failure_panics_when_enabled() {
    let dsn = temp_dsn("recon-panic");
    let db = connect_db(&dsn).await;
    let (tenant, owner, team) = seed_org(&db).await;
    let root = temp_root("recon-panic");
    // 预置启用 skill 行（首次物化正常写入 root/{tenant}/{slug}.md）
    let svc = SkillAdminService::new(
        db.as_ref().clone(),
        skill_enabled_section(&root),
        root.clone(),
        None,
    );
    svc.create(
        tenant,
        team,
        owner,
        SkillInput {
            slug: "recon-demo".into(),

            display_name: "recon-demo".to_string(),
            content: skill_with_tools("recon-demo", &[]),
            enabled: true,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("预置 skill 失败: {e}"));
    drop(svc);
    drop(db);
    // 租户目录 → 同名普通文件（write_file 的 create_dir_all 必败）
    let team_dir = root.join(team.to_string());
    std::fs::remove_dir_all(&team_dir).unwrap_or_else(|e| panic!("团队目录删除失败: {e}"));
    std::fs::write(&team_dir, "occupied").unwrap_or_else(|e| panic!("占位文件写入失败: {e}"));
    // 重启语义：同库重连 + 二次装配（reconcile 判 drifted → 重写失败 → panic）
    let db2 = connect_db(&dsn).await;
    let section = skill_enabled_section(&root);
    let _ = server_core::assemble_skill(&section, &db2, None).await;
}

// ---------------------------------------------------------------------------
// 用例 4：空租户 → 无 member 但 admin 就绪 + capabilities 仍上报
// ---------------------------------------------------------------------------

#[tokio::test]
async fn empty_tenant_no_toolset_member() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    // serve 链：enabled 且零 skill 行 → capabilities 仍上报（裁定留痕：能力位
    // 表态"域开启"非"有 skill"——管理面可用与工具面独立）
    let root = temp_root("empty-serve");
    let cfg = solo_cfg(temp_dsn("empty-serve"), skill_enabled_section(&root));
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("空租户 serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"skill\""),
        "空租户 capabilities 仍上报 skill（域开启表态）：{body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(handle.addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成");

    // 函数级：admin 就绪（assembly Some）+ 空索引 → Ok(None)（零 member）
    let db = connect_db(&temp_dsn("empty-fn")).await;
    let root2 = temp_root("empty-fn");
    let section2 = skill_enabled_section(&root2);
    let assembly = server_core::assemble_skill(&section2, &db, None)
        .await
        .unwrap_or_else(|e| panic!("空租户装配不应报错: {e}"));
    assert!(
        assembly.is_some(),
        "空租户 admin 服务应就绪（assembly Some）"
    );
    let toolset = build_skill_toolset(&root2, Uuid::now_v7(), snapshot_registry(), &section2)
        .await
        .unwrap_or_else(|e| panic!("空租户装载不应报错: {e}"));
    assert!(
        toolset.is_none(),
        "空索引应 Ok(None)（不空挂三工具），实际：{:?}",
        toolset.is_some()
    );
}

// ---------------------------------------------------------------------------
// 用例 5：install 后重装载路径（重建函数验证；偏差⑥：热重建触发挂后续接线）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn toolset_member_resolves_after_install() {
    // 装配期零 skill（空 member）→ admin create 新 skill → 重跑 build_skill_toolset
    // 路径 → 工具面含三核心工具且 list_skills 列出新装 skill
    let db = connect_db(&temp_dsn("reload")).await;
    let root = temp_root("reload");
    let section = skill_enabled_section(&root);
    let assembly = server_core::assemble_skill(&section, &db, None)
        .await
        .unwrap_or_else(|e| panic!("装配不应报错: {e}"));
    let assembly = assembly.unwrap_or_else(|| panic!("enabled 装配应返回 Some(assembly)"));
    let (tenant, owner, team) = seed_org(&db).await;
    // 装配期快照：零 skill → 空 member 面
    let before = build_skill_toolset(&root, team, snapshot_registry(), &section)
        .await
        .unwrap_or_else(|e| panic!("装配期装载不应报错: {e}"));
    assert!(before.is_none(), "install 前空租户应为 None（零 member）");
    // install：经 admin create（校验链 + 物化写穿）
    let slug = "reload-me";
    assembly
        .admin
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: slug.into(),

                display_name: slug.to_string(),
                content: skill_with_tools(slug, &["alpha"]),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("install skill 失败: {e}"));
    // 重装载：下一次 agent 装配周期经重建函数生效（toolset 是装配期快照，
    // 热重建触发挂 goal/model 变更链属后续接线——deviations ⑥ 留痕）
    let toolset = build_skill_toolset(&root, team, snapshot_registry(), &section)
        .await
        .unwrap_or_else(|e| panic!("重装载不应报错: {e}"));
    let toolset = toolset.unwrap_or_else(|| panic!("install 后重装载应返回 Some(toolset)"));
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
        "重装载后未激活态应恰有三核心工具"
    );
    // list_skills 列出新装 skill（重建路径实质性含新工具——非仅三核心存在）
    let list = tool_by_name(&tools, "list_skills");
    let listed = list
        .execute(ctx, json!({}))
        .await
        .unwrap_or_else(|e| panic!("list_skills 执行不应失败: {e}"));
    let rendered = listed.to_string();
    assert!(
        rendered.contains(slug),
        "list_skills 应列出新装 skill（{slug}）：{rendered}"
    );
}

// ---------------------------------------------------------------------------
// 用例 6：build Err → member 不进但 capabilities 仍上报（T5 评审 I-2 裁决锁定）
// ---------------------------------------------------------------------------

/// 装配段裁定锁定：build_skill_toolset Err 时 warn 忽略 member 不进，但
/// skill_caps_ready 取 (admin, true) 不变——capabilities 仍上报 "skill"
///（能力位表态"域开启"非"有工具面"，board 同款；管理面可用与工具面独立，
/// deviations ⑥ 补充登记）。Err 触发机制：租户物化路径被同名普通文件占据 →
/// 框架 discover_convention_files 对非目录 root 报 InvalidSkillsRoot → 装载
/// Err（函数级直断锚定，非静默 None）。装配期 reconcile 无启用行、目录扫描
/// 跳过非目录项，不受占位影响。
#[tokio::test]
async fn build_err_caps_still_reported() {
    let _serve_guard = SERVE_LOCK.lock().await;
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    set_temp_data_dir();
    let dsn = temp_dsn("builderr-serve");
    let db = connect_db(&dsn).await;
    let tenant = seed_tenant(&db).await;
    let root = temp_root("builderr-serve");
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("物化根创建失败: {e}"));
    // 租户路径文件占位：serve 链装配的 default_tenant（tenants 首行）装载必 Err
    std::fs::write(root.join(tenant.to_string()), "occupied")
        .unwrap_or_else(|e| panic!("租户路径占位失败: {e}"));
    drop(db);

    let cfg = solo_cfg(dsn, skill_enabled_section(&root));
    let shutdown = CancellationToken::new();
    let handle = server_core::serve(cfg, shutdown.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("build Err 场景 serve 失败"));
    let (status, body) = http_get(handle.addr, "/api/health").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"skill\""),
        "build Err 时 capabilities 仍上报 skill（域开启表态裁决）：{body}"
    );
    shutdown.cancel();
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(handle.addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false);
    assert!(stopped, "join 必须在超时内完成");

    // 函数级锚定 Err 触发机制（tenant_dir 非目录 → Err 非静默 None）——
    // 占位与装载用同一租户 uuid（now_v7 两次调用不同值，须先固化）；
    // build_skill_toolset 只扫文件系统，无需 db
    let root2 = temp_root("builderr-fn");
    let section2 = skill_enabled_section(&root2);
    std::fs::create_dir_all(&root2).unwrap_or_else(|e| panic!("函数级物化根创建失败: {e}"));
    let ghost = Uuid::now_v7();
    std::fs::write(root2.join(ghost.to_string()), "occupied")
        .unwrap_or_else(|e| panic!("函数级租户路径占位失败: {e}"));
    let out = build_skill_toolset(&root2, ghost, snapshot_registry(), &section2).await;
    assert!(
        out.is_err(),
        "tenant 路径被文件占据应 Err（非静默 None），实际：{:?}",
        out.is_ok()
    );
}
