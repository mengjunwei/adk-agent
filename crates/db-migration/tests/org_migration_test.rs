//! 组织与权限基座迁移（m20261212_000001_org_rbac）测试，spec §8.1 / §9「迁移」行：
//! - 新表与新列落库、权限目录种子、回滚链仍可执行；
//! - 带子表数据的旧库升级不丢行——SQLite 重建表必须先关外键检查，否则 DROP 被
//!   引用的父表会级联删除子行；升级后 `team_id` 全部回填到默认团队、成员关系正确、
//!   `foreign_key_check` 无违例。
//!
//! 夹具用裸 SQL 停在旧 schema（`Migrator::up` 步进 9 个），再跑第 10 个迁移。
use db_migration::Migrator;
use sea_orm::{ConnectionTrait, Statement};
use sea_orm_migration::MigratorTrait;

const T: &str = "10000000-0000-0000-0000-000000000001";
const ADMIN: &str = "10000000-0000-0000-0000-000000000002";
const MEMBER: &str = "10000000-0000-0000-0000-000000000003";
const TS: &str = "2026-12-01T00:00:00Z";

/// 本迁移播种的权限目录字面量（与 `authz::perms::CATALOG` 一致；db-migration 不依赖
/// authz，一致性由 authz 侧测试比对）。kind：1 菜单 2 资源。
const MENU_CODES: &[&str] = &[
    "menu:platform",
    "menu:tenants",
    "menu:accounts",
    "menu:tenant",
    "menu:teams",
    "menu:tenant_members",
    "menu:roles",
    "menu:sessions",
    "menu:team",
    "menu:team_members",
];
const RESOURCE_CODES: &[&str] = &[
    "tenant:manage",
    "user:manage",
    "team:manage",
    "member:manage",
    "role:manage",
    "audit:read",
    "rules:manage",
    "scheduler:manage",
    "team:manage_members",
    "provider:read",
    "provider:use",
    "provider:manage",
    "skill:read",
    "skill:use",
    "skill:manage",
    "mcp:read",
    "mcp:use",
    "mcp:manage",
    "session:create",
    "session:manage_any",
];

async fn fresh_migrated() -> db_core::Database {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));
    db
}

