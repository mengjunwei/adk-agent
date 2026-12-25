//! 插件压缩包安装/启停/卸载级联集成测试（真实 DB 迁移 + 真实文件系统 + SkillIndex
//! 索引核对 + McpAdminService 解密装载验证运行时真生效 + 冲突与原子回滚边界）。
use std::io::Write as _;
use std::sync::Arc;

use plugin::{PluginArchiveInput, PluginService};
use sea_orm::EntityTrait;
use skill::{SkillAdminService, SkillSection};
use util::{AppError, ErrorCode};
use uuid::Uuid;

struct FixedKey;
impl util_crypto::KeyProvider for FixedKey {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            w.start_file(*name, opts)
                .unwrap_or_else(|e| panic!("zip start: {e}"));
            w.write_all(data)
                .unwrap_or_else(|e| panic!("zip write: {e}"));
        }
        w.finish().unwrap_or_else(|e| panic!("zip finish: {e}"));
    }
    buf
}

fn make_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let enc = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
        let mut b = tar::Builder::new(enc);
        for (name, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, *name, *data)
                .unwrap_or_else(|e| panic!("tar append: {e}"));
        }
        b.finish().unwrap_or_else(|e| panic!("tar finish: {e}"));
    }
    out
}

fn md(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {name} skill desc\n---\n\n{body}\n")
}

struct Env {
    db: db_core::Database,
    skill_admin: Arc<SkillAdminService>,
    mcp_admin: Arc<mcp_admin::McpAdminService>,
    plugin_svc: PluginService,
    _root: tempfile::TempDir,
    mat_root: std::path::PathBuf,
    plugins_root: std::path::PathBuf,
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
}

async fn setup() -> Env {
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let file = root.path().join("plugin-arch.db");
    let dsn = format!(
        "sqlite:///{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("connect: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("migrate: {e}"));
    let org = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let mat_root = root.path().join("skills");
    let plugins_root = root.path().join("plugins");
    let skill_admin = Arc::new(SkillAdminService::new(
        db.clone(),
        SkillSection::default(),
        mat_root.clone(),
        None,
    ));
    let bus = bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64)));
    let key: Arc<dyn util_crypto::KeyProvider> = Arc::new(FixedKey);
    let mcp_admin = Arc::new(mcp_admin::McpAdminService::new(
        db.clone(),
        None,
        bus.clone(),
        key,
    ));
    let plugin_svc = PluginService::new(db.clone(), plugins_root.clone())
        .with_skill_admin(Some(skill_admin.clone()))
        .with_mcp_admin(Some(mcp_admin.clone()))
        .with_bus(Some(bus));
    Env {
        db,
        skill_admin,
        mcp_admin,
        plugin_svc,
        _root: root,
        mat_root,
        plugins_root,
        tenant: org.tenant,
        team: org.team,
        owner: org.owner,
    }
}

impl Env {
    fn input(
        &self,
        name: &str,
        bytes: Vec<u8>,
        replace: bool,
        allow_stdio: bool,
    ) -> PluginArchiveInput {
        PluginArchiveInput {
            tenant_id: self.tenant,
            team_id: self.team,
            owner_user_id: self.owner,
            filename: Some(name.to_string()),
            bytes,
            replace,
            allow_stdio_mcp: allow_stdio,
        }
    }

    fn skill_index_has(&self, slug: &str) -> bool {
        let team_dir = self.mat_root.join(self.team.to_string());
        if !team_dir.is_dir() {
            return false;
        }
        let idx =
            adk_skill::load_skill_index_with_extras(&team_dir, std::slice::from_ref(&team_dir))
                .unwrap_or_else(|e| panic!("load index: {e}"));
        idx.find_by_name(slug).is_some()
    }

    async fn db_counts(&self) -> (usize, usize, usize) {
        use sea_orm::PaginatorTrait;
        let p = db_entities::plugins::Entity::find()
            .count(self.db.conn())
            .await
            .unwrap_or(0);
        let s = db_entities::skills::Entity::find()
            .count(self.db.conn())
            .await
            .unwrap_or(0);
        let m = db_entities::mcp_servers::Entity::find()
            .count(self.db.conn())
            .await
            .unwrap_or(0);
        (p as usize, s as usize, m as usize)
    }
}

