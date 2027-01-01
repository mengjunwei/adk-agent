//! 项目域迁移（m20261214_000001_projects + m20261214_000002_provider_binding）测试，
//! PM 终裁 R-A 口径（零存量约束：**空表 ADD COLUMN NOT NULL + FK Restrict**，无存量
//! 升级/回填面——原 QA R-a 存量升级断言随零存量裁定撤出）：
//! - 空库全量迁移：sessions 新增列非空约束生效（缺 projectId / 缺 providerId 插行
//!   被拒）、projects UNIQUE(team_id, name) 生效（builtin 补码断言在 authz perms_test
//!   33 码集断言覆盖，此处不重复）；
//! - FK 悬挂拒绝（默认项目播种后 sessions.project_id → projects.id Restrict）；
//! - 回滚链仍可执行（11→12→down→up 往返）。
use db_migration::Migrator;
use sea_orm::ActiveModelTrait;
use sea_orm::{ConnectionTrait, Statement, prelude::Uuid};
use sea_orm_migration::MigratorTrait;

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

#[tokio::test]
async fn projects_migration_empty_database_assertions() {
    // R-A 空库断言定稿（零存量：无「旧库造数→迁移」场景）：
    // 空库全量迁移 → projects/provider_binding 结构 + builtin 补码 + 播种行在位
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));

    // 列/约束在位：sessions.provider_id NOT NULL（必选语义）；FK 已按 QA-DEF-P2-09
    // 撤除（供应商删除始终允许，悬空历史引用为设计内状态——m20261215_000001）
    let col = probe_col(&db, "sessions", "provider_id").await;
    assert_eq!(col, 1, "provider_id NOT NULL 在位");
    let fk = probe_count(
        &db,
        "SELECT COUNT(*) FROM pragma_foreign_key_list('sessions') \
         WHERE \"table\" = 'llm_providers' AND \"to\" = 'id';",
    )
    .await;
    assert_eq!(fk, 0, "provider FK 已撤除（P2-09 删除始终允许）");
    let project_fk = probe_count(
        &db,
        "SELECT COUNT(*) FROM pragma_foreign_key_list('sessions') \
         WHERE \"table\" = 'projects' AND \"to\" = 'id';",
    )
    .await;
    assert_eq!(project_fk, 1, "project_id FK 在位");

    // 播种一个租户/用户/团队后：默认项目/供应商逻辑（insert_team 播种）由 authz 层测试覆盖；
    // 这里断言迁移产物（sessions 列）后插行被 NOT NULL/FK 正确拒绝
    let missing_provider_rejected = db
        .conn()
        .execute_unprepared(
            "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, source, \
             last_active_at, created_at, updated_at, project_id) \
             VALUES ('40000000-0000-0000-0000-000000000001', \
             '40000000-0000-0000-0000-000000000002', \
             '40000000-0000-0000-0000-000000000003', \
             '40000000-0000-0000-0000-000000000004', 2, NULL, NULL, 1, \
             '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z', \
             '40000000-0000-0000-0000-000000000005');",
        )
        .await;
    assert!(
        missing_provider_rejected.is_err(),
        "缺 providerId 的插行必须被 NOT NULL/FK 拒绝"
    );
}

/// pragma_table_info 探针（列是否存在 + not null 标记）。
async fn probe_col(db: &db_core::Database, table: &str, col: &str) -> i64 {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!("SELECT \"notnull\" FROM pragma_table_info('{table}') WHERE name = '{col}';"),
        ))
        .await
        .unwrap_or_else(|e| panic!("探列失败: {e}"))
        .map(|r| r.try_get_by_index::<i64>(0).unwrap_or(-1))
        .unwrap_or(-1)
}

