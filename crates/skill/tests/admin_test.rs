//! skill 管理服务集成测试：解析校验/上限治理/物化写穿/启停联动/内置保护/启动对账。
//! 夹具：临时文件 SQLite（内存库在 db-core 读写双池下每连接独立会拿空库——
//! mcp_admin_test 同款口径）+ tempfile 物化目录 + db-migration 真迁移（skills 表就绪）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}"))
//! 或 is_err()/matches! 形态透出。
use sea_orm::ActiveModelTrait; // builtin 行直插（ActiveModel::insert）
use skill::{SkillAdminService, SkillInput, SkillPatch, SkillSection};
use std::path::PathBuf;
use uuid::Uuid;

/// 合法 skill 内容样例（frontmatter 必含 name/description；tags 单元素）。
fn skill_content(name: &str, description: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: {description}\ntags:\n  - demo\n---\nBody of {name}.\n"
    )
}

/// 默认输入（合法 slug + 合法 frontmatter + enabled=true）。
fn input(slug: &str) -> SkillInput {
    SkillInput {
        slug: slug.into(),

        display_name: slug.to_string(),
        content: skill_content(slug, "A demo skill for admin tests"),
        enabled: true,
    }
}

/// 物化 SKILL.md 路径（UUID 目录布局 `{root}/{team_id}/{skill_uuid}/SKILL.md` 测试侧镜像）。
fn skill_file(root: &std::path::Path, team: Uuid, skill_id: Uuid) -> PathBuf {
    root.join(team.to_string())
        .join(skill_id.to_string())
        .join("SKILL.md")
}

/// 临时文件 SQLite + 真迁移（skills 表 DDL 就绪，含 UNIQUE(tenant_id, slug)）。
/// DB 文件落 `parent`（夹具 TempDir 根）内随 guard drop 自动清理——测试进程
/// 退出时若连接池句柄仍占用（Windows unlink 语义），该单文件由 tempfile
/// 静默放弃删除，其余物化树不受影响。
async fn connect_db(parent: &std::path::Path) -> db_core::Database {
    let file = parent.join("adk-skill-admin.db");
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

/// 服务夹具：返回（服务，写连接句柄，物化根 TempDir，随机租户 id）。
/// TempDir 由返回值持有保活（drop 即清理整棵物化树与夹具 DB 文件），
/// 句柄 clone 供 builtin 直插等场景。
async fn setup_with(
    cfg: SkillSection,
) -> (
    SkillAdminService,
    db_core::Database,
    tempfile::TempDir,
    Uuid,
    Uuid,
    Uuid,
) {
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("物化临时目录创建失败: {e}"));
    let db = connect_db(root.path()).await;
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let svc = SkillAdminService::new(db.clone(), cfg, root.path().to_path_buf(), None);
    (svc, db, root, tenant, team, owner)
}

/// 默认 SkillSection 夹具：(服务, 写连接句柄, 物化根 TempDir, 租户, 团队, 属主)。
async fn setup() -> (
    SkillAdminService,
    db_core::Database,
    tempfile::TempDir,
    Uuid,
    Uuid,
    Uuid,
) {
    setup_with(SkillSection::default()).await
}

/// 断言错误为 Invalid（校验类 422 面）。
fn assert_invalid(err: util::AppError, what: &str) {
    assert!(
        matches!(err, util::AppError::Invalid(_)),
        "{what} 应为校验拒绝（Invalid），实际：{err}"
    );
}

