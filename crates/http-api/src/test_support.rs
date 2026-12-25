//! 测试支撑：最小可运行 AppState（临时文件 SQLite + kv-memory）。
//! 仅 test-support feature 下编译；agent 由本模块提供 mock 注入（Task 11）。
//! DSN 用临时文件而非 sqlite::memory:——读写双池下内存库每连接独立互不可见
//! （session 域测试同款结论），文件名 UUIDv7 防并行测试互踩。
use crate::state::{AppState, Inner};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter};
use std::sync::Arc;
use uuid::Uuid;

/// 组织夹具全量携出（组织基座 Task 4.4，计划口径 TestOrg）：state + 租户 +
/// 默认团队 + 用户位（tester 即平台管理员 + tenant_admin 角色——团队作用域码
/// 经租户级角色自动覆盖，无需 team_members 行）。
pub struct TestOrg {
    pub state: AppState,
    pub tenant: Uuid,
    pub team: Uuid,
    pub user: Uuid,
    pub admin_user: Uuid,
}

pub async fn minimal_org() -> TestOrg {
    let (inner, tenant, team, user) = minimal_inner().await;
    TestOrg {
        state: AppState::from_inner(inner),
        tenant,
        team,
        user,
        admin_user: user,
    }
}

/// 返回 (AppState, tenant_id, team_id)：审计/审批装配需租户维度、团队域端点
/// （/api/teams/{team_id}/...）需默认团队 id（组织基座 Task 4.4 测试用）。
pub async fn minimal_state() -> (AppState, Uuid, Uuid) {
    let (inner, tenant, team, _) = minimal_inner().await;
    (AppState::from_inner(inner), tenant, team)
}

fn clone_inner_for_node(
    base: &Inner,
    bus: bus::EventBus,
    cache: Arc<dyn kv_core::Cache<String, String>>,
) -> Inner {
    Inner {
        cfg: base.cfg.clone(),
        db: base.db.clone(),
        cache,
        bus,
        auth: base.auth.clone(),
        authz: base.authz.clone(),
        tenant_team: base.tenant_team.clone(),
        sessions: base.sessions.clone(),
        transcript: base.transcript.clone(),
        key: base.key.clone(),
        agent: base.agent.clone(),
        approval: base.approval.clone(),
        #[cfg(feature = "mcp")]
        mcp: base.mcp.clone(),
        #[cfg(feature = "skill")]
        skill: base.skill.clone(),
        plugin: base.plugin.clone(),
        #[cfg(feature = "attachments")]
        artifacts: base.artifacts.clone(),
        tool_workspace_root: base.tool_workspace_root.clone(),
        audit_query: base.audit_query.clone(),
        audit: base.audit.clone(),
        schedules: base.schedules.clone(),
        #[cfg(feature = "oidc")]
        oidc: base.oidc.clone(),
        test_storage: base.test_storage.clone(),
        goal: base.goal.clone(),
        subagents: base.subagents.clone(),
        capabilities: base.capabilities.clone(),
        static_dir: base.static_dir.clone(),
        embedded: base.embedded,
        allowed_origins: base.allowed_origins.clone(),
        // 每节点独立本机 RunRegistry（证明 native 路径不依赖它）；bus 为不同 EventBus 实例包同一 broker。
        runs: Arc::new(crate::routes::RunRegistry::default()),
        native_kernel: None,
    }
}

/// 构造两个模拟节点的 `AppState`：共享同一 SQLite `Database` 与同一 `MemoryPubSub` broker，
/// 但各自独立的 `Inner`、独立 `EventBus` 实例与独立本机 `RunRegistry`（天然跨实例测试隔离）。
/// 返回 `(node_a, node_b, tenant, team, tester_user_id)`。
pub async fn minimal_pair_on_shared_bus() -> (AppState, AppState, Uuid, Uuid, Uuid) {
    let (inner_a, tenant, team, tester) = minimal_inner().await;
    let broker = Arc::new(kv_memory::MemoryPubSub::new(4096)) as Arc<dyn kv_core::PubSub>;
    let bus_a = bus::EventBus::new(broker.clone());
    let bus_b = bus::EventBus::new(broker);
    let inner_a2 = clone_inner_for_node(
        &inner_a,
        bus_a,
        Arc::new(kv_memory::MemoryCache::<String, String>::new(1024)),
    );
    let inner_b2 = clone_inner_for_node(
        &inner_a,
        bus_b,
        Arc::new(kv_memory::MemoryCache::<String, String>::new(1024)),
    );
    (
        AppState::from_inner(inner_a2),
        AppState::from_inner(inner_b2),
        tenant,
        team,
        tester,
    )
}