/// 停在旧 schema 并灌入带子表引用的数据（用户 / 会话 / 事件 / 附件 / 供应商 / 模型 /
/// MCP / skill / 授权）。
async fn old_schema_with_rows() -> db_core::Database {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败: {e}"));
    Migrator::up(db.conn(), Some(9))
        .await
        .unwrap_or_else(|e| panic!("旧 schema 迁移失败: {e}"));
    exec(
        &db,
        &format!("INSERT INTO tenants (id, name, created_at) VALUES ('{T}', 't0', '{TS}')"),
    )
    .await;
    exec(&db, &format!(
        "INSERT INTO users (id, tenant_id, username, deleted_username, password_hash, display_name, is_admin, created_at, deleted_at) \
         VALUES ('{ADMIN}', '{T}', 'admin', NULL, 'x', 'Admin', 1, '{TS}', NULL)"
    ))
    .await;
    exec(&db, &format!(
        "INSERT INTO users (id, tenant_id, username, deleted_username, password_hash, display_name, is_admin, created_at, deleted_at) \
         VALUES ('{MEMBER}', '{T}', 'member', NULL, 'x', 'Member', 0, '{TS}', NULL)"
    ))
    .await;
    // 旧引导形态：superadmin 角色 + user_roles 绑定（迁移应删除并换成内置角色）
    exec(
        &db,
        &format!("INSERT INTO roles (id, tenant_id, code) VALUES ('r-super', '{T}', 'superadmin')"),
    )
    .await;
    exec(
        &db,
        &format!("INSERT INTO user_roles (user_id, role_id) VALUES ('{ADMIN}', 'r-super')"),
    )
    .await;
    exec(
        &db,
        "INSERT INTO role_permissions (role_id, perm_code) VALUES ('r-super', 'provider:manage')",
    )
    .await;
    exec(&db, &format!(
        "INSERT INTO llm_providers (id, tenant_id, name, protocol, base_url, api_key_enc, key_suffix, enabled) \
         VALUES ('p1', '{T}', 'p', 1, 'http://127.0.0.1:9/v1', NULL, NULL, 1)"
    ))
    .await;
    exec(&db, &format!(
        "INSERT INTO llm_models (id, tenant_id, provider_id, model_key, display_name, capabilities, default_chat_model_id) \
         VALUES ('m1', '{T}', 'p1', 'gpt', 'GPT', NULL, NULL)"
    ))
    .await;
    for (sid, owner) in [("s1", ADMIN), ("s2", MEMBER)] {
        exec(&db, &format!(
            "INSERT INTO sessions (id, tenant_id, owner_user_id, title, model_id, settings, source, fork_session_id, fork_ordinal, last_active_at, created_at, updated_at, archived_at) \
             VALUES ('{sid}', '{T}', '{owner}', 't', 'm1', NULL, 1, NULL, NULL, '{TS}', '{TS}', '{TS}', NULL)"
        ))
        .await;
    }
    for ordinal in 1..=3 {
        exec(&db, &format!(
            "INSERT INTO session_events (session_id, tenant_id, ordinal, kind, role, agent_path, text, created_at) \
             VALUES ('s1', '{T}', {ordinal}, 1, 1, '', 'x', '{TS}')"
        ))
        .await;
    }
    exec(&db, &format!(
        "INSERT INTO attachments (id, tenant_id, owner_user_id, session_id, kind, mime, size, object_key, digest, created_at) \
         VALUES ('a1', '{T}', '{ADMIN}', 's1', 1, 'text/plain', 3, 'k', X'0102', '{TS}')"
    ))
    .await;
    exec(&db, &format!(
        "INSERT INTO mcp_servers (id, tenant_id, slug, transport, enabled) VALUES ('mc1', '{T}', 'fs', 2, 1)"
    ))
    .await;
    exec(&db, &format!(
        "INSERT INTO skills (id, tenant_id, slug, description, tags, allowed_tools, refs, trigger_only, content, builtin, enabled, created_at, updated_at) \
         VALUES ('sk1', '{T}', 'demo', 'd', '[]', '[]', '[]', 0, '# demo', 0, 1, '{TS}', '{TS}')"
    ))
    .await;
    exec(&db, &format!(
        "INSERT INTO grants (id, tenant_id, subject_type, subject_id, resource_type, resource_id, relation, created_by, created_at) \
         VALUES ('g1', '{T}', 1, '{MEMBER}', 'session', 's1', 'reader', '{ADMIN}', '{TS}')"
    ))
    .await;
    db
}

async fn exec(db: &db_core::Database, sql: &str) {
    db.conn()
        .execute_unprepared(sql)
        .await
        .unwrap_or_else(|e| panic!("执行失败（{sql}）: {e}"));
}

async fn count(db: &db_core::Database, sql: &str) -> i64 {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            sql.to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("查询失败（{sql}）: {e}"))
        .unwrap_or_else(|| panic!("查询无结果（{sql}）"))
        .try_get_by_index::<i64>(0)
        .unwrap_or_else(|e| panic!("取值失败（{sql}）: {e}"))
}

async fn columns(db: &db_core::Database, table: &str) -> Vec<String> {
    let rows = db
        .conn()
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!("PRAGMA table_info({table})"),
        ))
        .await
        .unwrap_or_else(|e| panic!("table_info({table}) 失败: {e}"));
    rows.iter()
        .map(|r| r.try_get_by_index::<String>(1).unwrap_or_default())
        .collect()
}

/// `PRAGMA foreign_key_list` 里引用的目标表名清单。
async fn fk_targets(db: &db_core::Database, table: &str) -> Vec<String> {
    let rows = db
        .conn()
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!("PRAGMA foreign_key_list({table})"),
        ))
        .await
        .unwrap_or_else(|e| panic!("foreign_key_list({table}) 失败: {e}"));
    rows.iter()
        .map(|r| r.try_get_by_index::<String>(2).unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn up_creates_org_tables_on_sqlite() {
    let db = fresh_migrated().await;
    // tenant_members 已随派生模型退役（迁移 14 DROP）——断言它不复存在
    for t in ["teams", "team_members"] {
        assert_eq!(
            count(
                &db,
                &format!("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{t}'")
            )
            .await,
            1,
            "表 {t} 必须存在"
        );
    }
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tenant_members'"
        )
        .await,
        0,
        "表 tenant_members 必须已退役"
    );
    let tenant_cols = columns(&db, "tenants").await;
    assert!(
        tenant_cols.contains(&"created_by".to_string()),
        "tenants 必须有列 created_by（派生管理员锚）：{tenant_cols:?}"
    );
    let roles = columns(&db, "roles").await;
    for c in ["name", "scope", "builtin", "created_at"] {
        assert!(
            roles.contains(&c.to_string()),
            "roles 必须有列 {c}：{roles:?}"
        );
    }
    assert!(
        columns(&db, "perm_items")
            .await
            .contains(&"kind".to_string())
    );
    for t in ["llm_providers", "mcp_servers", "skills", "sessions"] {
        let cols = columns(&db, t).await;
        for c in ["team_id", "visibility"] {
            assert!(cols.contains(&c.to_string()), "{t} 必须有列 {c}：{cols:?}");
        }
        assert!(
            fk_targets(&db, t).await.contains(&"teams".to_string()),
            "{t}.team_id 必须外键到 teams"
        );
    }
    for t in ["llm_providers", "mcp_servers", "skills"] {
        assert!(
            columns(&db, t).await.contains(&"owner_user_id".to_string()),
            "{t} 必须有列 owner_user_id"
        );
    }
}