#[tokio::test]
async fn create_valid_skill_writes_row_and_file() {
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let content = "---\nname: repo-search\ndescription: Search the repo fast\nversion: \"1.2.0\"\ntags:\n  - demo\nallowed-tools:\n  - alpha\n  - beta\ntrigger: true\n---\nUse ripgrep first.\n";
    let id = svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "repo-search".into(),

                display_name: "repo-search".to_string(),
                content: content.into(),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("合法 create 失败: {e}"));

    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(list.len(), 1, "应恰好 1 行");
    let s = &list[0];
    assert_eq!(s.id, id.to_string(), "id 回传一致");
    assert_eq!(s.slug, "repo-search");
    assert_eq!(s.version.as_deref(), Some("1.2.0"), "version 冗余列正确");
    assert_eq!(
        s.description, "Search the repo fast",
        "description 冗余列正确"
    );
    assert_eq!(s.tags, vec!["demo".to_string()], "tags 冗余列正确");
    assert_eq!(
        s.allowed_tools,
        vec!["alpha".to_string(), "beta".to_string()],
        "allowed_tools 冗余列正确"
    );
    assert!(s.trigger_only, "trigger 冗余列正确");
    assert!(!s.builtin, "非内置");
    assert!(s.enabled, "创建即启用");

    let path = skill_file(root.path(), team, id);
    assert!(path.exists(), "物化文件应存在：{}", path.display());
    let on_disk = tokio::fs::read_to_string(&path)
        .await
        .unwrap_or_else(|e| panic!("读物化文件失败: {e}"));
    assert_eq!(on_disk, content, "文件内容与 input.content 逐字节一致");
}

#[tokio::test]
async fn create_rejects_bad_name_and_parse() {
    let (svc, _db, _root, tenant, team, owner) = setup().await;
    // slug 大写（validate_skill_name 拒绝）
    let err = svc.create(tenant, team, owner, input("Repo-Search")).await;
    let err = match err {
        Err(e) => e,
        Ok(_) => panic!("大写 slug 应被拒绝"),
    };
    assert_invalid(err, "大写 slug");
    // slug 超长（65 字符 > 框架 MAX_NAME_LEN=64）
    let long_slug = "a".repeat(65);
    let err = match svc.create(tenant, team, owner, input(&long_slug)).await {
        Err(e) => e,
        Ok(_) => panic!("超长 slug 应被拒绝"),
    };
    assert_invalid(err, "超长 slug");
    // slug 含点（路径安全边界）
    let err = match svc.create(tenant, team, owner, input("has.dot")).await {
        Err(e) => e,
        Ok(_) => panic!("含点 slug 应被拒绝"),
    };
    assert_invalid(err, "含点 slug");
    // content 无 frontmatter（解析失败）
    let err = match svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "no-fm".into(),

                display_name: "no-fm".to_string(),
                content: "# 只有正文，无 frontmatter\n".into(),
                enabled: true,
            },
        )
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("无 frontmatter 应被拒绝"),
    };
    assert_invalid(err, "无 frontmatter");
    // frontmatter.name 与 slug 不一致（防双名漂移）
    let err = match svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "slug-a".into(),
                display_name: "slug-a".to_string(),
                content: skill_content("slug-b", "不一致的双名"),
                enabled: true,
            },
        )
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("name != slug 应被拒绝"),
    };
    assert_invalid(err, "双名漂移");
}

#[tokio::test]
async fn create_rejects_oversize_description_or_version() {
    let (svc, _db, _root, tenant, team, owner) = setup().await;
    // description 超 1024 字节（表列 VARCHAR(1024) 定宽——前置校验拒绝，不让 DB 裸错误浮出）
    let long_desc = "描".repeat(513); // UTF-8 每字 3 字节 = 1539 > 1024
    let err = match svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "long-desc".into(),
                display_name: ("long-desc").to_string(),
                content: format!("---\nname: long-desc\ndescription: {long_desc}\n---\nbody\n"),
                enabled: true,
            },
        )
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("超长 description 应被拒绝"),
    };
    assert_invalid(err, "超长 description");
    // version 超 128 字符（表列 VARCHAR(128) 定宽）
    let long_version = "v".repeat(129);
    let err = match svc
        .create(tenant, team, owner, SkillInput {
            slug: "long-version".into(),
            display_name: ("long-version").to_string(),
            content: format!(
                "---\nname: long-version\ndescription: d\nversion: \"{long_version}\"\n---\nbody\n"
            ),
            enabled: true,
        })
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("超长 version 应被拒绝"),
    };
    assert_invalid(err, "超长 version");
}

