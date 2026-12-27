//! admin-cli 集成测试（Task 14）：bootstrap 幂等引导 / MCP JSON+TOML 导入 / 用户管理。
//! 测试全程离线（临时文件 SQLite + 固定主密钥 env）；夹具用临时文件 SQLite——内存库
//! 每连接独立，db-core 读写双池会拿到空库（镜像 mcp-admin/session_test 夹具口径）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use admin_cli::run_bootstrap;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

async fn db() -> db_core::Database {
    let file = std::env::temp_dir().join(format!("adk-cli-{}.db", Uuid::now_v7().simple()));
    // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠并以 sqlite:/// 引导绝对路径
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
    db
}

/// edition 2024 起 env 变更为 unsafe（进程级全局态）；测试进程内 3 例共用同一主密钥值。
#[allow(unsafe_code)] // edition 2024 起 env 变更为 unsafe；测试进程内串行假设成立
fn set_env(k: &str, v: &str) {
    // SAFETY：测试进程内串行假设成立（见上注），无其他线程并发读取同键
    unsafe { std::env::set_var(k, v) }
}

#[tokio::test]
async fn bootstrap_is_idempotent() {
    let db = db().await;
    let r1 = run_bootstrap(&db, "admin", "pw123456")
        .await
        .unwrap_or_else(|e| panic!("bootstrap 首次失败: {e}"));
    assert!(r1.created, "首次必须创建");
    let r2 = run_bootstrap(&db, "admin2", "pw123456")
        .await
        .unwrap_or_else(|e| panic!("bootstrap 重入失败: {e}"));
    assert!(!r2.created, "重复执行幂等跳过");
    assert_eq!(r1.tenant_id, r2.tenant_id, "租户复用");
    let users = db_entities::users::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(users.len(), 1, "不重复建用户");
    let perms = db_entities::perm_items::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(
        perms.len(),
        auth::authz::perms::CATALOG.len(),
        "种子权限码全量"
    );
    let roles = db_entities::roles::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(
        roles.len(),
        auth::authz::perms::BUILTIN_ROLES.len(),
        "四个内置角色就位"
    );
    let role_perms = db_entities::role_permissions::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    let expected: usize = auth::authz::perms::BUILTIN_ROLES
        .iter()
        .map(|r| r.perms.len())
        .sum();
    assert_eq!(role_perms.len(), expected, "内置角色各持其权限集");
    // QA-DEF-P3-RBAC 派生模型：首个管理员 = 默认团队的团队管理员一行
    // （租户归属从团队归属派生，tenant_members 行不再写入）
    let team_members = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(r1.admin_user_id))
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(team_members.len(), 1, "管理员加入默认团队");
    let teams = db_entities::teams::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(teams.len(), 1, "默认团队就位");
    assert_eq!(teams[0].id, team_members[0].team_id);
}

#[tokio::test]
async fn mcp_import_json_and_toml() {
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    let db = db().await;
    // 导入落在引导出的首租户的默认团队（--team <uuid>：团队行反查租户归属）
    let tenant = run_bootstrap(&db, "admin", "pw123456")
        .await
        .unwrap_or_else(|e| panic!("bootstrap 失败: {e}"))
        .tenant_id;
    let team = admin_cli::org_service(&db)
        .default_team(tenant)
        .await
        .unwrap_or_else(|e| panic!("查默认团队失败: {e}"))
        .id;
    let json_path = std::env::temp_dir().join(format!("mcp-{}.json", Uuid::now_v7()));
    std::fs::write(
        &json_path,
        r#"[{"slug":"fetch","transport":1,"command":"npx","args":["-y","mcp-server-fetch"],"env":{"K":"V"},"enabled":true},
        {"slug":"remote","transport":2,"base_url":"https://mcp.example.com","headers":{"Authorization":"Bearer t"},"enabled":false}]"#,
    )
    .ok();
    let n = admin_cli::mcp_import(&db, team, json_path.to_str().unwrap_or_default())
        .await
        .unwrap_or_else(|e| panic!("JSON 导入失败: {e}"));
    assert_eq!(n, 2, "两条导入");
    let toml_path = std::env::temp_dir().join(format!("mcp-{}.toml", Uuid::now_v7()));
    std::fs::write(
        &toml_path,
        "[[servers]]\nslug = \"fetch2\"\ntransport = 1\ncommand = \"node\"\nargs = [\"s.js\"]\nenabled = true\n",
    )
    .ok();
    let n2 = admin_cli::mcp_import(&db, team, toml_path.to_str().unwrap_or_default())
        .await
        .unwrap_or_else(|e| panic!("TOML 导入失败: {e}"));
    assert_eq!(n2, 1);
    // 加密直写：DB 有密文行
    let rows = db_entities::mcp_servers::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|r| r.env_enc.is_some() || r.headers_enc.is_some() || r.command.is_some()),
        "env/headers 现场加密直写"
    );
}

