//! 组织与权限基座实体落库往返（spec §2）：teams / tenant_members / team_members 三个新
//! 实体，roles / perm_items / 资源表的新列；`team_id` 在库层必填——缺省插入必须被拒。
//! 风格沿用仓库惯例：测试体内不用 unwrap()/expect()。
use sea_orm::{ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

async fn migrated() -> db_core::Database {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    db
}

/// FK 父行：tenants → users。
async fn seed_tenant_user(db: &db_core::Database) -> (Uuid, Uuid) {
    let (tenant, user) = (Uuid::now_v7(), Uuid::now_v7());
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        name: Set("t0".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 tenants 失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(user),
        username: Set(Some("alice".into())),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("Alice".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 users 失败: {e}"));
    (tenant, user)
}

#[tokio::test]
async fn org_entities_roundtrip() {
    let db = migrated().await;
    let (tenant, user) = seed_tenant_user(&db).await;

    // teams
    let team = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("平台组".into()),
        created_by: Set(user),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 teams 失败: {e}"));
    // 默认项目行（sessions.project_id 必选语义 FK 父行）
    let project = Uuid::now_v7();
    db_entities::projects::ActiveModel {
        id: Set(project),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("默认项目".into()),
        description: Set(None),
        created_by: Set(user),
        archived_at: Set(None),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 projects 失败: {e}"));
    let got = db_entities::teams::Entity::find_by_id(team)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 teams 失败: {e}"))
        .unwrap_or_else(|| panic!("teams 行不存在"));
    assert_eq!(
        (got.name.as_str(), got.tenant_id, got.created_by),
        ("平台组", tenant, user)
    );
    assert!(got.archived_at.is_none());

    // roles 新列
    let role = Uuid::now_v7();
    db_entities::roles::ActiveModel {
        id: Set(role),
        tenant_id: Set(tenant),
        code: Set("team_admin".into()),
        name: Set("团队管理员".into()),
        scope: Set(2),
        builtin: Set(true),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 roles 失败: {e}"));
    let got = db_entities::roles::Entity::find_by_id(role)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 roles 失败: {e}"))
        .unwrap_or_else(|| panic!("roles 行不存在"));
    assert_eq!(
        (got.code.as_str(), got.scope, got.builtin),
        ("team_admin", 2, true)
    );

    // perm_items 新列（用目录外的码——迁移已播种全部目录码，会撞唯一键）
    let perm = Uuid::now_v7();
    db_entities::perm_items::ActiveModel {
        id: Set(perm),
        code: Set("test:roundtrip".into()),
        parent_id: Set(None),
        kind: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 perm_items 失败: {e}"));
    let got = db_entities::perm_items::Entity::find_by_id(perm)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 perm_items 失败: {e}"))
        .unwrap_or_else(|| panic!("perm_items 行不存在"));
    assert_eq!(got.kind, 1);

    // 成员表（复合主键）
    let now = chrono::Utc::now();
    db_entities::tenant_members::ActiveModel {
        tenant_id: Set(tenant),
        user_id: Set(user),
        role_id: Set(role),
        created_by: Set(user),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 tenant_members 失败: {e}"));
    db_entities::team_members::ActiveModel {
        team_id: Set(team),
        user_id: Set(user),
        role_id: Set(role),
        created_by: Set(user),
        created_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 team_members 失败: {e}"));
    let tenant_rows = db_entities::tenant_members::Entity::find()
        .filter(db_entities::tenant_members::Column::TenantId.eq(tenant))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 tenant_members 失败: {e}"));
    assert_eq!(tenant_rows.len(), 1);
    assert_eq!(tenant_rows[0].role_id, role);
    let team_rows = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::TeamId.eq(team))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 team_members 失败: {e}"));
    assert_eq!(team_rows.len(), 1);
    assert_eq!(team_rows[0].user_id, user);

    // 供应商行（sessions.provider_id 必选 FK 父行）——轮转用例共用
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        name: Set("p".into()),
        protocol: Set(1),
        base_url: Set("http://127.0.0.1:9/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(team),
        visibility: Set(1),
        owner_user_id: Set(user),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 llm_providers 失败: {e}"));
    // 资源表新列：会话默认私有，供应商默认团队可见并带属主
    let session = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(session),
        tenant_id: Set(tenant),
        owner_user_id: Set(user),
        title: Set(None),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
        archived_at: Set(None),
        team_id: Set(team),
        visibility: Set(2),
        project_id: Set(project),
        provider_id: Set(provider),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 sessions 失败: {e}"));
    let got = db_entities::sessions::Entity::find_by_id(session)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 sessions 失败: {e}"))
        .unwrap_or_else(|| panic!("sessions 行不存在"));
    assert_eq!((got.team_id, got.visibility), (team, 2));

    let got = db_entities::llm_providers::Entity::find_by_id(provider)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读取 llm_providers 失败: {e}"))
        .unwrap_or_else(|| panic!("llm_providers 行不存在"));
    assert_eq!(
        (got.team_id, got.visibility, got.owner_user_id),
        (team, 1, user)
    );
}

#[tokio::test]
async fn session_requires_team_at_db_level() {
    // 库层守卫（spec §2.2）：team_id 是 NOT NULL，不靠应用层约定
    let db = migrated().await;
    let (tenant, user) = seed_tenant_user(&db).await;
    let sql = format!(
        "INSERT INTO sessions (id, tenant_id, owner_user_id, source, last_active_at, created_at, updated_at) \
         VALUES ('{}', '{tenant}', '{user}', 1, '2026-12-12T00:00:00Z', '2026-12-12T00:00:00Z', '2026-12-12T00:00:00Z')",
        Uuid::now_v7()
    );
    let res = db.conn().execute_unprepared(&sql).await;
    assert!(
        res.is_err(),
        "缺 team_id 的会话插入必须被库层 NOT NULL 拒绝"
    );
}
