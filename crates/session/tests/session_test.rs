//! 会话域行为测试：CRUD 往返 / 列表排序 / 配置合并 / 两段式删除级联 / fork 前缀零复制。
//! 测试全程离线；夹具用临时文件 SQLite——读写双池共享同一文件（内存库每连接独立，
//! transcript 读路径走读池会拿到空库）；夹具经 db_entities::fixtures 补插 FK 父行
//! （租户 / 用户 / 团队：sessions 的 owner_user_id 与 team_id 外键）。风格约束：测试体内禁 unwrap()/expect()——
//! 夹具与查询错误一律 `unwrap_or_else(|e| panic!("...: {e}"))` 透出，防静默吞错假红/假绿。
use sea_orm::{ActiveModelTrait, Set};
use session::SessionService;
use uuid::Uuid;

async fn setup() -> (
    SessionService,
    Uuid,
    Uuid,
    Uuid,
    transcript::TranscriptStore,
    Uuid,
    Uuid,
) {
    let file = std::env::temp_dir().join(format!("adk-session-{}.db", Uuid::now_v7().simple()));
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
    let provider = uuid::Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("session-test-provider".into()),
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
    // TranscriptStore 非 Clone：服务与测试断言各持一个实例（local 后端空 endpoint 同根目录）
    let objects = || {
        transcript::storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("存储初始化失败: {e}"))
    };
    let ts = transcript::TranscriptStore::new(db.clone(), objects());
    let svc = SessionService::new(db.clone(), transcript::TranscriptStore::new(db, objects()));
    (svc, tenant, team, owner, ts, project, provider)
}