#[tokio::test]
async fn user_add_and_list() {
    let db = db().await;
    run_bootstrap(&db, "admin", "pw123456").await.ok();
    let _tenant = db_entities::tenants::Entity::find()
        .all(db.conn())
        .await
        .ok()
        .unwrap_or_default()
        .first()
        .map(|t| t.id)
        .unwrap_or_default();
    let id = admin_cli::user_add(&db, "bob", "pw654321", "Bob")
        .await
        .unwrap_or_else(|e| panic!("user_add 失败: {e}"));
    assert_ne!(id, uuid::Uuid::nil());
    let names = admin_cli::user_list(&db)
        .await
        .unwrap_or_else(|e| panic!("user_list 失败: {e}"));
    assert!(names.iter().any(|u| u.contains("bob")));
}

/// 迁移后 schema 下 user add 全链回归锁（P3 退役列工单 ③；E2E 部署 5002 实锤面）：
/// 全量迁移链后的临时库上 bootstrap + user add 成功、字段落位（users 行七列逐列
/// 核对 + team_members 派生成员行），并核定退役列集合（迁移 18 五退役列不在：
/// users.deleted_at/deleted_username、tenants/projects/sessions.archived_at；
/// teams.archived_at 保留例外在位；users 表列集恰为迁移后七列真值）。user add
/// 链上任何退役列写入/读取引用在此现形为 5002；部署侧同形故障判定锚见
/// authn_test::login_chain_on_populated_migrated_database（二进制版本偏斜——
/// stale 树构建，「构建产物 strings 含 deleted_username 即 stale」核查重建）。
#[tokio::test]
async fn user_add_full_chain_on_migrated_schema() {
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    let db = db().await;
    run_bootstrap(&db, "admin", "pw123456")
        .await
        .unwrap_or_else(|e| panic!("bootstrap 失败: {e}"));
    // user add 全链（users insert + 首租户默认团队派生成员挂载）
    let id = admin_cli::user_add(&db, "bob", "pw654321", "Bob")
        .await
        .unwrap_or_else(|e| panic!("user_add 失败（退役列引用即在此 5002 现形）: {e}"));
    // 字段落位：users 行七列逐列核对
    let row = db_entities::users::Entity::find_by_id(id)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 users 行失败: {e}"))
        .unwrap_or_else(|| panic!("users 行缺失"));
    assert_eq!(row.username.as_deref(), Some("bob"), "username 落位");
    assert_eq!(row.display_name, "Bob", "display_name 落位");
    assert!(!row.is_platform_admin, "普通用户非平台管理员");
    assert!(row.disabled_at.is_none(), "在役账号未停用");
    assert!(
        util::crypto::password::verify_password(&row.password_hash, "pw654321").unwrap_or(false),
        "口令哈希落位可验"
    );
    // 派生成员行落位（add_team_member 半链——基础角色 team_member）
    let member = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(id))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 team_members 失败: {e}"));
    assert_eq!(member.len(), 1, "新用户恰一条默认团队成员行: {member:?}");
    // 退役列集合核定（迁移链终态真值）：五退役列不在 + teams.archived_at 保留例外
    for (table, col) in [
        ("users", "deleted_at"),
        ("users", "deleted_username"),
        ("tenants", "archived_at"),
        ("projects", "archived_at"),
        ("sessions", "archived_at"),
    ] {
        assert!(
            !has_col(&db, table, col).await,
            "退役列不得在迁移后 schema 出现：{table}.{col}"
        );
    }
    assert!(
        has_col(&db, "teams", "archived_at").await,
        "teams.archived_at 为保留例外（归档/恢复特性），必须在位"
    );
    // users 表列集恰为迁移后七列真值（多列/少列均偏斜）
    let mut got = table_cols(&db, "users").await;
    got.sort();
    let mut want: Vec<String> = [
        "id",
        "username",
        "password_hash",
        "display_name",
        "is_platform_admin",
        "created_at",
        "disabled_at",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    want.sort();
    assert_eq!(
        got, want,
        "users 表列集 = 迁移后 schema 真值（无退役列残留）"
    );
}