fn must_err(r: util::AppResult<impl Sized>) -> util::AppError {
    match r {
        Ok(_) => panic!("期望返回错误但实际 Ok"),
        Err(e) => e,
    }
}

#[tokio::test]
async fn plugin_install_skills_mcps_runtime_toggle_and_hard_uninstall_clean() {
    let env = setup().await;
    let manifest_s = serde_json::json!({
        "name": "pack-one",
        "version": "2.1.0",
        "description": "含技能与MCP的插件包"
    })
    .to_string();
    let mcp_json = serde_json::json!({
        "mcpServers": {
            "pack-echo": { "command": "echo", "args": ["hello-plugin"], "env": { "FOO": "bar" } },
            "pack-http": { "url": "https://example.com/mcp" }
        }
    })
    .to_string();
    let skill_md = md("pack-skill", "指令：参考 references/ref.md");
    let bytes = make_zip(&[
        ("plugin.json", manifest_s.as_bytes()),
        ("skills/pack-skill/SKILL.md", skill_md.as_bytes()),
        ("skills/pack-skill/references/ref.md", b"PACK-REF-BODY-456"),
        ("skills/pack-skill/scripts/run.py", b"print('hi')"),
        ("mcp.json", mcp_json.as_bytes()),
    ]);
    let out = env
        .plugin_svc
        .install_archive(env.input("pack.zip", bytes, false, true))
        .await
        .unwrap_or_else(|e| panic!("插件安装应成功: {e:?}"));
    assert_eq!(out.skills.len(), 1);
    assert_eq!(out.mcps.len(), 2, "stdio + http 两个 MCP 全部登记");
    assert!(out.mcps.iter().any(|m| m.slug == "pack-echo"
        && m.transport == 1
        && m.command.as_deref() == Some("echo")));
    assert_eq!(out.version, "2.1.0");
    assert_eq!(out.format.db_value(), "agent-plugins");

    let pid = out.id;
    let dto = &out.skills[0];
    assert_eq!(dto.slug, "pack-skill");
    assert_eq!(dto.plugin_id.as_deref(), Some(pid.to_string().as_str()));
    let sid = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("uuid: {e}"));
    let uuid_dir = env
        .mat_root
        .join(env.team.to_string())
        .join(sid.to_string());
    assert!(uuid_dir.join("SKILL.md").is_file());
    assert!(uuid_dir.join("references/ref.md").is_file());
    assert!(uuid_dir.join("scripts/run.py").is_file());
    assert!(env.skill_index_has("pack-skill"), "SkillIndex 真含插件技能");

    // MCP 真实落 mcp_servers 表且经 McpAdminService 解密装载为内核配置
    let (cfgs, failed) = env
        .mcp_admin
        .load_enabled_configs(env.team)
        .await
        .unwrap_or_else(|e| panic!("load_enabled_configs: {e}"));
    assert!(failed.is_empty());
    assert_eq!(cfgs.len(), 2);
    assert!(
        cfgs.iter().any(|c| c.slug == "pack-echo"),
        "stdio MCP 配置应在装载结果里"
    );
    let resolved = env
        .mcp_admin
        .get_config(env.tenant, "pack-echo")
        .await
        .unwrap_or_else(|e| panic!("get_config 解密: {e}"));
    assert_eq!(resolved.command.as_deref(), Some("echo"));
    assert_eq!(resolved.args, vec!["hello-plugin".to_string()]);
    assert!(resolved.env.iter().any(|(k, v)| k == "FOO" && v == "bar"));

    // 停用 → 技能退出索引、MCP 卸载；启用 → 恢复（含资源文件）
    env.plugin_svc
        .set_enabled(env.tenant, env.team, pid, false)
        .await
        .unwrap_or_else(|e| panic!("停用插件: {e}"));
    assert!(
        !env.skill_index_has("pack-skill"),
        "停用插件后技能退出运行时索引"
    );
    assert!(!uuid_dir.exists(), "停用后 UUID 物化目录已移除");
    let (cfgs_off, _) = env
        .mcp_admin
        .load_enabled_configs(env.team)
        .await
        .unwrap_or_default();
    assert_eq!(cfgs_off.len(), 0, "停用插件后归属 MCP 全部不挂载");
    let list_off = env.skill_admin.list(env.team).await.unwrap_or_default();
    assert_eq!(list_off.len(), 1);
    assert!(!list_off[0].enabled);

    env.plugin_svc
        .set_enabled(env.tenant, env.team, pid, true)
        .await
        .unwrap_or_else(|e| panic!("启用插件: {e}"));
    assert!(
        env.skill_index_has("pack-skill"),
        "重新启用后技能回运行时索引"
    );
    assert!(uuid_dir.join("references/ref.md").is_file());
    let (cfgs_on, _) = env
        .mcp_admin
        .load_enabled_configs(env.team)
        .await
        .unwrap_or_default();
    assert_eq!(cfgs_on.len(), 2, "重新启用后归属 MCP 恢复挂载");

    // 手工同团队技能（验证卸载只按 plugin_id/UUID 精确删，不误删他行目录）
    let manual_id = env
        .skill_admin
        .create(
            env.tenant,
            env.team,
            env.owner,
            skill::SkillInput {
                slug: "manual-keep".into(),
                display_name: "手工技能".into(),
                content: md("manual-keep", "keep me"),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("手工技能创建: {e}"));
    let manual_dir = env
        .mat_root
        .join(env.team.to_string())
        .join(manual_id.to_string());

    // 卸载硬删级联：DB 与磁盘零孤儿
    env.plugin_svc
        .uninstall(env.team, pid)
        .await
        .unwrap_or_else(|e| panic!("卸载插件: {e}"));
    assert!(
        !env.plugins_root.join(pid.to_string()).exists(),
        "插件独占存储目录已删除"
    );
    assert!(!uuid_dir.exists(), "插件技能 UUID 物化目录已删除");
    assert!(
        !env.skill_admin.package_dir(env.team, sid).exists(),
        "插件技能包缓存目录已删除"
    );
    assert!(!env.skill_index_has("pack-skill"));
    assert_eq!(
        db_entities::plugins::Entity::find_by_id(pid)
            .one(env.db.conn())
            .await
            .unwrap_or(None),
        None
    );
    let left_skills = db_entities::skills::Entity::find()
        .all(env.db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(left_skills.len(), 1, "仅剩非插件手工技能");
    let left_mcps = db_entities::mcp_servers::Entity::find()
        .all(env.db.conn())
        .await
        .unwrap_or_default();
    assert!(left_mcps.is_empty(), "归属 MCP 行全部硬删零残留");
    assert!(
        manual_dir.join("SKILL.md").is_file(),
        "手工技能的目录绝不被误删"
    );
}

#[tokio::test]
async fn cross_plugin_same_slug_conflict_then_replace_and_exact_uninstall() {
    let env = setup().await;
    let pkg_a = make_zip(&[
        (
            "plugin.json",
            serde_json::json!({"name":"plug-a"}).to_string().as_bytes(),
        ),
        (
            "skills/shared-tool/SKILL.md",
            md("shared-tool", "A 版技能正文").as_bytes(),
        ),
        (
            "skills/a-only/SKILL.md",
            md("a-only", "A 独有技能").as_bytes(),
        ),
    ]);
    let out_a = env
        .plugin_svc
        .install_archive(env.input("a.zip", pkg_a, false, false))
        .await
        .unwrap_or_else(|e| panic!("装插件 A: {e:?}"));
    let a_only_id = Uuid::parse_str(
        &out_a
            .skills
            .iter()
            .find(|s| s.slug == "a-only")
            .map(|s| s.id.clone())
            .unwrap_or_default(),
    )
    .unwrap_or(Uuid::nil());
    let shared_id_before = Uuid::parse_str(
        &out_a
            .skills
            .iter()
            .find(|s| s.slug == "shared-tool")
            .map(|s| s.id.clone())
            .unwrap_or_default(),
    )
    .unwrap_or(Uuid::nil());

    // 插件 B 携带同名技能且 replace=false → 冲突整包拒装，A 原封不动
    let pkg_b = make_zip(&[
        (
            "plugin.json",
            serde_json::json!({"name":"plug-b"}).to_string().as_bytes(),
        ),
        (
            "skills/shared-tool/SKILL.md",
            md("shared-tool", "B 版技能正文").as_bytes(),
        ),
        (
            "skills/b-new/SKILL.md",
            md("b-new", "B 的新技能").as_bytes(),
        ),
    ]);
    let err = must_err(
        env.plugin_svc
            .install_archive(env.input("b.zip", pkg_b.clone(), false, false))
            .await,
    );
    assert!(matches!(err, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_CONFLICT));
    assert_eq!(env.db_counts().await, (1, 2, 0), "B 未插任何行，A 两行不动");
    assert!(!env.plugins_root.join("b.zip").exists());
    let b_plugins = db_entities::plugins::Entity::find()
        .all(env.db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(b_plugins.len(), 1);
    assert_eq!(b_plugins[0].id, out_a.id);
    // A 的物化内容未被污染，且 b-new 未安装
    let shared_mat_dir = env
        .mat_root
        .join(env.team.to_string())
        .join(shared_id_before.to_string());
    assert!(
        std::fs::read_to_string(shared_mat_dir.join("SKILL.md"))
            .unwrap_or_default()
            .contains("A 版技能正文")
    );
    assert!(!env.skill_index_has("b-new"));

    // replace=true 显式覆盖：同名行 id 不变并归属插件 B，UUID 目录内容切换为 B
    let out_b = env
        .plugin_svc
        .install_archive(env.input("b.zip", pkg_b, true, false))
        .await
        .unwrap_or_else(|e| panic!("B replace 安装: {e:?}"));
    let shared_now = out_b
        .skills
        .iter()
        .find(|s| s.slug == "shared-tool")
        .cloned()
        .unwrap_or_else(|| panic!("B 应含 shared-tool"));
    assert_eq!(
        shared_now.id,
        shared_id_before.to_string(),
        "replace 只覆盖同一行"
    );
    assert_eq!(
        shared_now.plugin_id.as_deref(),
        Some(out_b.id.to_string().as_str())
    );
    assert!(
        std::fs::read_to_string(shared_mat_dir.join("SKILL.md"))
            .unwrap_or_default()
            .contains("B 版技能正文")
    );

    // 卸载插件 A：只清 A 独有的 a-only UUID 目录（已被 B 接管的 shared-tool 保留）
    env.plugin_svc
        .uninstall(env.team, out_a.id)
        .await
        .unwrap_or_else(|e| panic!("卸载 A: {e}"));
    assert!(
        !env.mat_root
            .join(env.team.to_string())
            .join(a_only_id.to_string())
            .exists(),
        "A 独有技能目录已精确删除"
    );
    assert!(
        shared_mat_dir.join("SKILL.md").exists(),
        "已归 B 的同名技能不被 A 卸载误删"
    );
}

#[tokio::test]
async fn root_skill_md_plugin_and_wrapper_and_targz_support() {
    let env = setup().await;
    // GitHub 风格单层目录包裹的根级 SKILL.md（无 plugin.json）——tar.gz 包
    let tgz = make_tar_gz(&[
        (
            "repo-main/SKILL.md",
            md("root-only-skill", "根技能内容").as_bytes(),
        ),
        ("repo-main/references/data.md", b"ROOT-REF"),
    ]);
    let out = env
        .plugin_svc
        .install_archive(env.input("root-skill.tar.gz", tgz, false, false))
        .await
        .unwrap_or_else(|e| panic!("根技能 tar.gz 插件安装: {e:?}"));
    assert_eq!(out.format.db_value(), "skill");
    assert_eq!(out.name, "root-only-skill");
    assert_eq!(out.skills.len(), 1);
    assert_eq!(out.skills[0].slug, "root-only-skill");
    assert!(env.skill_index_has("root-only-skill"));

    // .claude-plugin/plugin.json 发现
    let zip2 = make_zip(&[(
        "my-claude-pkg/.claude-plugin/plugin.json",
        serde_json::json!({"name":"claude-plug","version":"0.3.0"})
            .to_string()
            .as_bytes(),
    )]);
    let out2 = env
        .plugin_svc
        .install_archive(env.input("c.zip", zip2, false, false))
        .await
        .unwrap_or_else(|e| panic!("claude manifest 插件安装: {e:?}"));
    assert_eq!(out2.format.db_value(), "claude");
    assert_eq!(out2.version, "0.3.0");
}

#[tokio::test]
async fn stdio_permission_and_bad_mcp_and_missing_skill_atomic_rollback() {
    let env = setup().await;

    // ① 含外部命令型 MCP 但无 mcp:manage 权限（allow_stdio_mcp=false）→ 整包拒绝零残留
    let mcp_s = serde_json::json!({
        "mcpServers": { "exec-tool": { "command": "python", "args": ["server.py"] } }
    })
    .to_string();
    let p1 = make_zip(&[
        (
            "plugin.json",
            serde_json::json!({"name":"need-perm"})
                .to_string()
                .as_bytes(),
        ),
        ("skills/s1/SKILL.md", md("perm-skill", "技能").as_bytes()),
        ("mcp.json", mcp_s.as_bytes()),
    ]);
    let err = must_err(
        env.plugin_svc
            .install_archive(env.input("p1.zip", p1, false, false))
            .await,
    );
    assert!(matches!(err, AppError::Org(c, m) if c == 3001 && m.contains("mcp:manage")));
    assert_eq!(
        env.db_counts().await,
        (0, 0, 0),
        "权限不足整包未落任何 DB 行"
    );
    assert!(
        std::fs::read_dir(&env.plugins_root)
            .map(|r| r.count())
            .unwrap_or(0)
            == 0,
        "plugins 根下连暂存残留都清零"
    );

    // ② mcp.json 格式不兼容（sse）但技能合法 → 整包原子拒绝
    let bad_mcp = serde_json::json!({
        "mcpServers": { "bad-sse": { "type": "sse", "url": "https://x.example/sse" } }
    })
    .to_string();
    let p2 = make_zip(&[
        (
            "plugin.json",
            serde_json::json!({"name":"bad-mcp"}).to_string().as_bytes(),
        ),
        ("skills/s1/SKILL.md", md("bad-mcp-skill", "技能").as_bytes()),
        ("mcp.json", bad_mcp.as_bytes()),
    ]);
    let err2 = must_err(
        env.plugin_svc
            .install_archive(env.input("p2.zip", p2, false, true))
            .await,
    );
    assert!(matches!(err2, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_INVALID));
    assert_eq!(
        env.db_counts().await,
        (0, 0, 0),
        "MCP 不兼容整包回滚不装技能"
    );

    // ③ 包内第二个技能与团队已有技能冲突（非 replace）→ 预检阶段整包拒，第一个技能也不落
    env.skill_admin
        .create(
            env.tenant,
            env.team,
            env.owner,
            skill::SkillInput {
                slug: "existing-slug".into(),
                display_name: "已有".into(),
                content: md("existing-slug", "原有内容不可动"),
                enabled: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("预置已有技能: {e}"));
    let p3 = make_zip(&[
        (
            "plugin.json",
            serde_json::json!({"name":"partial-risk"})
                .to_string()
                .as_bytes(),
        ),
        (
            "skills/a/SKILL.md",
            md("would-be-first", "会先被遍历的技能").as_bytes(),
        ),
        (
            "skills/b/SKILL.md",
            md("existing-slug", "冲突同名技能").as_bytes(),
        ),
    ]);
    let err3 = must_err(
        env.plugin_svc
            .install_archive(env.input("p3.zip", p3, false, false))
            .await,
    );
    assert!(matches!(err3, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_CONFLICT));
    assert_eq!(
        env.db_counts().await,
        (0, 1, 0),
        "只有预置那 1 行，新包技能零落库"
    );
    assert!(!env.skill_index_has("would-be-first"));

    // ④ 缺 manifest 也缺 SKILL.md 的空壳包拒绝
    let p4 = make_zip(&[("readme.txt", b"nothing")]);
    assert!(
        env.plugin_svc
            .install_archive(env.input("empty.zip", p4, false, true))
            .await
            .is_err()
    );
    assert_eq!(env.db_counts().await, (0, 1, 0));
}
