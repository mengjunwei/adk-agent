#![cfg(feature = "artifact")]

//! adk_artifact::ArtifactService 适配桥一致性测试（item 150）：
//! 同一操作序列跑「框架 InMemoryArtifactService 参照实现」与「适配器（我方对象
//! 存储 + attachments 行；SQLite 临时文件 + local 对象存储，全程离线）」，断言
//! 可观测结果（版本号 / 列表 / 错误类别与码）一致；另设适配面专测（越权隔离 /
//! 超限 / 非内容 Part / 并发版本 / 主体导出擦除 / 序号压缩取舍）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use std::sync::Arc;

use adk_artifact::{
    ArtifactService as AdkArtifacts, DeleteRequest, InMemoryArtifactService, ListRequest,
    LoadRequest, SaveRequest, USER_SCOPE_SESSION_ID, VersionsRequest,
};
use adk_core::{ErrorCategory, Part};
use attachments::artifact::ArtifactService;
use attachments::artifact::adk_adapter::AdkArtifactAdapter;
use sea_orm::ActiveModelTrait;
use uuid::Uuid;

/// 夹具：临时 SQLite + 迁移 + 组织种子 + local 对象存储 + 一个真实会话行（FK 链）。
/// 返回（适配器 trait 对象、出站域服务句柄、db、tenant、owner、team、session）。
async fn setup() -> (
    Arc<dyn AdkArtifacts>,
    Arc<ArtifactService>,
    db_core::Database,
    Uuid,
    Uuid,
    Uuid,
    Uuid,
) {
    let file = std::env::temp_dir().join(format!("adk-adk-adapter-{}.db", Uuid::now_v7().simple()));
    // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠（artifact_test 同款口径）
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
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("存储初始化失败: {e}"));
    let inner = Arc::new(ArtifactService::new(storage, db.clone()));
    let adk: Arc<dyn AdkArtifacts> = Arc::new(AdkArtifactAdapter::new(inner.clone(), db.clone()));
    let session = seed_session(&db, tenant, owner, team).await;
    (adk, inner, db, tenant, owner, team, session)
}

/// 会话行夹具（projects/llm_providers/sessions FK 父链——artifact_test 同款）。
/// `tag` 进项目名——projects UNIQUE(team_id, name)，同库二次播种须异名。
async fn seed_session(db: &db_core::Database, tenant: Uuid, owner: Uuid, team: Uuid) -> Uuid {
    seed_session_tagged(db, tenant, owner, team, "main").await
}