#[tokio::test]
async fn create_then_get_roundtrip() {
    let (svc, tenant, team, owner, _, project, provider) = setup().await;
    let id = svc
        .create(
            tenant,
            team,
            owner,
            Some("调试会话"),
            None,
            2,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    assert_eq!(dto.title, "调试会话"); // phase3 定稿 title 非 Option（String）
    assert_eq!(dto.source, 2);
    // 跨租户隔离
    assert!(svc.get(Uuid::now_v7(), id).await.is_err());
}

#[tokio::test]
async fn list_orders_by_last_active_desc() {
    let (svc, tenant, team, owner, _, project, provider) = setup().await;
    let a = svc
        .create(
            tenant,
            team,
            owner,
            Some("a"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    // 隔开 last_active_at（亚毫秒碰撞会让 DESC 排序不稳定，防 flaky）
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let b = svc
        .create(
            tenant,
            team,
            owner,
            Some("b"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    let list = svc
        .list(tenant, Some(owner), 10, None)
        .await
        .unwrap_or_else(|e| panic!("列表失败: {e}"));
    assert_eq!(list.len(), 2);
    assert_eq!(
        list[0].id,
        b.to_string(),
        "最新创建（last_active_at 更大）在前"
    );
    assert_eq!(list[1].id, a.to_string());
}

#[tokio::test]
async fn update_merges_title_and_settings() {
    let (svc, tenant, team, owner, _, project, provider) = setup().await;
    let id = svc
        .create(
            tenant,
            team,
            owner,
            Some("旧标题"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    svc.update(
        tenant,
        id,
        wire::dto::SessionPatch {
            project_id: None,
            title: Some("新标题".into()),
            model_id: None,
            settings: Some(serde_json::json!({"thinkingLevel":"high"})), // SessionSettings camelCase 键
        },
    )
    .await
    .unwrap_or_else(|e| panic!("更新失败: {e}"));
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    assert_eq!(dto.title, "新标题");
    assert_eq!(
        dto.settings
            .as_ref()
            .and_then(|s| s.thinking_level.as_deref()),
        Some("high")
    );
    // B 档解析回显：显式设置时 effective=显式值（生效值与显式存储值分离，不回写）
    assert_eq!(dto.effective_thinking_level, "high");
    assert_eq!(dto.effective_approval_policy, "ask_when_needed");
}

#[tokio::test]
async fn delete_purges_row_and_cascades_events() {
    let (svc, tenant, team, owner, ts, project, provider) = setup().await;
    let id = svc
        .create(
            tenant,
            team,
            owner,
            Some("待删"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    ts.append(
        id,
        &mut vec![
            transcript::NewSessionEvent {
                kind: 1,
                role: Some(1),
                agent_path: String::new(),
                text: Some("hello".into()),
                content_ref: None,
                content_digest: None,
                meta: None,
                input_tokens: None,
                output_tokens: None,
            },
            transcript::NewSessionEvent {
                kind: 1,
                role: Some(2),
                agent_path: String::new(),
                text: Some("world".into()),
                content_ref: None,
                content_digest: None,
                meta: None,
                input_tokens: None,
                output_tokens: None,
            },
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("事件写入失败: {e}"));
    // 硬删（2026-12-20 裁定：DELETE 即物理清除，无归档相）：列表先行核对在列，
    // purge 后行级消失、事件级联清理（分区表无 FK，豁免条款②）
    let before = svc
        .list(tenant, Some(owner), 10, None)
        .await
        .unwrap_or_else(|e| panic!("列表失败: {e}"));
    assert!(before.iter().any(|d| d.id == id.to_string()), "删除前在列");
    svc.purge(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("清除失败: {e}"));
    let list = svc
        .list(tenant, Some(owner), 10, None)
        .await
        .unwrap_or_else(|e| panic!("列表失败: {e}"));
    assert!(
        list.iter().all(|d| d.id != id.to_string()),
        "删除后不出列表（行级消失）"
    );
    let events = ts
        .read(id, 0, 100)
        .await
        .unwrap_or_else(|e| panic!("事件读取失败: {e}"));
    assert!(events.is_empty(), "事件已级联清理");
    assert!(svc.get(tenant, id).await.is_err());
}

#[tokio::test]
async fn fork_shares_prefix_zero_copy() {
    let (svc, tenant, team, owner, ts, project, provider) = setup().await;
    let src = svc
        .create(
            tenant,
            team,
            owner,
            Some("原会话"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    ts.append(
        src,
        &mut vec![
            transcript::NewSessionEvent {
                kind: 1,
                role: Some(1),
                agent_path: String::new(),
                text: Some("m1".into()),
                content_ref: None,
                content_digest: None,
                meta: None,
                input_tokens: None,
                output_tokens: None,
            },
            transcript::NewSessionEvent {
                kind: 1,
                role: Some(1),
                agent_path: String::new(),
                text: Some("m2".into()),
                content_ref: None,
                content_digest: None,
                meta: None,
                input_tokens: None,
                output_tokens: None,
            },
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("事件写入失败: {e}"));
    let forked = svc
        .fork(tenant, src, 1, owner)
        .await
        .unwrap_or_else(|e| panic!("fork 失败: {e}"));
    let dto = svc
        .get(tenant, forked)
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    assert_eq!(dto.fork_session_id, Some(src.to_string()));
    assert_eq!(dto.fork_ordinal, Some(1));
    // 前缀共享零复制：源会话事件不受影响
    let events = ts
        .read(src, 0, 100)
        .await
        .unwrap_or_else(|e| panic!("事件读取失败: {e}"));
    assert_eq!(events.len(), 2);
}

#[tokio::test]
async fn update_settings_merges_object_keys() {
    // Object/Object 浅合并：base 保留其他键、patch 键覆盖（merge_json 核心分支回归防线）
    let (svc, tenant, team, owner, _, project, provider) = setup().await;
    let id = svc
        .create(
            tenant,
            team,
            owner,
            Some("合并"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    // 先注入 base settings（thinkingLevel + approvalPolicy），再打只含 thinkingLevel 的补丁
    svc.update(
        tenant,
        id,
        wire::dto::SessionPatch {
            project_id: None,
            title: None,
            model_id: None,
            settings: Some(
                serde_json::json!({"thinkingLevel":"low","approvalPolicy":"always_confirm"}),
            ),
        },
    )
    .await
    .unwrap_or_else(|e| panic!("base 注入失败: {e}"));
    svc.update(
        tenant,
        id,
        wire::dto::SessionPatch {
            project_id: None,
            title: None,
            model_id: None,
            settings: Some(serde_json::json!({"thinkingLevel":"high"})),
        },
    )
    .await
    .unwrap_or_else(|e| panic!("更新失败: {e}"));
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    let settings = dto.settings.unwrap_or_else(|| panic!("settings 应存在"));
    assert_eq!(settings.thinking_level, Some("high".into()), "patch 键覆盖");
    assert_eq!(
        settings.approval_policy,
        Some("always_confirm".into()),
        "base 其他键保留"
    );
}

#[tokio::test]
async fn fork_truncates_long_title_within_column_limit() {
    // 源标题超长时 fork 标题物化截断（VARCHAR(256)，MySQL/PG 严格模式不炸）
    let (svc, tenant, team, owner, _ts, project, provider) = setup().await;
    let src = svc
        .create(
            tenant,
            team,
            owner,
            Some(&"长".repeat(300)),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    let forked = svc
        .fork(tenant, src, 0, owner)
        .await
        .unwrap_or_else(|e| panic!("fork 失败: {e}"));
    let dto = svc
        .get(tenant, forked)
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    assert!(dto.title.chars().count() <= 256, "fork 标题不得超列宽");
}

/// B 档解析回显（PM 契约）：无显式设置的会话 effective=全局默认
/// （思考=medium / 审批=ask_when_needed）；显式存储字段保真 None 不回写。
#[tokio::test]
async fn get_without_explicit_settings_echoes_defaults() {
    let (svc, tenant, team, owner, _, project, provider) = setup().await;
    let id = svc
        .create(
            tenant,
            team,
            owner,
            Some("无显式设置"),
            None,
            2,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    assert_eq!(dto.effective_thinking_level, "medium");
    assert_eq!(dto.effective_approval_policy, "ask_when_needed");
    // 显式存储保真 None（分离契约：effective 不回写 settings）
    let explicit_unset = dto
        .settings
        .as_ref()
        .map(|s| s.thinking_level.is_none() && s.approval_policy.is_none())
        .unwrap_or(true);
    assert!(explicit_unset, "未显式设置时存储字段保真 None");
}

#[tokio::test]
async fn approval_and_thinking_patch_persist_clean_state_and_reject_invalid() {
    let (svc, tenant, team, owner, _ts, project, provider) = setup().await;
    let id = svc
        .create(
            tenant,
            team,
            owner,
            Some("策略归一"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    let patch = |settings| wire::dto::SessionPatch {
        project_id: None,
        title: None,
        model_id: None,
        settings: Some(settings),
    };

    // 先 snake_case 写 auto_approve → 落库归一成 approvalPolicy，回显与运行策略一致
    svc.update(
        tenant,
        id,
        patch(serde_json::json!({"approval_policy":"auto_approve"})),
    )
    .await
    .unwrap_or_else(|e| panic!("snake 写入失败: {e}"));
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"));
    assert_eq!(dto.effective_approval_policy, "auto_approve");
    assert_eq!(
        dto.settings
            .as_ref()
            .and_then(|s| s.approval_policy.clone()),
        Some("auto_approve".into())
    );

    // 再置 camelCase null → 清除覆盖回默认，旧 snake 键无残留
    svc.update(
        tenant,
        id,
        patch(serde_json::json!({"approvalPolicy":null})),
    )
    .await
    .unwrap_or_else(|e| panic!("null 恢复默认失败: {e}"));
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"));
    assert_eq!(dto.effective_approval_policy, "ask_when_needed");
    assert_eq!(
        dto.settings
            .as_ref()
            .and_then(|s| s.approval_policy.clone()),
        None
    );

    // 先设合法 auto_approve，再尝试非法值（含旧键非法值 / thinkingLevel 非法）→ Invalid 不入库
    svc.update(
        tenant,
        id,
        patch(serde_json::json!({"approvalPolicy":"auto_approve"})),
    )
    .await
    .unwrap_or_else(|e| panic!("设 auto_approve: {e}"));
    for bad in [
        serde_json::json!({"approvalPolicy":"bogus_policy"}),
        serde_json::json!({"approval_policy":"auto_approve2"}),
        serde_json::json!({"thinkingLevel":"turbo"}),
        serde_json::json!({"approvalPolicy":1}),
    ] {
        let r = svc.update(tenant, id, patch(bad.clone())).await;
        assert!(
            matches!(r, Err(util::AppError::Invalid(_))),
            "须拒绝并返 Invalid: {bad}"
        );
    }
    let dto = svc
        .get(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"));
    assert_eq!(
        dto.effective_approval_policy, "auto_approve",
        "非法写入不得改变原策略"
    );
}