#[tokio::test]
async fn create_enforces_content_and_tenant_limits() {
    // 收紧上限：max_content_bytes=1024（config 校验允许的下限）/ max_per_tenant=1
    let cfg = SkillSection {
        enabled: true,
        materialize_dir: None,
        max_content_bytes: 1024,
        max_per_tenant: 1,
        max_active_skills: 8,
        max_instruction_chars: 40_000,
        max_resource_chars: 16_000,
        ..SkillSection::default()
    };
    let (svc, _db, _root, tenant, team, owner) = setup_with(cfg).await;
    // 内容超字节上限（>1024 字节的 body 撑大全文）
    let big_body = "x".repeat(2048);
    let err = match svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "big".into(),
                display_name: ("big").to_string(),
                content: format!("---\nname: big\ndescription: d\n---\n{big_body}\n"),
                enabled: true,
            },
        )
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("超 max_content_bytes 应被拒绝"),
    };
    assert_invalid(err, "超内容字节上限");
    // 租户数超上限：第 1 个成功、第 2 个拒绝
    svc.create(tenant, team, owner, input("first"))
        .await
        .unwrap_or_else(|e| panic!("首个 skill 不应被上限拒绝: {e}"));
    let err = match svc.create(tenant, team, owner, input("second")).await {
        Err(e) => e,
        Ok(_) => panic!("第 2 个 skill 应被 max_per_tenant 拒绝"),
    };
    assert_invalid(err, "超租户数上限");
}

#[tokio::test]
async fn update_refreshes_derived_columns_and_file() {
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let id = svc
        .create(tenant, team, owner, input("refresh"))
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    // content 变更：description 随解析刷新 + 物化重写
    let new_content = skill_content("refresh", "刷新后的描述文案");
    svc.update(
        tenant,
        id,
        SkillPatch {
            content: Some(new_content.clone()),
            enabled: None,

            display_name: None,
            version: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("update content 失败: {e}"));
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(list.len(), 1);
    assert_eq!(
        list[0].description, "刷新后的描述文案",
        "description 冗余列应随解析刷新"
    );
    let on_disk = tokio::fs::read_to_string(skill_file(root.path(), team, id))
        .await
        .unwrap_or_else(|e| panic!("读物化文件失败: {e}"));
    assert_eq!(on_disk, new_content, "物化文件应重写为新 content");
    // 仅 version 变更：直接覆盖 version 列，content/文件不动
    svc.update(
        tenant,
        id,
        SkillPatch {
            content: None,
            enabled: None,

            display_name: None,
            version: Some("9.9.9".into()),
        },
    )
    .await
    .unwrap_or_else(|e| panic!("update version 失败: {e}"));
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("二次 list 失败: {e}"));
    assert_eq!(
        list[0].version.as_deref(),
        Some("9.9.9"),
        "version 列应被 patch 覆盖"
    );
    assert_eq!(
        list[0].description, "刷新后的描述文案",
        "description 不被 version patch 波及"
    );
}

#[tokio::test]
async fn set_enabled_toggles_materialized_file() {
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let id = svc
        .create(tenant, team, owner, input("toggle"))
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    let path = skill_file(root.path(), team, id);
    assert!(path.exists(), "启用行的物化文件应存在");
    // 禁用：文件消失、行保留
    svc.set_enabled(tenant, id, false)
        .await
        .unwrap_or_else(|e| panic!("禁用失败: {e}"));
    assert!(!path.exists(), "禁用后物化文件应删除");
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(list.len(), 1, "禁用仅删文件，表行保留");
    assert!(!list[0].enabled, "enabled 列应翻转");
    // 重新启用：文件回来
    svc.set_enabled(tenant, id, true)
        .await
        .unwrap_or_else(|e| panic!("重新启用失败: {e}"));
    assert!(path.exists(), "重新启用后物化文件应恢复");
}