async fn seed_session_tagged(
    db: &db_core::Database,
    tenant: Uuid,
    owner: Uuid,
    team: Uuid,
    tag: &str,
) -> Uuid {
    let project_id = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::projects::ActiveModel {
        id: sea_orm::Set(project_id),
        tenant_id: sea_orm::Set(tenant),
        team_id: sea_orm::Set(team),
        name: sea_orm::Set(format!("适配器夹具项目-{tag}")),
        description: sea_orm::Set(None),
        created_by: sea_orm::Set(owner),
        created_at: sea_orm::Set(now),
        updated_at: sea_orm::Set(now),
        workspace: sea_orm::Set(None), // 工作区 provision 元数据（item229 P1）
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 projects 行失败: {e}"));
    let provider_id = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: sea_orm::Set(provider_id),
        tenant_id: sea_orm::Set(tenant),
        team_id: sea_orm::Set(team),
        name: sea_orm::Set("adk-adapter-provider".into()),
        protocol: sea_orm::Set(1),
        base_url: sea_orm::Set("https://example.invalid/v1".into()),
        api_key_enc: sea_orm::Set(None),
        key_suffix: sea_orm::Set(None),
        enabled: sea_orm::Set(true),
        owner_user_id: sea_orm::Set(owner),
        visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 llm_providers 行失败: {e}"));
    let session_id = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: sea_orm::Set(session_id),
        tenant_id: sea_orm::Set(tenant),
        owner_user_id: sea_orm::Set(owner),
        team_id: sea_orm::Set(team),
        visibility: sea_orm::Set(2),
        project_id: sea_orm::Set(project_id),
        provider_id: sea_orm::Set(provider_id),
        title: sea_orm::Set(Some("适配器夹具会话".into())),
        model_id: sea_orm::Set(None),
        settings: sea_orm::Set(None),
        source: sea_orm::Set(1),
        fork_session_id: sea_orm::Set(None),
        fork_ordinal: sea_orm::Set(None),
        last_active_at: sea_orm::Set(chrono::Utc::now()),
        created_at: sea_orm::Set(chrono::Utc::now()),
        updated_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 sessions 失败: {e}"));
    session_id
}

// ---------------------------------------------------------------------------
// 框架请求构造辅助（app/user/session 均以 UUID 字符串寻址——适配层 UUID 形约束，
// 参照实现按不透明串处理，两侧语义对齐）
// ---------------------------------------------------------------------------

fn fs_req(
    app: &str,
    user: &str,
    session: &str,
    name: &str,
    part: Part,
    version: Option<i64>,
) -> SaveRequest {
    SaveRequest {
        app_name: app.into(),
        user_id: user.into(),
        session_id: session.into(),
        file_name: name.into(),
        part,
        version,
    }
}

fn fl_req(app: &str, user: &str, session: &str, name: &str, version: Option<i64>) -> LoadRequest {
    LoadRequest {
        app_name: app.into(),
        user_id: user.into(),
        session_id: session.into(),
        file_name: name.into(),
        version,
    }
}

fn fv_req(app: &str, user: &str, session: &str, name: &str) -> VersionsRequest {
    VersionsRequest {
        app_name: app.into(),
        user_id: user.into(),
        session_id: session.into(),
        file_name: name.into(),
    }
}

fn fd_req(app: &str, user: &str, session: &str, name: &str, version: Option<i64>) -> DeleteRequest {
    DeleteRequest {
        app_name: app.into(),
        user_id: user.into(),
        session_id: session.into(),
        file_name: name.into(),
        version,
    }
}

fn fls_req(app: &str, user: &str, session: &str) -> ListRequest {
    ListRequest {
        app_name: app.into(),
        user_id: user.into(),
        session_id: session.into(),
    }
}

fn text(s: &str) -> Part {
    Part::Text { text: s.into() }
}

fn inline(bytes: Vec<u8>) -> Part {
    Part::InlineData {
        mime_type: "application/octet-stream".into(),
        data: bytes,
        uri: None,
        annotations: None,
    }
}

/// 适配器载入响应 → 内联字节（变体不保留——重建恒 InlineData，见模块文档）。
fn inline_bytes_of(part: Part) -> (String, Vec<u8>) {
    match part {
        Part::InlineData {
            mime_type, data, ..
        } => (mime_type, data),
        other => panic!("适配器载入应为 InlineData 重建，实际 {other:?}"),
    }
}

/// 框架 not_found 断言（is_not_found 对全部后端成立）。
fn assert_not_found_load(r: adk_core::Result<adk_artifact::LoadResponse>, what: &str) {
    match r {
        Ok(_) => panic!("{what} 应 NotFound"),
        Err(e) => assert!(e.is_not_found(), "{what} 应 not_found: {e}"),
    }
}

// ---------------------------------------------------------------------------
// 一致性主测：save→load 往返 / 版本 Conflict / versions 序
// ---------------------------------------------------------------------------

#[tokio::test]
async fn save_load_roundtrip_versions_and_conflict_match_inmemory() {
    let (adk, _inner, _db, tenant, owner, _team, session) = setup().await;
    let mem = InMemoryArtifactService::new();
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());

    // v1: Text / v2: InlineData——版本号逐侧一致（框架 append 语义从 1 起）
    let v1a = adk
        .save(fs_req(&t, &u, &s, "report.txt", text("v1"), None))
        .await
        .unwrap_or_else(|e| panic!("适配器 v1 保存失败: {e}"));
    let v1m = mem
        .save(fs_req(&t, &u, &s, "report.txt", text("v1"), None))
        .await
        .unwrap_or_else(|e| panic!("参照 v1 保存失败: {e}"));
    assert_eq!(v1a.version, 1);
    assert_eq!(v1m.version, 1);

    let png = b"\x89PNG\r\n\x1a\nadapter-fake-image".to_vec();
    let v2a = adk
        .save(fs_req(&t, &u, &s, "report.txt", inline(png.clone()), None))
        .await
        .unwrap_or_else(|e| panic!("适配器 v2 保存失败: {e}"));
    let v2m = mem
        .save(fs_req(&t, &u, &s, "report.txt", inline(png.clone()), None))
        .await
        .unwrap_or_else(|e| panic!("参照 v2 保存失败: {e}"));
    assert_eq!(v2a.version, 2);
    assert_eq!(v2m.version, 2);

    // 显式已存在版本 → Conflict（类别与码与框架一致；版本不可变）
    let ca = adk
        .save(fs_req(&t, &u, &s, "report.txt", text("overwrite"), Some(1)))
        .await;
    let cm = mem
        .save(fs_req(&t, &u, &s, "report.txt", text("overwrite"), Some(1)))
        .await;
    match ca {
        Ok(_) => panic!("适配器显式重写 v1 应 Conflict"),
        Err(e) => {
            assert!(e.is_conflict(), "应 Conflict: {e}");
            assert_eq!(e.code, "artifact.version_exists", "码与框架一致: {e}");
            assert_eq!(e.category, ErrorCategory::Conflict);
        }
    }
    match cm {
        Ok(_) => panic!("参照显式重写 v1 应 Conflict"),
        Err(e) => assert!(e.is_conflict(), "参照应 Conflict: {e}"),
    }

    // versions：降序（新→旧，两个参考实现的行为口径）
    let va = adk
        .versions(fv_req(&t, &u, &s, "report.txt"))
        .await
        .unwrap_or_else(|e| panic!("适配器 versions 失败: {e}"));
    let vm = mem
        .versions(fv_req(&t, &u, &s, "report.txt"))
        .await
        .unwrap_or_else(|e| panic!("参照 versions 失败: {e}"));
    assert_eq!(va.versions, vec![2, 1]);
    assert_eq!(vm.versions, vec![2, 1]);

    // load latest：适配器重建 InlineData{sniff mime, 字节保真}；参照回原 Part
    let la = adk
        .load(fl_req(&t, &u, &s, "report.txt", None))
        .await
        .unwrap_or_else(|e| panic!("适配器载 latest 失败: {e}"));
    let (mime, bytes) = inline_bytes_of(la.part);
    assert_eq!(
        mime, "image/png",
        "mime 我方 sniff 口径（magic bytes 嗅探）"
    );
    assert_eq!(bytes, png, "v2 字节往返保真");
    let lm = mem
        .load(fl_req(&t, &u, &s, "report.txt", None))
        .await
        .unwrap_or_else(|e| panic!("参照载 latest 失败: {e}"));
    assert_eq!(lm.part, inline(png.clone()), "参照 latest = v2 原样");

    // load v1：内容字节一致（适配器变体不保留；参照回原 Text）
    let l1a = adk
        .load(fl_req(&t, &u, &s, "report.txt", Some(1)))
        .await
        .unwrap_or_else(|e| panic!("适配器载 v1 失败: {e}"));
    let (_, bytes1) = inline_bytes_of(l1a.part);
    assert_eq!(bytes1, b"v1");
    let l1m = mem
        .load(fl_req(&t, &u, &s, "report.txt", Some(1)))
        .await
        .unwrap_or_else(|e| panic!("参照载 v1 失败: {e}"));
    assert_eq!(l1m.part, text("v1"));

    // 缺失名/越界版本 → not_found（双侧；框架 not_found 对全部后端成立）
    assert_not_found_load(
        adk.load(fl_req(&t, &u, &s, "absent.txt", None)).await,
        "适配器缺失名",
    );
    assert_not_found_load(
        adk.load(fl_req(&t, &u, &s, "report.txt", Some(9))).await,
        "适配器越界版本",
    );
    assert!(
        mem.load(fl_req(&t, &u, &s, "absent.txt", None))
            .await
            .is_err()
    );
    // versions 缺失 → not_found（双侧）
    match adk.versions(fv_req(&t, &u, &s, "absent.txt")).await {
        Ok(_) => panic!("适配器缺失 versions 应 not_found"),
        Err(e) => assert!(e.is_not_found(), "{e}"),
    }
    assert!(
        mem.versions(fv_req(&t, &u, &s, "absent.txt"))
            .await
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// list 会话过滤 + user: 作用域跨会话共享 + 保留会话段
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_session_filter_and_user_scope_shared_match_inmemory() {
    let (adk, _inner, db, tenant, owner, team, s1) = setup().await;
    let s2 = seed_session_tagged(&db, tenant, owner, team, "second").await;
    let mem = InMemoryArtifactService::new();
    let (t, u, s1s, s2s) = (
        tenant.to_string(),
        owner.to_string(),
        s1.to_string(),
        s2.to_string(),
    );

    // a.txt@s1、b.txt@s2、user:shared.txt@s1（用户级——两侧均跨会话可见）
    for svc in [&*adk as &dyn AdkArtifacts, &mem] {
        svc.save(fs_req(&t, &u, &s1s, "a.txt", text("a"), None))
            .await
            .unwrap_or_else(|e| panic!("a.txt 保存失败: {e}"));
        svc.save(fs_req(&t, &u, &s2s, "b.txt", text("b"), None))
            .await
            .unwrap_or_else(|e| panic!("b.txt 保存失败: {e}"));
        svc.save(fs_req(
            &t,
            &u,
            &s1s,
            "user:shared.txt",
            text("shared"),
            None,
        ))
        .await
        .unwrap_or_else(|e| panic!("user:shared.txt 保存失败: {e}"));
    }

    // list = 会话行 ∪ 用户级行（升序；`user:` 前缀回显）
    let l1a = adk
        .list(fls_req(&t, &u, &s1s))
        .await
        .unwrap_or_else(|e| panic!("适配器 list s1 失败: {e}"));
    assert_eq!(
        l1a.file_names,
        vec!["a.txt".to_string(), "user:shared.txt".to_string()]
    );
    let l1m = mem
        .list(fls_req(&t, &u, &s1s))
        .await
        .unwrap_or_else(|e| panic!("参照 list s1 失败: {e}"));
    assert_eq!(l1m.file_names, l1a.file_names);
    let l2a = adk
        .list(fls_req(&t, &u, &s2s))
        .await
        .unwrap_or_else(|e| panic!("适配器 list s2 失败: {e}"));
    assert_eq!(
        l2a.file_names,
        vec!["b.txt".to_string(), "user:shared.txt".to_string()]
    );
    let l2m = mem
        .list(fls_req(&t, &u, &s2s))
        .await
        .unwrap_or_else(|e| panic!("参照 list s2 失败: {e}"));
    assert_eq!(l2m.file_names, l2a.file_names);

    // user: 载入跨会话（s2 读 s1 存的用户级行）
    let la = adk
        .load(fl_req(&t, &u, &s2s, "user:shared.txt", None))
        .await
        .unwrap_or_else(|e| panic!("适配器跨会话载 user: 失败: {e}"));
    assert_eq!(inline_bytes_of(la.part).1, b"shared");
    let lm = mem
        .load(fl_req(&t, &u, &s2s, "user:shared.txt", None))
        .await
        .unwrap_or_else(|e| panic!("参照跨会话载 user: 失败: {e}"));
    assert_eq!(lm.part, text("shared"));

    // 保留会话段 "user" → InvalidInput（双侧；码与框架一致）
    match adk.list(fls_req(&t, &u, USER_SCOPE_SESSION_ID)).await {
        Ok(_) => panic!("适配器保留会话段应拒绝"),
        Err(e) => {
            assert_eq!(e.category, ErrorCategory::InvalidInput, "{e}");
            assert_eq!(e.code, "artifact.reserved_session_id");
        }
    }
    assert!(
        mem.list(fls_req(&t, &u, USER_SCOPE_SESSION_ID))
            .await
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// 越权隔离（适配层安全核心）：行查询恒以 (tenant, user) 双过滤
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_user_and_cross_tenant_isolation() {
    let (adk, _inner, _db, tenant, owner, _team, session) = setup().await;
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());
    adk.save(fs_req(&t, &u, &s, "secret.txt", text("secret"), None))
        .await
        .unwrap_or_else(|e| panic!("属主保存失败: {e}"));

    let other_user = Uuid::now_v7();
    let other_tenant = Uuid::now_v7();
    let (ou, ot) = (other_user.to_string(), other_tenant.to_string());

    // 跨用户：load/versions → not_found；list → 空集（不泄漏存在性）
    assert_not_found_load(
        adk.load(fl_req(&t, &ou, &s, "secret.txt", None)).await,
        "跨用户载入",
    );
    match adk.versions(fv_req(&t, &ou, &s, "secret.txt")).await {
        Ok(_) => panic!("跨用户 versions 应 not_found"),
        Err(e) => assert!(e.is_not_found(), "{e}"),
    }
    let lb = adk
        .list(fls_req(&t, &ou, &s))
        .await
        .unwrap_or_else(|e| panic!("跨用户 list 失败: {e}"));
    assert!(
        lb.file_names.is_empty(),
        "跨用户 list 应空集: {:?}",
        lb.file_names
    );

    // 跨用户 delete（全版本）→ Ok 幂等且零副作用（属主仍可读）
    adk.delete(fd_req(&t, &ou, &s, "secret.txt", None))
        .await
        .unwrap_or_else(|e| panic!("跨用户 delete 应幂等 Ok: {e}"));
    let still = adk
        .load(fl_req(&t, &u, &s, "secret.txt", None))
        .await
        .unwrap_or_else(|e| panic!("属主应仍可读: {e}"));
    assert_eq!(inline_bytes_of(still.part).1, b"secret");

    // 跨租户：同 user 换 app_name → not_found
    assert_not_found_load(
        adk.load(fl_req(&ot, &u, &s, "secret.txt", None)).await,
        "跨租户载入",
    );

    // 跨用户 delete 指定版本 → 同样幂等 Ok、零副作用
    adk.delete(fd_req(&t, &ou, &s, "secret.txt", Some(1)))
        .await
        .unwrap_or_else(|e| panic!("跨用户 delete v1 应幂等 Ok: {e}"));
    assert!(
        adk.load(fl_req(&t, &u, &s, "secret.txt", None))
            .await
            .is_ok(),
        "属主仍可读"
    );
}

// ---------------------------------------------------------------------------
// 适配面专测：20MB 超限 / 非内容 Part / 空洞版本 / 并发版本 / 删除与序号压缩 /
// 主体导出擦除 / 健康探针
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oversize_and_non_content_parts_rejected() {
    let (adk, _inner, _db, tenant, owner, _team, session) = setup().await;
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());

    // >20MB → InvalidInput（框架类别映射；码 adapter 专有）
    let big = vec![0u8; attachments::artifact::MAX_UPLOAD_BYTES + 1];
    match adk
        .save(fs_req(&t, &u, &s, "big.bin", inline(big), None))
        .await
    {
        Ok(_) => panic!("超限应拒绝"),
        Err(e) => {
            assert_eq!(e.category, ErrorCategory::InvalidInput, "{e}");
            assert_eq!(e.code, "artifact.payload_too_large");
        }
    }
    // FileData（文件引用无内联字节）→ InvalidInput
    match adk
        .save(fs_req(
            &t,
            &u,
            &s,
            "ref.bin",
            Part::FileData {
                mime_type: "image/jpeg".into(),
                file_uri: "https://example.invalid/y.jpg".into(),
                annotations: None,
            },
            None,
        ))
        .await
    {
        Ok(_) => panic!("FileData 应拒绝"),
        Err(e) => assert_eq!(e.category, ErrorCategory::InvalidInput, "{e}"),
    }
    // FunctionCall（控制面变体）→ InvalidInput
    match adk
        .save(fs_req(
            &t,
            &u,
            &s,
            "call.json",
            Part::FunctionCall {
                name: "f".into(),
                args: serde_json::json!({}),
                id: None,
                thought_signature: None,
            },
            None,
        ))
        .await
    {
        Ok(_) => panic!("FunctionCall 应拒绝"),
        Err(e) => assert_eq!(e.category, ErrorCategory::InvalidInput, "{e}"),
    }
    // 被拒保存零残留
    match adk.versions(fv_req(&t, &u, &s, "big.bin")).await {
        Ok(_) => panic!("被拒保存不得留行"),
        Err(e) => assert!(e.is_not_found(), "{e}"),
    }
}

#[tokio::test]
async fn explicit_gap_version_rejected_next_appendable() {
    let (adk, _inner, _db, tenant, owner, _team, session) = setup().await;
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());
    // 空洞版本（> 行数+1）→ InvalidInput（序号语义不可物化——已知取舍，蓝图 §10）
    match adk
        .save(fs_req(&t, &u, &s, "g.txt", text("gap"), Some(3)))
        .await
    {
        Ok(_) => panic!("空洞版本应拒绝"),
        Err(e) => {
            assert_eq!(e.category, ErrorCategory::InvalidInput, "{e}");
            assert_eq!(e.code, "artifact.version_gap");
        }
    }
    // 下一秩可追加
    let v1 = adk
        .save(fs_req(&t, &u, &s, "g.txt", text("first"), None))
        .await
        .unwrap_or_else(|e| panic!("首存失败: {e}"));
    assert_eq!(v1.version, 1);
}

#[tokio::test]
async fn concurrent_saves_get_distinct_versions() {
    let (adk, _inner, _db, tenant, owner, _team, session) = setup().await;
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());
    // 框架契约：并发保存各得其一版、逐版落库（实例内保存互斥保证）
    let mut handles = Vec::new();
    for _ in 0..5 {
        let adk = adk.clone();
        let (t, u, s) = (t.clone(), u.clone(), s.clone());
        handles.push(tokio::spawn(async move {
            adk.save(fs_req(&t, &u, &s, "c.txt", text("x"), None))
                .await
                .unwrap_or_else(|e| panic!("并发保存失败: {e}"))
        }));
    }
    let mut versions = Vec::new();
    for h in handles {
        let r = h.await.unwrap_or_else(|e| panic!("join 失败: {e}"));
        versions.push(r.version);
    }
    versions.sort();
    assert_eq!(versions, vec![1, 2, 3, 4, 5], "并发保存版本号互异且连续");
    let va = adk
        .versions(fv_req(&t, &u, &s, "c.txt"))
        .await
        .unwrap_or_else(|e| panic!("versions 失败: {e}"));
    assert_eq!(va.versions, vec![5, 4, 3, 2, 1]);
}

