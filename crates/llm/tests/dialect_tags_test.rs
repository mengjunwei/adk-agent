//! 模型路由 capabilities tags 过滤的方言行为测试（返工对照 WSL 集成测试发现
//! #5）：task_type 自动路由按 `capabilities.tags` JSON 数组元素 LIKE 匹配选模型，
//! 原 `json_extract` 形态在 PG 5002——修复后 PG 走 `capabilities->>'tags'`。
//! SQLite（恒跑）/ PG（ADK_TEST_PG_DSN 门控）双方言锁同一行为：带 tag 的模型
//! 命中、无 tag 的不命中。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use uuid::Uuid;

/// 双方言共享场景：同供应商两模型（tags ["codegen"] 与 tags []），
/// `json_text_like` 过滤恰回带 tag 行。
async fn assert_tags_like_filters(db: db_core::Database) {
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("dialect-tags-provider".into()),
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
    let mk_model =
        |id: Uuid, key: &str, caps: serde_json::Value| db_entities::llm_models::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant),
            provider_id: Set(provider),
            model_key: Set(key.into()),
            display_name: Set(key.into()),
            capabilities: Set(Some(caps)),
            default_chat_model_id: Set(None),
        };
    let tagged = Uuid::now_v7();
    let plain = Uuid::now_v7();
    mk_model(
        tagged,
        "tagged-model",
        serde_json::json!({ "tags": ["codegen"] }),
    )
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 tagged 模型失败: {e}"));
    mk_model(plain, "plain-model", serde_json::json!({ "tags": [] }))
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 plain 模型失败: {e}"));

    let backend = db_core::Database::backend(&db);
    let hit = db_entities::llm_models::Entity::find()
        .filter(db_entities::llm_models::Column::ProviderId.eq(provider))
        .filter(db_entities::llm_models::Column::TenantId.eq(tenant))
        // 与 db_source.rs resolve_model 能力路由同形（json_text_like 收口）
        .filter(db_core::dialect::json_text_like(
            backend,
            "capabilities",
            "$.tags",
            "codegen",
        ))
        .order_by_asc(db_entities::llm_models::Column::ModelKey)
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("tags 过滤查询失败（PG 形态 5002 即在此暴露）: {e}"));
    assert_eq!(hit.len(), 1, "恰回带 tag 模型");
    assert_eq!(hit[0].id, tagged, "命中行 = tagged-model");
}

/// SQLite 面（恒跑）：json_extract 形态行为锁。
#[tokio::test]
async fn tags_like_filters_sqlite() {
    let file =
        std::env::temp_dir().join(format!("adk-dialect-llm-sq-{}.db", Uuid::now_v7().simple()));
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
    assert_tags_like_filters(db).await;
}

/// PG 面（ADK_TEST_PG_DSN 门控，未设跳过）：jsonb `->>'` 形态行为锁。
#[tokio::test]
async fn tags_like_filters_postgres() {
    let Ok(dsn) = std::env::var("ADK_TEST_PG_DSN") else {
        return;
    };
    if dsn.is_empty() {
        return;
    }
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "postgres".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("PG 连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("PG 迁移失败: {e}"));
    assert_tags_like_filters(db).await;
}