/// 带 static_dir 的夹具（审查 C1 静态托管 fallback 测试用）：目录需已存在
/// （build_router 按 is_dir() 决定是否挂载）。
pub async fn state_with_static_dir(dir: std::path::PathBuf) -> AppState {
    let (mut inner, _, _, _) = minimal_inner().await;
    inner.static_dir = Some(dir);
    AppState::from_inner(inner)
}

/// minimal_state 主体（Inner 未包装态）：供 static_dir 等装配期覆盖后再 from_inner。
/// 返回 (Inner, tenant, team, tester)。
async fn minimal_inner() -> (Inner, Uuid, Uuid, Uuid) {
    let cfg = config::AppConfig::default();
    let file = std::env::temp_dir().join(format!("adk-http-{}.db", Uuid::now_v7().simple()));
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
    .unwrap_or_else(|e| panic!("测试库连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));

    // FK 父行：tenants → users（foreign_keys=ON 下 users.tenant_id 引用 tenants.id）
    // QA-DEF-P3-RBAC 派生模型 bootstrap 形态：tester 先建，created_by 锚 → 租户
    // 管理员码；团队行挂 team_admin（团队级角色）→ 团队码。与 init_tenant 落位一致。
    let tester = Uuid::now_v7();
    let tenant = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant),
        created_by: sea_orm::Set(Some(tester)),
        name: sea_orm::Set("t0".into()),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),

        status: sea_orm::Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: sea_orm::Set(tester),
        username: sea_orm::Set(Some("tester".into())),
        password_hash: sea_orm::Set(
            util_crypto::password::hash_password("pw123456").unwrap_or_default(),
        ),
        display_name: sea_orm::Set("Tester".into()),
        is_platform_admin: sea_orm::Set(true),
        created_at: sea_orm::Set(chrono::Utc::now()),
        disabled_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入用户失败: {e}"));
    // 默认团队（组织基座）：团队域端点（/api/teams/{team_id}/...）与新建资源
    // 的归属团队；夹具预置命中行，minimal_org/minimal_state 均携出 team id。
    let team = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: sea_orm::Set(team),
        tenant_id: sea_orm::Set(tenant),
        name: sea_orm::Set("默认团队".into()),
        created_by: sea_orm::Set(tester),
        created_at: sea_orm::Set(chrono::Utc::now()),
        archived_at: sea_orm::Set(None), // 归档/恢复特性（非删除语义）
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入默认团队失败: {e}"));

    // ObjectStorage/TranscriptStore 不可 Clone 的旧结论已失效（storage::ObjectStorage
    // derive(Clone)）：各消费方独立装配保留（local 后端同根目录，语义等价）
    let bus = bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64)));
    let auth = Arc::new(authn::AuthService::new(
        db.clone(),
        util_crypto::jwt::JwtIssuer::new(&[3u8; 32]),
    ));
    let authz = Arc::new(authz::GrantsBook::new(
        db.clone(),
        Arc::new(kv_memory::MemoryCache::<String, String>::new(1024)),
    ));
    // 组织管理服务（过渡期路由解析默认团队、管理面写入经此）——夹具期即用。
    let tenant_team = Arc::new(::authz::TenantTeamService::new(db.clone(), authz.clone()));
    // 内置角色 + perm_items 播种（ensure_tenant_roles 内含 seed_perm_items）。
    tenant_team
        .ensure_tenant_roles(tenant)
        .await
        .unwrap_or_else(|e| panic!("内置角色播种失败: {e}"));
    // QA-DEF-P3-RBAC 派生模型：tester 身份 = created_by 锚（租户管理员码）+
    // 默认团队的 team_admin 团队成员行（团队级码；tenant_members 表已退役）
    let team_admin_role = db_entities::roles::Entity::find()
        .filter(db_entities::roles::Column::TenantId.eq(tenant))
        .filter(db_entities::roles::Column::Code.eq("team_admin"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询内置角色失败: {e}"))
        .unwrap_or_else(|| panic!("内置角色 team_admin 应已播种"));
    db_entities::team_members::ActiveModel {
        team_id: sea_orm::Set(team),
        user_id: sea_orm::Set(tester),
        role_id: sea_orm::Set(team_admin_role.id),
        created_by: sea_orm::Set(tester),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入团队成员失败: {e}"));
    let sessions = Arc::new(session::SessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), mk_storage()),
    ));
    let transcript = transcript::TranscriptStore::new(db.clone(), mk_storage());
    // 固定主密钥测试桩（mcp-admin 测试同款先例）：不直接用 EnvKeyProvider+环境变量——
    // 测试进程并行 case 间 set_var 竞态且 CI 环境未必注入 ADK_MASTER_KEY；Task 12 起
    // provider/api_key 加密入库路径（seal/open）依赖 master_key 必须稳定可用。
    let key: Arc<dyn util_crypto::KeyProvider> = Arc::new(FixedKey);
    // db/bus/key 挂点共享：approval/artifacts/mcp 装配与 Inner 同库同总线同密钥
    let db_for_approval = db.clone();
    let bus_for_mcp = bus.clone();
    let key_for_mcp = key.clone();
    // skill 管理域装配前置（feature "skill"；cfg 随 Inner 构造 move——先取段）
    #[cfg(feature = "skill")]
    let skill_cfg = cfg.skill.clone();
    #[cfg(feature = "skill")]
    let skill_mat_root =
        std::env::temp_dir().join(format!("adk-skill-mat-{}", Uuid::now_v7().simple()));

    // perm_items 播种已由上方 ensure_tenant_roles 覆盖（内置角色 + 全量码）。

    #[cfg(feature = "mcp")]
    let mcp_admin_svc = Arc::new(mcp_admin::McpAdminService::new(
        db_for_approval.clone(),
        None,
        bus_for_mcp.clone(),
        key_for_mcp,
    ));
    #[cfg(feature = "skill")]
    let skill_admin_svc = Arc::new(skill::SkillAdminService::new(
        db_for_approval.clone(),
        skill_cfg.clone(),
        skill_mat_root.clone(),
        Some(bus.clone()),
    ));
    let plugin_store_root =
        std::env::temp_dir().join(format!("adk-plugin-store-{}", Uuid::now_v7().simple()));
    let plugin_svc = Arc::new(
        plugin::PluginService::new(db.clone(), plugin_store_root)
            .with_skill_admin({
                #[cfg(feature = "skill")]
                {
                    Some(skill_admin_svc.clone())
                }
                #[cfg(not(feature = "skill"))]
                {
                    None
                }
            })
            .with_mcp_admin({
                #[cfg(feature = "mcp")]
                {
                    Some(mcp_admin_svc.clone())
                }
                #[cfg(not(feature = "mcp"))]
                {
                    None
                }
            })
            .with_bus(Some(bus.clone()))
            .with_archive_sizes(
                cfg.skill.max_archive_bytes,
                cfg.skill.max_unpacked_bytes,
                cfg.skill.max_archive_files,
            ),
    );
    let mut inner = Inner {
        cfg,
        db,
        cache: Arc::new(kv_memory::MemoryCache::<String, String>::new(1024)),
        bus,
        plugin: Some(plugin_svc),
        auth,
        authz,
        tenant_team,
        sessions,
        transcript,
        key,
        agent: None, // 端到端测试用 mock 注入（inject_mock_agent）
        native_kernel: None,
        // 审批域恒开挂点：ask-answer 回填链路端到端可用（Task 11）。
        // 单实例构造（组织基座 Task 2.1 去固化租户）
        approval: Some(Arc::new(approval::ApprovalGateImpl::new(
            db_for_approval.clone(),        ))),
        #[cfg(feature = "mcp")]
        mcp: Some(mcp_admin_svc.clone()),
        #[cfg(feature = "skill")]
        // skill 管理域装配（二期 skill P2 Task 4：端点面依赖；真服务 + 临时物化
        // 根——路由测试走全链写穿；kill switch 不在夹具面（enabled 默认 false 只
        // 影响 server-core 装配段，挂点表达"本节点是否已装配"与 mcp 同款）
        skill: Some(skill_admin_svc.clone()),
        #[cfg(feature = "attachments")]
        artifacts: Some(Arc::new(artifact::ArtifactService::new(
            mk_storage(),
            db_for_approval.clone(),
        ))),
        // 审计挂点（Task 13 定稿）：minimal_state 不装配 audit crate 实现（无审计依赖），
        // record 走中间件 None 短路、检索 404 兜底（§1.3 连带行为矩阵）；audit 装配在
        // server-core 直填（ledger ⑤）。
        audit_query: None,
        schedules: None,
        audit: None,
        // OIDC 挂点（feature "oidc"）：测试固定未配置（None）
        #[cfg(feature = "oidc")]
        oidc: None,
        // goal 运行时挂点（Task 9）：夹具恒 None（goals_route_test 经 set_goal 注入）
        goal: None,
        // 子代理域运行时挂点（Task 5）：夹具恒 None（subagents_route_test 经
        // set_subagents 注入）
        subagents: None,
        // 工具工作区根（后端联动批 4）：夹具恒 None（产物桥抄送跳过——产物桥
        // 用例自构造 Some 形态）
        tool_workspace_root: None,
        test_storage: Some(mk_storage()),
        capabilities: vec!["agent".into(), "auth".into()],
        static_dir: None,
        embedded: false,
        allowed_origins: Vec::new(),
        runs: std::sync::Arc::new(crate::routes::RunRegistry::default()),
    };
    // 审计记录挂 no-op（测试不落审计行；真实实现由 server-core 装配直填，ledger ⑤）
    inner.audit = Some(Arc::new(crate::audit::NoopRecorder));
    (inner, tenant, team, tester)
}

