//! 记忆域装配测试（adk-memory 双后端 + 隔离映射 + 关键词闭环）：
//! - 装配面：sqlite 配置=构造+建表（挂入物料）/ 缺省=不构造（零泄漏）/
//!   cluster+sqlite=启动即拒（集群态须 PG）/ postgres=离线构造成功面（不要求活库；
//!   真连 PG 的集成面挂 CI db-matrix 特性标注另行覆盖）；
//! - 关键词闭环 smoke：SQLite 临时库写入→检索命中；
//! - 隔离：(租户,人,项目) 三键（语义升级，原双键例保留为租户维度组成面）——
//!   租户 A/B 互不可见 + 同租户同人跨项目互不可见；
//! - Runner 挂点：memory=Some 装配成功（挂入）/ 缺省 None 装配成功（不挂）。
use std::sync::Arc;

use adk_memory::{MemoryEntry, SearchRequest};
// 适配器 add 走 adk_core::Memory trait（项目档写路径），trait 方法须在作用域
use adk_core::Memory as _;
use agent::AgentBuildContext;
use config::{MemoryBackend, MemorySection, MemorySqliteSection, Profile};
use llm::test_support::MockLlm;
use uuid::Uuid;

/// 临时 SQLite 文件路径（测试结束尽力清刷；rwc 自动建文件）。
fn temp_sqlite_path(tag: &str) -> String {
    std::env::temp_dir()
        .join(format!("agent-mem-test-{tag}-{}.db", Uuid::now_v7()))
        .to_string_lossy()
        .into_owned()
}

fn cleanup_sqlite(path: &str) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

fn sqlite_section(path: &str) -> MemorySection {
    MemorySection {
        enabled: true,
        backend: MemoryBackend::Sqlite,
        sqlite: MemorySqliteSection { path: path.into() },
        postgres: Default::default(),
    }
}

#[tokio::test]
async fn disabled_by_default_constructs_nothing() {
    // 缺省段（enabled=false）：零构造零泄漏——build_memory_service 返回 None
    let svc = agent::build_memory_service(Profile::Solo, &MemorySection::default())
        .await
        .unwrap_or_else(|e| panic!("缺省段校验必须放行：{e}"));
    assert!(svc.is_none(), "enabled=false 必须返回 None（不挂形态）");
}

#[tokio::test]
async fn sqlite_config_constructs_and_closes_keyword_loop() {
    let path = temp_sqlite_path("loop");
    let svc = agent::build_memory_service(Profile::Solo, &sqlite_section(&path))
        .await
        .unwrap_or_else(|e| panic!("sqlite 配置构造+建表必须成功：{e}"));
    let Some(svc) = svc else {
        panic!("enabled=true + sqlite 必须构造出后端（挂入物料）");
    };

    // 关键词闭环 smoke：写入 → 检索命中（memory_identity 映射键同源）
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let mid = agent::memory_identity(tenant, owner, None, None);
    svc.add_session(
        &mid.app_name,
        &mid.user_id,
        &Uuid::now_v7().to_string(),
        vec![MemoryEntry::new(
            adk_core::Content::new("user").with_text("The deploy pipeline runs every Friday."),
            "user",
        )],
    )
    .await
    .unwrap_or_else(|e| panic!("记忆写入失败：{e}"));

    let found = svc
        .search(SearchRequest {
            query: "pipeline".into(),
            user_id: mid.user_id.clone(),
            app_name: mid.app_name.clone(),
            limit: None,
            min_score: None,
            project_id: mid.project_id.clone(),
        })
        .await
        .unwrap_or_else(|e| panic!("记忆检索失败：{e}"));
    assert_eq!(found.memories.len(), 1, "关键词命中恰一条");
    assert!(
        found.memories[0]
            .content
            .parts
            .iter()
            .find_map(|p| p.text())
            .unwrap_or_default()
            .contains("deploy pipeline"),
        "命中内容须为写入原文"
    );
    // 未命中词：零结果（纯关键词语义——无向量泛化）
    let miss = svc
        .search(SearchRequest {
            query: "quantum".into(),
            user_id: mid.user_id,
            app_name: mid.app_name,
            limit: None,
            min_score: None,
            project_id: None,
        })
        .await
        .unwrap_or_else(|e| panic!("未命中检索失败：{e}"));
    assert!(miss.memories.is_empty(), "无关词必须零命中");
    cleanup_sqlite(&path);
}

