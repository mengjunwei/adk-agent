//! 硬删裁定迁移（m20261220_000001_hard_delete_policy）测试——临时 SQLite 库：
//! - 空库全量迁移后：五软删列退役（tenants/projects/sessions/users 的 archived_at/
//!   deleted_at/deleted_username 不在；teams.archived_at 保留——归档/恢复特性）；
//!   uq_tenants_name 唯一索引在位（同名第二笔插行被库级拒绝——N2 收口）；
//! - 归属 FK 退役：teams/projects/grants 的 creator FK、三资源表 owner FK 不在
//!   （teams.tenant 等归属 FK 保留）；创建过团队的用户可硬删（删除可行性面）；
//! - 存量硬清：先迁到 17 → 裸 SQL 造软删租户/软删账号及其派生链 → 迁移 18 →
//!   软删行 + 派生行全消失、存活行不受累。
use db_migration::Migrator;
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};
use sea_orm_migration::MigratorTrait;

async fn exec(db: &db_core::Database, sql: &str) {
    db.conn()
        .execute_unprepared(sql)
        .await
        .unwrap_or_else(|e| panic!("SQL 执行失败 {sql:?}: {e}"));
}

async fn count(db: &db_core::Database, sql: &str) -> i64 {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            sql.to_owned(),
        ))
        .await
        .unwrap_or_else(|e| panic!("探测失败: {e}"))
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0)
}

/// 列在位探测（PRAGMA table_info）。
async fn has_col(db: &db_core::Database, table: &str, col: &str) -> bool {
    count(
        db,
        &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{col}'"),
    )
    .await
        > 0
}

/// FK 在位探测（pragma_foreign_key_list 按 from 列）。
async fn has_fk(db: &db_core::Database, table: &str, from_col: &str) -> bool {
    count(
        db,
        &format!(
            "SELECT COUNT(*) FROM pragma_foreign_key_list('{table}') WHERE \"from\" = '{from_col}'"
        ),
    )
    .await
        > 0
}

#[tokio::test]
async fn hard_delete_policy_drops_soft_delete_columns_and_adds_tenant_name_unique() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));

    // 软删列退役
    for (table, col) in [
        ("tenants", "archived_at"),
        ("projects", "archived_at"),
        ("sessions", "archived_at"),
        ("users", "deleted_at"),
        ("users", "deleted_username"),
    ] {
        assert!(!has_col(&db, table, col).await, "{table}.{col} 应已退役");
    }
    // teams.archived_at 保留（归档/恢复特性，非删除语义）
    assert!(
        has_col(&db, "teams", "archived_at").await,
        "teams.archived_at 保留（归档/恢复）"
    );

    // uq_tenants_name 在位
    let idx = count(
        &db,
        "SELECT COUNT(*) FROM pragma_index_list('tenants') WHERE name = 'uq_tenants_name'",
    )
    .await;
    assert_eq!(idx, 1, "uq_tenants_name 唯一索引在位");

    // 同名第二笔插行被库级拒绝（应用层 4708 判重的兜底——N2 收口）
    exec(
        &db,
        "INSERT INTO tenants (id, name, created_by, status, created_at) \
         VALUES ('11111111-1111-4111-8111-111111111111', 'dup-name', NULL, 1, \
         '2026-12-20T00:00:00Z')",
    )
    .await;
    let dup = db.conn().execute_unprepared(
        "INSERT INTO tenants (id, name, created_by, status, created_at) \
         VALUES ('22222222-2222-4222-8222-222222222222', 'dup-name', NULL, 1, \
         '2026-12-20T00:00:00Z')",
    );
    assert!(dup.await.is_err(), "同名第二笔插行必须被唯一索引拒绝");
}