#[tokio::test]
async fn builtin_protected_from_delete_and_disable() {
    let (svc, db, root, tenant, team, owner) = setup().await;
    // create 面不暴露 builtin 字段（V1 无内置数据）——直插 builtin 行验证保护语义
    let id = util::id::new_id();
    let row = db_entities::skills::ActiveModel {
        id: sea_orm::Set(id),
        tenant_id: sea_orm::Set(tenant),
        slug: sea_orm::Set("builtin-core".into()),
        display_name: sea_orm::Set("内置核心".into()),
        version: sea_orm::Set(None),
        description: sea_orm::Set("内置核心技能".into()),
        tags: sea_orm::Set(serde_json::json!([])),
        allowed_tools: sea_orm::Set(serde_json::json!([])),
        refs: sea_orm::Set(serde_json::json!([])),
        trigger_only: sea_orm::Set(false),
        content: sea_orm::Set(skill_content("builtin-core", "内置核心技能")),
        builtin: sea_orm::Set(true),
        enabled: sea_orm::Set(true),
        plugin_id: sea_orm::Set(None),
        team_id: sea_orm::Set(team),
        visibility: sea_orm::Set(1),
        owner_user_id: sea_orm::Set(owner),
        created_at: sea_orm::Set(chrono::Utc::now()),
        updated_at: sea_orm::Set(chrono::Utc::now()),
    };
    row.insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("builtin 行直插失败: {e}"));
    // 直插不经过服务写穿——手动落物化文件模拟内置 skill 已物化状态
    tokio::fs::create_dir_all(
        skill_file(root.path(), team, id)
            .parent()
            .unwrap_or(std::path::Path::new(".")),
    )
    .await
    .unwrap_or_else(|e| panic!("物化目录创建失败: {e}"));
    tokio::fs::write(
        skill_file(root.path(), team, id),
        skill_content("builtin-core", "内置核心技能"),
    )
    .await
    .unwrap_or_else(|e| panic!("手动物化文件失败: {e}"));
    assert!(
        skill_file(root.path(), team, id).exists(),
        "前置：物化文件就位"
    );
    // 拒删
    let err = match svc.delete(tenant, id).await {
        Err(e) => e,
        Ok(_) => panic!("builtin 行应拒绝删除"),
    };
    assert_invalid(err, "builtin 拒删");
    // 拒禁用
    let err = match svc.set_enabled(tenant, id, false).await {
        Err(e) => e,
        Ok(_) => panic!("builtin 行应拒绝禁用"),
    };
    assert_invalid(err, "builtin 拒禁用");
    // 行与文件均未被动过
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(list.len(), 1, "行保留");
    assert!(
        list[0].builtin && list[0].enabled,
        "builtin/enabled 状态未变"
    );
    assert!(skill_file(root.path(), team, id).exists(), "物化文件保留");
}

#[tokio::test]
async fn delete_removes_row_and_file() {
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let id = svc
        .create(tenant, team, owner, input("doomed"))
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    let path = skill_file(root.path(), team, id);
    assert!(path.exists(), "前置：物化文件就位");
    svc.delete(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("delete 失败: {e}"));
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert!(list.is_empty(), "删除后行消失");
    assert!(!path.exists(), "删除后物化文件消失");
    let content = svc.get_content(tenant, id).await;
    assert!(
        matches!(content, Err(util::AppError::NotFound)),
        "get_content 应 NotFound，实际：{:?}",
        content.err()
    );
}