#[tokio::test]
async fn tenant_isolation_a_b_mutually_invisible() {
    // 语义升级注记：隔离已从 (租户,人) 双键升为 (租户,人,项目) 三键（三键由
    // memory_identity 的 project_id 维度承载，见
    // same_tenant_same_owner_cross_project_invisible）；本例保留为租户维度
    // 组成面——不同租户（各自无项目档）仍互不可见。
    let path = temp_sqlite_path("isol");
    let svc = agent::build_memory_service(Profile::Solo, &sqlite_section(&path))
        .await
        .unwrap_or_else(|e| panic!("sqlite 配置构造失败：{e}"));
    let Some(svc) = svc else {
        panic!("enabled=true + sqlite 必须构造出后端");
    };

    // 租户 A / B 各自映射身份写入（memory_identity：app_name=tenant、user_id=owner）
    let (tenant_a, tenant_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (owner_a, owner_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (mid_a, mid_b) = (
        agent::memory_identity(tenant_a, owner_a, None, None),
        agent::memory_identity(tenant_b, owner_b, None, None),
    );
    for (mid, text) in [
        (&mid_a, "Alpha tenant stores the quarterly report."),
        (&mid_b, "Beta tenant stores the on-call roster."),
    ] {
        svc.add_session(
            &mid.app_name,
            &mid.user_id,
            &Uuid::now_v7().to_string(),
            vec![MemoryEntry::new(
                adk_core::Content::new("user").with_text(text),
                "user",
            )],
        )
        .await
        .unwrap_or_else(|e| panic!("记忆写入失败：{e}"));
    }

    // 各自可见自己、互不可见（app/user 双维隔离——跨租户查询零命中）
    let search_of = |mid: &agent::MemoryIdentity, query: String| {
        let mid = mid.clone();
        let svc = svc.clone();
        async move {
            svc.search(SearchRequest {
                query,
                user_id: mid.user_id,
                app_name: mid.app_name,
                limit: None,
                min_score: None,
                project_id: mid.project_id,
            })
            .await
            .unwrap_or_else(|e| panic!("隔离检索失败：{e}"))
        }
    };
    let a_view = search_of(&mid_a, "stores".into()).await;
    assert_eq!(a_view.memories.len(), 1, "租户 A 只见自己的 1 条");
    assert!(
        a_view.memories[0]
            .content
            .parts
            .iter()
            .find_map(|p| p.text())
            .unwrap_or_default()
            .contains("Alpha"),
        "租户 A 命中的须是 A 内容"
    );
    let b_view = search_of(&mid_b, "stores".into()).await;
    assert_eq!(b_view.memories.len(), 1, "租户 B 只见自己的 1 条");
    assert!(
        b_view.memories[0]
            .content
            .parts
            .iter()
            .find_map(|p| p.text())
            .unwrap_or_default()
            .contains("Beta"),
        "租户 B 命中的须是 B 内容"
    );
    cleanup_sqlite(&path);
}

#[tokio::test]
async fn same_tenant_same_owner_cross_project_invisible() {
    // 三键隔离（语义升级核心例）：同租户同人，会话挂项目 A vs B——记忆互不可
    // 见。写入经项目 A 绑定的适配器（assemble 同构：new + with_project_id 消费
    // memory_identity 产物，落项目档）；检索按项目键 A/B 各自视图断言。
    let path = temp_sqlite_path("proj");
    let svc = agent::build_memory_service(Profile::Solo, &sqlite_section(&path))
        .await
        .unwrap_or_else(|e| panic!("sqlite 配置构造失败：{e}"));
    let Some(svc) = svc else {
        panic!("enabled=true + sqlite 必须构造出后端");
    };

    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let (project_a, project_b) = (Uuid::now_v7(), Uuid::now_v7());
    let mid_a = agent::memory_identity(tenant, owner, None, Some(project_a));
    let mid_b = agent::memory_identity(tenant, owner, None, Some(project_b));

    // 项目 A 绑定适配器写入（adk_core::Memory::add → add_entry_to_project 项目档）
    let adapter_a = adk_memory::MemoryServiceAdapter::new(
        svc.clone(),
        mid_a.app_name.clone(),
        mid_a.user_id.clone(),
    );
    let adapter_a = match mid_a.project_id.clone() {
        Some(pid) => adapter_a.with_project_id(pid),
        None => adapter_a,
    };
    adapter_a
        .add(adk_core::MemoryEntry {
            content: adk_core::Content::new("user")
                .with_text("Project alpha keeps the rollout checklist here."),
            author: "user".into(),
        })
        .await
        .unwrap_or_else(|e| panic!("项目 A 记忆写入失败：{e}"));

    // 各项目键视图检索（SearchRequest.project_id 即适配器绑定面同参）
    let view_of = |mid: &agent::MemoryIdentity, query: String| {
        let svc = svc.clone();
        let mid = mid.clone();
        async move {
            svc.search(SearchRequest {
                query,
                user_id: mid.user_id,
                app_name: mid.app_name,
                limit: None,
                min_score: None,
                project_id: mid.project_id,
            })
            .await
            .unwrap_or_else(|e| panic!("项目视图检索失败：{e}"))
        }
    };
    let a_view = view_of(&mid_a, "rollout".into()).await;
    assert_eq!(a_view.memories.len(), 1, "项目 A 视图命中自己 1 条");
    let b_view = view_of(&mid_b, "rollout".into()).await;
    assert!(
        b_view.memories.is_empty(),
        "同租户同人项目 B 视图必须零命中（三键第三维隔离）"
    );
    // 项目 B 绑定适配器写入后互不串（B 视图只见 B 条，A 视图只见 A 条）
    let adapter_b = adk_memory::MemoryServiceAdapter::new(
        svc.clone(),
        mid_b.app_name.clone(),
        mid_b.user_id.clone(),
    );
    let adapter_b = match mid_b.project_id.clone() {
        Some(pid) => adapter_b.with_project_id(pid),
        None => adapter_b,
    };
    adapter_b
        .add(adk_core::MemoryEntry {
            content: adk_core::Content::new("user")
                .with_text("Project beta tracks the rotation schedule here."),
            author: "user".into(),
        })
        .await
        .unwrap_or_else(|e| panic!("项目 B 记忆写入失败：{e}"));
    let b_view2 = view_of(&mid_b, "rollout".into()).await;
    assert!(
        b_view2.memories.is_empty(),
        "rollout 词属项目 A 条目，项目 B 视图仍零命中"
    );
    let b_view3 = view_of(&mid_b, "rotation".into()).await;
    assert_eq!(b_view3.memories.len(), 1, "项目 B 视图命中 B 条目");
    let a_view2 = view_of(&mid_a, "rotation".into()).await;
    assert!(
        a_view2.memories.is_empty(),
        "rotation 词属项目 B 条目，项目 A 视图零命中（双向隔离）"
    );
    cleanup_sqlite(&path);
}

#[tokio::test]
async fn session_project_id_reads_sessions_row_with_tenant_guard() {
    // 取数点实测（记忆第三键事实源）：session_project_id 经租户网关点查
    // sessions.project_id——命中返回 Some；跨租户探测与行缺失合并 None
    //（防探测 + 防御退化双语义）。真库真迁移（临时文件库）。
    let path = format!(
        "{}/agent-mem-sess-{}.db",
        std::env::temp_dir()
            .display()
            .to_string()
            .replace('\\', "/"),
        Uuid::now_v7().simple()
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: format!("sqlite://{path}?mode=rwc"),
    })
    .await
    .unwrap_or_else(|e| panic!("临时库连接失败：{e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("临时库迁移失败：{e}"));

    // 夹具组织 + 项目 + 供应商（sessions 两必选 FK 父行）
    let org = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let project =
        db_entities::fixtures::seed_project(db.conn(), org.tenant, org.team, org.owner).await;
    let provider =
        db_entities::fixtures::seed_provider(db.conn(), org.tenant, org.team, org.owner).await;
    let session = Uuid::now_v7();
    use sea_orm::ActiveModelTrait;
    db_entities::sessions::ActiveModel {
        id: sea_orm::Set(session),
        tenant_id: sea_orm::Set(org.tenant),
        owner_user_id: sea_orm::Set(org.owner),
        team_id: sea_orm::Set(org.team),
        visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: sea_orm::Set(project),
        provider_id: sea_orm::Set(provider),
        title: sea_orm::Set(Some("记忆取数夹具".into())),
        model_id: sea_orm::Set(None),
        settings: sea_orm::Set(None),
        source: sea_orm::Set(1),
        fork_session_id: sea_orm::Set(None),
        fork_ordinal: sea_orm::Set(None),
        last_active_at: sea_orm::Set(chrono::Utc::now()),
        created_at: sea_orm::Set(chrono::Utc::now()),
        updated_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 sessions 失败：{e}"));

    assert_eq!(
        agent::session_project_id(&db, org.tenant, session).await,
        Some(project),
        "命中会话行取 project_id（三键第三维事实源）"
    );
    assert_eq!(
        agent::session_project_id(&db, org.tenant, Uuid::now_v7()).await,
        None,
        "行缺失防御退化 None（全局档双键）"
    );
    assert_eq!(
        agent::session_project_id(&db, Uuid::now_v7(), session).await,
        None,
        "跨租户探测经网关合并 None（防探测语义）"
    );
    drop(db);
    cleanup_sqlite(&path);
}

#[tokio::test]
async fn cluster_with_sqlite_backend_is_startup_error() {
    let section = sqlite_section(&temp_sqlite_path("cluster"));
    let Err(err) = agent::build_memory_service(Profile::Cluster, &section).await else {
        panic!("cluster+sqlite 必须启动报错（集群态须 PG）");
    };
    assert!(
        err.to_string().contains("集群态须 PG"),
        "错误信息必须说明集群态须 PG，实际：{err}"
    );
}

#[tokio::test]
async fn postgres_config_constructs_offline_without_live_db() {
    // 构造成功面：惰性池离线构造（不拨号，端口 1 不可达也不影响构造）——
    // migrate/真连集成面挂 CI db-matrix 特性标注另行覆盖
    let section = MemorySection {
        enabled: true,
        backend: MemoryBackend::Postgres,
        sqlite: Default::default(),
        postgres: config::MemoryPostgresSection {
            dsn: "postgres://u:p@127.0.0.1:1/none".into(),
        },
    };
    // 离线构造面直接验证（build_memory_service 会走 migrate 需活库，启动路径另行覆盖）
    let svc = agent::postgres_service_offline(&section.postgres.dsn)
        .unwrap_or_else(|e| panic!("postgres 离线构造不应失败：{e}"));
    let mid = agent::memory_identity(Uuid::now_v7(), Uuid::now_v7(), None, None);
    // 适配器构造期绑定身份（装配形态与 service.rs assemble 同构）
    let adapter: Arc<dyn adk_core::Memory> = Arc::new(adk_memory::MemoryServiceAdapter::new(
        svc,
        mid.app_name,
        mid.user_id,
    ));
    let _ = adapter;
}

#[tokio::test]
async fn build_runner_mounts_memory_and_defaults_to_none() {
    // 挂入形态：sqlite 配置构造后端 → 适配器绑定身份 → build_runner 装配成功
    let path = temp_sqlite_path("mount");
    let Some(svc) = agent::build_memory_service(Profile::Solo, &sqlite_section(&path))
        .await
        .unwrap_or_else(|e| panic!("sqlite 配置构造失败：{e}"))
    else {
        panic!("enabled=true 必须构造出后端（挂入物料）");
    };
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let mid = agent::memory_identity(tenant, owner, None, None);
    let memory: Arc<dyn adk_core::Memory> = Arc::new(adk_memory::MemoryServiceAdapter::new(
        svc,
        mid.app_name.clone(),
        mid.user_id,
    ));
    let ctx = AgentBuildContext {
        thinking_effort: None,
        vision: true,
        pre_model_guard: None,
        app_name: mid.app_name.clone(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: Arc::new(MockLlm::new("mock", vec![])),
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: std::time::Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: Some(memory),
        retry_reflect: None,
    };
    let inner = agent::build_agent(AgentBuildContext {
        thinking_effort: None,
        vision: true,
        pre_model_guard: None,
        app_name: mid.app_name.clone(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: Arc::new(MockLlm::new("mock", vec![])),
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: std::time::Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: None,
        retry_reflect: None,
    })
    .await
    .unwrap_or_else(|e| panic!("build_agent 失败：{e}"));
    let runner = agent::build_runner(
        Arc::new(inner),
        Arc::new(adk_session::InMemorySessionService::default()),
        ctx,
    )
    .await
    .unwrap_or_else(|e| panic!("挂入 memory 的 build_runner 失败：{e}"));
    assert_eq!(
        runner.app_name(),
        mid.app_name,
        "Runner app_name 与记忆身份 app_name 同源（tenant 字符串形）"
    );

    // 缺省形态：memory=None → build_runner 装配成功（不挂，零记忆能力）
    let ctx_none = AgentBuildContext {
        thinking_effort: None,
        vision: true,
        pre_model_guard: None,
        app_name: mid.app_name.clone(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: Arc::new(MockLlm::new("mock", vec![])),
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: std::time::Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: None,
        retry_reflect: None,
    };
    let inner2 = agent::build_agent(AgentBuildContext {
        thinking_effort: None,
        vision: true,
        pre_model_guard: None,
        app_name: mid.app_name.clone(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: Arc::new(MockLlm::new("mock", vec![])),
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: std::time::Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: None,
        retry_reflect: None,
    })
    .await
    .unwrap_or_else(|e| panic!("build_agent 失败：{e}"));
    let runner2 = agent::build_runner(
        Arc::new(inner2),
        Arc::new(adk_session::InMemorySessionService::default()),
        ctx_none,
    )
    .await
    .unwrap_or_else(|e| panic!("缺省（不挂）build_runner 失败：{e}"));
    assert_eq!(runner2.app_name(), mid.app_name);
    cleanup_sqlite(&path);
}

/// 真连 PG 集成面（CI db-matrix / 本地容器矩阵标注，默认 ignore）：
/// `ADK_TEST_PG_DSN=postgres://… cargo test -p agent --test memory_test -- --ignored`
/// ——postgres 配置走完整 build_memory_service（连接 + migrate 建表含 pgvector
/// 扩展 + tsvector 关键词闭环）。需服务器装有 pgvector 扩展（源码实据：v1 建表
/// SQL 无条件 CREATE EXTENSION vector）。
#[tokio::test]
#[ignore = "真连 PG 集成面：ADK_TEST_PG_DSN 门控（CI db-matrix / docker-compose.test.yml）"]
async fn postgres_full_build_and_keyword_loop_against_live_pg() {
    let Ok(dsn) = std::env::var("ADK_TEST_PG_DSN") else {
        panic!("本测试须设 ADK_TEST_PG_DSN（-- --ignored 运行）");
    };
    let section = MemorySection {
        enabled: true,
        backend: MemoryBackend::Postgres,
        sqlite: Default::default(),
        postgres: config::MemoryPostgresSection { dsn },
    };
    let Some(svc) = agent::build_memory_service(Profile::Solo, &section)
        .await
        .unwrap_or_else(|e| panic!("postgres 完整构造（连接+migrate）失败：{e}"))
    else {
        panic!("enabled=true 必须构造出后端");
    };
    // 关键词闭环（tsvector 回落路径）：写入 → 检索命中
    let mid = agent::memory_identity(Uuid::now_v7(), Uuid::now_v7(), None, None);
    svc.add_session(
        &mid.app_name,
        &mid.user_id,
        &Uuid::now_v7().to_string(),
        vec![MemoryEntry::new(
            adk_core::Content::new("user").with_text("The pg keyword loop works end to end."),
            "user",
        )],
    )
    .await
    .unwrap_or_else(|e| panic!("PG 记忆写入失败：{e}"));
    let found = svc
        .search(SearchRequest {
            query: "keyword".into(),
            user_id: mid.user_id,
            app_name: mid.app_name,
            limit: None,
            min_score: None,
            project_id: None,
        })
        .await
        .unwrap_or_else(|e| panic!("PG 记忆检索失败：{e}"));
    assert!(
        found.memories.iter().any(|m| m
            .content
            .parts
            .iter()
            .any(|p| p.text().is_some_and(|t| t.contains("keyword")))),
        "PG tsvector 关键词必须命中写入原文"
    );
}
