//! 技能压缩包上传安装集成测试（zip / tar.gz 真实解包 → 校验 → UUID 目录物化 →
//! SkillToolset load_skill / load_skill_resource 真读资源 + 全部安全/冲突边界）。
//! 断言纪律：禁 unwrap()/expect()，用 unwrap_or_else(panic!) 或 matches!。
use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use adk_core::{CallbackContext, Content, EventActions, ReadonlyContext, State, Tool, ToolContext};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use skill::{
    PlatformToolRegistry, SkillAdminService, SkillArchiveInstall, SkillSection, build_skill_toolset,
};
use util::{AppError, ErrorCode};
use uuid::Uuid;

const FAKE_AGENT: &str = "fake-agent";

struct MockTool;
#[async_trait::async_trait]
impl Tool for MockTool {
    fn name(&self) -> &str {
        "alpha"
    }
    fn description(&self) -> &str {
        "mock"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn ToolContext>,
        _args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        Ok(serde_json::Value::Null)
    }
}

#[derive(Default)]
struct FakeState {
    values: HashMap<String, serde_json::Value>,
}
impl State for FakeState {
    fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.values.get(key).cloned()
    }
    fn set(&mut self, key: String, value: serde_json::Value) {
        self.values.insert(key, value);
    }
    fn all(&self) -> HashMap<String, serde_json::Value> {
        self.values.clone()
    }
}

struct FakeCtx {
    state: FakeState,
    actions: Mutex<EventActions>,
    user_content: Content,
}
impl FakeCtx {
    fn new() -> Self {
        Self {
            state: FakeState::default(),
            actions: Mutex::new(EventActions::default()),
            user_content: Content::new("user").with_text("t"),
        }
    }
    fn with_state(key: String, value: serde_json::Value) -> Self {
        let mut s = FakeState::default();
        s.set(key, value);
        Self {
            state: s,
            actions: Mutex::new(EventActions::default()),
            user_content: Content::new("user").with_text("t"),
        }
    }
    fn delta(&self) -> HashMap<String, serde_json::Value> {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .state_delta
            .clone()
    }
}
#[async_trait::async_trait]
impl ReadonlyContext for FakeCtx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        FAKE_AGENT
    }
    fn user_id(&self) -> &str {
        "user"
    }
    fn app_name(&self) -> &str {
        "app"
    }
    fn session_id(&self) -> &str {
        "session"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.user_content
    }
    fn state(&self) -> Option<&dyn State> {
        Some(&self.state)
    }
}
#[async_trait::async_trait]
impl CallbackContext for FakeCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}
#[async_trait::async_trait]
impl ToolContext for FakeCtx {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
    fn set_actions(&self, a: EventActions) {
        *self.actions.lock().unwrap_or_else(|p| p.into_inner()) = a;
    }
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(Vec::new())
    }
}

fn snapshot_registry() -> Arc<PlatformToolRegistry> {
    let mut m: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    m.insert("alpha".into(), Arc::new(MockTool));
    Arc::new(PlatformToolRegistry::new(m))
}

