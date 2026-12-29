//! 账号硬删级联的方言行为测试（NEW-2 同族收口）：`delete_account` 的级联清理
//! 裸 SQL 原以 `?` 占位符直写（`Statement::from_sql_and_values` 不做 `?`→`$N`
//! 改写），SQLite 可用、PG 语法全挂——与 session purge（NEW-2 主缺陷）同族。
//! 修复后占位符经 `db_core::dialect::build_stmt` 按方言下发。本文件在
//! **SQLite（恒跑）与 PG（ADK_TEST_PG_DSN 门控，未设跳过）双方言**锁同一行为：
//! 删除成功 + 无 FK 会话旁表显式清空 + grants 双向撤销 + fork 指针切割 +
//! 用户行 FK 级联收尾。
//!
//! 断言形态纪律：禁 unwrap()/expect()——错误一律 panic! 透出防假红/假绿。
use auth::authn::AuthService;
use db_core::Database;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, NotSet, QueryFilter, Set,
};
use util::crypto::jwt::JwtIssuer;
use uuid::Uuid;

/// 双方言共享场景：bob（被删）与 alice（幸存）双账号 + bob 会话 + 五面旁表行 +
/// 双向 grants + alice 指向 bob 会话的 fork 指针；删 bob 后级联面全清。
async fn assert_delete_account_cascades(db: Database) {
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let svc = AuthService::new(db.clone(), JwtIssuer::new(&[9u8; 32]));
    let tenant = Uuid::now_v7();
    let bob = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let now = chrono::Utc::now();
    // 租户名/用户名全局唯一（uq_tenants_name/uq_users_username）——随机后缀保重跑安全
    let suffix = Uuid::now_v7().simple().to_string();
    db_entities::tenants::ActiveModel {
        created_by: Set(None),
        id: Set(tenant),
        name: Set(format!("t-dialect-{suffix}")),
        brand_ref: Set(None),
        status: Set(1),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 tenants 失败: {e}"));
    for (id, name) in [
        (bob, format!("bob-{suffix}")),
        (alice, format!("alice-{suffix}")),
    ] {
        db_entities::users::ActiveModel {
            id: Set(id),
            username: Set(Some(name.clone())),
            password_hash: Set("x".into()),
            display_name: Set(name),
            is_platform_admin: Set(false),
            created_at: Set(now),
            disabled_at: Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 users 失败: {e}"));
    }
    let team = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(bob),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 teams 失败: {e}"));
    let project = Uuid::now_v7();
    db_entities::projects::ActiveModel {
        id: Set(project),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("默认项目".into()),
        description: Set(None),
        created_by: Set(bob),
        created_at: Set(now),
        updated_at: Set(now),
        workspace: Set(None), // 工作区 provision 元数据（item229 P1）
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 projects 失败: {e}"));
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
        owner_user_id: Set(bob),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 providers 失败: {e}"));
    // bob 会话 + alice 的 fork 子会话（指向 bob 会话——指针切割锚）
    let s1 = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(s1),
        tenant_id: Set(tenant),
        owner_user_id: Set(bob),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("bob-s".into())),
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
    .unwrap_or_else(|e| panic!("插 bob 会话失败: {e}"));
    let s2 = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(s2),
        tenant_id: Set(tenant),
        owner_user_id: Set(alice),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("alice-fork".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(3),
        fork_session_id: Set(Some(s1)),
        fork_ordinal: Set(Some(0)),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 fork 子会话失败: {e}"));
    // 五面无 FK 旁表行（显式级联面）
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
        owner_user_id: Set(bob),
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
    // subagent_launches 无实体——方言安全 INSERT 造数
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
    // 双向 grants（created_by=bob / subject=bob——OR 双臂各一条）
    for (id, subject, creator) in [(Uuid::now_v7(), alice, bob), (Uuid::now_v7(), bob, alice)] {
        db_entities::grants::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant),
            subject_type: Set(1),
            subject_id: Set(subject),
            resource_type: Set("session".into()),
            resource_id: Set(s1),
            relation: Set("view".into()),
            created_by: Set(creator),
            created_at: Set(now),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 grants 失败: {e}"));
    }

    // 删除本体：NEW-2 同族主断言——PG 形态修复前本调用确定性 5002
    svc.delete_account(bob)
        .await
        .unwrap_or_else(|e| panic!("delete_account 失败（NEW-2 同族主断言）: {e}"));

    // 级联面全清
    assert!(
        db_entities::users::Entity::find_by_id(bob)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 bob 失败: {e}"))
            .is_none(),
        "用户行应删除"
    );
    assert!(
        db_entities::sessions::Entity::find_by_id(s1)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查会话失败: {e}"))
            .is_none(),
        "bob 会话应随用户 FK 级联删除"
    );
    // 五面旁表逐表断言（各实体 Model 类型不同，不做异构聚合）
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_events 失败: {e}"));
    assert!(rows.is_empty(), "session_events 应级联清除: {}", rows.len());
    let rows = db_entities::session_assignments::Entity::find()
        .filter(db_entities::session_assignments::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 session_assignments 失败: {e}"));
    assert!(
        rows.is_empty(),
        "session_assignments 应级联清除: {}",
        rows.len()
    );
    let rows = db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 approval_pending 失败: {e}"));
    assert!(
        rows.is_empty(),
        "approval_pending 应级联清除: {}",
        rows.len()
    );
    let rows = db_entities::board::pending_injections::Entity::find()
        .filter(db_entities::board::pending_injections::Column::SessionId.eq(s1))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 pending_injections 失败: {e}"));
    assert!(
        rows.is_empty(),
        "pending_injections 应级联清除: {}",
        rows.len()
    );
    let launches = db
        .conn()
        .query_all_raw(db_core::dialect::build_stmt(
            backend,
            "SELECT id FROM subagent_launches WHERE parent_session_id = {0}",
            &[sea_orm::Value::Uuid(Some(s1))],
        ))
        .await
        .unwrap_or_else(|e| panic!("查 subagent_launches 失败: {e}"));
    assert!(launches.is_empty(), "subagent_launches 应级联清除");
    let grants = db_entities::grants::Entity::find()
        .filter(db_entities::grants::Column::TenantId.eq(tenant))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 grants 失败: {e}"));
    assert!(grants.is_empty(), "双向 grants 应撤销：{}", grants.len());
    // fork 指针切割：alice 会话仍在、指针置空
    let s2_row = db_entities::sessions::Entity::find_by_id(s2)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 fork 子会话失败: {e}"));
    match s2_row {
        Some(row) => assert!(row.fork_session_id.is_none(), "fork 指针应被切割置空"),
        None => panic!("幸存者 fork 子会话不随删除"),
    }
    assert!(
        db_entities::users::Entity::find_by_id(alice)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 alice 失败: {e}"))
            .is_some(),
        "幸存者不受影响"
    );
}

/// SQLite 面（恒跑）：`?N` 编号占位符形态行为锁。
#[tokio::test]
async fn delete_account_cascade_sqlite() {
    let db = Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: "sqlite::memory:".into(),
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    assert_delete_account_cascades(db).await;
}

/// PG 面（ADK_TEST_PG_DSN 门控，未设跳过）：`$N` 编号占位符形态行为锁——
/// 修复前本场景 delete_account 级联确定性 5002（NEW-2 同族）。
#[tokio::test]
async fn delete_account_cascade_postgres() {
    let Ok(dsn) = std::env::var("ADK_TEST_PG_DSN") else {
        return;
    };
    if dsn.is_empty() {
        return;
    }
    let db = Database::connect(&config::DatabaseSection {
        backend: "postgres".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("PG 连接失败: {e}"));
    assert_delete_account_cascades(db).await;
}
