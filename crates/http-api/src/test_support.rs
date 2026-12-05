//! 测试支撑：最小可运行 AppState（临时文件 SQLite + kv-memory）。
//! 仅 test-support feature 下编译；agent 由 Task 11 提供 mock 注入。
//! DSN 用临时文件而非 sqlite::memory:——读写双池下内存库每连接独立互不可见
//! （session 域测试同款结论），文件名 UUIDv7 防并行测试互踩。
use crate::state::{AppState, Inner};
use sea_orm::ActiveModelTrait;
use std::sync::Arc;
use uuid::Uuid;

pub async fn minimal_state() -> AppState {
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
    let tenant = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant),
        name: sea_orm::Set("t0".into()),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入租户失败: {e}"));
    db_entities::users::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()),
        tenant_id: sea_orm::Set(tenant),
        username: sea_orm::Set(Some("tester".into())),
        deleted_username: sea_orm::Set(None),
        password_hash: sea_orm::Set(
            util_crypto::password::hash_password("pw123456").unwrap_or_default(),
        ),
        display_name: sea_orm::Set("Tester".into()),
        is_admin: sea_orm::Set(true),
        created_at: sea_orm::Set(chrono::Utc::now()),
        deleted_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入用户失败: {e}"));

    // ObjectStorage/TranscriptStore 不可 Clone：各消费方独立装配（local 后端同根目录，语义等价）
    let bus = bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64)));
    let auth = Arc::new(authn::AuthService::new(
        db.clone(),
        util_crypto::jwt::JwtIssuer::new(&[3u8; 32]),
    ));
    let authz = Arc::new(authz::GrantsBook::new(
        db.clone(),
        Arc::new(kv_memory::MemoryCache::<String, String>::new(1024)),
    ));
    let sessions = Arc::new(session::SessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), mk_storage()),
    ));
    let transcript = transcript::TranscriptStore::new(db.clone(), mk_storage());
    let key: Arc<dyn util_crypto::KeyProvider> = Arc::new(util_crypto::EnvKeyProvider);

    let mut inner = Inner {
        cfg,
        db,
        cache: Arc::new(kv_memory::MemoryCache::<String, String>::new(1024)),
        bus,
        auth,
        authz,
        sessions,
        transcript,
        key,
        agent: None, // 端到端测试用 mock 注入（Task 11 提供 setter）
        #[cfg(feature = "approval")]
        approval: None,
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "attachments")]
        artifacts: None,
        #[cfg(feature = "audit")]
        audit_query: None,
        audit: None,
        #[cfg(feature = "test-support")]
        test_storage: mk_storage(),
        capabilities: vec!["agent".into(), "auth".into()],
        static_dir: None,
        embedded: false,
        allowed_origins: Vec::new(),
        runs: crate::routes::RunRegistry::default(),
    };
    // audit feature 关闭（audit crate Task 8 落地）时无注册者 → NoopRecorder；
    // 落地后此处应改走 collect_recorder（含 audit_query 填充），保持挂点语义不变。
    inner.audit = Some(Arc::new(crate::audit::NoopRecorder));
    AppState::from_inner(inner)
}

fn mk_storage() -> storage::ObjectStorage {
    storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("测试存储装配失败: {e}"))
}
