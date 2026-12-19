//! 三库贯通：同一套语义在 SQLite/PostgreSQL/MySQL 上一致（设计 §6.2 测试矩阵）。
//!
//! 运行方式：
//!   cargo test -p agent --test three_db_test                # SQLite（默认，随时可跑）
//!   ADK_TEST_PG_DSN=postgres://… cargo test -p agent --test three_db_test -- --ignored
//!   ADK_TEST_MYSQL_DSN=mysql://… cargo test -p agent --test three_db_test -- --ignored
//!
//! 本地容器矩阵（CI 同一拓扑，仓库根部）：
//!   docker compose -f docker-compose.test.yml up -d --wait
//!   ADK_TEST_PG_DSN='postgres://adk:adk@127.0.0.1:5432/adk_test' \
//!   ADK_TEST_MYSQL_DSN='mysql://adk:adk@127.0.0.1:3306/adk_test' \
//!   cargo test -p agent --test three_db_test -- --ignored
//!
//! 「步」语义对齐（Task 10 关注点）：`rewind` 的 target ordinal 与 `rewind_steps` 的
//! steps 均为**物理行数语义**（transcript 表行计数，含 agent 翻译层落库的业务行）；
//! 而历史投影（codec 读路径 `row_to_event`）会跳过非 RowMeta 业务行，此时投影事件数
//! 小于物理行数，"步"与"投影事件"二者存在定义偏差。本测试的事件只经
//! `append_event` 落 codec RowMeta 行（无业务行），物理行数 == 投影事件数，故下方
//! 断言数值在两种语义下一致；按物理行数语义书写并在注释中显式声明（收尾审查定稿：
//! 步的定义 = 物理行数，含业务行，投影过滤不影响步计数）。
use adk_core::{Content, Event, EventActions, LlmResponse};
// Session trait 方法经 Box<dyn Session> 对象类型直接解析，无须导入 trait 本身
use adk_session::{CreateRequest, DeleteRequest, GetRequest, ListRequest, SessionService};
use util::AppResult;

fn user_event(text: &str) -> Event {
    Event {
        id: String::new(),
        timestamp: chrono::Utc::now(),
        invocation_id: "inv".into(),
        branch: String::new(),
        author: "user".into(),
        llm_response: LlmResponse::new(Content::new("user").with_text(text)),
        actions: EventActions::default(),
        long_running_tool_ids: vec![],
        llm_request: None,
        provider_metadata: Default::default(),
    }
}

/// brief 传 `AppName::new(..)` 的写法不可编译（`new` 返回 `Result<Self, IdentityError>`，
/// 镜像 identity.rs:139）；跟随 service_test 用 `new_unchecked`（UUID 字符串合法不 panic）。
fn identity_of(tenant: &uuid::Uuid, owner: &uuid::Uuid, sid: &str) -> adk_core::AdkIdentity {
    adk_core::AdkIdentity {
        app_name: adk_core::AppName::new_unchecked(tenant.to_string()),
        user_id: adk_core::UserId::new_unchecked(owner.to_string()),
        session_id: adk_core::SessionId::new_unchecked(sid.to_string()),
    }
}