#[tokio::test]
async fn hard_delete_policy_relaxes_user_attribution_foreign_keys() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));

    // 归属 FK 退役：creator/owner 列不再持 FK（溯源语义，对齐 tenants.created_by 先例）
    for (table, col) in [
        ("teams", "created_by"),
        ("projects", "created_by"),
        ("grants", "created_by"),
        ("llm_providers", "owner_user_id"),
        ("mcp_servers", "owner_user_id"),
        ("skills", "owner_user_id"),
    ] {
        assert!(
            !has_fk(&db, table, col).await,
            "{table}.{col} 归属 FK 应已退役"
        );
    }
    // 连接级外键开关回位（PRAGMA OFF 后必须 ON——池化连接约束状态守护）
    let fk_flag = db
        .conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "PRAGMA foreign_keys".to_owned(),
        ))
        .await
        .unwrap_or_else(|e| panic!("PRAGMA foreign_keys 探测失败: {e}"))
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        .unwrap_or(-1);
    assert_eq!(fk_flag, 1, "迁移后连接的 foreign_keys 必须回位为 ON");

    // 归属域 FK 保留：tenant/team 链不受本迁移影响
    for (table, col) in [
        ("teams", "tenant_id"),
        ("projects", "team_id"),
        ("llm_providers", "team_id"),
        ("mcp_servers", "team_id"),
        ("skills", "team_id"),
        ("sessions", "team_id"),
        ("sessions", "project_id"),
        ("team_members", "user_id"),
        ("sessions", "owner_user_id"),
        ("api_tokens", "user_id"),
    ] {
        assert!(
            has_fk(&db, table, col).await,
            "{table}.{col} 归属 FK 应保留"
        );
    }

    // 删除可行性：创建过团队的用户可硬删（归属链清成员行后行级删除不再被拦）
    exec(
        &db,
        "INSERT INTO tenants (id, name, created_by, status, created_at) \
         VALUES ('33333333-3333-4333-8333-333333333333', 'fk-relax-t', \
         '44444444-4444-4444-8444-444444444444', 1, '2026-12-20T00:00:00Z')",
    )
    .await;
    exec(
        &db,
        "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, created_at, disabled_at) \
         VALUES ('44444444-4444-4444-8444-444444444444', 'creator-u', 'x', 'c', 0, '2026-12-20T00:00:00Z', NULL)",
    )
    .await;
    exec(
        &db,
        "INSERT INTO teams (id, tenant_id, name, created_by, created_at, archived_at) \
         VALUES ('55555555-5555-4555-8555-555555555555', '33333333-3333-4333-8333-333333333333', \
         'creators-team', '44444444-4444-4444-8444-444444444444', '2026-12-20T00:00:00Z', NULL)",
    )
    .await;
    // 删除创建者：无成员行可清（teams.created_by 已无 FK）——行级删除成功
    exec(
        &db,
        "DELETE FROM users WHERE id = '44444444-4444-4444-8444-444444444444'",
    )
    .await;
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM users WHERE id = '44444444-4444-4444-8444-444444444444'"
        )
        .await,
        0,
        "创建过团队的用户行级删除成功"
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM teams").await,
        1,
        "团队行存活（资源属团队，不随创建者消亡）"
    );

    // 重建逐列复刻守护：skills/mcp_servers 的 display_name（m20261219_000001 追加）
    // 在重建后仍在位且可写（防列复刻遗漏——down 链/实体投影均依赖）
    exec(
        &db,
        "INSERT INTO skills (id, tenant_id, slug, description, tags, allowed_tools, refs, \
         trigger_only, content, builtin, enabled, created_at, updated_at, team_id, visibility, \
         owner_user_id, display_name) \
         VALUES ('66666666-6666-4666-8666-666666666666', '33333333-3333-4333-8333-333333333333', \
         'probe-skill', 'd', '[]', '[]', '[]', 0, 'content', 0, 1, '2026-12-20T00:00:00Z', \
         '2026-12-20T00:00:00Z', '55555555-5555-4555-8555-555555555555', 1, \
         '77777777-7777-4777-8777-777777777777', '探针显示名')",
    )
    .await;
    let got = db
        .conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT display_name FROM skills WHERE slug = 'probe-skill'".to_owned(),
        ))
        .await
        .unwrap_or_else(|e| panic!("display_name 回读失败: {e}"))
        .and_then(|r| r.try_get_by_index::<String>(0).ok())
        .unwrap_or_default();
    assert_eq!(got, "探针显示名", "skills.display_name 重建后在位且保真");
}