fn md(name: &str, desc: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {desc}\n---\n\n{body}\n")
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

async fn setup(
    cfg: SkillSection,
) -> (
    SkillAdminService,
    db_core::Database,
    tempfile::TempDir,
    Uuid,
    Uuid,
    Uuid,
) {
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let file = root.path().join("skill-arch.db");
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
    let svc = SkillAdminService::new(db.clone(), cfg, root.path().join("materialize"), None);
    (svc, db, root, org.tenant, org.team, org.owner)
}

fn archive_input(
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
    filename: &str,
    bytes: Vec<u8>,
    replace: bool,
) -> SkillArchiveInstall {
    SkillArchiveInstall {
        tenant_id: tenant,
        team_id: team,
        owner_user_id: owner,
        filename: Some(filename.to_string()),
        bytes,
        display_name: None,
        replace,
    }
}

/// 经 SkillToolset 真调 load_skill 再 load_skill_resource，验证运行时确实读到包内资源。
async fn read_skill_resource_via_runtime(
    root: &Path,
    team: Uuid,
    cfg: &SkillSection,
    slug: &str,
    resource: &str,
) -> String {
    let ts = build_skill_toolset(root, team, snapshot_registry(), cfg)
        .await
        .unwrap_or_else(|e| panic!("build_skill_toolset: {e}"))
        .unwrap_or_else(|| panic!("非空团队应返回 Some(SkillToolset)"));
    let ctx1 = Arc::new(FakeCtx::new());
    let tools1 = ts
        .tools(ctx1.clone())
        .await
        .unwrap_or_else(|e| panic!("tools: {e}"));
    let load = tools1
        .iter()
        .find(|t| t.name() == "load_skill")
        .cloned()
        .unwrap_or_else(|| panic!("load_skill 应在工具面"));
    load.execute(ctx1.clone(), serde_json::json!({ "skill_name": slug }))
        .await
        .unwrap_or_else(|e| panic!("load_skill 执行失败: {e}"));
    let key = adk_skill::SkillToolset::activation_state_key(FAKE_AGENT);
    let act = ctx1
        .delta()
        .get(&key)
        .cloned()
        .unwrap_or_else(|| panic!("state_delta 应含激活键"));
    let ctx2 = Arc::new(FakeCtx::with_state(key, act));
    let tools2 = ts
        .tools(ctx2.clone())
        .await
        .unwrap_or_else(|e| panic!("tools2: {e}"));
    let lsr = tools2
        .iter()
        .find(|t| t.name() == "load_skill_resource")
        .cloned()
        .unwrap_or_else(|| panic!("load_skill_resource 应在工具面"));
    let res = lsr
        .execute(
            ctx2,
            serde_json::json!({ "skill_name": slug, "file_path": resource }),
        )
        .await
        .unwrap_or_else(|e| panic!("load_skill_resource 失败: {e}"));
    res["content"]
        .as_str()
        .unwrap_or_else(|| panic!("load_skill_resource 回包应含 content 字符串：{res}"))
        .to_string()
}

fn must_err(r: util::AppResult<impl Sized>) -> util::AppError {
    match r {
        Ok(_) => panic!("期望返回错误但实际 Ok"),
        Err(e) => e,
    }
}

#[tokio::test]
async fn zip_and_tar_gz_install_materialize_dir_and_runtime_reads_resources() {
    for is_zip in [true, false] {
        let (svc, db, root, tenant, team, owner) = setup(SkillSection::default()).await;
        let slug = if is_zip {
            "pdf-zip-skill"
        } else {
            "pdf-tgz-skill"
        };
        let body = md(
            slug,
            "处理 PDF 文档",
            "主指令正文：按 references/guide.md 操作。",
        );
        let bytes = if is_zip {
            make_zip(&[
                ("wrap-pkg/SKILL.md", body.as_bytes()),
                ("wrap-pkg/references/guide.md", b"REFERENCE-CONTENT-123"),
                ("wrap-pkg/scripts/run.sh", b"echo run-ok"),
                ("wrap-pkg/assets/tpl.json", b"{\"tpl\":true}"),
            ])
        } else {
            make_tar_gz(&[
                ("SKILL.md", body.as_bytes()),
                ("references/guide.md", b"REFERENCE-CONTENT-123"),
                ("scripts/run.sh", b"echo run-ok"),
                ("assets/tpl.json", b"{\"tpl\":true}"),
            ])
        };
        let dto = svc
            .install_archive(archive_input(
                tenant,
                team,
                owner,
                if is_zip { "s.zip" } else { "s.tar.gz" },
                bytes,
                false,
            ))
            .await
            .unwrap_or_else(|e| panic!("安装应成功: {e:?}"));
        assert_eq!(dto.slug, slug);
        assert_eq!(dto.description, "处理 PDF 文档");
        assert_eq!(dto.team_id, team.to_string());
        assert_eq!(dto.plugin_id, None);
        let sid = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("uuid: {e}"));
        let uuid_dir = root
            .path()
            .join("materialize")
            .join(team.to_string())
            .join(sid.to_string());
        assert!(
            uuid_dir.join("SKILL.md").is_file(),
            "UUID 目录 SKILL.md 落盘"
        );
        assert!(uuid_dir.join("scripts/run.sh").is_file(), "脚本资源落盘");
        assert!(uuid_dir.join("assets/tpl.json").is_file(), "资产资源落盘");

        // 行落 DB 且 content 为主文件全文
        let got = svc
            .get_content(tenant, sid)
            .await
            .unwrap_or_else(|e| panic!("get_content: {e}"));
        assert_eq!(got, body);

        // 运行时 SkillToolset 真加载并读资源（references 文本 + assets 文本）
        let r1 = read_skill_resource_via_runtime(
            &root.path().join("materialize"),
            team,
            &SkillSection::default(),
            slug,
            "references/guide.md",
        )
        .await;
        assert_eq!(r1, "REFERENCE-CONTENT-123");
        let r2 = read_skill_resource_via_runtime(
            &root.path().join("materialize"),
            team,
            &SkillSection::default(),
            slug,
            "scripts/run.sh",
        )
        .await;
        assert_eq!(r2, "echo run-ok");

        // 禁用→重新启用后资源文件仍完整（包缓存恢复）
        svc.set_enabled(tenant, sid, false)
            .await
            .unwrap_or_else(|e| panic!("disable: {e}"));
        assert!(
            !uuid_dir.join("SKILL.md").exists(),
            "禁用后 UUID 目录已撤下"
        );
        svc.set_enabled(tenant, sid, true)
            .await
            .unwrap_or_else(|e| panic!("enable: {e}"));
        assert!(
            uuid_dir.join("references/guide.md").exists(),
            "重启/重启用资源从包缓存完整恢复"
        );
        let rows = db_entities::skills::Entity::find()
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("rows: {e}"));
        assert_eq!(rows.len(), 1);
    }
}

