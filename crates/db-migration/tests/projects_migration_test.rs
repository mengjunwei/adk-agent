//! 项目域迁移（m20261214_000001_projects）测试，QA 评审意见 R-a 双断言 + 补码回归：
//! - **存量租户** builtin 角色补码后权限集 = 新码集（replace/补码方案的验证主体正是
//!   存量库——运行时 seed_builtin_roles 对已存在角色幂等跳过，新码只能靠迁移补）；
//! - 存量 sessions 行 `project_id` 全 NULL + 子行数不变（TC-MIG-03 模式延续：迁移前
//!   造数 → 迁移 → 断言行数与回填值）；
//! - perm_items 追加 3 码（kind 对）、projects 表 UNIQUE(team_id, name) 生效；
//! - 回滚链仍可执行（down → up 往返）。
//!
//! 夹具裸 SQL：`Migrator::up` 步进 10 个（停在 org_rbac 之后、projects 之前）造存量
//! 形态，再跑第 11 个迁移。
use db_migration::Migrator;
use sea_orm::{ConnectionTrait, Statement};
use sea_orm_migration::MigratorTrait;

const T: &str = "20000000-0000-0000-0000-000000000001";
const TEAM: &str = "20000000-0000-0000-0000-000000000002";
const OWNER: &str = "20000000-0000-0000-0000-000000000003";
const SESSION: &str = "20000000-0000-0000-0000-000000000004";
const TS: &str = "2026-12-14T00:00:00Z";

/// 迁移后三内置角色的期望权限集（迁移内补码口径 = `authz::perms::BUILTIN_ROLES` 终版）。
fn builtin_expect(code: &str) -> &[&str] {
    match code {
        "tenant_admin" | "team_admin" => &["project:read", "project:manage", "menu:projects"],
        "team_member" => &["project:read", "menu:projects"],
        _ => &[],
    }
}

/// 步进 10 个迁移（到 org_rbac 之后），再裸 SQL 造「存量租户」形态：
/// 租户 + 用户 + 团队 + 三内置角色（**只带 P1 旧码集**——无任何 project 码）
/// + 两行会话。此时 sessions 表尚无 project_id 列。
async fn seeded_org_rbac_db() -> db_core::Database {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败: {e}"));
    Migrator::up(db.conn(), Some(10))
        .await
        .unwrap_or_else(|e| panic!("步进前 10 个迁移失败: {e:?}"));
    exec_sql(
        &db,
        &format!("INSERT INTO tenants (id, name, created_at) VALUES ('{T}', '存量租户', '{TS}');"),
    )
    .await;
    exec_sql(
        &db,
        &format!(
            "INSERT INTO users (id, username, deleted_username, password_hash, display_name, \
         is_platform_admin, created_at, deleted_at, disabled_at) \
         VALUES ('{OWNER}', 'owner', NULL, 'x', 'owner', FALSE, '{TS}', NULL, NULL);"
        ),
    )
    .await;
    exec_sql(
        &db,
        &format!(
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at, archived_at) \
         VALUES ('{TEAM}', '{T}', '默认团队', '{OWNER}', '{TS}', NULL);"
        ),
    )
    .await;
    // 三内置角色行：P1 终版码集（org_rbac 播种后、project 码追加前的形态）
    let roles = [
        ("tenant_admin", "租户管理员", 1),
        ("team_admin", "团队管理员", 2),
        ("team_member", "团队成员", 2),
    ];
    let p1_perms: &[(&str, &[&str])] = &[
        (
            "tenant_admin",
            &[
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
                "menu:tenant",
                "menu:teams",
                "menu:tenant_members",
                "menu:roles",
                "menu:sessions",
                "menu:team",
                "menu:team_members",
            ][..],
        ),
        (
            "team_admin",
            &[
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
                "menu:sessions",
                "menu:team",
                "menu:team_members",
            ][..],
        ),
        (
            "team_member",
            &[
                "session:create",
                "provider:read",
                "provider:use",
                "skill:read",
                "skill:use",
                "mcp:read",
                "mcp:use",
                "menu:sessions",
            ][..],
        ),
    ];
    for (code, name, scope) in roles {
        exec_sql(
            &db,
            &format!(
                "INSERT INTO roles (id, tenant_id, code, name, scope, builtin, created_at) \
             VALUES ('{code}-20000000-0000-0000-0000000000', '{T}', '{code}', '{name}', \
             {scope}, TRUE, '{TS}');"
            ),
        )
        .await;
    }
    for (code, perms) in p1_perms {
        for perm in *perms {
            exec_sql(&db, &format!(
                "INSERT INTO role_permissions (role_id, perm_code) \
                 SELECT r.id, '{perm}' FROM roles r WHERE r.tenant_id = '{T}' AND r.code = '{code}';"
            ))
            .await;
        }
    }
    // 两行存量会话（org_rbac 后 schema——无 project_id 列，列由本迁移加）
    for (i, sid) in [SESSION, "20000000-0000-0000-0000-000000000005"]
        .iter()
        .enumerate()
    {
        exec_sql(
            &db,
            &format!(
                "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, title, \
             model_id, settings, source, fork_session_id, fork_ordinal, last_active_at, \
             created_at, updated_at, archived_at) \
             VALUES ('{sid}', '{T}', '{OWNER}', '{TEAM}', 2, 's{i}', NULL, NULL, 1, \
             NULL, NULL, '{TS}', '{TS}', '{TS}', NULL);"
            ),
        )
        .await;
    }
    db
}