/// 固定主密钥测试桩（字节 "01"/"02" 交错；mcp-admin 测试 FixedKey 同款）。
struct FixedKey;

impl util_crypto::KeyProvider for FixedKey {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        let mut k = [0u8; 32];
        for (i, b) in k.iter_mut().enumerate() {
            *b = if i % 2 == 0 { 0x01 } else { 0x02 };
        }
        Ok(k)
    }
}

fn mk_storage() -> storage::ObjectStorage {
    storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("测试存储装配失败: {e}"))
}

// ---------------------------------------------------------------------------
// mock agent 注入（Task 11）：MockLlm 脚本回放 + AgentDeps 装配 + 审批域注入
// ---------------------------------------------------------------------------

/// 测试注入口：注入 mock AgentService（MockLlm 脚本回放：单轮文本响应 + usage）。
/// 契约 A：AgentService::new(AgentDeps) 为同步构造（无 .await）；approvals 字段接
/// approval::ApprovalGateImpl（None = 无审批模式：工具确认一律超时拒绝）。
pub fn mock_agent_echo(
    db: db_core::Database,
    storage: storage::ObjectStorage,
    approval: Option<Arc<approval::ApprovalGateImpl>>,
) -> Arc<agent::AgentService> {
    // llm::test_support::MockLlm（feature test-support，契约 E 测试面）：脚本回放
    // LlmResponse + 录制 LlmRequest；install_default 后 ProviderFactory::build 的
    // test-support 分支优先返回该 mock，端到端用例不触网。
    let mut resp =
        adk_core::LlmResponse::new(adk_core::Content::new("mock-model").with_text("你好，世界"));
    resp.turn_complete = true; // 单轮收束（脚本耗尽会被 Runner 视作上游故障）
    resp.usage_metadata = Some(adk_core::UsageMetadata {
        prompt_token_count: 1,
        candidates_token_count: 2,
        total_token_count: 3,
        ..Default::default()
    });
    llm::test_support::install_default(std::sync::Arc::new(llm::test_support::MockLlm::new(
        "mock",
        vec![vec![resp]],
    )));
    let leases = Arc::new(agent::StoreSessionLease::new(Arc::new(
        adk_core::InMemoryLeaseStore::new(),
    ))); // 契约 D 框架桥接（进程内 InMemory store——测试形态零 DB 依赖）
    let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), storage));
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), mk_storage()),
    ));
    std::sync::Arc::new(agent::AgentService::new(agent::AgentDeps {
        db,
        transcript,
        sessions,
        resolver: std::sync::Arc::new(llm::ModelResolver::new(std::sync::Arc::new(
            MockModelSource,
        ))),
        tools: std::sync::Arc::new(agent::StaticToolset::new(std::sync::Arc::new(
            tools::ToolRegistry::new(),
        ))),
        attachments: std::sync::Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: std::sync::Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util_redact::Redactor::new(),
        )),
        approvals: approval.map(|a| a as std::sync::Arc<dyn tools::ApprovalStore>),
        leases,
        native_cross_guard: None,
        approval_timeout: std::time::Duration::from_secs(30),
        lease_ttl: std::time::Duration::from_secs(600), // 测试缺省档（= [ha] 缺省）
        window_slot: None,
        board: None,
        // 无人值守 run store（Task 5）：http-api 测试为 attended 路径，恒 None
        durable_runs: None,
        // 记忆后端（[memory] 域）：http-api 测试不装配，恒 None（零泄漏缺省）
        memory: None,
        // attended durable 镜像面（HA H2）：测试形态不装配，恒 None
        attended_runs: None,
        audit: None, // 治理审计挂点（对账裁定项二）——测试形态旁路
        // 子代理宿主装配槽（P3 Task 5）：http-api 测试为 attended 路径，槽恒空
        subagent: std::sync::Arc::new(agent::SubagentSlot::empty()),
    }))
}

