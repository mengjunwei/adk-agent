//! 迁移 SQLite 全量测试（两库矩阵的本地段；PG 见 matrix_test；MySQL 支持已下线）。
use db_migration::{Migrator, migrate};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};
use sea_orm_migration::MigratorTrait;

async fn table_count(db: &DatabaseConnection, name: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{name}';");
    db.query_one_raw(Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        sql,
    ))
    .await
    .ok()
    .flatten()
    .and_then(|r| r.try_get_by_index::<i64>(0).ok())
    .unwrap_or(0)
}

async fn table_sql(db: &DatabaseConnection, name: &str) -> String {
    let sql = format!("SELECT sql FROM sqlite_master WHERE type='table' AND name='{name}';");
    db.query_one_raw(Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        sql,
    ))
    .await
    .ok()
    .flatten()
    .and_then(|r| r.try_get_by_index::<String>(0).ok())
    .unwrap_or_default()
}

#[tokio::test]
async fn up_creates_all_tables_on_sqlite() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    for t in [
        "sessions",
        "session_events",
        "tenants",
        "users",
        "user_identities",
        "api_tokens",
        "roles",
        "role_permissions",
        "perm_items",
        "grants",
        "llm_providers",
        "llm_models",
        "mcp_servers",
        "approval_rules",
        "shell_rules",
        "attachments",
        "audit_logs",
        "nodes",
        "session_assignments",
        "leases",
        "goals",
        "subagent_launches",
        "skills",
    ] {
        assert_eq!(
            table_count(db.conn(), t).await,
            1,
            "表 {t} 必须存在（恒建全表，设计 §1.3 连带行为矩阵）"
        );
    }
}

#[tokio::test]
async fn migrate_is_idempotent() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    assert!(migrate(&db).await.is_ok());
    assert!(
        migrate(&db).await.is_ok(),
        "重复迁移必须幂等（sea-orm-migration 版本表跳过）"
    );
}

#[tokio::test]
async fn applied_migration_version_recorded() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    let applied = Migrator::get_applied_migrations(db.conn())
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    // 计数随迁移追加同步更新：board 追加时漏改导致 3→既有红测试（goals P2 连带
    // 修复留痕）；subagent 追加更新为 4；skill 追加 m20261206_000004_skill 更新为 5；
    // fork 追加 m20261206_000005_subagent_fork 更新为 6；
    // 等待表落库追加 m20261208_000001_approval_pending 更新为 7；
    // goal 活跃时长计量追加 m20261208_000002_goal_time 更新为 8；
    // kind 值域扩展追加 m20261210_000001_event_kind_range 更新为 9；
    // 组织与权限基座追加 m20261212_000001_org_rbac 更新为 10；
    // 项目域追加 m20261214_000001_projects 更新为 11；
    // 供应商绑定追加 m20261214_000002_provider_binding 更新为 12；
    // 供应商删除始终允许追加 m20261215_000001_sessions_provider_fk_drop 更新为 13；
    // RBAC 精简追加 m20261216_000001_rbac_derived_membership 更新为 14；
    // 中文名称批追加 m20261219_000001_skill_mcp_display_name 更新为 15；
    // 插件系统批 1 骨架追加 m20261219_000002_plugins 更新为 16；
    // 租户管理批追加 m20261219_000003_tenant_management 更新为 17；
    // 硬删裁定追加 m20261220_000001_hard_delete_policy 更新为 18；
    // 归属标注批追加 m20261220_000002_team_attribution 更新为 19；
    // 技能/插件压缩包安装来源列追加 m20261225_000001_plugin_archive_link 更新为 20；
    // item229 P1 worktree 基座追加 m20261229_000001_project_workspace 更新为 21；
    // P2-C1 检查点指针表追加 m20261231_000001_workspace_checkpoints 更新为 22；
    // DF-2 board 订阅 target 列文本化追加 m20261231_000002_board_target_text 更新为 23；
    // item 316 G7 附件库三列+两索引追加 m20270101_000001_attachment_library 更新为 24
    assert_eq!(
        applied, 24,
        "恰好二十四个已应用版本（m20250101_000001_init + m20261206_000001_goals + \
         m20251206_000002_board + m20261206_000003_subagent + m20261206_000004_skill + \
         m20261206_000005_subagent_fork + m20261208_000001_approval_pending + \
         m20261208_000002_goal_time + m20261210_000001_event_kind_range + \
         m20261212_000001_org_rbac + m20261214_000001_projects + \
         m20261214_000002_provider_binding + m20261215_000001_sessions_provider_fk_drop + \
         m20261216_000001_rbac_derived_membership + \
         m20261219_000001_skill_mcp_display_name + \
         m20261219_000002_plugins + \
         m20261219_000003_tenant_management + \
         m20261220_000001_hard_delete_policy + \
         m20261220_000002_team_attribution + m20261225_000001_plugin_archive_link + \
         m20261229_000001_project_workspace + \
         m20261231_000001_workspace_checkpoints + \
         m20261231_000002_board_target_text + m20270101_000001_attachment_library）"
    );
}