#[tokio::test]
async fn delete_version_semantics_and_rank_compression() {
    let (adk, _inner, _db, tenant, owner, _team, session) = setup().await;
    let mem = InMemoryArtifactService::new();
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());
    for (svc, tag) in [(&*adk as &dyn AdkArtifacts, "适配器"), (&mem, "参照")] {
        for content in ["1", "2", "3"] {
            svc.save(fs_req(&t, &u, &s, "d.txt", text(content), None))
                .await
                .unwrap_or_else(|e| panic!("{tag} v{content} 保存失败: {e}"));
        }
    }
    // 删指定版本（秩 2 = 原 v2）
    adk.delete(fd_req(&t, &u, &s, "d.txt", Some(2)))
        .await
        .unwrap_or_else(|e| panic!("适配器删 v2 失败: {e}"));
    mem.delete(fd_req(&t, &u, &s, "d.txt", Some(2)))
        .await
        .unwrap_or_else(|e| panic!("参照删 v2 失败: {e}"));

    // 已知取舍（蓝图 §10）：适配器序号按剩余行压缩 [2,1]；框架参照保号 [3,1]。
    // 两侧语义等价处：v1 内容不变、最新版内容 = 原 v3。
    let va = adk
        .versions(fv_req(&t, &u, &s, "d.txt"))
        .await
        .unwrap_or_else(|e| panic!("适配器 versions 失败: {e}"));
    assert_eq!(va.versions, vec![2, 1], "序号压缩口径");
    let vm = mem
        .versions(fv_req(&t, &u, &s, "d.txt"))
        .await
        .unwrap_or_else(|e| panic!("参照 versions 失败: {e}"));
    assert_eq!(vm.versions, vec![3, 1], "框架保号口径（对照）");
    let l1 = adk
        .load(fl_req(&t, &u, &s, "d.txt", Some(1)))
        .await
        .unwrap_or_else(|e| panic!("适配器载秩1 失败: {e}"));
    assert_eq!(inline_bytes_of(l1.part).1, b"1", "v1 内容不变");
    let l2 = adk
        .load(fl_req(&t, &u, &s, "d.txt", Some(2)))
        .await
        .unwrap_or_else(|e| panic!("适配器载秩2 失败: {e}"));
    assert_eq!(inline_bytes_of(l2.part).1, b"3", "原 v3 顶到秩 2");

    // 删不存在版本 → Ok 幂等（双侧一致）
    adk.delete(fd_req(&t, &u, &s, "d.txt", Some(9)))
        .await
        .unwrap_or_else(|e| panic!("删不存在版本应幂等 Ok: {e}"));
    mem.delete(fd_req(&t, &u, &s, "d.txt", Some(9)))
        .await
        .unwrap_or_else(|e| panic!("参照删不存在版本应幂等 Ok: {e}"));

    // delete None → 全版本删除（双侧一致；载入 not_found）
    adk.delete(fd_req(&t, &u, &s, "d.txt", None))
        .await
        .unwrap_or_else(|e| panic!("适配器全删失败: {e}"));
    mem.delete(fd_req(&t, &u, &s, "d.txt", None))
        .await
        .unwrap_or_else(|e| panic!("参照全删失败: {e}"));
    assert_not_found_load(
        adk.load(fl_req(&t, &u, &s, "d.txt", None)).await,
        "适配器全删后载入",
    );
    assert!(mem.load(fl_req(&t, &u, &s, "d.txt", None)).await.is_err());
    // versions 全删后 → not_found（双侧一致）
    match adk.versions(fv_req(&t, &u, &s, "d.txt")).await {
        Ok(_) => panic!("全删后 versions 应 not_found"),
        Err(e) => assert!(e.is_not_found(), "{e}"),
    }
}