/// mock 模型源：恒解析到 mock 假模型（契约 E 三方法；ProviderFactory 的 test-support
/// 覆盖点优先返回已注册 MockLlm，binding 只需给出协议合法的 ResolvedModel）。
struct MockModelSource;

/// 带工具注册的 mock agent 构造（审批恢复链 e2e 用）：`customize` 在空注册表上
/// 注册工具（如 builtin ask_user），其余装配与 [`mock_agent_echo`] 同构——
/// 审批域注入（None = 无审批模式）与 MockLlm 脚本回放（install_default 由调用方负责）。
pub fn mock_agent_with_tools(
    db: db_core::Database,
    storage: storage::ObjectStorage,
    approval: Option<Arc<approval::ApprovalGateImpl>>,
    customize: impl FnOnce(&mut tools::ToolRegistry),
) -> Arc<agent::AgentService> {
    let mut registry = tools::ToolRegistry::new();
    customize(&mut registry);
    let leases = Arc::new(agent::StoreSessionLease::new(Arc::new(
        adk_core::InMemoryLeaseStore::new(),
    )));
    let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), storage));
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), mk_storage()),
    ));
    std::sync::Arc::new(agent::AgentService::new(agent::AgentDeps {
        db,
        transcript,
        sessions,
        resolver: std::sync::Arc::new(llm::ModelResolver::new(std::sync::Arc::new(
            MockModelSource,
        ))),
        tools: std::sync::Arc::new(agent::StaticToolset::new(std::sync::Arc::new(registry))),
        attachments: std::sync::Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: std::sync::Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util_redact::Redactor::new(),
        )),
        approvals: approval.map(|a| a as std::sync::Arc<dyn tools::ApprovalStore>),
        leases,
        native_cross_guard: None,
        approval_timeout: std::time::Duration::from_secs(30),
        lease_ttl: std::time::Duration::from_secs(600), // 测试缺省档（= [ha] 缺省）
        window_slot: None,
        board: None,
        // 无人值守 run store：http-api 测试为 attended 路径，恒 None
        durable_runs: None,
        // 记忆后端（[memory] 域）：http-api 测试不装配，恒 None（零泄漏缺省）
        memory: None,
        // attended durable 镜像面（HA H2）：测试形态不装配，恒 None
        attended_runs: None,
        audit: None, // 治理审计挂点（对账裁定项二）——测试形态旁路
        // 子代理宿主装配槽：http-api 测试为 attended 路径，槽恒空
        subagent: std::sync::Arc::new(agent::SubagentSlot::empty()),
    }))
}