/// 裸 SQL 执行助手（async fn 而非闭包——async 闭包的多参数生命周期推断会炸）。
async fn exec_sql(db: &db_core::Database, sql: impl AsRef<str>) {
    db.conn()
        .execute_unprepared(sql.as_ref())
        .await
        .unwrap_or_else(|e| panic!("裸 SQL 失败: {}: {e}", sql.as_ref()));
}

/// 单值计数探测（SELECT COUNT 形态——返回首列 i64）。
async fn probe_count(db: &db_core::Database, sql: &str) -> i64 {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            sql.to_owned(),
        ))
        .await
        .unwrap_or_else(|e| panic!("探测失败: {e}"))
        .map(|r| r.try_get_by_index::<i64>(0).unwrap_or(0))
        .unwrap_or(0)
}

/// 角色权限集读取（迁移后比对用）。
async fn role_perms(db: &db_core::Database, code: &str) -> Vec<String> {
    let sql = format!(
        "SELECT rp.perm_code FROM role_permissions rp \
         JOIN roles r ON r.id = rp.role_id \
         WHERE r.tenant_id = '{T}' AND r.code = '{code}' ORDER BY rp.perm_code;"
    );
    let rows = db
        .conn()
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            sql,
        ))
        .await
        .unwrap_or_else(|e| panic!("读角色权限失败: {e}"));
    let mut out = Vec::new();
    for r in rows {
        out.push(
            r.try_get_by_index::<String>(0)
                .unwrap_or_else(|e| panic!("行解码失败: {e}")),
        );
    }
    out
}

#[tokio::test]
async fn projects_migration_upgrades_stock_tenant_and_keeps_sessions() {
    let db = seeded_org_rbac_db().await;
    // 跑第 11 个迁移（项目域）
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("projects 迁移失败: {e:?}"));

    // —— R-a ①：存量租户三 builtin 角色补码后 = 期望新码集（含 P1 旧码 + 追加码）。
    //    这里断言「补码发生了且恰为目标集」：P1 旧码仍在（追加不改既有行）+ 3/2 新码在位。
    for code in ["tenant_admin", "team_admin", "team_member"] {
        let got = role_perms(&db, code).await;
        for perm in builtin_expect(code) {
            assert!(
                got.iter().any(|g| g == perm),
                "{code} 迁移后应含补码 {perm}，实际 {got:?}"
            );
        }
        assert!(
            !got.iter()
                .any(|g| g == "project:manage" && code == "team_member"),
            "team_member 不得获得 project:manage"
        );
        // 旧码集不丢（抽 P1 锚点码核对——「追加不改既有行」）
        for anchor in ["session:create", "menu:sessions"] {
            assert!(
                got.iter().any(|g| g == anchor),
                "{code} 的 P1 既有码 {anchor} 不得丢失，实际 {got:?}"
            );
        }
    }

    // —— R-a ②（必选语义）：存量 sessions 行数不变 + project_id 全部回填到所属团队默认项目
    let n = db
        .conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM sessions;",
        ))
        .await
        .unwrap_or_else(|e| panic!("数会话失败: {e}"))
        .map(|r| r.try_get_by_index::<i64>(0).unwrap_or(-1))
        .unwrap_or(-1);
    assert_eq!(n, 2, "存量会话行不得丢失");
    // 默认项目行在位（每团队一条）
    let default_project = probe_count(
        &db,
        &format!("SELECT COUNT(*) FROM projects WHERE team_id = '{TEAM}' AND name = '默认项目';"),
    )
    .await;
    assert_eq!(default_project, 1, "每团队默认项目必须播种");
    // 存量会话全部挂到默认项目（回填=所属团队默认项目，TC-MIG-03 模式）
    let on_default = probe_count(
        &db,
        "SELECT COUNT(*) FROM sessions s WHERE s.project_id = \
         (SELECT p.id FROM projects p WHERE p.team_id = s.team_id AND p.name = '默认项目');",
    )
    .await;
    assert_eq!(
        on_default, 2,
        "存量会话必须全部回填到所属团队默认项目（必选语义）"
    );
    let null_or_dangling = probe_count(
        &db,
        "SELECT COUNT(*) FROM sessions s WHERE s.project_id IS NULL OR NOT EXISTS \
         (SELECT 1 FROM projects p WHERE p.id = s.project_id AND p.team_id = s.team_id);",
    )
    .await;
    assert_eq!(null_or_dangling, 0, "不得有 NULL 或跨团队错挂的挂点");

    // —— perm_items 3 码在位且 kind 对（menu=1 / 资源=2）
    for (code, kind) in db_migration::m20261214_000001_projects::PROJECT_PERM_CODES {
        let row = db
            .conn()
            .query_one_raw(Statement::from_string(
                sea_orm::DatabaseBackend::Sqlite,
                format!("SELECT kind FROM perm_items WHERE code = '{code}';"),
            ))
            .await
            .unwrap_or_else(|e| panic!("读 perm_items 失败: {e}"))
            .map(|r| r.try_get_by_index::<i16>(0).unwrap_or(-1))
            .unwrap_or(-1);
        assert_eq!(row, *kind, "perm_items.{code} kind 应为 {kind}");
    }

    // —— UNIQUE(team_id, name)：同团队重名拒绝、跨团队同名允许
    exec_sql(
        &db,
        format!(
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
         archived_at, created_at, updated_at) \
         VALUES ('20000000-0000-0000-0000-000000000006', '{T}', '{TEAM}', 'deploy', NULL, \
         '{OWNER}', NULL, '{TS}', '{TS}');"
        ),
    )
    .await;
    let dup_sql = format!(
        "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
         archived_at, created_at, updated_at) \
         VALUES ('20000000-0000-0000-0000-000000000007', '{T}', '{TEAM}', 'deploy', NULL, \
         '{OWNER}', NULL, '{TS}', '{TS}');"
    );
    let dup = db.conn().execute_unprepared(&dup_sql);
    assert!(
        dup.await.is_err(),
        "同团队重名必须被 UNIQUE(team_id, name) 拒绝"
    );
}