#[tokio::test]
async fn reconcile_restores_missing_and_removes_orphan() {
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let content = skill_content("lost", "对账恢复样例");
    let lost_id = svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "lost".into(),

                display_name: "lost".to_string(),
                content: content.clone(),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    // 手删启用行文件（模拟另一节点写库本节点未物化 / 磁盘丢失）
    let path = skill_file(root.path(), team, lost_id);
    tokio::fs::remove_file(&path)
        .await
        .unwrap_or_else(|e| panic!("手删物化文件失败: {e}"));
    // 手放孤儿 UUID 目录 + 旧平铺 .md（无对应启用行）
    let orphan_id = Uuid::now_v7();
    let orphan = skill_file(root.path(), team, orphan_id);
    tokio::fs::create_dir_all(orphan.parent().unwrap_or(std::path::Path::new(".")))
        .await
        .unwrap_or_else(|e| panic!("建孤儿目录失败: {e}"));
    tokio::fs::write(
        &orphan,
        "---\nname: orphan-guest\ndescription: 孤儿\n---\nbody\n",
    )
    .await
    .unwrap_or_else(|e| panic!("手放孤儿文件失败: {e}"));
    let legacy_orphan = root.path().join(team.to_string()).join("legacy-orphan.md");
    tokio::fs::write(&legacy_orphan, "old flat md")
        .await
        .unwrap_or_else(|e| panic!("写旧孤儿文件失败: {e}"));
    // 对账：DB 权威——缺失重写、多余清除
    svc.reconcile()
        .await
        .unwrap_or_else(|e| panic!("reconcile 失败: {e}"));
    assert!(path.exists(), "对账后缺失文件应恢复");
    let restored = tokio::fs::read_to_string(&path)
        .await
        .unwrap_or_else(|e| panic!("读恢复文件失败: {e}"));
    assert_eq!(restored, content, "恢复内容与 DB 行一致");
    assert!(!orphan.exists(), "对账后孤儿目录应清除");
    assert!(!legacy_orphan.exists(), "对账后旧平铺孤儿 .md 应清除");
}