#[async_trait::async_trait]
impl llm::ModelSource for MockModelSource {
    async fn session_model(
        &self,
        _tenant_id: uuid::Uuid,
        _session_id: uuid::Uuid,
    ) -> util::AppResult<Option<uuid::Uuid>> {
        Ok(None)
    }
    async fn global_default(&self, _tenant_id: uuid::Uuid) -> util::AppResult<Option<uuid::Uuid>> {
        Ok(Some(uuid::Uuid::nil()))
    }
    async fn binding(
        &self,
        _tenant_id: uuid::Uuid,
        _model_id: uuid::Uuid,
    ) -> util::AppResult<llm::ResolvedModel> {
        Ok(llm::ResolvedModel {
            // 契约 E 九字段
            model_id: uuid::Uuid::nil(),
            model_key: "mock-model".into(),
            protocol: llm::ProviderProtocol::OpenAiCompatible,
            base_url: "http://127.0.0.1:9".into(),
            api_key: String::new(),
            context_window: 100_000,
            thinking: false,
            vision: false,
            max_output: 4096,
        })
    }
}

impl crate::state::AppState {
    /// 注入 mock AgentService：仅装配期（AppState 共享/build_router 前）可调用——
    /// Arc 独占窗口与 set_embedded 同款约束（共享后静默忽略，debug 构建断言失败）。
    pub fn inject_mock_agent(&mut self, agent: std::sync::Arc<agent::AgentService>) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "inject_mock_agent 需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(inner) = exclusive {
            inner.agent = Some(agent);
        }
    }

    /// ask-answer 文本回填链路的端到端用例注入审批域（须在 build_router 前，与
    /// inject_mock_agent 同受 Arc::get_mut 时序约束；approve 链路走 agent.approve 无需注入）。
    pub fn inject_native_kernel_runtime(
        &mut self,
        rt: std::sync::Arc<agent::native_kernel::NativeRuntime>,
    ) {
        assert!(
            self.inject_native_kernel(rt),
            "inject_native_kernel_runtime 必须在 AppState clone 前调用"
        );
    }

    pub fn inject_approval(&mut self, gate: std::sync::Arc<approval::ApprovalGateImpl>) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "inject_approval 需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(inner) = exclusive {
            inner.approval = Some(gate);
        }
    }

    /// 注入收集型审计记录器（audit_mw 用例）：须在 build_router 前（同上时序约束）。
    pub fn inject_audit(&mut self, recorder: std::sync::Arc<dyn crate::audit::AuditRecorder>) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "inject_audit 需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(inner) = exclusive {
            inner.audit = Some(recorder);
        }
    }

    /// 测试辅助：把夹具用户（tester）降为普通用户（is_admin=false、无成员行）。
    /// 用于端点组 B 的权限码门控 403 用例：组织基座起判定按成员行角色
    /// （派生模型：判定按团队成员行角色 + created_by 锚，is_admin 不短路），
    /// 降级须同时移除租户成员行——这才是新模型的「无角色」。
    pub async fn downgrade_to_normal_user(&self) {
        let m = db_entities::users::Entity::find()
            .filter(db_entities::users::Column::Username.eq("tester"))
            .one(self.db.conn())
            .await
            .ok()
            .flatten();
        if let Some(m) = m {
            let tester_id = m.id;
            let mut am = m.into_active_model();
            am.is_platform_admin = sea_orm::Set(false);
            am.update(self.db.conn()).await.ok();
            // 派生模型「无角色」= 移除全部团队成员行（租户归属随之派生取消）
            db_entities::team_members::Entity::delete_many()
                .filter(db_entities::team_members::Column::UserId.eq(tester_id))
                .exec(self.db.conn())
                .await
                .ok();
            // 判定集缓存 30s TTL——成员行变更后即时失效（TenantTeamService 写操作同款
            // 语义），否则降级后首个请求仍命中旧权限集。
            self.authz
                .invalidate_user(tester_id)
                .await
                .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
        }
    }
}

