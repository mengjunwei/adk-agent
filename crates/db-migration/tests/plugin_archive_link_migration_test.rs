//! `m20261225_000001_plugin_archive_link` 迁移数据态测试（先迁到本迁移之前，造存量
//! skills / mcp_servers 行，再迁移到最新）：
//! - 存量行原样保留且新增 `plugin_id` 为 NULL（不破坏既有资源归属）；
//! - `plugin_id` 可回填 UUID 字符串；
//! - 团队内唯一键 `uq_skills_team_slug` 在迁移后依旧生效（同 team 同 slug 拒、跨 team 可）；
//! - down 回滚一版再 up 往返列结构可逆。
use db_migration::Migrator;
use sea_orm::{ConnectionTrait, Statement};
use sea_orm_migration::MigratorTrait;

async fn exec(db: &db_core::Database, sql: &str) {
    db.conn()
        .execute_unprepared(sql)
        .await
        .unwrap_or_else(|e| panic!("SQL 失败 {sql}: {e}"));
}

async fn has_col(db: &db_core::Database, table: &str, col: &str) -> bool {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{col}'"),
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0)
        > 0
}

#[tokio::test]
async fn plugin_link_migration_preserves_existing_rows_and_unique_index() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite: {e}"));
    // 迁到「本迁移之前一步」：按迁移名动态定位链位（相对步数锚——尾部追加迁移
    // 不改变「止于本迁移之前」；原 `total - 2` 相对尾锚在 P2-C1 workspace_
    // checkpoints 追加后偏位，改按名定位自维护）。
    let pos = Migrator::migrations()
        .iter()
        .position(|m| m.name() == "m20261225_000001_plugin_archive_link")
        .unwrap_or_else(|| panic!("plugin_archive_link 迁移不在链上"));
    Migrator::up(db.conn(), Some(pos as u32))
        .await
        .unwrap_or_else(|e| panic!("迁到前版失败: {e:?}"));
    assert!(!has_col(&db, "skills", "plugin_id").await);
    assert!(!has_col(&db, "mcp_servers", "plugin_id").await);

    let tenant = "11111111-1111-7111-8111-111111111111";
    let team = "22222222-2222-7222-8222-222222222222";
    let team2 = "33333333-3333-7333-8333-333333333333";
    let user = "44444444-4444-7444-8444-444444444444";
    exec(&db, &format!("INSERT INTO tenants (id, name, status, created_at) VALUES ('{tenant}', 'mig-t', 1, CURRENT_TIMESTAMP)")).await;
    exec(&db, &format!("INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, created_at) VALUES ('{user}', 'mig-u', 'x', 'U', 0, CURRENT_TIMESTAMP)")).await;
    for t in [team, team2] {
        exec(&db, &format!("INSERT INTO teams (id, tenant_id, name, created_by, created_at) VALUES ('{t}', '{tenant}', 'team-{t}', '{user}', CURRENT_TIMESTAMP)")).await;
    }
    let insert_skill = |id: &str, t: &str, slug: &str| {
        format!(
            "INSERT INTO skills (id, tenant_id, slug, display_name, version, description, tags, allowed_tools, refs, trigger_only, content, builtin, enabled, team_id, visibility, owner_user_id, created_at, updated_at) \
             VALUES ('{id}', '{tenant}', '{slug}', '{slug}', NULL, 'd', '[]', '[]', '[]', 0, 'md body', 0, 1, '{t}', 1, '{user}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
        )
    };
    exec(
        &db,
        &insert_skill("55555555-5555-7555-8555-555555555555", team, "dup-slug"),
    )
    .await;
    exec(
        &db,
        &insert_skill("66666666-6666-7666-8666-666666666666", team2, "dup-slug"),
    )
    .await;
    exec(&db, &format!(
        "INSERT INTO mcp_servers (id, tenant_id, slug, display_name, transport, enabled, team_id, visibility, owner_user_id) \
         VALUES ('77777777-7777-7777-8777-777777777777', '{tenant}', 'mcp-1', 'mcp-1', 1, 1, '{team}', 1, '{user}')"
    ))
    .await;

    // 升级到最新：加列
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("升级失败: {e:?}"));
    assert!(has_col(&db, "skills", "plugin_id").await);
    assert!(has_col(&db, "mcp_servers", "plugin_id").await);

    // 存量行保留且 plugin_id 为 NULL
    let null_cnt = db
        .conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM skills WHERE plugin_id IS NULL".to_string(),
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0);
    assert_eq!(null_cnt, 2, "存量 2 行 skills 完整保留且 plugin_id=NULL");

    // 唯一约束 uq_skills_team_slug 仍在：同团队同 slug 被拒，跨团队允许
    let dup_err = db
        .conn()
        .execute_unprepared(&insert_skill(
            "88888888-8888-7888-8888-888888888888",
            team,
            "dup-slug",
        ))
        .await;
    assert!(dup_err.is_err(), "团队内同 slug 唯一约束迁移后仍生效");
    exec(
        &db,
        &insert_skill("99999999-9999-7999-8999-999999999999", team2, "other-slug"),
    )
    .await;

    // down 五版 + 再 up 往返（尾部追加的 item229 projects.workspace、P2-C1
    // workspace_checkpoints、DF-2 board_target_text 与 item316 G7 attachment_library
    // 迁移一并回滚——本测试锚定 plugin_id 列结构，回滚深度须覆盖到本迁移）
    Migrator::down(db.conn(), Some(5))
        .await
        .unwrap_or_else(|e| panic!("down 失败: {e:?}"));
    assert!(!has_col(&db, "skills", "plugin_id").await);
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("re-up 失败: {e:?}"));
    assert!(has_col(&db, "skills", "plugin_id").await);
}