#[tokio::test]
async fn down_drops_core_tables() {
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    let ok = Migrator::down(db.conn(), None).await.map(|_| ()).is_ok();
    assert!(ok, "down 必须可执行（回滚脚本与 up 同步维护）");
    assert_eq!(table_count(db.conn(), "sessions").await, 0);
    assert_eq!(table_count(db.conn(), "session_events").await, 0);
}

#[tokio::test]
async fn sqlite_unique_index_and_composite_pk_present() {
    // 低成本抽查约束落库：approval_rules 五列唯一（规范 7/12）、session_events 复合主键。
    // 注：SQLite 不支持表内命名索引，sea_query 把 .index(..).unique() 归一为表级
    // CONSTRAINT <name> UNIQUE (...)——约束生效但索引名注册为 sqlite_autoindex_*，
    // 故这里断言建表 SQL 文本含约束名与 UNIQUE（PG 侧为真名索引/约束）。
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    let ddl = table_sql(db.conn(), "approval_rules").await;
    assert!(
        ddl.contains("uq_approval_rules_full") && ddl.contains("UNIQUE"),
        "approval_rules 唯一约束必须落进建表 SQL：{ddl}"
    );
    let ddl_users = table_sql(db.conn(), "users").await;
    // users 全局化（m20261212）：租户前导表内 CONSTRAINT 移除、全局唯一走独立
    // 索引（username 列 nullable 形态遗留——应用层恒写 Some，NULL 不占唯一性）
    assert!(
        !ddl_users.contains("uq_users_tenant_username"),
        "users 租户前导唯一约束应已移除：{ddl_users}"
    );
    let uq_users = db
        .conn()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'uq_users_username'"
                .to_string(),
        ))
        .await
        .unwrap_or_else(|e| panic!("查询失败: {e}"))
        .unwrap_or_else(|| panic!("查询无结果"))
        .try_get_by_index::<i64>(0)
        .unwrap_or_else(|e| panic!("取值失败: {e}"));
    assert_eq!(uq_users, 1, "uq_users_username 全局唯一索引应在位");
    let ddl = table_sql(db.conn(), "session_events").await;
    let Some(pos) = ddl.find("PRIMARY KEY") else {
        panic!("session_events 建表 SQL 缺 PRIMARY KEY：{ddl}")
    };
    let pk_tail = &ddl[pos..];
    assert!(
        pk_tail.contains("session_id") && pk_tail.contains("ordinal"),
        "session_events 复合主键须为 (session_id, ordinal)：{ddl}"
    );
}

#[tokio::test]
async fn session_events_kind_accepts_approval_resolved_16() {
    // approval_resolved 终态行落库修复（m20261210_event_kind_range）：kind 值域
    // 1..16。真机缺陷回归——CHECK 留在 1..15 时 kind=16（EventKind::
    // APPROVAL_RESOLVED）恒被拒（"数据库错误"），审批终态行永远写不进、回放
    // 侧交互卡永远回退"等待审批"误导态。
    let Ok(db) = db_core::Database::test_sqlite().await else {
        panic!("夹具失败")
    };
    let Ok(()) = migrate(&db).await else {
        panic!("迁移失败")
    };
    let ddl = table_sql(db.conn(), "session_events").await;
    assert!(
        ddl.to_uppercase().contains("1 AND 16"),
        "session_events.kind 值域必须含 16：{ddl}"
    );
    let insert_16 = "INSERT INTO session_events (session_id, tenant_id, ordinal, kind, role, agent_path, text, created_at) \
         VALUES ('s1', 't1', 1, 16, 3, '', '已允许执行', '2026-12-10T00:00:00Z');";
    assert!(
        db.conn().execute_unprepared(insert_16).await.is_ok(),
        "kind=16（approval_resolved）必须可落库"
    );
    let insert_17 = "INSERT INTO session_events (session_id, tenant_id, ordinal, kind, role, agent_path, text, created_at) \
         VALUES ('s1', 't1', 2, 17, 3, '', 'x', '2026-12-10T00:00:00Z');";
    assert!(
        db.conn().execute_unprepared(insert_17).await.is_err(),
        "kind=17 仍必须被值域拒绝（上界 16）"
    );
}