// ---------------------------------------------------------------------------
// 组织测试帮助（组织基座 Task 4.4 计划口径）+ 审计收集器
// ---------------------------------------------------------------------------

/// 以夹具同密钥（[3u8; 32]）签 access token——各路由测试的 Bearer 面。
pub fn sign_access_token(user_id: Uuid) -> String {
    util_crypto::jwt::JwtIssuer::new(&[3u8; 32])
        .issue(&util_crypto::jwt::Claims {
            sub: user_id.to_string(),
            exp: chrono::Utc::now().timestamp() + 3600,
            iat: chrono::Utc::now().timestamp(),
            jti: Uuid::now_v7().to_string(),
            token_type: "access".into(),
        })
        .unwrap_or_else(|e| panic!("签发测试 token 失败: {e}"))
}

impl TestOrg {
    /// 建全局账号（非平台管理员、无任何成员关系）——需要成员关系的用例再挂
    /// [`Self::add_tenant_member`] / [`Self::add_team_member`]。
    pub async fn add_account(&self, username: &str) -> Uuid {
        self.state
            .auth
            .create_account_on(self.state.db.conn(), username, "pw-123456", None, false)
            .await
            .unwrap_or_else(|e| panic!("建号失败: {e}"))
    }

    /// 计划口径帮助函数（QA-DEF-P3-RBAC 派生模型）：建账号 + 挂团队成员行
    /// （租户归属从团队归属派生，一步化）。
    pub async fn add_user(&self, username: &str, role_code: &str) -> Uuid {
        let uid = self.add_account(username).await;
        self.add_team_member(uid, role_code).await;
        uid
    }