#[tokio::test]
async fn list_user_delete_user_subject_face() {
    let (adk, inner, _db, tenant, owner, _team, session) = setup().await;
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());
    // 适配器两行：会话行 + 用户级行
    adk.save(fs_req(&t, &u, &s, "out.txt", text("o"), None))
        .await
        .unwrap_or_else(|e| panic!("out.txt 保存失败: {e}"));
    adk.save(fs_req(&t, &u, &s, "user:prefs.txt", text("[1,2]"), None))
        .await
        .unwrap_or_else(|e| panic!("user:prefs.txt 保存失败: {e}"));
    // 出站域直存一行（session None——共表语义：主体视图含出站入口行）
    inner
        .store(tenant, owner, None, "直传.bin", b"\x00\x01\x02".to_vec())
        .await
        .unwrap_or_else(|e| panic!("出站直存失败: {e}"));

    let list = adk
        .list_user(&t, &u)
        .await
        .unwrap_or_else(|e| panic!("list_user 失败: {e}"));
    assert_eq!(list.len(), 3, "共表语义：2 适配行 + 1 出站行");
    // 排序 (session, name, version)：None 组在前组内按名，Some 组殿后
    assert_eq!(list[0].file_name, "user:prefs.txt");
    assert_eq!(list[0].session_id, None, "用户级无会话");
    assert_eq!(list[0].version, 1);
    assert_eq!(
        list[0].mime_type.as_deref(),
        Some("application/octet-stream"),
        "mime 我方 sniff 口径"
    );
    assert_eq!(
        list[1].file_name, "user:直传.bin",
        "出站行以 user: 前缀投影"
    );
    assert_eq!(list[1].session_id, None);
    assert_eq!(list[2].file_name, "out.txt");
    assert_eq!(
        list[2].session_id.as_deref(),
        Some(s.as_str()),
        "会话行带会话标识"
    );
    assert_eq!(list[2].version, 1);

    // 擦除：计数 = 版本行数；擦后空集且载入 not_found
    let deleted = adk
        .delete_user(&t, &u)
        .await
        .unwrap_or_else(|e| panic!("delete_user 失败: {e}"));
    assert_eq!(deleted, 3);
    let after = adk
        .list_user(&t, &u)
        .await
        .unwrap_or_else(|e| panic!("擦后 list_user 失败: {e}"));
    assert!(after.is_empty());
    assert_not_found_load(
        adk.load(fl_req(&t, &u, &s, "out.txt", None)).await,
        "擦后载入",
    );
}