#[tokio::test]
async fn missing_skill_md_and_format_spoof_and_zipslip_and_abs_rejected() {
    let (svc, _db, root, tenant, team, owner) = setup(SkillSection::default()).await;
    let mat = root.path().join("materialize");
    // 缺 SKILL.md
    let z = make_zip(&[("README.md", b"no skill here")]);
    let err = must_err(
        svc.install_archive(archive_input(tenant, team, owner, "a.zip", z, false))
            .await,
    );
    assert!(
        matches!(err, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_INVALID),
        "缺 SKILL.md 报 ARCHIVE_INVALID"
    );

    // Zip Slip ../evil.txt
    let z2 = make_zip(&[
        ("SKILL.md", md("ok-one", "d", "b").as_bytes()),
        ("../evil.txt", b"pwn"),
    ]);
    let err2 = must_err(
        svc.install_archive(archive_input(tenant, team, owner, "evil.zip", z2, false))
            .await,
    );
    assert!(matches!(err2, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_UNSAFE));
    assert!(
        !root.path().join("evil.txt").exists(),
        "暂存上级绝不落 evil.txt"
    );
    assert!(!mat.join(team.to_string()).join("evil.txt").exists());

    // 绝对路径条目
    let z3 = make_zip(&[
        ("SKILL.md", md("ok-two", "d", "b").as_bytes()),
        ("/abs_evil_xyz.txt", b"pwn"),
    ]);
    let err3 = must_err(
        svc.install_archive(archive_input(tenant, team, owner, "abs.zip", z3, false))
            .await,
    );
    assert!(matches!(err3, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_UNSAFE));

    // 格式伪装：裸文本改名 .zip 拒绝
    let err4 = must_err(
        svc.install_archive(archive_input(
            tenant,
            team,
            owner,
            "fake.zip",
            b"not a zip".to_vec(),
            false,
        ))
        .await,
    );
    assert!(matches!(err4, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_UNSAFE));
    // .tar.xz 明确拒绝
    let err5 = must_err(
        svc.install_archive(archive_input(
            tenant,
            team,
            owner,
            "a.tar.xz",
            b"\xfd7zXZ\0xxx".to_vec(),
            false,
        ))
        .await,
    );
    assert!(matches!(err5, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_UNSAFE));

    assert_eq!(
        svc.list(team).await.unwrap_or_default().len(),
        0,
        "全部拒绝后 DB 零行污染"
    );
}