    /// QA-DEF-P3-RBAC 派生模型：挂团队成员行（本租户内置角色 code）并失效判定
    /// 缓存——租户归属从团队归属派生，一行即成员。
    pub async fn add_team_member(&self, user_id: Uuid, role_code: &str) {
        let role = db_entities::roles::Entity::find()
            .filter(db_entities::roles::Column::TenantId.eq(self.tenant))
            .filter(db_entities::roles::Column::Code.eq(role_code))
            .one(self.state.db.conn())
            .await
            .unwrap_or_else(|e| panic!("查询角色失败: {e}"))
            .unwrap_or_else(|| panic!("内置角色 {role_code} 应已播种"));
        self.state
            .tenant_team
            .add_team_member(self.team, user_id, role.id, self.user)
            .await
            .unwrap_or_else(|e| panic!("添加团队成员失败: {e}"));
        self.state
            .authz
            .invalidate_user(user_id)
            .await
            .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
    }

    /// 计划口径帮助函数：按用户名解析夹具库用户并签 access token（Bearer 值）。
    pub async fn login(&self, username: &str) -> String {
        let uid = self
            .state
            .auth
            .find_active_by_username(username)
            .await
            .unwrap_or_else(|e| panic!("查名失败: {e}"))
            .unwrap_or_else(|| panic!("用户 {username} 应已存在"));
        sign_access_token(uid)
    }
}

/// 收集型审计记录器（audit_mw 用例）：锁存 AuditEntry 供断言。
pub struct CollectingRecorder(std::sync::Mutex<Vec<crate::audit::AuditEntry>>);

impl CollectingRecorder {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self(std::sync::Mutex::new(Vec::new())))
    }

    /// 已收集条目快照（中间件异步落条目——调用方轮询直至齐或超时）。
    pub fn snapshot(&self) -> Vec<crate::audit::AuditEntry> {
        self.0.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl crate::audit::AuditRecorder for CollectingRecorder {
    fn record(
        &self,
        entry: crate::audit::AuditEntry,
    ) -> futures::future::BoxFuture<'static, Result<(), util::ErrorEnvelope>> {
        if let Ok(mut guard) = self.0.lock() {
            guard.push(entry);
        }
        Box::pin(async { Ok(()) })
    }
}
