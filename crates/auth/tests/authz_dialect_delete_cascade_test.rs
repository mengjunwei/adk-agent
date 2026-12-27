//! 租户删除级联的方言行为测试（NEW-2 同族收口）：`delete_tenant` 的级联清理
//! 裸 SQL 原以 `?` 占位符直写（`Statement::from_sql_and_values` 不做 `?`→`$N`
//! 改写），SQLite 可用、PG 语法全挂——与 session purge（NEW-2 主缺陷）同族，
//! 全仓扫尾批次修复。修复后占位符经 `db_core::dialect::build_stmt` 按方言下发。
//! 本文件在 **SQLite（恒跑）与 PG（ADK_TEST_PG_DSN 门控，未设跳过）双方言**
//! 锁同一行为：删除成功（26 条级联语句 PG 全部通过解析执行）+ 会话旁表/board 族/
//! 资源面/组织结构面逐层清空 + 关联用户集返回。
//!
//! 断言形态纪律：禁 unwrap()/expect()——错误一律 panic! 透出防假红/假绿。
use auth::authz::{GrantsBook, TenantTeamService};
use kv_core::memory::MemoryCache;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, NotSet, QueryFilter, Set,
};
use std::sync::Arc;
use uuid::Uuid;

/// 双方言共享场景：init_tenant 播种（角色/默认团队/成员行）+ 会话与五面旁表 +
/// board 族 + grants + 供应商；delete_tenant 后逐层清空、租户行删除。
async fn assert_delete_tenant_cascades(db: db_core::Database) {
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let book = Arc::new(GrantsBook::new(
        db.clone(),
        Arc::new(MemoryCache::<String, String>::new(1024)),
    ));
    let svc = TenantTeamService::new(db.clone(), book.clone());
    let admin = Uuid::now_v7();
    let now = chrono::Utc::now();
    // 用户名全局唯一（uq_users_username）——随机后缀保重跑安全（同库残留不撞）
    let admin_name = format!("admin-{}", Uuid::now_v7().simple());
    db_entities::users::ActiveModel {
        id: Set(admin),
        username: Set(Some(admin_name)),
        password_hash: Set("x".into()),
        display_name: Set("admin".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 users 失败: {e}"));
    let tenant = svc
        // 租户名全局唯一（uq_tenants_name）——随机后缀保重跑安全（同库残留不撞）
        .init_tenant(
            &format!("t-dialect-{}", Uuid::now_v7().simple()),
            Some((admin, admin)),
        )
        .await
        .unwrap_or_else(|e| panic!("init_tenant 失败（NEW-2 同族主断言前置）: {e}"))
        .id;
    let team = db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::TenantId.eq(tenant))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 teams 失败: {e}"));
    assert_eq!(team.len(), 1, "init_tenant 应播种默认团队：{}", team.len());
    let team = team[0].id;
    // 项目行（init_tenant 播种默认项目——UNIQUE(team_id, name)，查询复用）
    let project = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 projects 失败: {e}"));
    assert!(!project.is_empty(), "init_tenant 应播种默认项目");
    let project = project[0].id;
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("p".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(admin),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 providers 失败: {e}"));
    let s1 = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(s1),
        tenant_id: Set(tenant),
        owner_user_id: Set(admin),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("s".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 sessions 失败: {e}"));
    // 五面无 FK 旁表行 + board 族 + grants（级联面代表样本）
    db_entities::session_events::ActiveModel {
        session_id: Set(s1),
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
        session_id: Set(s1),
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
        session_id: Set(s1),
        owner_user_id: Set(admin),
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
        session_id: Set(s1),
        kind: Set(1),
        envelope: Set("e".into()),
        created_at: Set(now),
        consumed_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 pending_injections 失败: {e}"));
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
                sea_orm::Value::Uuid(Some(s1)),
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
    let board = Uuid::now_v7();
    db_entities::board::boards::ActiveModel {
        board_id: Set(board),
        tenant_id: Set(tenant),
        user_id: Set(admin),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 boards 失败: {e}"));
    db_entities::board::board_channels::ActiveModel {
        board_id: Set(board),
        name: Set("general".into()),
        name_search: Set("general".into()),
        description: Set(None),
        created_by: Set(Uuid::now_v7()),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 board_channels 失败: {e}"));
    db_entities::board::board_posts::ActiveModel {
        seq: NotSet,
        board_id: Set(board),
        id: Set(Uuid::now_v7()),
        channel: Set("general".into()),
        root: Set(Uuid::now_v7()),
        author: Set("sess-1".into()),
        author_session: Set(s1),
        payload: Set("hi".into()),
        body_search: Set("hi".into()),
        request_id: Set("req-1".into()),
        request_json: Set("{}".into()),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 board_posts 失败: {e}"));
    db_entities::grants::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        subject_type: Set(1),
        subject_id: Set(admin),
        resource_type: Set("session".into()),
        resource_id: Set(s1),
        relation: Set("view".into()),
        created_by: Set(admin),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 grants 失败: {e}"));

    // 删除本体：NEW-2 同族主断言——PG 形态修复前本调用确定性 5002（26 条
    // 级联语句逐条过解析，任一失败即整体回滚报错）
    let affected = svc
        .delete_tenant(tenant)
        .await
        .unwrap_or_else(|e| panic!("delete_tenant 失败（NEW-2 同族主断言）: {e}"));
    assert!(
        affected.contains(&admin),
        "关联用户集应含管理员：{affected:?}"
    );

    // 逐层清空（逐表断言——各实体 Model 类型不同，不做异构聚合）
    macro_rules! assert_tenant_empty {
        ($what:expr, $entity:path, $col:path) => {{
            let rows = <$entity>::find()
                .filter($col.eq(tenant))
                .all(db.conn())
                .await
                .unwrap_or_else(|e| panic!("查 {}: {e}", $what));
            assert!(rows.is_empty(), "{} 应级联清除：{}", $what, rows.len());
        }};
    }
    assert!(
        db_entities::tenants::Entity::find_by_id(tenant)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 tenants 失败: {e}"))
            .is_none(),
        "租户行应删除"
    );
    assert_tenant_empty!(
        "sessions",
        db_entities::sessions::Entity,
        db_entities::sessions::Column::TenantId
    );
    assert_tenant_empty!(
        "llm_providers",
        db_entities::llm_providers::Entity,
        db_entities::llm_providers::Column::TenantId
    );
    assert_tenant_empty!(
        "grants",
        db_entities::grants::Entity,
        db_entities::grants::Column::TenantId
    );
    assert_tenant_empty!(
        "teams",
        db_entities::teams::Entity,
        db_entities::teams::Column::TenantId
    );
    assert_tenant_empty!(
        "projects",
        db_entities::projects::Entity,
        db_entities::projects::Column::TenantId
    );
    assert_tenant_empty!(
        "boards",
        db_entities::board::boards::Entity,
        db_entities::board::boards::Column::TenantId
    );
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_events 失败: {e}"));
    assert!(rows.is_empty(), "session_events 应级联清除：{}", rows.len());
    let rows = db_entities::session_assignments::Entity::find()
        .filter(db_entities::session_assignments::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_assignments 失败: {e}"));
    assert!(
        rows.is_empty(),
        "session_assignments 应级联清除：{}",
        rows.len()
    );
    let rows = db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 approval_pending 失败: {e}"));
    assert!(
        rows.is_empty(),
        "approval_pending 应级联清除：{}",
        rows.len()
    );
    let rows = db_entities::board::pending_injections::Entity::find()
        .filter(db_entities::board::pending_injections::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 pending_injections 失败: {e}"));
    assert!(
        rows.is_empty(),
        "pending_injections 应级联清除：{}",
        rows.len()
    );
    let rows = db_entities::board::board_channels::Entity::find()
        .filter(db_entities::board::board_channels::Column::BoardId.eq(board))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 board_channels 失败: {e}"));
    assert!(rows.is_empty(), "board_channels 应级联清除：{}", rows.len());
    let rows = db_entities::board::board_posts::Entity::find()
        .filter(db_entities::board::board_posts::Column::BoardId.eq(board))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 board_posts 失败: {e}"));
    assert!(rows.is_empty(), "board_posts 应级联清除：{}", rows.len());
    let launches = db
        .conn()
        .query_all_raw(db_core::dialect::build_stmt(
            backend,
            "SELECT id FROM subagent_launches WHERE tenant_id = {0}",
            &[sea_orm::Value::Uuid(Some(tenant))],
        ))
        .await
        .unwrap_or_else(|e| panic!("查 subagent_launches 失败: {e}"));
    assert!(launches.is_empty(), "subagent_launches 应级联清除");
    let roles = db_entities::roles::Entity::find()
        .filter(db_entities::roles::Column::TenantId.eq(tenant))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 roles 失败: {e}"));
    assert!(roles.is_empty(), "内置角色应级联清除：{}", roles.len());
    assert!(
        db_entities::users::Entity::find_by_id(admin)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 users 失败: {e}"))
            .is_some(),
        "用户本体不随租户删除（全局化）"
    );
}

/// SQLite 面（恒跑）：`?N` 编号占位符形态行为锁。
#[tokio::test]
async fn delete_tenant_cascade_sqlite() {
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: "sqlite::memory:".into(),
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    assert_delete_tenant_cascades(db).await;
}

/// PG 面（ADK_TEST_PG_DSN 门控，未设跳过）：`$N` 编号占位符形态行为锁——
/// 修复前本场景 delete_tenant 级联确定性 5002（NEW-2 同族）。
#[tokio::test]
async fn delete_tenant_cascade_postgres() {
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
    assert_delete_tenant_cascades(db).await;
}
