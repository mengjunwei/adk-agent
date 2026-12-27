//! 会话 purge 硬删级联的方言行为测试（NEW-2）：DELETE /api/sessions/{id} 的
//! purge 路径裸 SQL 原以 `?` 占位符直写，SQLite 可用、PG 语法全挂——
//! `Statement::from_sql_and_values` 不做 `?`→`$N` 改写（WSL 第四轮三节点
//! 确定性 5002，PG 日志原文
//! `DELETE FROM session_events WHERE session_id = ? AND tenant_id = ?`）。
//! 修复后占位符经 `db_core::dialect::build_stmt` 按方言下发。本文件在
//! **SQLite（恒跑）与 PG（ADK_TEST_PG_DSN 门控，未设跳过——CI db-matrix
//! 容器注入）双方言**锁同一行为：purge 成功 + 事件/指派/审批等待/投递/
//! 子代理登记/会话主行六面全清 + fork 指针切割。
//!
//! 断言形态纪律：禁 unwrap()/expect()——错误一律 panic! 透出防假红/假绿。
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, NotSet, QueryFilter, Set,
};
use session::SessionService;
use uuid::Uuid;

/// 双方言共享场景：建会话 + 六面旁表行（含 fork 子会话指针），purge 后
/// 全部清空且 fork 子会话指针置空。
async fn assert_purge_cascades(db: db_core::Database) {
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let project = db_entities::fixtures::seed_project(db.conn(), tenant, team, owner).await;
    let provider = db_entities::fixtures::seed_provider(db.conn(), tenant, team, owner).await;
    let ts = || {
        transcript::TranscriptStore::new(
            db.clone(),
            transcript::storage::ObjectStorage::new(&config::StorageSection::default())
                .unwrap_or_else(|e| panic!("存储初始化失败: {e}")),
        )
    };
    let svc = SessionService::new(db.clone(), ts());
    let parent = svc
        .create(
            tenant,
            team,
            owner,
            Some("purge-me"),
            None,
            1,
            project,
            provider,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("建会话失败: {e}"));

    // fork 子会话（fork_session_id 指向 parent——purge 的指针切割断言锚）
    let child = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::sessions::ActiveModel {
        id: Set(child),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("fork-child".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(3),
        fork_session_id: Set(Some(parent)),
        fork_ordinal: Set(Some(0)),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 fork 子会话失败: {e}"));
    // 五面无 FK 旁表行（purge 级联面，逐面各一条）
    db_entities::session_events::ActiveModel {
        session_id: Set(parent),
        tenant_id: Set(tenant),
        ordinal: Set(1),
        kind: Set(1),
        role: Set(Some(1)),
        agent_path: Set(String::new()),
        text: Set(Some("hello".into())),
        content_ref: Set(None),
        content_digest: Set(None),
        meta: Set(None),
        input_tokens: Set(None),
        output_tokens: Set(None),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 session_events 失败: {e}"));
    db_entities::session_assignments::ActiveModel {
        session_id: Set(parent),
        node_id: Set(Uuid::now_v7()),
        lease_expires_at: Set(now),
        generation: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 session_assignments 失败: {e}"));
    db_entities::approval_pending::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        session_id: Set(parent),
        owner_user_id: Set(owner),
        run_id: Set("run-1".into()),
        function_call_id: Set("call-1".into()),
        tool: Set("ask_user".into()),
        preview: Set("p".into()),
        created_at: Set(now),
        decision_json: Set(None),
        decided_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 approval_pending 失败: {e}"));
    db_entities::board::pending_injections::ActiveModel {
        seq: NotSet,
        session_id: Set(parent),
        kind: Set(1),
        envelope: Set("e".into()),
        created_at: Set(now),
        consumed_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 pending_injections 失败: {e}"));
    // subagent_launches 无实体（LaunchStore 全裸 SQL 面）——方言安全 INSERT 造数
    let backend = db.conn().get_database_backend();
    db.conn()
        .execute_raw(db_core::dialect::build_stmt(
            backend,
            "INSERT INTO subagent_launches \
             (id, tenant_id, parent_session_id, name, target, parent, mode, depth, \
             notify_parent, task, created_at) \
             VALUES ({0}, {1}, {2}, {3}, {4}, {5}, {6}, {7}, {8}, {9}, {10})",
            &[
                sea_orm::Value::String(Some("la-1".into())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(parent)),
                sea_orm::Value::String(Some("sub".into())),
                sea_orm::Value::String(Some("agent".into())),
                sea_orm::Value::String(Some("{}".into())),
                sea_orm::Value::String(Some("fresh".into())),
                sea_orm::Value::BigInt(Some(1)),
                sea_orm::Value::Bool(Some(true)),
                sea_orm::Value::String(Some("t".into())),
                sea_orm::Value::ChronoDateTimeUtc(Some(now)),
            ],
        ))
        .await
        .unwrap_or_else(|e| panic!("插 subagent_launches 失败: {e}"));

    // 造数自检：六面行齐（防假绿——级联断言前先证行存在）
    assert!(
        db_entities::sessions::Entity::find_by_id(parent)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查父会话失败: {e}"))
            .is_some(),
        "父会话应在库"
    );
    let events = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_events 失败: {e}"));
    assert_eq!(events.len(), 1, "session_events 造数应在库");
    let assigns = db_entities::session_assignments::Entity::find()
        .filter(db_entities::session_assignments::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_assignments 失败: {e}"));
    assert_eq!(assigns.len(), 1, "session_assignments 造数应在库");
    let pendings = db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 approval_pending 失败: {e}"));
    assert_eq!(pendings.len(), 1, "approval_pending 造数应在库");
    let injections = db_entities::board::pending_injections::Entity::find()
        .filter(db_entities::board::pending_injections::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 pending_injections 失败: {e}"));
    assert_eq!(injections.len(), 1, "pending_injections 造数应在库");
    let launches = db
        .conn()
        .query_all_raw(db_core::dialect::build_stmt(
            backend,
            "SELECT id FROM subagent_launches WHERE parent_session_id = {0}",
            &[sea_orm::Value::Uuid(Some(parent))],
        ))
        .await
        .unwrap_or_else(|e| panic!("查 subagent_launches 失败: {e}"));
    assert_eq!(launches.len(), 1, "subagent_launches 造数应在库");

    // purge 本体：NEW-2 主断言——PG 形态修复前本调用确定性 5002
    svc.purge(tenant, parent)
        .await
        .unwrap_or_else(|e| panic!("purge 失败（NEW-2 主断言）: {e}"));

    // 六面全清
    assert!(
        db_entities::sessions::Entity::find_by_id(parent)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查父会话失败: {e}"))
            .is_none(),
        "会话主行应删除"
    );
    let events = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_events 失败: {e}"));
    assert!(events.is_empty(), "事件行应级联清除: {:?}", events.len());
    let assigns = db_entities::session_assignments::Entity::find()
        .filter(db_entities::session_assignments::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_assignments 失败: {e}"));
    assert!(assigns.is_empty(), "指派行应级联清除");
    let pendings = db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 approval_pending 失败: {e}"));
    assert!(pendings.is_empty(), "审批等待行应级联清除");
    let injections = db_entities::board::pending_injections::Entity::find()
        .filter(db_entities::board::pending_injections::Column::SessionId.eq(parent))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 pending_injections 失败: {e}"));
    assert!(injections.is_empty(), "投递行应级联清除");
    let launches = db
        .conn()
        .query_all_raw(db_core::dialect::build_stmt(
            backend,
            "SELECT id FROM subagent_launches WHERE parent_session_id = {0}",
            &[sea_orm::Value::Uuid(Some(parent))],
        ))
        .await
        .unwrap_or_else(|e| panic!("查 subagent_launches 失败: {e}"));
    assert!(launches.is_empty(), "子代理登记行应级联清除");
    // fork 指针切割：子会话仍在、指针置空（UPDATE 形态断言锚）
    let child_row = db_entities::sessions::Entity::find_by_id(child)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 fork 子会话失败: {e}"));
    match child_row {
        Some(row) => assert!(row.fork_session_id.is_none(), "fork 指针应被切割置空"),
        None => panic!("fork 子会话不随 purge 删除"),
    }
}

/// SQLite 面（恒跑）：`?N` 编号占位符形态行为锁。
#[tokio::test]
async fn purge_cascade_sqlite() {
    let file = std::env::temp_dir().join(format!("adk-purge-sq-{}.db", Uuid::now_v7().simple()));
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
    assert_purge_cascades(db).await;
}

/// PG 面（ADK_TEST_PG_DSN 门控，未设跳过）：`$N` 编号占位符形态行为锁——
/// 修复前本场景 purge 必 5002（NEW-2 主缺陷证据）。
#[tokio::test]
async fn purge_cascade_postgres() {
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
    assert_purge_cascades(db).await;
}