#[tokio::test]
async fn catalog_seeded_idempotently() {
    let db = fresh_migrated().await;
    for code in MENU_CODES {
        assert_eq!(
            count(
                &db,
                &format!("SELECT COUNT(*) FROM perm_items WHERE code = '{code}' AND kind = 1")
            )
            .await,
            1,
            "菜单码 {code} 必须播种且 kind=1"
        );
    }
    for code in RESOURCE_CODES {
        assert_eq!(
            count(
                &db,
                &format!("SELECT COUNT(*) FROM perm_items WHERE code = '{code}' AND kind = 2")
            )
            .await,
            1,
            "资源码 {code} 必须播种且 kind=2"
        );
    }
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("重复迁移必须成功: {e}"));
    // 全量终态（含 m20261214_000001_projects 追加的 menu:projects + project:read/manage）
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM perm_items WHERE kind = 1").await,
        11
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM perm_items WHERE kind = 2").await,
        22
    );
}

#[tokio::test]
async fn upgrade_preserves_child_rows() {
    let db = old_schema_with_rows().await;
    // 零存量终裁：只跑第 10 个迁移（org_rbac 面断言）；11/12 为零存量新迁移
    // （NOT NULL ADD 空表语义），有行场景由 projects_migration_test 覆盖（空库断言）。
    Migrator::up(db.conn(), Some(1))
        .await
        .unwrap_or_else(|e| panic!("升级迁移失败: {e}"));

    // 子表行一行不少
    assert_eq!(count(&db, "SELECT COUNT(*) FROM session_events").await, 3);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM attachments").await, 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM llm_models").await, 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM sessions").await, 2);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM users").await, 2);

    // team_id 全部回填到该租户的默认团队
    for (t, expected) in [
        ("sessions", 2),
        ("llm_providers", 1),
        ("mcp_servers", 1),
        ("skills", 1),
    ] {
        assert_eq!(
            count(
                &db,
                &format!(
                    "SELECT COUNT(*) FROM {t} WHERE team_id = \
                     (SELECT id FROM teams WHERE tenant_id = '{T}' AND name = '默认团队')"
                )
            )
            .await,
            expected,
            "{t}.team_id 必须指向默认团队"
        );
    }
    // 可见性与属主
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM sessions WHERE visibility = 2").await,
        2
    );
    assert_eq!(
        count(
            &db,
            &format!("SELECT COUNT(*) FROM llm_providers WHERE visibility = 1 AND owner_user_id = '{ADMIN}'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            &format!("SELECT COUNT(*) FROM mcp_servers WHERE visibility = 1 AND owner_user_id = '{ADMIN}'")
        )
        .await,
        1
    );

    // 内置角色替换 superadmin
    assert_eq!(
        count(
            &db,
            &format!("SELECT COUNT(*) FROM roles WHERE tenant_id = '{T}' AND builtin = 1")
        )
        .await,
        4
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM roles WHERE code = 'superadmin'").await,
        0
    );
    // 成员关系：原管理员 → tenant_admin + team_admin；普通用户 → tenant_member + team_member
    fn holds(user: &str, table: &str, code: &str) -> String {
        format!(
            "SELECT COUNT(*) FROM {table} m JOIN roles r ON r.id = m.role_id \
             WHERE m.user_id = '{user}' AND r.code = '{code}'"
        )
    }
    assert_eq!(
        count(&db, &holds(ADMIN, "tenant_members", "tenant_admin")).await,
        1
    );
    assert_eq!(
        count(&db, &holds(MEMBER, "tenant_members", "tenant_member")).await,
        1
    );
    assert_eq!(
        count(&db, &holds(ADMIN, "team_members", "team_admin")).await,
        1
    );
    assert_eq!(
        count(&db, &holds(MEMBER, "team_members", "team_member")).await,
        1
    );
    // 授权关系改名
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM grants WHERE relation = 'viewer' AND resource_id = 's1'"
        )
        .await,
        1
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM grants WHERE relation = 'reader'").await,
        0
    );
    // 外键完整
    let violations = db
        .conn()
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check",
        ))
        .await
        .unwrap_or_else(|e| panic!("foreign_key_check 失败: {e}"));
    assert!(violations.is_empty(), "外键违例：{violations:?}");
    // 唯一键收紧到团队
    let ddl = db
        .conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='skills'",
        ))
        .await
        .unwrap_or_else(|e| panic!("读取 skills DDL 失败: {e}"))
        .unwrap_or_else(|| panic!("skills 表不存在"))
        .try_get_by_index::<String>(0)
        .unwrap_or_default();
    assert!(
        ddl.contains("uq_skills_team_slug"),
        "skills 唯一键必须是 (team_id, slug)：{ddl}"
    );
    assert!(
        !ddl.contains("uq_skills_tenant_slug"),
        "旧唯一键必须移除：{ddl}"
    );
}

