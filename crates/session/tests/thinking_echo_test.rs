//! item 110 低项 1 集成测试：thinking 回显与实际下发同源（DB 取行链路）。
//!
//! 会话显式思考档在绑定模型不可下发 effort/thinking（目录 Unsupported 姿态 /
//! capabilities.thinking 显式 false / 缺键保守）时，`SessionService::get` /
//! `list_for_team` 的 `effectiveThinkingLevel` 同源降级回显 `default`；模型可下发
//! 时维持显式档位。夹具临时文件 SQLite，全程离线。
use sea_orm::{ActiveModelTrait, Set};
use serde_json::json;
use session::SessionService;
use uuid::Uuid;

async fn setup() -> (
    SessionService,
    db_core::Database,
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    Uuid,
) {
    let file =
        std::env::temp_dir().join(format!("adk-session-echo-{}.db", Uuid::now_v7().simple()));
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
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let project = db_entities::fixtures::seed_project(db.conn(), tenant, team, owner).await;
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("echo-test-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插供应商失败: {e}"));
    let objects = || {
        transcript::storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("存储初始化失败: {e}"))
    };
    let svc = SessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects()),
    );
    (svc, db, tenant, team, owner, project, provider)
}

/// 插模型行（capabilities JSON 直传，None = 缺键）。
async fn seed_model(
    db: &db_core::Database,
    tenant: Uuid,
    provider: Uuid,
    model_key: &str,
    capabilities: Option<serde_json::Value>,
) -> Uuid {
    let id = Uuid::now_v7();
    db_entities::llm_models::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        provider_id: Set(provider),
        model_key: Set(model_key.into()),
        display_name: Set(model_key.into()),
        capabilities: Set(capabilities),
        default_chat_model_id: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插模型失败: {e}"));
    id
}

#[tokio::test]
async fn get_and_list_degrade_echo_for_unsupported_bound_model() {
    let (svc, db, tenant, team, owner, project, provider) = setup().await;
    // 目录 Unsupported 姿态（claude-sonnet-4-5-*），capabilities 显式 true 也不可下发
    let unsupported = seed_model(
        &db,
        tenant,
        provider,
        "claude-sonnet-4-5-20250929",
        Some(json!({"thinking": true})),
    )
    .await;
    // 目录 Unknown 姿态 + 显式 true → 可下发对照
    let takes = seed_model(
        &db,
        tenant,
        provider,
        "glm-4.6",
        Some(json!({"thinking": true})),
    )
    .await;
    let degraded = svc
        .create(
            tenant,
            team,
            owner,
            Some("degraded"),
            Some(unsupported),
            1,
            project,
            provider,
            Some(json!({"thinkingLevel": "medium"})),
        )
        .await
        .unwrap_or_else(|e| panic!("创建降级会话失败: {e}"));
    let kept = svc
        .create(
            tenant,
            team,
            owner,
            Some("kept"),
            Some(takes),
            1,
            project,
            provider,
            Some(json!({"thinkingLevel": "medium"})),
        )
        .await
        .unwrap_or_else(|e| panic!("创建对照会话失败: {e}"));

    // ① get：降级会话回显真实值 default；可下发会话维持显式 medium
    let dto = svc
        .get(tenant, degraded)
        .await
        .unwrap_or_else(|e| panic!("get 降级会话失败: {e}"));
    assert_eq!(dto.effective_thinking_level, "default");
    let dto_kept = svc
        .get(tenant, kept)
        .await
        .unwrap_or_else(|e| panic!("get 对照会话失败: {e}"));
    assert_eq!(dto_kept.effective_thinking_level, "medium");

    // ② list_for_team：同源降级（批量取行链路）
    let rows = svc
        .list_for_team(
            team,
            Some(owner),
            Vec::new(),
            session::ProjectScope::All,
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(rows.len(), 2, "两会话都应入列表");
    for dto in &rows {
        let want = if dto.id == degraded.to_string() {
            "default"
        } else {
            "medium"
        };
        assert_eq!(
            dto.effective_thinking_level, want,
            "list 回显应与 get 同源：{}",
            dto.title
        );
    }
}

#[tokio::test]
async fn missing_capabilities_key_degrades_echo_conservatively() {
    let (svc, db, tenant, team, owner, project, provider) = setup().await;
    // 建档未标记（capabilities NULL）→ 保守按不可下发 → 回显降级
    let unmarked = seed_model(&db, tenant, provider, "glm-4.6", None).await;
    let id = svc
        .create(
            tenant,
            team,
            owner,
            Some("unmarked"),
            Some(unmarked),
            1,
            project,
            provider,
            Some(json!({"thinkingLevel": "medium"})),
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("get 失败: {e}"));
    assert_eq!(
        dto.effective_thinking_level, "default",
        "缺键保守降级应与运行时同判"
    );
}