#[tokio::test]
async fn size_limits_and_frontmatter_invalid_rejected() {
    let cfg = SkillSection {
        max_archive_bytes: 1024 * 1024, // 1 MiB 包上限（允许范围内最小 1 MiB）
        max_unpacked_bytes: 2048,       // 解压预算压到 2 KiB 验证炸弹拦截
        ..SkillSection::default()
    };
    let (svc, _db, _root, tenant, team, owner) = setup(cfg).await;

    // 压缩包本身超 max_archive_bytes
    let big_bytes = vec![0u8; 2 * 1024 * 1024];
    let err = must_err(
        svc.install_archive(archive_input(
            tenant, team, owner, "big.zip", big_bytes, false,
        ))
        .await,
    );
    assert!(matches!(err, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_TOO_LARGE));

    // 压缩包小但解压后炸弹超 max_unpacked_bytes
    let bomb_payload = vec![b'x'; 8192];
    let z = make_zip(&[
        ("SKILL.md", md("bomb-skill", "d", "b").as_bytes()),
        ("references/big.txt", &bomb_payload),
    ]);
    let err2 = must_err(
        svc.install_archive(archive_input(tenant, team, owner, "bomb.zip", z, false))
            .await,
    );
    assert!(matches!(err2, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_TOO_LARGE));

    // 非法 frontmatter（缺 description）
    let bad_md = "---\nname: bad-frontmatter\n---\nbody\n";
    let z3 = make_zip(&[("SKILL.md", bad_md.as_bytes())]);
    assert!(
        svc.install_archive(archive_input(tenant, team, owner, "bad.zip", z3, false))
            .await
            .is_err()
    );
    assert_eq!(svc.list(team).await.unwrap_or_default().len(), 0);
}

#[tokio::test]
async fn conflict_and_replace_same_row_and_cross_team_isolation() {
    let (svc, db, root, tenant, team, owner) = setup(SkillSection::default()).await;
    let mat = root.path().join("materialize");
    let v1 = md("same-skill", "第一版", "v1 body");
    let dto1 = svc
        .install_archive(archive_input(
            tenant,
            team,
            owner,
            "s1.zip",
            make_zip(&[
                ("SKILL.md", v1.as_bytes()),
                ("references/old.txt", b"OLD-RESIDUE"),
            ]),
            false,
        ))
        .await
        .unwrap_or_else(|e| panic!("v1 install: {e}"));
    let uuid1 = Uuid::parse_str(&dto1.id).unwrap_or_else(|e| panic!("uuid: {e}"));
    let dir1 = mat.join(team.to_string()).join(uuid1.to_string());
    assert!(dir1.join("references/old.txt").is_file());

    // 同团队同名非 replace → ARCHIVE_CONFLICT
    let v2 = md("same-skill", "第二版", "v2 body");
    let err = must_err(
        svc.install_archive(archive_input(
            tenant,
            team,
            owner,
            "s2.zip",
            make_zip(&[("SKILL.md", v2.as_bytes())]),
            false,
        ))
        .await,
    );
    assert!(matches!(err, AppError::Org(c, _) if c == ErrorCode::ARCHIVE_CONFLICT));
    assert_eq!(
        svc.list(team).await.unwrap_or_default().len(),
        1,
        "冲突后仍只一行"
    );

    // replace=true → 同行 id 不变、DB 正文更新、UUID 目录整目录原子换入（旧文件零残留）
    let dto2 = svc
        .install_archive(archive_input(
            tenant,
            team,
            owner,
            "s2.zip",
            make_zip(&[
                ("SKILL.md", v2.as_bytes()),
                ("references/new.txt", b"NEW-RES"),
            ]),
            true,
        ))
        .await
        .unwrap_or_else(|e| panic!("replace install: {e}"));
    assert_eq!(dto2.id, dto1.id, "replace 必须更新同一行 id，不另插新行");
    assert_eq!(dto2.description, "第二版");
    assert!(dir1.join("references/new.txt").is_file());
    assert!(
        !dir1.join("references/old.txt").exists(),
        "整目录替换旧资源文件已清掉"
    );
    assert_eq!(svc.list(team).await.unwrap_or_default().len(), 1);

    // 跨团队同名允许，两个 UUID 目录互不干扰
    let team2 = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team2),
        tenant_id: Set(tenant),
        name: Set("第二团队".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("建第二团队: {e}"));
    let dto_other_team = svc
        .install_archive(archive_input(
            tenant,
            team2,
            owner,
            "s.zip",
            make_zip(&[(
                "SKILL.md",
                md("same-skill", "另一团队版", "other team body").as_bytes(),
            )]),
            false,
        ))
        .await
        .unwrap_or_else(|e| panic!("跨团队同名安装: {e}"));
    assert_ne!(dto_other_team.id, dto1.id, "跨团队同名各是各的行");
    let dir_team2 = mat.join(team2.to_string()).join(
        Uuid::parse_str(&dto_other_team.id)
            .unwrap_or(Uuid::nil())
            .to_string(),
    );
    assert!(dir_team2.join("SKILL.md").is_file());
    // 删 team2 行只删它自己的 UUID 目录，team1 的原封不动
    let other_uuid = Uuid::parse_str(&dto_other_team.id).unwrap_or(Uuid::nil());
    svc.delete(tenant, other_uuid)
        .await
        .unwrap_or_else(|e| panic!("删 team2 skill: {e}"));
    assert!(!dir_team2.exists());
    assert!(
        dir1.join("references/new.txt").is_file(),
        "删他团队同名绝不误删本团队 UUID 目录"
    );
}