#[tokio::test]
async fn down_keeps_rollback_chain_runnable() {
    let db = fresh_migrated().await;
    // 先确认 up 确实建了表（否则下面的「已删除」断言会空过）
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='teams'"
        )
        .await,
        1
    );
    Migrator::down(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("down 必须可执行（空库）: {e}"));
    for t in ["teams", "tenant_members", "team_members"] {
        assert_eq!(
            count(
                &db,
                &format!("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{t}'")
            )
            .await,
            0,
            "down 后 {t} 必须删除"
        );
    }
}

/// users 全局化（Task 4.1）：旧库 users 行迁移后——tenant_id 列消失、
/// is_platform_admin 值等于旧 is_admin、disabled_at 列就位、username 全局唯一
/// 索引在位（旧租户前导索引删除）、旧 org 域三表（user_roles / org_units /
/// org_unit_members）删除、引用 users 的子行数不变、foreign_key_check 无违例。
#[tokio::test]
async fn users_become_global_without_touching_children() {
    let db = old_schema_with_rows().await;
    // 零存量终裁：只跑第 10 个迁移（org_rbac 面断言；11/12 空表语义另测）
    Migrator::up(db.conn(), Some(1))
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));

    // 引用 users 的子行数不变（会话 2 / 事件 3 / 附件 1）
    assert_eq!(count(&db, "SELECT COUNT(*) FROM sessions").await, 2);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM session_events").await, 3);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM attachments").await, 1);

    // 列形态：tenant_id 删、is_platform_admin 在（值 = 旧 is_admin）、disabled_at 在
    let cols = columns(&db, "users").await;
    assert!(
        !cols.iter().any(|c| c == "tenant_id"),
        "users.tenant_id 应已删除：{cols:?}"
    );
    assert!(
        cols.iter().any(|c| c == "is_platform_admin"),
        "is_platform_admin 列应在位：{cols:?}"
    );
    assert!(
        cols.iter().any(|c| c == "disabled_at"),
        "disabled_at 列应在位：{cols:?}"
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM users WHERE is_platform_admin = 1"
        )
        .await,
        1,
        "旧 is_admin=1 行应平移为 is_platform_admin=1"
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM users WHERE is_platform_admin = 0"
        )
        .await,
        1
    );

    // username 全局唯一索引：新索引在位、旧租户前导索引删除
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'uq_users_username'"
        )
        .await,
        1,
        "uq_users_username 应在位"
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'uq_users_tenant_username'").await,
        0,
        "旧 uq_users_tenant_username 应已删除"
    );

    // 旧 org 域三表删除
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('user_roles', 'org_units', 'org_unit_members')").await,
        0,
        "user_roles / org_units / org_unit_members 应已删除"
    );

    // 全库外键无违例（无违例 = 空结果集，query_all 形态）
    let violations = db
        .conn()
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check",
        ))
        .await
        .unwrap_or_else(|e| panic!("foreign_key_check 失败: {e}"));
    assert!(violations.is_empty(), "外键违例：{violations:?}");
}