#[tokio::test]
async fn health_check_and_invalid_identifiers() {
    let (adk, _inner, _db, tenant, owner, _team, session) = setup().await;
    let mem = InMemoryArtifactService::new();
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());
    // 健康探针：业务库可达
    adk.health_check()
        .await
        .unwrap_or_else(|e| panic!("health_check 失败: {e}"));

    // 框架名/会话校验（码与框架一致；双侧同类）
    for (name, tag) in [("../escape.txt", "穿越"), ("", "空名")] {
        match adk.save(fs_req(&t, &u, &s, name, text("x"), None)).await {
            Ok(_) => panic!("{tag}名应拒绝"),
            Err(e) => {
                assert_eq!(e.category, ErrorCategory::InvalidInput, "{e}");
                assert_eq!(e.code, "artifact.invalid_name");
            }
        }
        assert!(
            mem.save(fs_req(&t, &u, &s, name, text("x"), None))
                .await
                .is_err(),
            "{tag}名参照亦拒绝"
        );
    }
    // UUID 形约束（适配器专有——我方存储身份；框架类别语义一致 InvalidInput）
    match adk
        .save(fs_req("not-a-uuid", &u, &s, "x.txt", text("x"), None))
        .await
    {
        Ok(_) => panic!("非 UUID app 应拒绝"),
        Err(e) => {
            assert_eq!(e.category, ErrorCategory::InvalidInput, "{e}");
            assert_eq!(e.code, "artifact.invalid_identifier");
        }
    }
    match adk
        .save(fs_req(&t, &u, "sess-not-uuid", "x.txt", text("x"), None))
        .await
    {
        Ok(_) => panic!("非 UUID session 应拒绝"),
        Err(e) => assert_eq!(e.code, "artifact.invalid_identifier", "{e}"),
    }
    // 保留会话段 save（双侧一致）
    match adk
        .save(fs_req(
            &t,
            &u,
            USER_SCOPE_SESSION_ID,
            "x.txt",
            text("x"),
            None,
        ))
        .await
    {
        Ok(_) => panic!("保留会话段应拒绝"),
        Err(e) => assert_eq!(e.code, "artifact.reserved_session_id", "{e}"),
    }
    assert!(
        mem.save(fs_req(
            &t,
            &u,
            USER_SCOPE_SESSION_ID,
            "x.txt",
            text("x"),
            None
        ))
        .await
        .is_err()
    );
}

