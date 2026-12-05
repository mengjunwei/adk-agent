//! admin-cli 集成测试（Task 14）：bootstrap 幂等引导 / MCP JSON+TOML 导入 / 用户管理。
//! 测试全程离线（临时文件 SQLite + 固定主密钥 env）；夹具用临时文件 SQLite——内存库
//! 每连接独立，db-core 读写双池会拿到空库（镜像 mcp-admin/session_test 夹具口径）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use admin_cli::run_bootstrap;
use sea_orm::EntityTrait;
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
    assert_eq!(perms.len(), authz::perms::ALL.len(), "种子权限码全量");
    let roles = db_entities::roles::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(roles.len(), 1, "超管角色就位");
    let role_perms = db_entities::role_permissions::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(
        role_perms.len(),
        authz::perms::ALL.len(),
        "超管角色含全部权限"
    );
}

#[tokio::test]
async fn mcp_import_json_and_toml() {
    set_env("ADK_MASTER_KEY", &"0102".repeat(16));
    let db = db().await;
    let tenant = Uuid::now_v7();
    let json_path = std::env::temp_dir().join(format!("mcp-{}.json", Uuid::now_v7()));
    std::fs::write(
        &json_path,
        r#"[{"slug":"fetch","transport":1,"command":"npx","args":["-y","mcp-server-fetch"],"env":{"K":"V"},"enabled":true},
        {"slug":"remote","transport":2,"base_url":"https://mcp.example.com","headers":{"Authorization":"Bearer t"},"enabled":false}]"#,
    )
    .ok();
    let n = admin_cli::mcp_import(&db, tenant, json_path.to_str().unwrap_or_default())
        .await
        .unwrap_or_else(|e| panic!("JSON 导入失败: {e}"));
    assert_eq!(n, 2, "两条导入");
    let toml_path = std::env::temp_dir().join(format!("mcp-{}.toml", Uuid::now_v7()));
    std::fs::write(
        &toml_path,
        "[[servers]]\nslug = \"fetch2\"\ntransport = 1\ncommand = \"node\"\nargs = [\"s.js\"]\nenabled = true\n",
    )
    .ok();
    let n2 = admin_cli::mcp_import(&db, tenant, toml_path.to_str().unwrap_or_default())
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
    let tenant = db_entities::tenants::Entity::find()
        .all(db.conn())
        .await
        .ok()
        .unwrap_or_default()
        .first()
        .map(|t| t.id)
        .unwrap_or_default();
    let id = admin_cli::user_add(&db, tenant, "bob", "pw654321", "Bob")
        .await
        .unwrap_or_else(|e| panic!("user_add 失败: {e}"));
    assert_ne!(id, uuid::Uuid::nil());
    let names = admin_cli::user_list(&db, tenant)
        .await
        .unwrap_or_else(|e| panic!("user_list 失败: {e}"));
    assert!(names.iter().any(|u| u.contains("bob")));
}