/// 私用真机 E2E 探针（`#[ignore]` 默认不跑，由 E2E 脚本在私用 server 上传/启停后
/// 用环境变量指向真机物化根触发）：验证生产同款 `build_skill_toolset` 与
/// `SkillToolset.tools(ctx)`/`load_skill`/`load_skill_resource` 在真机落盘树上读到技能与资源。
#[tokio::test]
#[ignore = "由私用 E2E 脚本显式触发（需 E2E_SKILL_MAT_ROOT 等环境变量）"]
async fn live_server_materialize_tree_skilltoolset_probe() {
    let mat_root = std::env::var("E2E_SKILL_MAT_ROOT").unwrap_or_default();
    let team_id: Uuid = std::env::var("E2E_SKILL_TEAM_ID")
        .unwrap_or_default()
        .parse()
        .unwrap_or_else(|e| panic!("team uuid: {e}"));
    let slug = std::env::var("E2E_EXPECT_SLUG").unwrap_or_default();
    let expect_present = std::env::var("E2E_EXPECT_PRESENT").unwrap_or_default() == "1";
    let expect_res = std::env::var("E2E_EXPECT_RESOURCE_CONTENT").unwrap_or_default();
    let root_path = std::path::Path::new(&mat_root);
    let cfg = SkillSection::default();
    let ts = build_skill_toolset(root_path, team_id, snapshot_registry(), &cfg)
        .await
        .unwrap_or_else(|e| panic!("live build_skill_toolset: {e}"));
    if !expect_present {
        let team_dir = root_path.join(team_id.to_string());
        if team_dir.is_dir() {
            let idx =
                adk_skill::load_skill_index_with_extras(&team_dir, std::slice::from_ref(&team_dir))
                    .unwrap_or_else(|e| panic!("live index: {e}"));
            assert!(
                idx.find_by_name(&slug).is_none(),
                "停用/卸载后真机 SkillIndex 不应再含 {slug}"
            );
        }
        // 若仍有其他启用技能导致 toolset 非空，验证 tools(ctx) 加载 list_skills 正常且不报错
        if let Some(ts_other) = ts {
            let ctx = Arc::new(FakeCtx::new());
            let _ = ts_other
                .tools(ctx)
                .await
                .unwrap_or_else(|e| panic!("tools: {e}"));
        }
        return;
    }
    assert!(ts.is_some(), "真机物化根应非空可组装 SkillToolset");
    let body =
        read_skill_resource_via_runtime(root_path, team_id, &cfg, &slug, "references/probe.txt")
            .await;
    assert_eq!(
        body, expect_res,
        "load_skill_resource 读到的内容应与包内文件一致"
    );
}