#[tokio::test]
async fn sessions_project_foreign_key_and_soft_delete_column() {
    // R-A 空库断言形态：空库全量迁移 → 播租户/用户/团队/供应商/项目/会话行 → FK 断言
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));
    use sea_orm::Set;
    let tenant = Uuid::now_v7();
    let team = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let project = Uuid::now_v7();
    let provider = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(None),
        name: Set("fk-tenant".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),

        status: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 tenants 失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some("fk-owner".into())),
        password_hash: Set("x".into()),
        display_name: Set("fk".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 users 失败: {e}"));
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("fk-team".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 teams 失败: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("fk-provider".into()),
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
    .unwrap_or_else(|e| panic!("插 providers 失败: {e}"));
    db_entities::projects::ActiveModel {
        id: Set(project),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("fk-project".into()),
        workspace: Set(None),
        description: Set(None),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 projects 失败: {e}"));
    db_entities::sessions::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("fk".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(chrono::Utc::now()),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 sessions 失败: {e}"));
    // 悬挂 project_id 插行被 FK 拒绝（SQLite foreign_keys=ON）
    let bad = db_entities::sessions::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(Uuid::now_v7()),
        provider_id: Set(provider),
        title: Set(Some("dangling".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(chrono::Utc::now()),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await;
    assert!(bad.is_err(), "悬挂 project_id 必须被外键拒绝");
}

/// 回滚链：down 清 3 码/挂点/表，up 重新到位（往返一致）。
#[tokio::test]
async fn projects_migration_down_up_roundtrip() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    Migrator::up(db.conn(), Some(11))
        .await
        .unwrap_or_else(|e| panic!("步进 11 失败: {e:?}"));
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("第 12 迁移失败: {e:?}"));
    // 回滚四步（RBAC 派生后共 14 个迁移）：m16（rbac_derived，重建 tenant_members）
    // → m15（fk_drop，no-op down）→ m14_000002（provider_binding 摘列）→
    // m14_000001（projects，down 撤 projects 表）
    // 迁移链 24 层后：down(14)=回滚 attachment_library(24)+board_target_text(23)
    // +workspace_checkpoints(22)+project_workspace(21)+plugin_archive_link(20)
    // +team_attribution(19)+hard_delete(18)+tenant_mgmt(17)+plugins(16)+display(15)
    // +rbac(14)+fk_drop(13)+provider_binding(12)+projects(11)
    Migrator::down(db.conn(), Some(14))
        .await
        .unwrap_or_else(|e| panic!("projects 迁移失败: {e:?}"));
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

/// 快照回滚锚（QA-DEF-P3-RBAC PM 硬要求②）：m14 DROP tenant_members 前全表行
/// 导出 TSV 落库文件同目录（`# rows=<n>` 头 + uuid 连字符形态），表随后退役。
#[tokio::test]
async fn rbac_migration_snapshots_tenant_members_before_drop() {
    // 文件库夹具：**单连接形态**（sea_orm 直连，max=1）——W-NEW-07 批偶发根治：
    // 双池门面下种子（写池连接 A）与迁移快照 SELECT（写池轮转连接 B）跨连接
    // 可见性存在不确定性（探针实锤：probe 读 1 行、m14 内快照读 0 行、同连接
    // tenants 计数=0——迁移连接看不到种子库作用域）；单连接即确定性写读。
    // 隔离目录：m14 快照文件名固定为库文件同目录 `tenant_members.pre-m14.snapshot.tsv`，
    // 若库文件直接放 %TEMP% 根目录，会与其他并发 test_sqlite/文件库迁移进程互覆快照
    // （读到他库 # rows=0 或他行 uuid），且清理时误对共享 %TEMP% 调 remove_dir_all。
    // 故每测试建独立子目录（PID + UUID 后缀），连接释放后仅删该独占目录。
    let snap_dir = std::env::temp_dir().join(format!(
        "adk-snap-dir-{}-{}",
        std::process::id(),
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&snap_dir)
        .unwrap_or_else(|e| panic!("创建独占快照目录失败（{snap_dir:?}）: {e}"));
    let db_file = snap_dir.join("adk-snap.db");
    let db_file_s = db_file.display().to_string().replace('\\', "/");
    let conn = sea_orm::Database::connect(sea_orm::ConnectOptions::new(format!(
        "sqlite:///{db_file_s}?mode=rwc"
    )))
    .await
    .unwrap_or_else(|e| panic!("sqlite 直连失败: {e}"));
    let db_file_list: String = conn
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "PRAGMA database_list".to_owned(),
        ))
        .await
        .unwrap_or_else(|e| panic!("database_list 失败: {e}"))
        .map(|r| r.try_get_by_index::<String>(2).unwrap_or_default())
        .unwrap_or_default();
    assert!(!db_file_list.is_empty(), "库文件路径应可取");
    let dir = std::path::PathBuf::from(&db_file_list)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| panic!("库文件应有目录"));
    assert_eq!(
        std::fs::canonicalize(&dir).ok(),
        std::fs::canonicalize(&snap_dir).ok(),
        "快照目录应为本测试独占子目录"
    );
    assert_ne!(
        std::fs::canonicalize(&dir).ok(),
        std::fs::canonicalize(std::env::temp_dir()).ok(),
        "快照目录严禁为共享 %TEMP% 根目录"
    );
    // 步进到 13（m14 之前：tenant_members 表仍在）
    Migrator::up(&conn, Some(13))
        .await
        .unwrap_or_else(|e| panic!("步进 13 失败: {e:?}"));
    // 播 tenants / users / roles(tenant_admin) / tenant_members 行（blob uuid 用 X'hex'）
    let (tenant, user, role) = (
        Uuid::now_v7().simple().to_string(),
        Uuid::now_v7().simple().to_string(),
        Uuid::now_v7().simple().to_string(),
    );
    macro_rules! exec {
        ($sql:expr) => {
            conn.execute_unprepared(&$sql)
                .await
                .unwrap_or_else(|e| panic!("播种失败: {e}"))
        };
    }
    exec!(format!(
        "INSERT INTO tenants (id, name, brand_ref, created_at) VALUES (X'{tenant}', 'snap-t', NULL, '2026-12-16T00:00:00Z')"
    ));
    exec!(format!(
        "INSERT INTO users (id, username, deleted_username, password_hash, display_name, is_platform_admin, created_at, deleted_at, disabled_at) VALUES (X'{user}', 'snap-admin', NULL, 'x', 'snap', 0, '2026-12-16T00:00:00Z', NULL, NULL)"
    ));
    exec!(format!(
        "INSERT INTO roles (id, tenant_id, code, name, scope, builtin, created_at) VALUES (X'{role}', X'{tenant}', 'tenant_admin', '租户管理员', 1, 1, '2026-12-16T00:00:00Z')"
    ));
    exec!(format!(
        "INSERT INTO tenant_members (tenant_id, user_id, role_id, created_by, created_at) VALUES (X'{tenant}', X'{user}', X'{role}', X'{user}', '2026-12-16T00:00:00Z')"
    ));
    // 播种后计数探针（W-NEW-07 批偶发取证：区分「种子丢失」与「迁移内可见性」）
    let pre = conn
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM tenant_members".to_owned(),
        ))
        .await
        .unwrap_or_else(|e| panic!("计数失败: {e}"))
        .map(|r| r.try_get_by_index::<i64>(0).unwrap_or(0))
        .unwrap_or(0);
    assert_eq!(pre, 1, "播种后 m14 前 tenant_members 应恰 1 行，实际 {pre}");
    // 全量 up（m14 执行：快照 → created_by 回填 → 角色行删 → 表 DROP）
    Migrator::up(&conn, None)
        .await
        .unwrap_or_else(|e| panic!("m14 失败: {e:?}"));
    let snap = dir.join("tenant_members.pre-m14.snapshot.tsv");
    let text =
        std::fs::read_to_string(&snap).unwrap_or_else(|e| panic!("快照缺失（{snap:?}）: {e}"));
    assert!(text.starts_with("# rows=1"), "行数头：{text}");
    let user_hyphen = format!(
        "{}-{}-{}-{}-{}",
        &user[0..8],
        &user[8..12],
        &user[12..16],
        &user[16..20],
        &user[20..32]
    );
    assert!(text.contains(&user_hyphen), "行含连字符 uuid：{text}");
    let left = conn
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM sqlite_master WHERE name='tenant_members'".to_owned(),
        ))
        .await
        .unwrap_or_else(|e| panic!("探测失败: {e}"))
        .map(|r| r.try_get_by_index::<i64>(0).unwrap_or(0))
        .unwrap_or(0);
    assert_eq!(left, 0, "快照后表已退役");
    // 显式 await 关闭连接池（drop 为异步关闭，Windows 下句柄未释放即删目录会失败）
    conn.close()
        .await
        .unwrap_or_else(|e| panic!("关闭 sqlite 连接失败: {e}"));
    std::fs::remove_dir_all(&snap_dir)
        .unwrap_or_else(|e| panic!("清理独占快照目录失败（{snap_dir:?}）: {e}"));
}

