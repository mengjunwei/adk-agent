//! 子代理标记过滤的方言行为测试（返工对照 WSL 集成测试发现 #5）：spawn 链对
//! subagent 会话注入 `settings.ctx_origin = 'subagent'`，用户列表按该标记过滤。
//! 原 `json_extract` 形态在 PG 读路径 5002（SQLite 函数，PG 无此函数）——修复后
//! 经 db-core::dialect 方言分支产出 `settings->>'ctx_origin'`（PG jsonb）/ 既有
//! `json_extract`（SQLite）。本文件在 **SQLite（恒跑）与 PG（ADK_TEST_PG_DSN
//! 门控，未设跳过——CI db-matrix 容器注入）双方言**锁同一行为：标记会话不出
//! 用户列表、普通会话照常返回。
//!
//! 断言形态纪律：禁 unwrap()/expect()——错误一律 panic! 透出防假红/假绿。
use sea_orm::{ActiveModelTrait, Set};
use session::SessionService;
use uuid::Uuid;

/// 双方言共享场景：建 2 个普通会话 + 1 个 ctx_origin=subagent 标记会话，
/// `list` 必须只回普通会话（标记面零泄漏）。
async fn assert_list_filters_ctx_origin(db: db_core::Database) {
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
        name: Set("dialect-provider".into()),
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
    let ts = || {
        transcript::TranscriptStore::new(
            db.clone(),
            transcript::storage::ObjectStorage::new(&config::StorageSection::default())
                .unwrap_or_else(|e| panic!("存储初始化失败: {e}")),
        )
    };
    let svc = SessionService::new(db.clone(), ts());
    let normal_a = svc
        .create(
            tenant,
            team,
            owner,
            Some("normal-a"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建 normal-a 失败: {e}"));
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let normal_b = svc
        .create(
            tenant,
            team,
            owner,
            Some("normal-b"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建 normal-b 失败: {e}"));
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let marked = svc
        .create(
            tenant,
            team,
            owner,
            Some("subagent-child"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建标记会话失败: {e}"));
    // spawn 链同款标记注入（settings 合并——update 漏斗）
    svc.update(
        tenant,
        marked,
        wire::dto::SessionPatch {
            title: None,
            model_id: None,
            settings: Some(serde_json::json!({ "ctx_origin": "subagent" })),
            project_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("标记注入失败: {e}"));

    let list = svc
        .list(tenant, Some(owner), 10, None)
        .await
        .unwrap_or_else(|e| panic!("列表失败: {e}"));
    let ids: Vec<String> = list.iter().map(|d| d.id.clone()).collect();
    assert_eq!(list.len(), 2, "标记会话不得进用户列表：{ids:?}");
    assert!(
        ids.contains(&normal_a.to_string()),
        "normal-a 应在列表：{ids:?}"
    );
    assert!(
        ids.contains(&normal_b.to_string()),
        "normal-b 应在列表：{ids:?}"
    );
    // 标记会话按 id 直取仍可达（过滤只在列表面，goal/子代理链不受影响）
    let marked_dto = svc
        .get(tenant, marked)
        .await
        .unwrap_or_else(|e| panic!("标记会话直取失败: {e}"));
    assert_eq!(marked_dto.title, "subagent-child");
}

/// SQLite 面（恒跑）：json_extract 形态行为锁。
#[tokio::test]
async fn list_filters_ctx_origin_sqlite() {
    let file = std::env::temp_dir().join(format!("adk-dialect-sq-{}.db", Uuid::now_v7().simple()));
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
    assert_list_filters_ctx_origin(db).await;
}

/// PG 面（ADK_TEST_PG_DSN 门控，未设跳过）：jsonb `->>'` 形态行为锁——
/// 修复前本场景 PG 必 5002（发现 #5 主缺陷证据）。
#[tokio::test]
async fn list_filters_ctx_origin_postgres() {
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
    assert_list_filters_ctx_origin(db).await;
}