#[tokio::test]
async fn list_excludes_content_get_content_roundtrip() {
    let (svc, _db, _root, tenant, team, owner) = setup().await;
    let content = skill_content("roundtrip", "全文回读样例");
    let id = svc
        .create(
            tenant,
            team,
            owner,
            SkillInput {
                slug: "roundtrip".into(),

                display_name: "roundtrip".to_string(),
                content: content.clone(),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    // list 投影无 content 字段（wire SkillDto 类型层面无此字段——序列化键断言双保险）
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(list.len(), 1);
    let json = serde_json::to_value(&list[0]).unwrap_or_default();
    let obj = match json {
        serde_json::Value::Object(m) => m,
        other => panic!("list 投影应为 JSON object，实际：{other}"),
    };
    assert!(
        !obj.contains_key("content"),
        "列表投影不得携带 content 全文"
    );
    // get_content 返回全文
    let got = svc
        .get_content(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("get_content 失败: {e}"));
    assert_eq!(got, content, "全文往返一致");
}

#[tokio::test]
async fn update_enable_flip_writes_materialized_file() {
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let id = svc
        .create(tenant, team, owner, input("flip"))
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    let path = skill_file(root.path(), team, id);
    // 先禁用删文件
    svc.set_enabled(tenant, id, false)
        .await
        .unwrap_or_else(|e| panic!("禁用失败: {e}"));
    assert!(!path.exists(), "前置：禁用后物化文件应已删除");
    // update 仅翻 enabled=true（不改 content）——与 set_enabled(true) 同语义，
    // 文件须联动写回（维持"启用行必有物化文件"不变式）
    svc.update(
        tenant,
        id,
        SkillPatch {
            content: None,
            enabled: Some(true),

            display_name: None,
            version: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("update 启用翻转失败: {e}"));
    assert!(
        path.exists(),
        "update 启用翻转后物化文件应写回：{}",
        path.display()
    );
    // 写回内容与 DB 行 content 逐字节一致
    let on_disk = tokio::fs::read_to_string(&path)
        .await
        .unwrap_or_else(|e| panic!("读物化文件失败: {e}"));
    let content = svc
        .get_content(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("get_content 失败: {e}"));
    assert_eq!(on_disk, content, "写回内容应与 DB 行 content 一致");
}

#[tokio::test]
async fn patch_version_over_limit_rejected() {
    let (svc, _db, _root, tenant, team, owner) = setup().await;
    let id = svc
        .create(tenant, team, owner, input("ver-limit"))
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    // 显式 patch.version 129 字符超 VARCHAR(128) 列宽——前置 422 拒绝，
    // 不让超长以 DB 裸错误浮出（与 frontmatter 透传路径同口径）
    let long_version = "v".repeat(129);
    let err = match svc
        .update(
            tenant,
            id,
            SkillPatch {
                content: None,
                enabled: None,

                display_name: None,
                version: Some(long_version),
            },
        )
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("超长 patch.version 应被拒绝"),
    };
    assert_invalid(err, "超长 patch.version");
    // 拒绝后行未动：version 列保持 create 时的原值（None）
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert!(
        list[0].version.is_none(),
        "超长 patch.version 拒绝后 version 列不应被写入"
    );
}

#[tokio::test]
async fn atomic_write_replaces_existing_without_tmp_residue() {
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let id = svc
        .create(tenant, team, owner, input("atomic"))
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    // 目标已存在场景：update 重写走 tmp+rename（persist 以 REPLACE_EXISTING
    // 覆盖已存在目标，与 POSIX rename 等价）
    let updated = skill_content("atomic", "replaced content");
    svc.update(
        tenant,
        id,
        SkillPatch {
            content: Some(updated.clone()),
            enabled: None,

            display_name: None,
            version: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("update 失败: {e}"));
    let on_disk = tokio::fs::read_to_string(skill_file(root.path(), team, id))
        .await
        .unwrap_or_else(|e| panic!("读物化文件失败: {e}"));
    assert_eq!(on_disk, updated, "已存在目标应被原子覆盖为新 content");
    // 无临时残留：租户目录内仅剩目标 .md（.skill-tmp- 临时文件随 persist 消费）
    let tenant_dir = root.path().join(team.to_string());
    let mut names = Vec::new();
    let mut rd = tokio::fs::read_dir(&tenant_dir)
        .await
        .unwrap_or_else(|e| panic!("读租户目录失败: {e}"));
    while let Some(entry) = rd
        .next_entry()
        .await
        .unwrap_or_else(|e| panic!("遍历租户目录失败: {e}"))
    {
        names.push(entry.file_name().to_string_lossy().to_string());
    }
    names.sort();
    assert_eq!(
        names,
        vec![id.to_string()],
        "租户目录不应有临时文件残留，实际 {names:?}"
    );
}

#[tokio::test]
async fn atomic_write_failure_keeps_previous_content() {
    // 写入失败路径锁定（Windows 平台语义）：独占句柄打开目标（std 默认
    // share_mode 不含 FILE_SHARE_DELETE）→ persist 的 REPLACE_EXISTING rename
    // 不可达 → 错误透出、旧物化内容原样保留、临时文件随 drop 清理不残留——
    // 半截内容窗口与失败破坏既有文件两条退路均被封死。
    let (svc, _db, root, tenant, team, owner) = setup().await;
    let id = svc
        .create(tenant, team, owner, input("locked"))
        .await
        .unwrap_or_else(|e| panic!("create 失败: {e}"));
    let path = skill_file(root.path(), team, id);
    let original = tokio::fs::read_to_string(&path)
        .await
        .unwrap_or_else(|e| panic!("读物化文件失败: {e}"));
    let guard = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap_or_else(|e| panic!("独占锁定目标失败: {e}"));
    let result = svc
        .update(
            tenant,
            id,
            SkillPatch {
                content: Some(skill_content("locked", "should not land")),
                enabled: None,

                display_name: None,
                version: None,
            },
        )
        .await;
    assert!(result.is_err(), "目标被独占锁定时 persist 应失败透出");
    drop(guard);
    let on_disk = tokio::fs::read_to_string(&path)
        .await
        .unwrap_or_else(|e| panic!("回读失败: {e}"));
    assert_eq!(on_disk, original, "persist 失败不得破坏既有物化内容");
    // 失败路径同样无临时残留
    let tenant_dir = root.path().join(team.to_string());
    let mut names = Vec::new();
    let mut rd = tokio::fs::read_dir(&tenant_dir)
        .await
        .unwrap_or_else(|e| panic!("读租户目录失败: {e}"));
    while let Some(entry) = rd
        .next_entry()
        .await
        .unwrap_or_else(|e| panic!("遍历租户目录失败: {e}"))
    {
        names.push(entry.file_name().to_string_lossy().to_string());
    }
    names.sort();
    assert_eq!(
        names,
        vec![id.to_string()],
        "persist 失败路径不应有临时文件残留，实际 {names:?}"
    );
}