/// 列在位探测（pragma_table_info，镜像 db-migration 硬删迁移测试助手）。
async fn has_col(db: &db_core::Database, table: &str, col: &str) -> bool {
    table_cols(db, table).await.iter().any(|c| c == col)
}

/// 表全列名（pragma_table_info 有序行）。
async fn table_cols(db: &db_core::Database, table: &str) -> Vec<String> {
    db.conn()
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!("SELECT name FROM pragma_table_info('{table}')"),
        ))
        .await
        .unwrap_or_else(|e| panic!("列探测失败 {table}: {e}"))
        .iter()
        .filter_map(|r| r.try_get_by_index::<String>(0).ok())
        .collect()
}

/// plan Task 4.5：全新库单事务原子引导——首账号（平台管理员）+ default 租户 +
/// 内置角色播种 + 默认团队 + 管理员双级成员关系；二次 bootstrap 幂等（不建号、
/// 不产生第二租户）。
#[tokio::test]
async fn bootstrap_creates_platform_admin_with_memberships() {
    // 引导路径构造 JwtIssuer 需要主密钥（与 serve 部署口径一致：同密钥先于 bootstrap）
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    let db = db().await;
    let r1 = run_bootstrap(&db, "root-admin", "pw123456")
        .await
        .unwrap_or_else(|e| panic!("首次 bootstrap 失败: {e}"));
    assert!(r1.created, "全新库首次引导必须建号");
    // 平台管理员行
    let admin = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("root-admin"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 users 失败: {e}"))
        .unwrap_or_else(|| panic!("管理员行缺失"));
    assert!(admin.is_platform_admin, "首账号=平台管理员");
    assert!(admin.disabled_at.is_none(), "在役账号未停用");
    // QA-DEF-P3-RBAC 派生模型：租户成员行退役——管理员身份 = created_by 锚
    // + 默认团队成员行
    // 默认团队成员行（team_admin 角色）
    let team_member = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::UserId.eq(admin.id))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查团队成员失败: {e}"));
    assert_eq!(
        team_member.len(),
        1,
        "引导管理员恰有一个默认团队成员行：{team_member:?}"
    );
    // 默认项目行（P2 决策①必选语义：团队建成即带「默认项目」——会话永远有处可挂）
    let default_project = db_entities::projects::Entity::find()
        .filter(
            db_entities::projects::Column::Name.eq(auth::authz::tenant_team::DEFAULT_PROJECT_NAME),
        )
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查默认项目失败: {e}"));
    assert_eq!(
        default_project.len(),
        1,
        "bootstrap 必须为默认团队播种恰好一个默认项目：{default_project:?}"
    );
    assert_eq!(
        default_project[0].team_id, team_member[0].team_id,
        "默认项目挂默认团队"
    );
    // 幂等：二次 bootstrap 不建号、不产生第二租户
    let r2 = run_bootstrap(&db, "root-admin", "pw123456")
        .await
        .unwrap_or_else(|e| panic!("二次 bootstrap 失败: {e}"));
    assert!(!r2.created, "已有平台管理员 → 幂等跳过");
    assert_eq!(r2.tenant_id, r1.tenant_id, "不产生第二租户");
    assert_eq!(r2.admin_user_id, r1.admin_user_id, "不产生第二管理员");
    let tenants = db_entities::tenants::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查租户失败: {e}"));
    assert_eq!(tenants.len(), 1, "引导后恰单租户");
}