/// item 316 G7（B-3）：框架适配桥 save 写 `origin=4`（ORIGIN_FRAMEWORK_ARTIFACT）+
/// `display_name`（原件名）；用户级作用域 session NULL、会话级绑定会话。
#[tokio::test]
async fn adapter_save_writes_framework_origin_and_display_name() {
    use attachments::artifact::ORIGIN_FRAMEWORK_ARTIFACT;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
    let (adk, _inner, db, tenant, owner, _team, session) = setup().await;
    let (t, u, s) = (tenant.to_string(), owner.to_string(), session.to_string());
    adk.save(fs_req(&t, &u, &s, "My Report.txt", text("fw"), None))
        .await
        .unwrap_or_else(|e| panic!("适配器保存失败: {e}"));
    let rows = db_entities::attachments::Entity::find()
        .filter(db_entities::attachments::Column::TenantId.eq(tenant))
        .order_by_asc(db_entities::attachments::Column::CreatedAt)
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 attachments 行失败: {e}"));
    assert!(!rows.is_empty(), "保存应落 attachments 行");
    let last = rows.last().unwrap_or_else(|| panic!("应至少一行"));
    assert_eq!(last.origin, ORIGIN_FRAMEWORK_ARTIFACT, "适配桥 origin=4");
    assert_eq!(
        last.display_name.as_deref(),
        Some("My_Report.txt"),
        "display_name = sanitize 后原件名"
    );
    assert_eq!(last.session_id, Some(session), "会话级保存绑定会话");
}