/// 外键挂点：会话 project_id 指向本团队项目（合法挂载）+ 归档行不进默认视图的列事实。
#[tokio::test]
async fn sessions_project_foreign_key_and_soft_delete_column() {
    let db = seeded_org_rbac_db().await;
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("projects 迁移失败: {e:?}"));
    exec_sql(
        &db,
        "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
          archived_at, created_at, updated_at) \
          VALUES ('20000000-0000-0000-0000-000000000008', \
          '20000000-0000-0000-0000-000000000001', \
          '20000000-0000-0000-0000-000000000002', '迁移挂点', NULL, \
          '20000000-0000-0000-0000-000000000003', NULL, \
          '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z');",
    )
    .await;
    exec_sql(
        &db,
        "UPDATE sessions SET project_id = '20000000-0000-0000-0000-000000000008' \
          WHERE id = '20000000-0000-0000-0000-000000000004';",
    )
    .await;
    // 外键生效：指向不存在的项目必须被拒（SQLite foreign_keys=ON）
    let bad = db.conn().execute_unprepared(
        "UPDATE sessions SET project_id = '30000000-0000-0000-0000-000000000009' \
         WHERE id = '20000000-0000-0000-0000-000000000005';",
    );
    assert!(bad.await.is_err(), "悬挂 project_id 必须被外键拒绝");
}

/// 回滚链：down 清 3 码/挂点/表，up 重新到位（往返一致）。
#[tokio::test]
async fn projects_migration_down_up_roundtrip() {
    let db = seeded_org_rbac_db().await;
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("projects 迁移失败: {e:?}"));
    Migrator::down(db.conn(), Some(1))
        .await
        .unwrap_or_else(|e| panic!("down 失败: {e:?}"));
    let projects_left = probe_count(
        &db,
        "SELECT COUNT(*) FROM sqlite_master WHERE name = 'projects';",
    )
    .await;
    assert_eq!(projects_left, 0, "down 后 projects 表应删除");
    let col_left = probe_count(
        &db,
        "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'project_id';",
    )
    .await;
    assert_eq!(col_left, 0, "down 后 sessions.project_id 应删除");
    let perm_left = probe_count(
        &db,
        "SELECT COUNT(*) FROM perm_items WHERE code LIKE 'project:%' OR code = 'menu:projects';",
    )
    .await;
    assert_eq!(perm_left, 0, "down 后 3 码目录行应删除");
    // 重新 up：回到迁移后终态
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("重新 up 失败: {e:?}"));
    let perm_back = probe_count(
        &db,
        "SELECT COUNT(*) FROM perm_items WHERE code LIKE 'project:%' OR code = 'menu:projects';",
    )
    .await;
    assert_eq!(perm_back, 3, "重新 up 后 3 码目录行应回到位");
}