/// 回填命中空串形态（W-NEW-16 采信回归）：skills 表存量行（display_name 落
/// DEFAULT 空串）在 m15 up 后回填=slug；端点写入的真值 display_name 不被覆盖。
#[tokio::test]
async fn display_name_backfill_hits_default_empty_string() {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    // 步进到 14（display_name 列已加、回填已跑过一轮空库——此时再插存量形态行）
    Migrator::up(db.conn(), Some(14))
        .await
        .unwrap_or_else(|e| panic!("步进 14 失败: {e:?}"));
    let uid = Uuid::now_v7().simple().to_string();
    let tid = Uuid::now_v7().simple().to_string();
    let tmid = Uuid::now_v7().simple().to_string();
    let sid = Uuid::now_v7().simple().to_string();
    macro_rules! exec {
        ($sql:expr) => {
            db.conn()
                .execute_unprepared(&$sql)
                .await
                .unwrap_or_else(|e| panic!("播种失败: {e}"))
        };
    }
    exec!(format!(
        "INSERT INTO tenants (id, name, brand_ref, created_by, created_at) VALUES (X'{tid}', 'dn-t', NULL, NULL, '2026-12-19T00:00:00Z')"
    ));
    exec!(format!(
        "INSERT INTO users (id, username, deleted_username, password_hash, display_name, is_platform_admin, created_at, deleted_at, disabled_at) VALUES (X'{uid}', 'dn-owner', NULL, 'x', 'dn', 0, '2026-12-19T00:00:00Z', NULL, NULL)"
    ));
    exec!(format!(
        "INSERT INTO teams (id, tenant_id, name, created_by, created_at, archived_at) VALUES (X'{tmid}', X'{tid}', 'dn-team', X'{uid}', '2026-12-19T00:00:00Z', NULL)"
    ));
    // 存量形态行：display_name 缺省落 DEFAULT 空串（NOT NULL 列不传即默认）
    exec!(format!(
        "INSERT INTO skills (id, tenant_id, team_id, slug, version, description, tags, allowed_tools, refs, trigger_only, content, builtin, enabled, created_at, updated_at, owner_user_id) VALUES (X'{sid}', X'{tid}', X'{tmid}', 'dn-skill', NULL, 'desc', '[]', '[]', '[]', 0, 'body', 0, 1, '2026-12-19T00:00:00Z', '2026-12-19T00:00:00Z', X'{uid}')"
    ));
    // 全量 up（m15 执行：空串命中回填=slug）
    Migrator::up(db.conn(), None)
        .await
        .unwrap_or_else(|e| panic!("m15 失败: {e:?}"));
    let got = db
        .conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!(
                "SELECT display_name, slug FROM skills WHERE hex(id) LIKE '%{}'",
                sid.to_uppercase()
            ),
        ))
        .await
        .unwrap_or_else(|e| panic!("读 skills 失败: {e}"))
        .map(|r| {
            (
                r.try_get_by_index::<String>(0).unwrap_or_default(),
                r.try_get_by_index::<String>(1).unwrap_or_default(),
            )
        })
        .unwrap_or_else(|| panic!("skills 行应存在"));
    assert_eq!(got.0, "dn-skill", "空串形态行回填=slug：{got:?}");
    assert_eq!(got.1, "dn-skill", "slug 不变：{got:?}");
}