/// seed 租户、用户与默认团队行（sessions 行外键依赖：owner_user_id → users.id、
/// users.tenant_id → tenants.id；brief 代码块缺此步，直 create 会 FK 失败）。
/// 会话自组织基座迁移起会话归属团队——session-store create 的 fallback_team
/// 需要租户已有未归档 teams 行，一并预置。批4a-v2 供应商绑定必选语义：
/// create 内部链兜底 first_team_provider 需团队已有启用供应商行，一并预置。
async fn seed_tenant_user(db: &db_core::Database, tenant: uuid::Uuid, owner: uuid::Uuid) {
    use sea_orm::{ActiveModelTrait, Set};
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        archived_at: Set(None),
        name: Set(format!("tenant-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败（seed tenants）: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("user-{owner}"))),
        deleted_username: Set(None),
        password_hash: Set("test-hash".into()),
        display_name: Set("测试用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败（seed users）: {e}"));
    let team = uuid::Uuid::now_v7();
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
    .unwrap_or_else(|e| panic!("前置步骤失败（seed teams）: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        name: Set("默认供应商".into()),
        protocol: Set(1),
        base_url: Set("http://127.0.0.1:1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(team),
        visibility: Set(1),
        owner_user_id: Set(owner),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("前置步骤失败（seed llm_providers）: {e}"));
}

/// create → append → get → rewind → rewind_steps → delete 的最小闭环（AppError 判等返回）。
/// 所有断言按「步 = 物理行数」语义书写（见模块注释）。
async fn run_semantics(db: db_core::Database) -> AppResult<()> {
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-3db-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })?;
    let transcript = transcript::TranscriptStore::new(db.clone(), store);
    let svc = session_store::DbSessionService::new(db.clone(), transcript);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    seed_tenant_user(&db, tenant, owner).await;

    let sess = svc
        .create(CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    let sid = sess.id().to_string();
    for i in 0..3 {
        svc.append_event(&sid, user_event(&format!("第 {i} 句")))
            .await
            .map_err(|e| util::AppError::Internal(e.message))?;
    }
    let got = svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid.clone(),
            num_recent_events: None,
            after: None,
        })
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    // 3 次 append = 3 物理行（RowMeta），投影无业务行可滤，事件数必为 3
    assert_eq!(got.events().len(), 3, "get 投影事件数应等于物理行数 3");

    // list 语义：该用户名下应能看到刚建的会话
    let listed = svc
        .list(ListRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            limit: None,
            offset: None,
        })
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    assert_eq!(listed.len(), 1, "list 应命中刚建的会话");

    // health_check 语义：健康库返回通过
    svc.health_check()
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    assert!(
        got.events()
            .at(0)
            .map(|e| e.id.clone())
            .is_some_and(|id| id.ends_with(":1")),
        "事件 id 应为 {{session_id}}:{{ordinal}} 形态且 ordinal 从 1 起"
    );

    let identity = identity_of(&tenant, &owner, &sid);
    // rewind 到 ordinal 2：截断物理行 >2 的后缀，保留 2 行
    let rewound = svc
        .rewind(&identity, &format!("{sid}:2"))
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    assert_eq!(
        rewound.events().len(),
        2,
        "rewind 截断后按物理行数语义保留 2 行"
    );
    // rewind_steps(1)：物理行语义下再退 1 行，剩 1 行
    let stepped = svc
        .rewind_steps(&identity, 1)
        .await
        .map_err(|e| util::AppError::Internal(e.message))?;
    assert_eq!(
        stepped.events().len(),
        1,
        "rewind_steps(1) 物理行语义再退 1 行"
    );

    // delete 闭环：删除后 get 必须 NotFound
    svc.delete(DeleteRequest {
        app_name: tenant.to_string(),
        user_id: owner.to_string(),
        session_id: sid.clone(),
    })
    .await
    .map_err(|e| util::AppError::Internal(e.message))?;
    let after = svc
        .get(GetRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: sid,
            num_recent_events: None,
            after: None,
        })
        .await;
    assert!(after.is_err(), "delete 后 get 应失败");
    Ok(())
}

/// 容器 DSN 门控：env 缺省/为空返回 None（用例跳过）。
fn container_dsn(env_key: &str) -> Option<String> {
    match std::env::var(env_key) {
        Ok(d) if !d.is_empty() => Some(d),
        _ => None,
    }
}

#[tokio::test]
async fn sqlite_semantics() {
    // SQLite 是默认主路径：前置失败必须显红，禁静默跳过假绿（测试纪律）
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败（SQLite 测试库）: {e}"));
    run_semantics(db)
        .await
        .unwrap_or_else(|e| panic!("SQLite 语义断言失败: {e}"));
}

#[tokio::test]
#[ignore = "需 ADK_TEST_PG_DSN（CI 服务容器；本地 docker-compose.test.yml 可复现）"]
async fn postgres_semantics() {
    let Some(dsn) = container_dsn("ADK_TEST_PG_DSN") else {
        return; // 无 env：本地缺省跳过（#[ignore] 双保险，-- --ignored 也安全）
    };
    // backend 合法值以 db-core parse_backend 为准：postgres（非 postgresql）
    let cfg = config::DatabaseSection {
        backend: "postgres".into(),
        dsn,
    };
    let db = db_core::Database::connect(&cfg)
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败（PostgreSQL 连接）: {e}"));
    run_semantics(db)
        .await
        .unwrap_or_else(|e| panic!("PostgreSQL 语义断言失败: {e}"));
}

#[tokio::test]
#[ignore = "需 ADK_TEST_MYSQL_DSN（CI 服务容器；本地 docker-compose.test.yml 可复现）"]
async fn mysql_semantics() {
    let Some(dsn) = container_dsn("ADK_TEST_MYSQL_DSN") else {
        return; // 无 env：本地缺省跳过（#[ignore] 双保险，-- --ignored 也安全）
    };
    let cfg = config::DatabaseSection {
        backend: "mysql".into(),
        dsn,
    };
    let db = db_core::Database::connect(&cfg)
        .await
        .unwrap_or_else(|e| panic!("前置步骤失败（MySQL 连接）: {e}"));
    run_semantics(db)
        .await
        .unwrap_or_else(|e| panic!("MySQL 语义断言失败: {e}"));
}
