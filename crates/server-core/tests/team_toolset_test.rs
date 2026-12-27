//! 团队工具集惰性装配测试（组织与权限基座 Task 3.2）：两团队的 skill 目录互不可见
//! （tools_for 按 (team, tenant) 首次装配并缓存）+ bus 失效后重建（缓存清空重装）。
//! skill 按团队物化（{root}/{team_id}/{slug}.md）+ MCP 配置按团队装载为装配面。
use std::sync::Arc;

use agent::ToolsetSource as _;
use sea_orm::{ActiveModelTrait, Set};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// 临时文件 SQLite + 全表迁移夹具（UUID 命名防并行互踩）。
async fn migrated_db() -> db_core::Database {
    let file = std::env::temp_dir().join(format!("adk-team-ts-{}.db", Uuid::now_v7().simple()));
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

/// 组织三元组夹具（tenants + users + teams 行）。
async fn seed_org(db: &db_core::Database) -> (Uuid, Uuid, Uuid) {
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let team = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        created_by: Set(None),
        name: Set(format!("team-ts-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("u-{owner}"))),
        password_hash: Set("x".into()),
        display_name: Set("owner".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造用户失败: {e}"));
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("造团队失败: {e}"));
    (tenant, owner, team)
}

fn skill_section(root: &std::path::Path) -> config::SkillSection {
    config::SkillSection {
        enabled: true,
        materialize_dir: Some(root.display().to_string()),
        max_per_tenant: 64,
        ..config::SkillSection::default()
    }
}

fn legal_skill(slug: &str) -> String {
    format!("---\nname: {slug}\ndescription: 团队工具集测试 skill\n---\n\n# {slug}\n正文。\n")
}

/// 两团队各建一个 skill：tools_for 得到的 skill 目录互不可见（惰性装配按团队隔离）。
#[tokio::test]
async fn two_teams_see_only_their_toolsets() {
    let db = migrated_db().await;
    let (tenant_a, owner_a, team_a) = seed_org(&db).await;
    let (tenant_b, owner_b, team_b) = seed_org(&db).await;
    let root = std::env::temp_dir().join(format!("adk-team-ts-root-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("物化根创建失败: {e}"));

    let section = skill_section(&root);
    let admin = Arc::new(skill::SkillAdminService::new(
        db.clone(),
        section.clone(),
        root.clone(),
        None,
    ));
    admin
        .create(
            tenant_a,
            team_a,
            owner_a,
            skill::SkillInput {
                slug: "a-skill".into(),

                display_name: "a-skill".to_string(),
                content: legal_skill("a-skill"),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("团队 A skill 创建失败: {e}"));
    admin
        .create(
            tenant_b,
            team_b,
            owner_b,
            skill::SkillInput {
                slug: "b-skill".into(),

                display_name: "b-skill".to_string(),
                content: legal_skill("b-skill"),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("团队 B skill 创建失败: {e}"));

    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    let source = server_core::TeamToolsetSource::new(
        Arc::new(tools::ToolRegistry::new()) as Arc<dyn adk_core::Toolset>,
        None,
        Some(server_core::SkillTeamAssembly {
            admin: admin.clone(),
            materialize_root: root.clone(),
            section: section.clone(),
            registry: Arc::new(skill::PlatformToolRegistry::new(
                std::collections::HashMap::new(),
            )),
        }),
        Arc::new(approval::ApprovalGateImpl::new(db.clone())),
    );
    source.start_invalidation_subscription(bus, CancellationToken::new());

    // 团队 A：list_skills 目录恰含 a-skill（不串 B 的 b-skill）
    let tools_a = source
        .tools_for(team_a, tenant_a)
        .await
        .unwrap_or_else(|e| panic!("团队 A 装配失败: {e}"));
    let listing_a = list_skills_text(&tools_a.toolset).await;
    assert!(
        listing_a.contains("a-skill"),
        "团队 A skill 目录应含 a-skill：{listing_a}"
    );
    assert!(
        !listing_a.contains("b-skill"),
        "团队 A 不应见团队 B 的 b-skill：{listing_a}"
    );

    // 团队 B：只见 b-skill
    let tools_b = source
        .tools_for(team_b, tenant_b)
        .await
        .unwrap_or_else(|e| panic!("团队 B 装配失败: {e}"));
    let listing_b = list_skills_text(&tools_b.toolset).await;
    assert!(
        listing_b.contains("b-skill") && !listing_b.contains("a-skill"),
        "团队 B skill 目录只见自己的：{listing_b}"
    );
}

/// bus 失效（skills 通道发布）后缓存清空重建：新建 skill 经 tools_for 可见。
#[tokio::test]
async fn invalidation_rebuilds_team_toolset() {
    let db = migrated_db().await;
    let (tenant, owner, team) = seed_org(&db).await;
    let root = std::env::temp_dir().join(format!("adk-team-ts-inv-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("物化根创建失败: {e}"));
    let section = skill_section(&root);
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64)));
    // admin 携同一 bus：create/update 经 publish_toolset_invalidation 广播失效
    //（TeamToolsetSource 订阅消费清缓存——失效链闭环）
    let admin = Arc::new(skill::SkillAdminService::new(
        db.clone(),
        section.clone(),
        root.clone(),
        Some(bus.clone()),
    ));
    let source = server_core::TeamToolsetSource::new(
        Arc::new(tools::ToolRegistry::new()) as Arc<dyn adk_core::Toolset>,
        None,
        Some(server_core::SkillTeamAssembly {
            admin: admin.clone(),
            materialize_root: root.clone(),
            section: section.clone(),
            registry: Arc::new(skill::PlatformToolRegistry::new(
                std::collections::HashMap::new(),
            )),
        }),
        Arc::new(approval::ApprovalGateImpl::new(db.clone())),
    );
    source.start_invalidation_subscription(bus.clone(), CancellationToken::new());

    // 预置初始 skill（保证首次装配即有三工具面——空索引返回 Ok(None) 不空挂）
    admin
        .create(
            tenant,
            team,
            owner,
            skill::SkillInput {
                slug: "seed-skill".into(),

                display_name: "seed-skill".to_string(),
                content: legal_skill("seed-skill"),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("seed-skill 创建失败: {e}"));

    // 首次装配（缓存建立）时只有 seed-skill
    let tools0 = source
        .tools_for(team, tenant)
        .await
        .unwrap_or_else(|e| panic!("首次装配失败: {e}"));
    let listing0 = list_skills_text(&tools0.toolset).await;
    assert!(
        listing0.contains("seed-skill") && !listing0.contains("late-skill"),
        "首次装配只见 seed-skill：{listing0}"
    );

    // 新建 skill（SkillAdminService.create 发布 skills 失效事件）
    admin
        .create(
            tenant,
            team,
            owner,
            skill::SkillInput {
                slug: "late-skill".into(),

                display_name: "late-skill".to_string(),
                content: legal_skill("late-skill"),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("late-skill 创建失败: {e}"));
    // 等失效订阅消费（bus 异步分发窗口）
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // 重建后 late-skill 可见（缓存已清、二次 tools_for 重装）
    let tools1 = source
        .tools_for(team, tenant)
        .await
        .unwrap_or_else(|e| panic!("重建装配失败: {e}"));
    let listing = list_skills_text(&tools1.toolset).await;
    assert!(
        listing.contains("late-skill"),
        "失效重建后新 skill 应可见：{listing}"
    );
}

/// FakeState（list_skills 执行所需的最小 State 桩——skill_assembly_test 同款形态）。
#[derive(Default)]
struct FakeState {
    values: std::collections::HashMap<String, serde_json::Value>,
}

impl adk_core::State for FakeState {
    fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.values.get(key).cloned()
    }
    fn set(&mut self, key: String, value: serde_json::Value) {
        self.values.insert(key, value);
    }
    fn all(&self) -> std::collections::HashMap<String, serde_json::Value> {
        self.values.clone()
    }
}

/// 最小工具上下文（list_skills execute 只读面）。
struct FakeCtx {
    state: FakeState,
    actions: std::sync::Mutex<adk_core::EventActions>,
    user_content: adk_core::Content,
}

impl FakeCtx {
    fn new() -> Self {
        Self {
            state: FakeState::default(),
            actions: std::sync::Mutex::new(adk_core::EventActions::default()),
            user_content: adk_core::Content::new("user").with_text("test"),
        }
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for FakeCtx {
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
    fn user_content(&self) -> &adk_core::Content {
        &self.user_content
    }
    fn state(&self) -> Option<&dyn adk_core::State> {
        Some(&self.state)
    }
}

#[async_trait::async_trait]
impl adk_core::CallbackContext for FakeCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl adk_core::ToolContext for FakeCtx {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> adk_core::EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
    fn set_actions(&self, actions: adk_core::EventActions) {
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

/// 执行 list_skills 取渲染文本（skill 目录断言面）。
async fn list_skills_text(toolset: &Arc<dyn adk_core::Toolset>) -> String {
    let tools = toolset
        .tools(Arc::new(FakeCtx::new()))
        .await
        .unwrap_or_else(|e| panic!("tools 不应报错: {e}"));
    let list = tools
        .iter()
        .find(|t| t.name() == "list_skills")
        .cloned()
        .unwrap_or_else(|| panic!("list_skills 应在工具面中"));
    let out = list
        .execute(Arc::new(FakeCtx::new()), serde_json::json!({}))
        .await
        .unwrap_or_else(|e| panic!("list_skills 执行不应失败: {e}"));
    out.to_string()
}