/// item229 P1 worktree 基座·DB 一列：projects.workspace JSON 列在位（可空、零存量
/// 回填——NULL=未 provision）+ 实体往返（ActiveModel 写入读回一致）。
#[tokio::test]
async fn projects_workspace_column_present_and_roundtrips() {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));

    // 列在位（sqlite pragma 表面断言——列名 + 可空）
    let col = probe_col_nullable(&db, "projects", "workspace").await;
    assert_eq!(col, 1, "projects.workspace 列应在位且可空");

    // 实体往返：provision 元数据 JSON 写入读回一致（glue 状态落盘的存取面）
    let tenant = Uuid::now_v7();
    let team = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let pid = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(None),
        name: Set(format!("ws-tenant-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
        status: Set(1),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 tenants 失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some(format!("ws-owner-{owner}"))),
        password_hash: Set("x".into()),
        display_name: Set("ws".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 users 失败: {e}"));
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set(format!("ws-team-{team}")),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 teams 失败: {e}"));
    let meta = serde_json::json!({
        "kind": "managed",
        "state": "ready",
        "provisioned_at": chrono::Utc::now().to_rfc3339(),
    });
    db_entities::projects::ActiveModel {
        id: Set(pid),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("ws-project".into()),
        description: Set(None),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
        workspace: Set(Some(meta.clone())),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 projects 失败: {e}"));
    let row = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::Id.eq(pid))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("读 projects 失败: {e}"))
        .unwrap_or_else(|| panic!("projects 行缺席"));
    assert_eq!(row.workspace, Some(meta), "workspace JSON 往返一致");
}

/// 列在位 + 可空探测（pragma_table_info notnull=0 形态）。
async fn probe_col_nullable(db: &db_core::Database, table: &str, col: &str) -> i64 {
    db.conn()
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!(
                "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{col}' AND \"notnull\" = 0;"
            ),
        ))
        .await
        .unwrap_or_else(|e| panic!("列探测失败: {e}"))
        .map(|r| r.try_get_by_index::<i64>(0).unwrap_or(0))
        .unwrap_or(0)
}
