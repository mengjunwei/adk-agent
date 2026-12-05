//! artifact 域集成测试：mime sniff / 上传读往返与 key 规范 / 20MB 超限 / 归属校验代理读。
//! 测试全程离线（SQLite 临时文件 + local 对象存储系统临时目录）；夹具口径镜像 mcp_admin_test
//! 与 session_test——内存库每连接独立，db-core 读写双池会拿到空库，故用临时文件 DSN；
//! 夹具补插 FK 父行 users（foreign_keys=ON 下 attachments.owner_user_id 引用 users）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use artifact::ArtifactService;
use sea_orm::ActiveModelTrait;
use uuid::Uuid;

async fn setup() -> (ArtifactService, Uuid, Uuid) {
    let (svc, tenant, owner, _db) = setup_full().await;
    (svc, tenant, owner)
}

/// 带 db 句柄的完整夹具：供需要补插 sessions 行（FK 挂载链路）的测试使用。
async fn setup_full() -> (ArtifactService, Uuid, Uuid, db_core::Database) {
    let file = std::env::temp_dir().join(format!("adk-artifact-{}.db", Uuid::now_v7().simple()));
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
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    // FK 父行：users（foreign_keys=ON 下 attachments.owner_user_id 引用 users.id）
    db_entities::users::ActiveModel {
        id: sea_orm::Set(owner),
        tenant_id: sea_orm::Set(tenant),
        username: sea_orm::Set(Some("u1".into())),
        deleted_username: sea_orm::Set(None),
        password_hash: sea_orm::Set("x".into()),
        display_name: sea_orm::Set("u1".into()),
        is_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(chrono::Utc::now()),
        deleted_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 users 失败: {e}"));
    // solo 默认本地盘：endpoint 空 → 系统临时目录 adk-objects（key 含 UUID 不会互踩）
    let storage = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("存储初始化失败: {e}"));
    (ArtifactService::new(storage, db.clone()), tenant, owner, db)
}

#[test]
fn sniff_mime_detects_common_formats() {
    assert_eq!(
        ArtifactService::sniff_mime(b"\x89PNG\r\n\x1a\n...."),
        "image/png"
    );
    assert_eq!(
        ArtifactService::sniff_mime(b"\xFF\xD8\xFF\xe0.."),
        "image/jpeg"
    );
    assert_eq!(
        ArtifactService::sniff_mime(b"%PDF-1.7..."),
        "application/pdf"
    );
    assert_eq!(
        ArtifactService::sniff_mime(b"PK\x03\x04...."),
        "application/zip"
    );
    assert_eq!(ArtifactService::sniff_mime(b"GIF89a..."), "image/gif");
    assert_eq!(
        ArtifactService::sniff_mime(b"\x00\x01\x02\xFF\xFE"),
        "application/octet-stream"
    );
}

#[tokio::test]
async fn store_and_read_roundtrip_with_key_layout() {
    let (svc, tenant, owner) = setup().await;
    let png = b"\x89PNG\r\n\x1a\nfake-image-bytes".to_vec();
    let dto = svc
        .store(tenant, owner, None, "截图 one.png", png.clone())
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    assert_eq!(dto.mime, "image/png");
    assert_eq!(dto.size, png.len() as i64);
    let id = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析失败: {e}"));
    let key = ArtifactService::object_key(tenant, owner, id, "截图 one.png");
    assert!(
        key.starts_with(&format!("uploads/{tenant}/{owner}/")),
        "key 规范：{key}"
    );
    assert!(!key.contains(' '), "文件名安全化后不含空白");
    let (bytes, mime) = svc
        .read(tenant, owner, false, id)
        .await
        .unwrap_or_else(|e| panic!("代理读失败: {e}"));
    assert_eq!(bytes, png);
    assert_eq!(mime, "image/png");
}

#[tokio::test]
async fn oversize_upload_rejected() {
    let (svc, tenant, owner) = setup().await;
    let big = vec![0u8; artifact::MAX_UPLOAD_BYTES + 1];
    assert!(
        svc.store(tenant, owner, None, "big.bin", big)
            .await
            .is_err(),
        "超限必须拒绝"
    );
}

#[tokio::test]
async fn read_denies_other_user_without_admin() {
    let (svc, tenant, owner) = setup().await;
    let dto = svc
        .store(
            tenant,
            owner,
            None,
            "a.png",
            b"\x89PNG\r\n\x1a\nxx".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析失败: {e}"));
    let other = Uuid::now_v7();
    assert!(
        svc.read(tenant, other, false, id).await.is_err(),
        "非属主非管理员拒绝"
    );
    assert!(
        svc.read(tenant, other, true, id).await.is_ok(),
        "管理员代读允许"
    );
}

#[tokio::test]
async fn store_with_session_mounts_and_delete_roundtrips() {
    // 挂载 Some(session) 成功（FK 链路）+ delete 行先删后对象删（读回 NotFound）
    let (svc, tenant, owner, db) = setup_full().await;
    // FK 父行 sessions：挂载 Some(session) 的归属链路
    let session_id = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: sea_orm::Set(session_id),
        tenant_id: sea_orm::Set(tenant),
        owner_user_id: sea_orm::Set(owner),
        title: sea_orm::Set(Some("挂载目标".into())),
        model_id: sea_orm::Set(None),
        settings: sea_orm::Set(None),
        source: sea_orm::Set(1),
        fork_session_id: sea_orm::Set(None),
        fork_ordinal: sea_orm::Set(None),
        last_active_at: sea_orm::Set(chrono::Utc::now()),
        created_at: sea_orm::Set(chrono::Utc::now()),
        updated_at: sea_orm::Set(chrono::Utc::now()),
        archived_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 sessions 失败: {e}"));
    let ack = svc
        .store(
            tenant,
            owner,
            Some(session_id),
            "报告.pdf",
            b"%PDF-1.4 fake".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("挂载上传失败: {e}"));
    assert_eq!(ack.mime, "application/pdf");
    let aid = uuid::Uuid::parse_str(&ack.id).unwrap_or_else(|e| panic!("ack.id 非法: {e}"));
    let (bytes, mime) = svc
        .read(tenant, owner, false, aid)
        .await
        .unwrap_or_else(|e| panic!("代理读失败: {e}"));
    assert_eq!(bytes, b"%PDF-1.4 fake");
    assert_eq!(mime, "application/pdf");
    svc.delete(tenant, aid)
        .await
        .unwrap_or_else(|e| panic!("删除失败: {e}"));
    assert!(
        svc.read(tenant, owner, false, aid).await.is_err(),
        "删除后读应 NotFound"
    );
    // 二次删除同 id → NotFound（幂等语义一致）
    assert!(svc.delete(tenant, aid).await.is_err());
}