#[tokio::test]
async fn hard_delete_policy_purges_legacy_soft_deleted_rows_with_derived_chain() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    // 迁移到 17（硬删迁移前置态：软删列仍在位）→ 裸 SQL 造存量 → 应用 18
    Migrator::up(db.conn(), Some(17))
        .await
        .unwrap_or_else(|e| panic!("前置迁移失败: {e:?}"));

    const T_DEAD: &str = "aaaaaaa1-0000-4000-8000-000000000001";
    const T_ALIVE: &str = "aaaaaaa2-0000-4000-8000-000000000002";
    const U_DEAD: &str = "bbbbbbb1-0000-4000-8000-000000000001";
    const U_ALIVE: &str = "bbbbbbb2-0000-4000-8000-000000000002";
    const TEAM_DEAD: &str = "ccccccc1-0000-4000-8000-000000000001";
    const TEAM_ALIVE: &str = "ccccccc2-0000-4000-8000-000000000002";
    const PROJ_DEAD: &str = "ddddddd1-0000-4000-8000-000000000001";
    const PROJ_ALIVE: &str = "ddddddd2-0000-4000-8000-000000000002";
    const S_DEAD: &str = "eeeeeee1-0000-4000-8000-000000000001";
    const S_ALIVE: &str = "eeeeeee2-0000-4000-8000-000000000002";
    const ROLE_DEAD: &str = "fffffff1-0000-4000-8000-000000000001";
    const ROLE_ALIVE: &str = "fffffff2-0000-4000-8000-000000000002";
    const TS: &str = "2026-01-01T00:00:00Z";

    // 存量形态（迁移 17 判别列仍可用）：软删租户 + 软删账号（deleted_at 非空）
    for (id, name, archived) in [
        (T_DEAD, "dead-tenant", format!("'{TS}'")),
        (T_ALIVE, "alive-tenant", "NULL".to_string()),
    ] {
        exec(
            &db,
            &format!(
                "INSERT INTO tenants (id, name, created_by, status, archived_at, created_at) \
                 VALUES ('{id}', '{name}', NULL, 1, {archived}, '{TS}')"
            ),
        )
        .await;
    }
    for (id, name, deleted) in [
        (U_DEAD, "dead-user", format!("'{TS}'")),
        (U_ALIVE, "alive-user", "NULL".to_string()),
    ] {
        exec(
            &db,
            &format!(
                "INSERT INTO users (id, username, deleted_username, password_hash, display_name, \
                 is_platform_admin, created_at, deleted_at, disabled_at) \
                 VALUES ('{id}', '{name}', NULL, 'x', '{name}', 0, '{TS}', {deleted}, NULL)"
            ),
        )
        .await;
    }
    // 软删租户链：团队（创建者=软删账号——FK 退役先行后硬删不被拦）/角色/权限/成员/
    // 项目/供应商/会话/事件；存活租户同构对照组
    for (team, tenant, proj, role, sess, prov, creator, owner, team_name, proj_name, sess_title) in [
        (
            TEAM_DEAD,
            T_DEAD,
            PROJ_DEAD,
            ROLE_DEAD,
            S_DEAD,
            "eeee0001-0000-4000-8000-000000000001",
            U_DEAD,
            U_DEAD,
            "dead-team",
            "dead-proj",
            "dead-sess",
        ),
        (
            TEAM_ALIVE,
            T_ALIVE,
            PROJ_ALIVE,
            ROLE_ALIVE,
            S_ALIVE,
            "eeee0002-0000-4000-8000-000000000002",
            U_ALIVE,
            U_ALIVE,
            "alive-team",
            "alive-proj",
            "alive-sess",
        ),
    ] {
        exec(
            &db,
            &format!(
                "INSERT INTO teams (id, tenant_id, name, created_by, created_at, archived_at) \
                 VALUES ('{team}', '{tenant}', '{team_name}', '{creator}', '{TS}', NULL)"
            ),
        )
        .await;
        exec(
            &db,
            &format!(
                "INSERT INTO roles (id, tenant_id, code, name, scope, builtin, created_at) \
                 VALUES ('{role}', '{tenant}', 'role_{team_name}', 'r', 2, 0, '{TS}')"
            ),
        )
        .await;
        exec(
            &db,
            &format!(
                "INSERT INTO role_permissions (role_id, perm_code) VALUES ('{role}', 'session:create')"
            ),
        )
        .await;
        exec(
            &db,
            &format!(
                "INSERT INTO team_members (team_id, user_id, role_id, created_by, created_at) \
                 VALUES ('{team}', '{owner}', '{role}', '{owner}', '{TS}')"
            ),
        )
        .await;
        exec(
            &db,
            &format!(
                "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
                 archived_at, created_at, updated_at) \
                 VALUES ('{proj}', '{tenant}', '{team}', '{proj_name}', NULL, '{creator}', NULL, '{TS}', '{TS}')"
            ),
        )
        .await;
        exec(
            &db,
            &format!(
                "INSERT INTO llm_providers (id, tenant_id, name, protocol, base_url, api_key_enc, \
                 key_suffix, enabled, team_id, visibility, owner_user_id) \
                 VALUES ('{prov}', '{tenant}', 'prov_{team_name}', 1, 'https://example.invalid', \
                 NULL, NULL, 1, '{team}', 1, '{owner}')"
            ),
        )
        .await;
        exec(
            &db,
            &format!(
                "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, title, \
                 model_id, settings, source, fork_session_id, fork_ordinal, last_active_at, \
                 created_at, updated_at, archived_at, project_id, provider_id) \
                 VALUES ('{sess}', '{tenant}', '{owner}', '{team}', 2, '{sess_title}', NULL, NULL, \
                 1, NULL, NULL, '{TS}', '{TS}', '{TS}', NULL, '{proj}', '{prov}')"
            ),
        )
        .await;
        exec(
            &db,
            &format!(
                "INSERT INTO session_events (session_id, tenant_id, ordinal, kind, role, agent_path, \
                 text, content_ref, content_digest, meta, input_tokens, output_tokens, created_at) \
                 VALUES ('{sess}', '{tenant}', 1, 1, 1, '', '历史事件', NULL, NULL, NULL, NULL, NULL, '{TS}')"
            ),
        )
        .await;
    }
    // 授权关系：软删账号创建的 grant（存活租户内——硬清语义：创建者行随删、授权行
    // 一并撤销，与 authn::delete_account 同口径）；存活账号创建的 grant 对照组
    exec(
        &db,
        &format!(
            "INSERT INTO grants (id, tenant_id, subject_type, subject_id, resource_type, \
             resource_id, relation, created_by, created_at) \
             VALUES ('ffff0000-0000-4000-8000-00000000000f', '{T_ALIVE}', 1, '{U_ALIVE}', \
             'session', '{S_ALIVE}', 'viewer', '{U_DEAD}', '{TS}')"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO grants (id, tenant_id, subject_type, subject_id, resource_type, \
             resource_id, relation, created_by, created_at) \
             VALUES ('ffff0000-0000-4000-8000-00000000000a', '{T_ALIVE}', 1, '{U_ALIVE}', \
             'session', '{S_ALIVE}', 'editor', '{U_ALIVE}', '{TS}')"
        ),
    )
    .await;

    // 应用 18：归属 FK 退役 → 存量硬清 → 列退役 → 唯一索引
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("硬删迁移失败: {e:?}"));

    // 软删租户链全清
    for (label, sql) in [
        (
            "软删租户行",
            &format!("SELECT COUNT(*) FROM tenants WHERE id = '{T_DEAD}'"),
        ),
        (
            "软删租户团队",
            &format!("SELECT COUNT(*) FROM teams WHERE tenant_id = '{T_DEAD}'"),
        ),
        (
            "软删租户角色",
            &format!("SELECT COUNT(*) FROM roles WHERE tenant_id = '{T_DEAD}'"),
        ),
        (
            "软删租户项目",
            &format!("SELECT COUNT(*) FROM projects WHERE tenant_id = '{T_DEAD}'"),
        ),
        (
            "软删租户会话",
            &format!("SELECT COUNT(*) FROM sessions WHERE tenant_id = '{T_DEAD}'"),
        ),
        (
            "软删租户事件",
            &format!("SELECT COUNT(*) FROM session_events WHERE tenant_id = '{T_DEAD}'"),
        ),
        (
            "软删账号行",
            &format!("SELECT COUNT(*) FROM users WHERE id = '{U_DEAD}'"),
        ),
        (
            "软删账号成员行",
            &format!("SELECT COUNT(*) FROM team_members WHERE user_id = '{U_DEAD}'"),
        ),
        (
            "软删账号创建的授权行",
            &format!("SELECT COUNT(*) FROM grants WHERE created_by = '{U_DEAD}'"),
        ),
        (
            "软删账号指身的授权行",
            &format!("SELECT COUNT(*) FROM grants WHERE subject_id = '{U_DEAD}'"),
        ),
    ] {
        assert_eq!(count(&db, sql).await, 0, "{label} 应已硬清");
    }
    // 存活对照组不受累
    for (label, sql) in [
        (
            "存活租户行",
            &format!("SELECT COUNT(*) FROM tenants WHERE id = '{T_ALIVE}'"),
        ),
        (
            "存活团队行",
            &format!("SELECT COUNT(*) FROM teams WHERE id = '{TEAM_ALIVE}'"),
        ),
        (
            "存活账号行",
            &format!("SELECT COUNT(*) FROM users WHERE id = '{U_ALIVE}'"),
        ),
        (
            "存活会话行",
            &format!("SELECT COUNT(*) FROM sessions WHERE id = '{S_ALIVE}'"),
        ),
        (
            "存活会话事件",
            &format!("SELECT COUNT(*) FROM session_events WHERE session_id = '{S_ALIVE}'"),
        ),
        (
            "存活账号创建的授权行",
            &format!("SELECT COUNT(*) FROM grants WHERE created_by = '{U_ALIVE}'"),
        ),
    ] {
        assert_eq!(count(&db, sql).await, 1, "{label} 应存活");
    }
}
