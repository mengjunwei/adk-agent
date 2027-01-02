#![cfg(feature = "artifact")]

//! artifact 域集成测试：mime sniff / 上传读往返与 key 规范 / 20MB 超限 / 归属校验代理读。
//! 测试全程离线（SQLite 临时文件 + local 对象存储系统临时目录）；夹具口径镜像 mcp_admin_test
//! 与 session_test——内存库每连接独立，db-core 读写双池会拿到空库，故用临时文件 DSN；
//! 夹具经 db_entities::fixtures 补插 FK 父行（attachments.owner_user_id 引用 users，
//! sessions.team_id 引用 teams）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use attachments::artifact::{ArtifactService, BoundedAttachment};
use sea_orm::ActiveModelTrait;
use uuid::Uuid;

async fn setup() -> (ArtifactService, Uuid, Uuid) {
    let (svc, tenant, owner, _db, _team) = setup_full().await;
    (svc, tenant, owner)
}

/// 带 db 句柄的完整夹具：供需要补插 sessions 行（FK 挂载链路）的测试使用。
async fn setup_full() -> (ArtifactService, Uuid, Uuid, db_core::Database, Uuid) {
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
    let db_entities::fixtures::Org {
        tenant,
        owner,
        team,
    } = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    // solo 默认本地盘：endpoint 空 → 系统临时目录 adk-objects（key 含 UUID 不会互踩）
    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("存储初始化失败: {e}"));
    (
        ArtifactService::new(storage, db.clone()),
        tenant,
        owner,
        db,
        team,
    )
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
        .read(owner, false, id)
        .await
        .unwrap_or_else(|e| panic!("代理读失败: {e}"));
    assert_eq!(bytes, png);
    assert_eq!(mime, "image/png");
}

#[tokio::test]
async fn oversize_upload_rejected() {
    let (svc, tenant, owner) = setup().await;
    let big = vec![0u8; attachments::artifact::MAX_UPLOAD_BYTES + 1];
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
        svc.read(other, false, id).await.is_err(),
        "非属主非管理员拒绝"
    );
    assert!(svc.read(other, true, id).await.is_ok(), "管理员代读允许");
}

#[tokio::test]
async fn store_with_session_mounts_and_delete_roundtrips() {
    // 挂载 None 成功（FK 链路）+ delete 行先删后对象删（读回 NotFound）
    let (svc, tenant, owner, db, team) = setup_full().await;
    // FK 父行 projects（必选语义）+ sessions：挂载链路
    let project_id = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::projects::ActiveModel {
        id: sea_orm::Set(project_id),
        tenant_id: sea_orm::Set(tenant),
        team_id: sea_orm::Set(team),
        name: sea_orm::Set("默认项目".into()),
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
        name: sea_orm::Set("artifact-bridge-provider".into()),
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
        title: sea_orm::Set(Some("挂载目标".into())),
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
        .read(owner, false, aid)
        .await
        .unwrap_or_else(|e| panic!("代理读失败: {e}"));
    assert_eq!(bytes, b"%PDF-1.4 fake");
    assert_eq!(mime, "application/pdf");
    svc.delete(tenant, aid)
        .await
        .unwrap_or_else(|e| panic!("删除失败: {e}"));
    assert!(
        svc.read(owner, false, aid).await.is_err(),
        "删除后读应 NotFound"
    );
    // 二次删除同 id → NotFound（幂等语义一致）
    assert!(svc.delete(tenant, aid).await.is_err());
}

/// delete_checked 用户面门控：非属主非管理员 Forbidden（拒绝路径不误删）、
/// 平台管理员代删放行、删除后读 NotFound。
#[tokio::test]
async fn delete_checked_denies_non_owner_and_allows_admin() {
    let (svc, tenant, owner) = setup().await;
    let dto = svc
        .store(
            tenant,
            owner,
            None,
            "gate.png",
            b"\x89PNG\r\n\x1a\ngate".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let aid = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析失败: {e}"));
    let other = Uuid::now_v7();
    // 非属主非管理员 → Forbidden（与 read 同口径）
    match svc.delete_checked(other, false, aid).await {
        Err(util::AppError::Forbidden) => {}
        other => panic!("非属主删除必须 Forbidden，实际 ok={}", other.is_ok()),
    }
    // 拒绝路径不误删（行仍在，属主可读）
    assert!(
        svc.read(owner, false, aid).await.is_ok(),
        "Forbidden 后行必须仍在"
    );
    // 平台管理员代删放行（admin/member 边界与 read 一致）
    svc.delete_checked(other, true, aid)
        .await
        .unwrap_or_else(|e| panic!("管理员代删失败: {e}"));
    assert!(
        svc.read(owner, false, aid).await.is_err(),
        "删除后读应 NotFound"
    );
}

/// 硬删盘面断言：夹具对象真实落盘 → delete_checked 后盘上文件消失 + 行级
/// NotFound + 幂等重删 NotFound（不存在/已删同形防探测）。
#[tokio::test]
async fn delete_checked_removes_object_file_from_disk() {
    let (svc, tenant, owner) = setup().await;
    let dto = svc
        .store(
            tenant,
            owner,
            None,
            "disk.png",
            b"\x89PNG\r\n\x1a\ndisk".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let aid = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析失败: {e}"));
    // 盘面锚：object_key 规范 → normalize_key（小写化，与落库 key 同形）→
    // local 后端根目录（StorageSection::default() endpoint 空 → temp/adk-objects）
    let key = ArtifactService::object_key(tenant, owner, aid, "disk.png");
    let normalized =
        transcript::storage::normalize_key(&key).unwrap_or_else(|e| panic!("key 归一失败: {e}"));
    let disk_path = std::env::temp_dir().join("adk-objects").join(normalized);
    assert!(
        disk_path.exists(),
        "上传后对象应真实落盘: {}",
        disk_path.display()
    );
    // 属主删除（用户面入口）
    svc.delete_checked(owner, false, aid)
        .await
        .unwrap_or_else(|e| panic!("删除失败: {e}"));
    assert!(
        !disk_path.exists(),
        "删除后对象文件必须从盘上消失: {}",
        disk_path.display()
    );
    assert!(
        svc.read(owner, false, aid).await.is_err(),
        "删除后读应 NotFound"
    );
    // 幂等重删：已删同形 NotFound（防探测）
    match svc.delete_checked(owner, false, aid).await {
        Err(util::AppError::NotFound) => {}
        other => panic!("重删已删附件必须 NotFound，实际 ok={}", other.is_ok()),
    }
}

// ---------------------------------------------------------------------------
// 产物桥（后端联动批 4）：capture_workspace_file 工作区文件抄送 + bridge_tool_response
// 写文件工具响应判定
// ---------------------------------------------------------------------------

#[tokio::test]
async fn capture_workspace_file_stores_and_sanitizes() {
    let (svc, tenant, owner) = setup().await;
    // 工作区夹具（写一个 markdown + 一个越界试探路径）
    let root = std::env::temp_dir().join(format!("artifact-cap-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("夹具目录创建失败: {e}"));
    let rel = "docs/report.md";
    std::fs::create_dir_all(root.join("docs")).unwrap_or_else(|e| panic!("夹具目录创建失败: {e}"));
    std::fs::write(root.join(rel), "# 产物标题\n正文")
        .unwrap_or_else(|e| panic!("夹具文件写入失败: {e}"));

    let ack = svc
        .capture_workspace_file(tenant, owner, None, &root, rel)
        .await
        .unwrap_or_else(|e| panic!("抄送失败: {e}"));
    assert_eq!(
        ack.mime, "application/octet-stream",
        "markdown sniff 兜底 octet-stream 之外的纯文本分支不可达——octet-stream 口径"
    );
    assert!(ack.size > 0);
    // attachments 行已落（read 路径可回读）
    let aid = uuid::Uuid::parse_str(&ack.id).unwrap_or_default();
    let (bytes, _mime) = svc
        .read(owner, false, aid)
        .await
        .unwrap_or_else(|e| panic!("回读失败: {e}"));
    assert_eq!(bytes, "# 产物标题\n正文".as_bytes());

    // 越界防御：`..` 逃逸拒绝
    let escaped = svc
        .capture_workspace_file(tenant, owner, None, &root, "../secret.txt")
        .await;
    assert!(escaped.is_err(), "越界路径应拒绝");

    // 不存在的路径拒绝（io 错误出口）
    let missing = svc
        .capture_workspace_file(tenant, owner, None, &root, "docs/nope.md")
        .await;
    assert!(missing.is_err(), "不存在路径应拒绝");
}

#[tokio::test]
async fn bridge_tool_response_only_write_tools_success() {
    let (svc, tenant, owner) = setup().await;
    let root = std::env::temp_dir().join(format!("artifact-bridge-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("夹具目录创建失败: {e}"));
    std::fs::write(root.join("out.txt"), "bridge-body")
        .unwrap_or_else(|e| panic!("夹具写入失败: {e}"));
    let ctx = attachments::artifact::ToolArtifactCtx {
        tenant_id: tenant,
        owner_user_id: owner,
        session_id: None,
        workspace_root: root.clone(),
    };

    // 非写文件工具 → None
    let shell = serde_json::json!({ "path": "out.txt" });
    assert!(
        svc.bridge_tool_response(&ctx, "shell", false, &shell)
            .await
            .is_none(),
        "非写文件工具不产产物卡"
    );
    // 失败响应 → None
    assert!(
        svc.bridge_tool_response(&ctx, "write_file", true, &shell)
            .await
            .is_none(),
        "is_error 响应不产产物卡"
    );
    // 无 path 字段 → None
    let no_path = serde_json::json!({ "diff": "+x", "bytes": 3 });
    assert!(
        svc.bridge_tool_response(&ctx, "write_file", false, &no_path)
            .await
            .is_none(),
        "无 path 不产产物卡"
    );

    // write_file 成功 + path：SSE ArtifactCreated 事件 + artifact 落库行
    let (event, row) = svc
        .bridge_tool_response(&ctx, "write_file", false, &shell)
        .await
        .unwrap_or_else(|| panic!("写文件成功响应应产产物卡"));
    match event {
        wire::SseEvent::ArtifactCreated {
            ref filename,
            ref mime,
            size,
            ref file_id,
            origin,
            ..
        } => {
            assert_eq!(filename, "out.txt");
            assert_eq!(file_id, &ack_id_of(&event), "fileId 与事件自洽");
            assert!(size > 0);
            assert!(!mime.is_empty());
            // item 329 UX P-A：workspace 抄送分支事件带 origin=3（过程产物锚）
            assert_eq!(
                origin,
                attachments::artifact::ORIGIN_WORKSPACE_ARTIFACT,
                "workspace 抄送事件 origin=ORIGIN_WORKSPACE_ARTIFACT"
            );
        }
        other => panic!("应为 ArtifactCreated 事件，实际 {other:?}"),
    }
    assert_eq!(
        row.kind,
        transcript::EventKind::ARTIFACT,
        "落库行 kind=artifact"
    );
    let meta = row.meta.unwrap_or_default();
    assert_eq!(meta["path"], "out.txt");
    assert!(meta["fileId"].is_string());
    // 行 meta 同步带 origin（回放侧与事件同源——前端过程/交付分流数据源）
    assert_eq!(
        meta["origin"],
        attachments::artifact::ORIGIN_WORKSPACE_ARTIFACT,
        "workspace 抄送行 meta origin=ORIGIN_WORKSPACE_ARTIFACT"
    );
}

/// G1 产物卡化（vision 编辑产物桥）：crop/redact/annotate 产物已在 store_edited
/// 入库，桥从工具响应直取字段构造事件+行（信号面），跳过工作区抄送；describe
/// 纯文本无产物、失败响应、缺 fileId 均不产卡。
#[tokio::test]
async fn bridge_tool_response_emits_vision_artifact_pair() {
    let (svc, tenant, owner) = setup().await;
    let root = std::env::temp_dir().join(format!("artifact-vbridge-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("夹具目录创建失败: {e}"));
    let ctx = attachments::artifact::ToolArtifactCtx {
        tenant_id: tenant,
        owner_user_id: owner,
        session_id: None,
        workspace_root: root.clone(),
    };
    // 判定单源：vision 编辑三工具与 write/edit 同桥，describe/shell 不入桥
    assert!(attachments::artifact::ArtifactService::is_artifact_bridge_tool("vision_crop"));
    assert!(attachments::artifact::ArtifactService::is_artifact_bridge_tool("vision_annotate"));
    assert!(!attachments::artifact::ArtifactService::is_artifact_bridge_tool("vision_describe"));
    assert!(!attachments::artifact::ArtifactService::is_artifact_bridge_tool("shell"));

    // 正例：vision_crop 成功响应（store_edited 响应形态——字段直取构造）
    let vision_resp = serde_json::json!({
        "fileId": Uuid::now_v7().to_string(),
        "filename": "vision-crop-abc123.png",
        "mime": "image/png",
        "size": 2048_i64,
        "digest": "sha256:aa11",
        "note": "编辑产物已入库为新附件",
    });
    let (event, row) = svc
        .bridge_tool_response(&ctx, "vision_crop", false, &vision_resp)
        .await
        .unwrap_or_else(|| panic!("vision 编辑成功响应应产产物卡"));
    let file_id = ack_id_of(&event);
    assert_eq!(file_id, vision_resp["fileId"], "fileId 直取自响应");
    match event {
        wire::SseEvent::ArtifactCreated {
            ref filename,
            ref mime,
            size,
            ref digest,
            origin,
            ..
        } => {
            assert_eq!(filename, "vision-crop-abc123.png", "filename 自响应带出");
            assert_eq!(mime, "image/png");
            assert_eq!(size, 2048);
            assert_eq!(digest, "sha256:aa11");
            // item 329 UX P-A：vision 分支事件带 origin=2（交付物锚）
            assert_eq!(
                origin,
                attachments::artifact::ORIGIN_VISION_ARTIFACT,
                "vision 编辑产物事件 origin=ORIGIN_VISION_ARTIFACT"
            );
        }
        other => panic!("应为 ArtifactCreated 事件，实际 {other:?}"),
    }
    assert_eq!(
        row.kind,
        transcript::EventKind::ARTIFACT,
        "落库行 kind=artifact"
    );
    assert_eq!(row.text.as_deref(), Some("vision-crop-abc123.png"));
    let meta = row.meta.unwrap_or_default();
    assert_eq!(meta["fileId"], vision_resp["fileId"]);
    assert_eq!(meta["mime"], "image/png");
    assert_eq!(meta["size"], 2048);
    assert_eq!(
        meta["path"], "vision-crop-abc123.png",
        "path=展示名（工作区语义缺席）"
    );
    // 行 meta 同步带 origin（回放侧与事件同源——交付物锚）
    assert_eq!(
        meta["origin"],
        attachments::artifact::ORIGIN_VISION_ARTIFACT,
        "vision 行 meta origin=ORIGIN_VISION_ARTIFACT"
    );

    // filename 缺席 → 防御性回落 vision-artifact-{fileId}.png
    let no_name = serde_json::json!({ "fileId": Uuid::now_v7().to_string(), "mime": "image/png" });
    let (event, _) = svc
        .bridge_tool_response(&ctx, "vision_redact", false, &no_name)
        .await
        .unwrap_or_else(|| panic!("缺 filename 应回落构造"));
    match event {
        wire::SseEvent::ArtifactCreated { ref filename, .. } => assert!(
            filename.starts_with("vision-artifact-") && filename.ends_with(".png"),
            "filename 防御回落：{filename}"
        ),
        other => panic!("应为 ArtifactCreated 事件，实际 {other:?}"),
    }

    // 负例：describe 纯文本（无产物）/ is_error / 缺 fileId → None
    let describe_resp = serde_json::json!({ "answer": "图中是一个方块" });
    assert!(
        svc.bridge_tool_response(&ctx, "vision_describe", false, &describe_resp)
            .await
            .is_none(),
        "describe 无产物不产卡"
    );
    assert!(
        svc.bridge_tool_response(&ctx, "vision_crop", true, &vision_resp)
            .await
            .is_none(),
        "失败响应不产卡"
    );
    let no_file = serde_json::json!({ "filename": "x.png" });
    assert!(
        svc.bridge_tool_response(&ctx, "vision_annotate", false, &no_file)
            .await
            .is_none(),
        "缺 fileId 不产卡"
    );
}

/// 事件自洽辅助（fileId 从事件体取——避免断言重复解析）。
fn ack_id_of(event: &wire::SseEvent) -> String {
    match event {
        wire::SseEvent::ArtifactCreated { file_id, .. } => file_id.clone(),
        other => panic!("非产物事件 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 期B D5 会话代操作读（read_in_session）：协作者跑属主会话读属主附件不再 403；
// 越权面（无会话写权 / 附件属主≠会话属主）仍 403。
// ---------------------------------------------------------------------------

/// 追加第二个用户行（协作者）。
async fn seed_second_user(db: &db_core::Database, _tenant: Uuid) -> Uuid {
    use sea_orm::ActiveModelTrait;
    let user = Uuid::now_v7();
    db_entities::users::ActiveModel {
        id: sea_orm::Set(user),
        username: sea_orm::Set(Some(format!("collab-{}", user.simple()))),
        password_hash: sea_orm::Set("x".into()),
        display_name: sea_orm::Set("协作者".into()),
        is_platform_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(chrono::Utc::now()),
        disabled_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("协作者插入失败: {e}"));
    user
}

#[tokio::test]
async fn read_in_session_allows_collaborator_with_write_access() {
    let (svc, tenant, owner, db, _team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let png = b"\x89PNG\r\n\x1a\nd5".to_vec();
    let dto = svc
        .store(tenant, owner, None, "owner-shot.png", png.clone())
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析: {e}"));

    // 对照：直接 read（协作者非属主非管理员）→ 403
    assert!(
        svc.read(collab, false, id).await.is_err(),
        "普通 read 对非属主仍拒绝"
    );
    // D5：会话可写协作者 + 附件属主==会话属主 → 放行
    let (bytes, mime) = svc
        .read_in_session(collab, false, id, owner, true)
        .await
        .unwrap_or_else(|e| panic!("代操作读应放行: {e}"));
    assert_eq!(bytes, png);
    assert_eq!(mime, "image/png");
    // 无会话写权（观察者）→ 仍 403
    assert!(
        svc.read_in_session(collab, false, id, owner, false)
            .await
            .is_err(),
        "无会话写权不放大"
    );
    // 附件属主 ≠ 会话属主且 ≠ 请求者（第三方附件挂不进会话读路径——不给枚举
    // 放大面）：会话属主本人读协作者上传的第三方附件，经 read_in_session 仍 403
    //（协作者读自己的附件走 requester==owner 分支，本就合法）
    let third = seed_second_user(&db, tenant).await;
    let third_file = svc
        .store(tenant, third, None, "third-file.bin", b"x".to_vec())
        .await
        .unwrap_or_else(|e| panic!("第三方上传失败: {e}"));
    let third_id = Uuid::parse_str(&third_file.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    assert!(
        svc.read_in_session(owner, false, third_id, owner, true)
            .await
            .is_err(),
        "附件属主≠会话属主≠请求者不放行"
    );
}

/// item 282 B-3：read_in_session_with_filename 带展示名变体——授权判定与
/// read_in_session 完全同源（属主直读/D5 协作者放行/第三方 403/不存在 NotFound），
/// 文件名取对象 key 末段（上传 sanitize + 小写化形态）。
#[tokio::test]
async fn read_in_session_with_filename_shares_auth_and_returns_object_name() {
    let (svc, tenant, owner, db, _team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let bytes = b"\x89PNG\r\n\x1a\nb3".to_vec();
    let dto = svc
        .store(tenant, owner, None, "Report Final.PNG", bytes.clone())
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析: {e}"));

    // 属主直读：字节/mime/展示名（item 316 G7 D-316-10：展示名优先 display_name
    // ——sanitize 空白→'_'、大小写保真；NULL 存量行才回落小写 key 末段）
    let (got, mime, filename) = svc
        .read_in_session_with_filename(owner, false, id, owner, true)
        .await
        .unwrap_or_else(|e| panic!("属主带名读应放行: {e}"));
    assert_eq!(got, bytes);
    assert_eq!(mime, "image/png");
    assert_eq!(filename, "Report_Final.PNG");
    // D5 协作者 + 会话写权放行；无写权拒绝
    let (_, _, name_d5) = svc
        .read_in_session_with_filename(collab, false, id, owner, true)
        .await
        .unwrap_or_else(|e| panic!("D5 代操作带名读应放行: {e}"));
    assert_eq!(name_d5, "Report_Final.PNG");
    assert!(
        svc.read_in_session_with_filename(collab, false, id, owner, false)
            .await
            .is_err(),
        "无会话写权不放大"
    );
    // 第三方（既非属主也非会话代操作）：无会话写权拒绝；有会话写权（D5 协作者）
    // 则按「附件属主==会话属主」放行——与 read_in_session 同一判定面。
    let third = seed_second_user(&db, tenant).await;
    assert!(
        svc.read_in_session_with_filename(third, false, id, owner, false)
            .await
            .is_err(),
        "第三方无会话写权读他人附件应拒绝"
    );
    let (_, _, name_collab) = svc
        .read_in_session_with_filename(third, false, id, owner, true)
        .await
        .unwrap_or_else(|e| panic!("D5 会话可写协作者带名读应放行: {e}"));
    assert_eq!(name_collab, "Report_Final.PNG");
    // 反向：会话属主读第三方上传的附件仍拒绝（不给枚举放大面）
    let third_file = svc
        .store(tenant, third, None, "third.bin", b"x".to_vec())
        .await
        .unwrap_or_else(|e| panic!("第三方上传失败: {e}"));
    let third_id = Uuid::parse_str(&third_file.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    assert!(
        svc.read_in_session_with_filename(owner, false, third_id, owner, true)
            .await
            .is_err(),
        "附件属主≠会话属主≠请求者不放行"
    );
    // 不存在附件 → 拒绝（与 Forbidden 同为 Err，由上层统一文案）
    assert!(
        svc.read_in_session_with_filename(owner, false, Uuid::now_v7(), owner, true)
            .await
            .is_err(),
        "不存在附件应拒绝"
    );
}

/// item 282 B-3 评审 O2/L1：上传侧消毒与工具侧单源——Windows 保留设备名
/// （CONIN$/CONOUT$/CLOCK$ + 上标数字形态）在上传文件名消毒中同样前置 `_`，
/// 不再原样落进对象 key 末段（旧上传副本缺失设备名处理）。
#[test]
fn sanitize_filename_neutralizes_windows_reserved_device_names() {
    assert_eq!(ArtifactService::sanitize_filename("CON"), "_CON");
    assert_eq!(
        ArtifactService::sanitize_filename("conin$.txt"),
        "_conin$.txt"
    );
    assert_eq!(ArtifactService::sanitize_filename("CONOUT$"), "_CONOUT$");
    assert_eq!(
        ArtifactService::sanitize_filename("CLOCK$.log"),
        "_CLOCK$.log"
    );
    assert_eq!(ArtifactService::sanitize_filename("COM¹.png"), "_COM¹.png");
    assert_eq!(ArtifactService::sanitize_filename("LPT³"), "_LPT³");
    // 非保留对照（不误伤普通名字）与空名回落
    assert_eq!(
        ArtifactService::sanitize_filename("console.txt"),
        "console.txt"
    );
    assert_eq!(ArtifactService::sanitize_filename("clock"), "clock");
    assert_eq!(ArtifactService::sanitize_filename(""), "file");
}

/// O2/L1 上传路径回归：设备名文件名经 store → 对象 key 末段（normalize_key 小写）
/// 为 `_` 前缀形态，读回展示名同形。
#[tokio::test]
async fn upload_key_neutralizes_device_name_segment() {
    let (svc, tenant, owner) = setup().await;
    let dto = svc
        .store(
            tenant,
            owner,
            None,
            "CONIN$.txt",
            b"device-name-bytes".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let key = ArtifactService::object_key(tenant, owner, id, "CONIN$.txt");
    assert!(
        key.ends_with("/_CONIN$.txt"),
        "上传 key 末段应消毒为 _CONIN$.txt（单源设备名处理）: {key}"
    );
    let normalized =
        transcript::storage::normalize_key(&key).unwrap_or_else(|e| panic!("key 归一: {e}"));
    assert!(
        normalized.ends_with("/_conin$.txt"),
        "落库/物理 key 末段（小写化后）应保持 _ 前缀: {normalized}"
    );
    let (bytes, _mime, filename) = svc
        .read_in_session_with_filename(owner, false, id, owner, true)
        .await
        .unwrap_or_else(|e| panic!("带名读失败: {e}"));
    assert_eq!(bytes, b"device-name-bytes");
    assert_eq!(
        filename, "_CONIN$.txt",
        "展示名 = display_name（设备名已前置 _、大小写保真；item 316 G7 D-316-10）"
    );
}

/// item 282 B-3 评审 O1：有界读取变体——授权同源（属主/代操作/第三方/不存在），
/// 超限在整读前按行 size / 对象 HEAD 元信息拒绝（`TooLarge`），放行返回字节。
#[tokio::test]
async fn read_in_session_with_filename_bounded_prechecks_and_keeps_auth() {
    let (svc, tenant, owner, db, _team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let payload = b"01234567".to_vec();
    let dto = svc
        .store(tenant, owner, None, "bounded.bin", payload.clone())
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&dto.id).unwrap_or_else(|e| panic!("id 解析: {e}"));

    // 行 size 预检：上限 7 < 8 字节 → TooLarge（零整读）
    match svc
        .read_in_session_with_filename_bounded(owner, false, id, owner, true, 7)
        .await
        .unwrap_or_else(|e| panic!("行 size 超限应返回 TooLarge 而非 Err: {e}"))
    {
        BoundedAttachment::TooLarge { size } => assert_eq!(size, 8),
        other => panic!("超限应返回 TooLarge，实际 {other:?}"),
    }
    // 恰好上限 → Read（Bytes 直取，digest 校验通过）
    match svc
        .read_in_session_with_filename_bounded(owner, false, id, owner, true, 8)
        .await
        .unwrap_or_else(|e| panic!("恰好上限应放行: {e}"))
    {
        BoundedAttachment::Read {
            bytes,
            mime,
            filename,
        } => {
            assert_eq!(&bytes[..], payload.as_slice());
            assert_eq!(mime, "application/octet-stream");
            assert_eq!(filename, "bounded.bin");
        }
        other => panic!("恰好上限应 Read，实际 {other:?}"),
    }
    // 授权同源：D5 协作者放行；第三方无写权 403；不存在 NotFound
    assert!(
        matches!(
            svc.read_in_session_with_filename_bounded(collab, false, id, owner, true, 100)
                .await,
            Ok(BoundedAttachment::Read { .. })
        ),
        "D5 代操作协作者应放行"
    );
    assert!(
        matches!(
            svc.read_in_session_with_filename_bounded(collab, false, id, owner, false, 100)
                .await,
            Err(util::AppError::Forbidden)
        ),
        "无会话写权应 Forbidden"
    );
    assert!(
        matches!(
            svc.read_in_session_with_filename_bounded(
                owner,
                false,
                Uuid::now_v7(),
                owner,
                true,
                100
            )
            .await,
            Err(util::AppError::NotFound)
        ),
        "不存在附件应 NotFound"
    );

    // HEAD 元信息二次预检（行 size 未超限但物理对象超限）：行 size=8、上限 50，
    // 物理对象被替换为 100 字节 → HEAD 拒 TooLarge(100)（不是 digest read_failed）
    let key = transcript::storage::normalize_key(&ArtifactService::object_key(
        tenant,
        owner,
        id,
        "bounded.bin",
    ))
    .unwrap_or_else(|e| panic!("key 归一失败: {e}"));
    let disk_path = std::env::temp_dir().join("adk-objects").join(&key);
    std::fs::write(&disk_path, vec![0u8; 100]).unwrap_or_else(|e| panic!("覆写对象失败: {e}"));
    match svc
        .read_in_session_with_filename_bounded(owner, false, id, owner, true, 50)
        .await
        .unwrap_or_else(|e| panic!("HEAD 超限应返回 TooLarge 而非 Err: {e}"))
    {
        BoundedAttachment::TooLarge { size } => {
            assert_eq!(size, 100, "TooLarge 尺寸应来自 HEAD 元信息")
        }
        other => panic!("HEAD 超限应返回 TooLarge，实际 {other:?}"),
    }
    // 放行上限但内容与行 digest 不符 → 仍走 digest 校验（9102 口径）
    assert!(
        matches!(
            svc.read_in_session_with_filename_bounded(owner, false, id, owner, true, 100)
                .await,
            Err(util::AppError::ObjectStore(_))
        ),
        "object 被替换后 digest 不一致须报错"
    );
}

// ---------------------------------------------------------------------------
// item 282 G6 协作者读（read_with_filename_for_session_reader）：附件归属会话
// 可读者放行 / 孤儿与伪造文本拒绝——会话可读判定由调用方注入（单源=http-api
// load_session_ctx().can_read），本域只负责归属会话解析（session_id 直取 ∨
// session_events codec 行可信锚反查）与读路。
// ---------------------------------------------------------------------------

type CheckFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = util::AppResult<bool>> + Send>>;

/// 夹具：为 owner 建一条会话（projects / llm_providers / sessions 三行 FK 链）。
async fn seed_session(db: &db_core::Database, tenant: Uuid, owner: Uuid, team: Uuid) -> Uuid {
    use sea_orm::ActiveModelTrait;
    let project_id = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::projects::ActiveModel {
        id: sea_orm::Set(project_id),
        tenant_id: sea_orm::Set(tenant),
        team_id: sea_orm::Set(team),
        name: sea_orm::Set(format!("g6 项目-{}", Uuid::now_v7().simple())),
        description: sea_orm::Set(None),
        created_by: sea_orm::Set(owner),
        created_at: sea_orm::Set(now),
        updated_at: sea_orm::Set(now),
        workspace: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 projects 行失败: {e}"));
    let provider_id = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: sea_orm::Set(provider_id),
        tenant_id: sea_orm::Set(tenant),
        team_id: sea_orm::Set(team),
        name: sea_orm::Set(format!("g6-provider-{}", Uuid::now_v7().simple())),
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
        title: sea_orm::Set(Some("g6 会话".into())),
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

/// 夹具：插一行 USER MESSAGE codec 行（text + meta 可空——meta=None 模拟伪造
/// 文本行；meta=锚形态模拟 executor 注锚的真实落库行）。
async fn seed_user_message_row(
    db: &db_core::Database,
    tenant: Uuid,
    session_id: Uuid,
    ordinal: i64,
    text: &str,
    meta: Option<serde_json::Value>,
) {
    use sea_orm::ActiveModelTrait;
    db_entities::session_events::ActiveModel {
        session_id: sea_orm::Set(session_id),
        tenant_id: sea_orm::Set(tenant),
        ordinal: sea_orm::Set(ordinal),
        kind: sea_orm::Set(transcript::EventKind::MESSAGE),
        role: sea_orm::Set(Some(transcript::EventRole::USER)),
        agent_path: sea_orm::Set(String::new()),
        text: sea_orm::Set(Some(text.to_string())),
        content_ref: sea_orm::Set(None),
        content_digest: sea_orm::Set(None),
        meta: sea_orm::Set(meta),
        input_tokens: sea_orm::Set(None),
        output_tokens: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 session_events 行失败: {e}"));
}

/// executor 期B B2 注锚形态（USER MESSAGE codec 行 meta.parts InlineData）。
fn anchor_meta(id: Uuid) -> serde_json::Value {
    serde_json::json!({
        "parts": [{
            "mime_type": "image/png",
            "data": [],
            "uri": format!("adk-attachment://{id}"),
            "annotations": { "fileId": id.to_string(), "mime": "image/png", "size": 1 }
        }]
    })
}

#[tokio::test]
async fn session_reader_read_allows_session_bound_collaborator() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (svc, tenant, owner, db, team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let session_id = seed_session(&db, tenant, owner, team).await;
    let png = b"\x89PNG\r\n\x1a\ng6-bound".to_vec();
    // 会话绑定行（工具产物 store_edited / 工作区抄送形态）：session_id 非空直取归属
    let ack = svc
        .store(
            tenant,
            owner,
            Some(session_id),
            "vision-crop.png",
            png.clone(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&ack.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    // 可读者（归属会话命中）→ 放行，字节/mime/文件名完整
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_check = calls.clone();
    let allow = move |sid: Uuid| -> CheckFuture {
        let calls = calls_for_check.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(sid == session_id)
        })
    };
    let (bytes, mime, filename) = svc
        .read_with_filename_for_session_reader(collab, false, id, &allow)
        .await
        .unwrap_or_else(|e| panic!("归属会话可读者应放行: {e}"));
    assert_eq!(bytes, png);
    assert_eq!(mime, "image/png");
    assert_eq!(filename, "vision-crop.png");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "归属会话恰判定一次");
    // 不可读者（回调 false）→ 403
    let deny = |_sid: Uuid| -> CheckFuture { Box::pin(async { Ok(false) }) };
    let err = svc
        .read_with_filename_for_session_reader(collab, false, id, &deny)
        .await;
    assert!(
        matches!(&err, Err(util::AppError::Forbidden)),
        "会话不可读应 403：{err:?}"
    );
    // 属主 / 平台管理员直读：不触会话判定回调（与 read 同路零额外判定）
    let owner_calls = Arc::new(AtomicUsize::new(0));
    let owner_calls_for_check = owner_calls.clone();
    let should_not_run = move |_sid: Uuid| -> CheckFuture {
        let calls = owner_calls_for_check.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(false)
        })
    };
    let (bytes, _, _) = svc
        .read_with_filename_for_session_reader(owner, false, id, &should_not_run)
        .await
        .unwrap_or_else(|e| panic!("属主直读应放行: {e}"));
    assert_eq!(bytes, png);
    let (bytes, _, _) = svc
        .read_with_filename_for_session_reader(collab, true, id, &should_not_run)
        .await
        .unwrap_or_else(|e| panic!("平台管理员直读应放行: {e}"));
    assert_eq!(bytes, png);
    assert_eq!(
        owner_calls.load(Ordering::SeqCst),
        0,
        "属主/管理员直读不触会话判定"
    );
}

#[tokio::test]
async fn session_reader_reverse_lookup_anchors_and_rejects_spoofed_text() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (svc, tenant, owner, db, team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let bound_session = seed_session(&db, tenant, owner, team).await;
    let other_session = seed_session(&db, tenant, owner, team).await;
    let png = b"\x89PNG\r\n\x1a\ng6-upload".to_vec();
    // HTTP 上传形态：session_id = NULL（uploads 路由 store(…, None, …)）
    let ack = svc
        .store(tenant, owner, None, "shot.png", png.clone())
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&ack.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let note = format!("[附件 file {id}: image/png]");

    // ① 孤儿（无任何会话引用）→ 归属会话集空 → 403，不触回调
    let orphan_calls = Arc::new(AtomicUsize::new(0));
    let orphan_calls_for_check = orphan_calls.clone();
    let always_true = move |_sid: Uuid| -> CheckFuture {
        let calls = orphan_calls_for_check.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })
    };
    let err = svc
        .read_with_filename_for_session_reader(collab, false, id, &always_true)
        .await;
    assert!(
        matches!(&err, Err(util::AppError::Forbidden)),
        "孤儿附件维持 403：{err:?}"
    );
    assert_eq!(
        orphan_calls.load(Ordering::SeqCst),
        0,
        "孤儿无候选会话，不触判定"
    );

    // ② 伪造文本行：用户可自写同形 `[附件 file …]` 标记（无 meta 可信锚）→ 不构成归属
    seed_user_message_row(
        &db,
        tenant,
        other_session,
        1,
        &note,
        Some(serde_json::json!({ "parts": [] })),
    )
    .await;
    // 同形文本但 meta 锚指向其它 fileId → 亦不命中
    let other_id = Uuid::now_v7();
    seed_user_message_row(
        &db,
        tenant,
        other_session,
        2,
        &note,
        Some(anchor_meta(other_id)),
    )
    .await;
    let err = svc
        .read_with_filename_for_session_reader(collab, false, id, &always_true)
        .await;
    assert!(
        matches!(&err, Err(util::AppError::Forbidden)),
        "伪造文本/错锚不构成归属：{err:?}"
    );
    assert_eq!(orphan_calls.load(Ordering::SeqCst), 0, "伪造行不进候选会话");

    // ③ 正常注锚行（executor 形态：text 含标记 + meta InlineData 锚）→ 归属命中
    seed_user_message_row(&db, tenant, bound_session, 1, &note, Some(anchor_meta(id))).await;
    let candidate_calls = Arc::new(AtomicUsize::new(0));
    let candidate_calls_for_check = candidate_calls.clone();
    let allow_bound = move |sid: Uuid| -> CheckFuture {
        let calls = candidate_calls_for_check.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(sid == bound_session)
        })
    };
    let (bytes, mime, filename) = svc
        .read_with_filename_for_session_reader(collab, false, id, &allow_bound)
        .await
        .unwrap_or_else(|e| panic!("可信锚归属会话可读者应放行: {e}"));
    assert_eq!(bytes, png);
    assert_eq!(mime, "image/png");
    assert_eq!(filename, "shot.png");
    assert_eq!(
        candidate_calls.load(Ordering::SeqCst),
        1,
        "仅可信锚命中的会话进候选（other_session 伪造行被过滤）"
    );
}

#[tokio::test]
async fn session_reader_read_ignores_non_user_and_non_message_rows() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (svc, tenant, owner, db, team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let session_id = seed_session(&db, tenant, owner, team).await;
    let png = b"\x89PNG\r\n\x1a\ng6-kind".to_vec();
    let ack = svc
        .store(tenant, owner, None, "shot.png", png)
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&ack.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let note = format!("[附件 file {id}: image/png]");
    // 锚只认 USER MESSAGE 行：ASSISTANT 行/非 MESSAGE kind 上的同形 meta 不构成归属
    {
        use sea_orm::ActiveModelTrait;
        for (ordinal, kind, role) in [
            (
                1_i64,
                transcript::EventKind::MESSAGE,
                transcript::EventRole::ASSISTANT,
            ),
            (
                2,
                transcript::EventKind::TOOL_RESULT,
                transcript::EventRole::TOOL,
            ),
        ] {
            db_entities::session_events::ActiveModel {
                session_id: sea_orm::Set(session_id),
                tenant_id: sea_orm::Set(tenant),
                ordinal: sea_orm::Set(ordinal),
                kind: sea_orm::Set(kind),
                role: sea_orm::Set(Some(role)),
                agent_path: sea_orm::Set(String::new()),
                text: sea_orm::Set(Some(note.clone())),
                content_ref: sea_orm::Set(None),
                content_digest: sea_orm::Set(None),
                meta: sea_orm::Set(Some(anchor_meta(id))),
                input_tokens: sea_orm::Set(None),
                output_tokens: sea_orm::Set(None),
                created_at: sea_orm::Set(chrono::Utc::now()),
            }
            .insert(db.conn())
            .await
            .unwrap_or_else(|e| panic!("插 session_events 行失败: {e}"));
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_check = calls.clone();
    let allow = move |_sid: Uuid| -> CheckFuture {
        let calls = calls_for_check.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })
    };
    let err = svc
        .read_with_filename_for_session_reader(collab, false, id, &allow)
        .await;
    assert!(
        matches!(&err, Err(util::AppError::Forbidden)),
        "非 USER MESSAGE 行锚不构成归属：{err:?}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "非 USER MESSAGE 行不进候选"
    );
}

// ---------------------------------------------------------------------------
// item 316 G7（T-1）：origin/display_name/team_id 落库 + is_readable_by 单源 +
// G2 非图锚 / STEER 扫描 / 绑定短路
// ---------------------------------------------------------------------------

/// T-1：`store_with_origin` 三列落库（origin/team_id/display_name 保大小写、空白折 '_'）；
/// `store` 薄包装默认 origin=1（ORIGIN_UPLOAD）；`capture_workspace_file` 写 origin=3。
#[tokio::test]
async fn store_with_origin_persists_three_columns_and_store_defaults_upload() {
    use attachments::artifact::{ORIGIN_UPLOAD, ORIGIN_VISION_ARTIFACT, ORIGIN_WORKSPACE_ARTIFACT};
    use sea_orm::EntityTrait;
    let (svc, tenant, owner, db, team) = setup_full().await;

    let ack = svc
        .store_with_origin(
            ORIGIN_VISION_ARTIFACT,
            Some(team),
            tenant,
            owner,
            None,
            "My Report.PNG",
            b"\x89PNG\r\n\x1a\norigin".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("store_with_origin 失败: {e}"));
    let id = Uuid::parse_str(&ack.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let row = db_entities::attachments::Entity::find_by_id(id)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查行失败: {e}"))
        .unwrap_or_else(|| panic!("行应存在"));
    assert_eq!(row.origin, ORIGIN_VISION_ARTIFACT, "origin 写入");
    assert_eq!(row.team_id, Some(team), "team_id 写入");
    assert_eq!(
        row.display_name.as_deref(),
        Some("My_Report.PNG"),
        "display_name = sanitize 后原名（大小写保真、空白折 '_'）"
    );
    assert!(
        row.object_key.contains("/my_report.png"),
        "对象 key 仍小写化（normalize_key 既有口径）：{}",
        row.object_key
    );

    // store 薄包装：默认 ORIGIN_UPLOAD、team_id NULL
    let ack2 = svc
        .store(
            tenant,
            owner,
            None,
            "plain.png",
            b"\x89PNG\r\n\x1a\nx".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("store 失败: {e}"));
    let id2 = Uuid::parse_str(&ack2.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let row2 = db_entities::attachments::Entity::find_by_id(id2)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查行失败: {e}"))
        .unwrap_or_else(|| panic!("行应存在"));
    assert_eq!(row2.origin, ORIGIN_UPLOAD, "store 默认 origin=1");
    assert_eq!(row2.team_id, None, "store 默认 team_id NULL");
    assert_eq!(row2.display_name.as_deref(), Some("plain.png"));

    // 工作区产物抄送（B-3）：origin=3
    let root = std::env::temp_dir().join(format!("adk-g7-ws-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("建目录失败: {e}"));
    std::fs::write(root.join("out.txt"), b"workspace artifact")
        .unwrap_or_else(|e| panic!("写工作区文件失败: {e}"));
    let ack3 = svc
        .capture_workspace_file(tenant, owner, None, root.as_path(), "out.txt")
        .await
        .unwrap_or_else(|e| panic!("capture_workspace_file 失败: {e}"));
    let id3 = Uuid::parse_str(&ack3.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let row3 = db_entities::attachments::Entity::find_by_id(id3)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查行失败: {e}"))
        .unwrap_or_else(|| panic!("行应存在"));
    assert_eq!(
        row3.origin, ORIGIN_WORKSPACE_ARTIFACT,
        "工作区抄送 origin=3"
    );
}

/// T-1：读路径展示名优先 `display_name`（D-316-10）；display_name 为 NULL 的存量行
/// 回落对象 key 末段（小写）。
#[tokio::test]
async fn read_with_filename_prefers_display_name_and_falls_back_to_key_segment() {
    use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel};
    let (svc, tenant, owner, db, _team) = setup_full().await;
    let ack = svc
        .store(
            tenant,
            owner,
            None,
            "My Photo.PNG",
            b"\x89PNG\r\n\x1a\ndn".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let id = Uuid::parse_str(&ack.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let (_, _, filename) = svc
        .read_with_filename(owner, false, id)
        .await
        .unwrap_or_else(|e| panic!("读失败: {e}"));
    assert_eq!(
        filename, "My_Photo.PNG",
        "展示名优先 display_name（大小写保真）"
    );

    // 模拟存量行 display_name=NULL → 回落对象 key 末段（小写）
    let row = db_entities::attachments::Entity::find_by_id(id)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查行失败: {e}"))
        .unwrap_or_else(|| panic!("行应存在"));
    let mut am = row.into_active_model();
    am.display_name = sea_orm::Set(None);
    am.update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("置空 display_name 失败: {e}"));
    let (_, _, fallback) = svc
        .read_with_filename(owner, false, id)
        .await
        .unwrap_or_else(|e| panic!("读失败: {e}"));
    assert_eq!(fallback, "my_photo.png", "NULL 回落 key 末段（小写）");
}

/// T-1：`is_readable_by` 与 `read_with_filename_for_session_reader` 逐格等价
/// （owner / admin / 绑定会话协作者 / 锚定图 / 锚定非图 / 伪造文本 / 孤儿）。
#[tokio::test]
async fn is_readable_by_matches_session_reader_read_per_cell() {
    use sea_orm::EntityTrait;
    use std::sync::Arc;
    let (svc, tenant, owner, db, team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let bound_session = seed_session(&db, tenant, owner, team).await;
    let anchor_session = seed_session(&db, tenant, owner, team).await;

    // 绑定行
    let bound = svc
        .store(
            tenant,
            owner,
            Some(bound_session),
            "bound.png",
            b"\x89PNG\r\n\x1a\nb".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let bound_id = Uuid::parse_str(&bound.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    // 上传行（图锚定在 anchor_session）
    let anchored = svc
        .store(
            tenant,
            owner,
            None,
            "anchored.png",
            b"\x89PNG\r\n\x1a\na".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let anchored_id = Uuid::parse_str(&anchored.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    // 上传行（非图 PDF，无锚）
    let pdf = svc
        .store(
            tenant,
            owner,
            None,
            "doc.pdf",
            b"%PDF-1.7 unanchored".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let pdf_id = Uuid::parse_str(&pdf.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    // 孤儿上传行（无锚无绑定）
    let orphan = svc
        .store(
            tenant,
            owner,
            None,
            "orphan.png",
            b"\x89PNG\r\n\x1a\no".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let orphan_id = Uuid::parse_str(&orphan.id).unwrap_or_else(|e| panic!("id 解析: {e}"));

    let note_img = format!("[附件 file {anchored_id}: image/png]");
    seed_user_message_row(
        &db,
        tenant,
        anchor_session,
        1,
        &note_img,
        Some(anchor_meta(anchored_id)),
    )
    .await;
    // 伪造文本行（PDF 同形标记但无 meta 锚）→ 不放行
    let note_pdf = format!("[附件 file {pdf_id}: application/pdf]");
    seed_user_message_row(
        &db,
        tenant,
        anchor_session,
        2,
        &note_pdf,
        Some(serde_json::json!({ "parts": [] })),
    )
    .await;

    let allow_both = {
        let (b, a) = (bound_session, anchor_session);
        move |sid: Uuid| -> CheckFuture { Box::pin(async move { Ok(sid == b || sid == a) }) }
    };
    let deny_all = |_sid: Uuid| -> CheckFuture { Box::pin(async { Ok(false) }) };

    // 逐格：(行 id, requester, admin, check, 期望可读)
    type CheckRef = Arc<dyn Fn(Uuid) -> CheckFuture + Send + Sync>;
    let allow_both_ref: CheckRef = Arc::new(allow_both);
    let deny_ref: CheckRef = Arc::new(deny_all);
    let cells: Vec<(&str, Uuid, Uuid, bool, CheckRef, bool)> = vec![
        ("owner", bound_id, owner, false, deny_ref.clone(), true),
        ("admin", bound_id, collab, true, deny_ref.clone(), true),
        (
            "bound-collab-allow",
            bound_id,
            collab,
            false,
            allow_both_ref.clone(),
            true,
        ),
        (
            "bound-collab-deny",
            bound_id,
            collab,
            false,
            deny_ref.clone(),
            false,
        ),
        (
            "anchor-img-collab",
            anchored_id,
            collab,
            false,
            allow_both_ref.clone(),
            true,
        ),
        (
            "anchor-img-deny",
            anchored_id,
            collab,
            false,
            deny_ref.clone(),
            false,
        ),
        (
            "unanchored-pdf-collab",
            pdf_id,
            collab,
            false,
            allow_both_ref.clone(),
            false,
        ),
        (
            "orphan-collab",
            orphan_id,
            collab,
            false,
            allow_both_ref.clone(),
            false,
        ),
        (
            "owner-orphan",
            orphan_id,
            owner,
            false,
            deny_ref.clone(),
            true,
        ),
    ];
    for (name, att_id, requester, admin, check, expect_ok) in cells {
        let row = db_entities::attachments::Entity::find_by_id(att_id)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("[{name}] 查行失败: {e}"))
            .unwrap_or_else(|| panic!("[{name}] 行应存在"));
        let readable = svc
            .is_readable_by(requester, admin, &row, check.as_ref())
            .await
            .unwrap_or_else(|e| panic!("[{name}] is_readable_by 出错: {e}"));
        assert_eq!(readable, expect_ok, "[{name}] is_readable_by 判定");
        let read_res = svc
            .read_with_filename_for_session_reader(requester, admin, att_id, check.as_ref())
            .await;
        assert_eq!(
            read_res.is_ok(),
            expect_ok,
            "[{name}] read_with_filename_for_session_reader 与 is_readable_by 必须逐格等价"
        );
    }
}

/// T-1/G2：非图 InlineData 锚（meta `{mime_type, data, annotations.fileId}`）命中；
/// `functionResponse.inline_data[]` 顶层无 mime_type/data 形态不命中。
#[tokio::test]
async fn non_image_inline_anchor_hits_and_function_response_shape_does_not() {
    let (svc, tenant, owner, db, team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let session_id = seed_session(&db, tenant, owner, team).await;
    let pdf = svc
        .store(tenant, owner, None, "doc.pdf", b"%PDF-1.7 g2".to_vec())
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let pdf_id = Uuid::parse_str(&pdf.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let note = format!("[附件 file {pdf_id}: application/pdf]");
    let non_image_meta = serde_json::json!({
        "parts": [{
            "mime_type": "application/pdf",
            "data": "JVBERi0=",
            "annotations": {
                "fileId": pdf_id.to_string(),
                "mime": "application/pdf",
                "size": 11,
                "digest": "00"
            }
        }]
    });

    // ① 只有 functionResponse 包裹形态（顶层无 mime_type/data）→ 不命中
    let fr_meta = serde_json::json!({
        "parts": [{
            "functionResponse": {
                "name": "tool",
                "response": { "inline_data": [{
                    "mime_type": "application/pdf",
                    "data": "JVBERi0=",
                    "annotations": { "fileId": pdf_id.to_string() }
                }] }
            }
        }]
    });
    seed_user_message_row(&db, tenant, session_id, 1, &note, Some(fr_meta)).await;
    let allow = move |sid: Uuid| -> CheckFuture { Box::pin(async move { Ok(sid == session_id) }) };
    let readable = svc
        .is_readable_by(collab, false, &row_of(&db, pdf_id).await, &allow)
        .await
        .unwrap_or_else(|e| panic!("is_readable_by 出错: {e}"));
    assert!(!readable, "functionResponse.inline_data 顶层形态不构成归属");

    // ② 非图 InlineData 锚形态（G2）→ 命中
    seed_user_message_row(&db, tenant, session_id, 2, &note, Some(non_image_meta)).await;
    let readable = svc
        .is_readable_by(collab, false, &row_of(&db, pdf_id).await, &allow)
        .await
        .unwrap_or_else(|e| panic!("is_readable_by 出错: {e}"));
    assert!(readable, "非图 InlineData 锚命中 → 会话可读者放行（G2）");
}

async fn row_of(db: &db_core::Database, id: Uuid) -> db_entities::attachments::Model {
    use sea_orm::EntityTrait;
    db_entities::attachments::Entity::find_by_id(id)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查行失败: {e}"))
        .unwrap_or_else(|| panic!("行应存在"))
}

/// T-1/G2-b：`session_ids_of_row` kind 扫描扩为 MESSAGE ∪ STEER（ANCHOR_SCAN_KINDS）；
/// STEER 行锚命中；非 USER 的 STEER 行不命中；**绑定短路**：绑定不可读会话时
/// 即使锚在可读会话也不叠加（读路径 403，与列表不变式一致）。
#[tokio::test]
async fn session_ids_scan_steer_rows_and_binding_short_circuits() {
    let (svc, tenant, owner, db, team) = setup_full().await;
    let collab = seed_second_user(&db, tenant).await;
    let steer_session = seed_session(&db, tenant, owner, team).await;
    let bound_session = seed_session(&db, tenant, owner, team).await;
    let readable_session = seed_session(&db, tenant, owner, team).await;

    // STEER + USER 行锚（G2-b）→ 命中
    let steer_att = svc
        .store(tenant, owner, None, "steer.pdf", b"%PDF-1.7 steer".to_vec())
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let steer_id = Uuid::parse_str(&steer_att.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let steer_meta = serde_json::json!({
        "parts": [{
            "mime_type": "application/pdf",
            "data": "JVBERi0=",
            "annotations": { "fileId": steer_id.to_string(), "mime": "application/pdf", "size": 13 }
        }]
    });
    seed_event_row(
        &db,
        tenant,
        steer_session,
        1,
        transcript::EventKind::STEER,
        transcript::EventRole::USER,
        &format!("[附件 file {steer_id}: application/pdf]"),
        Some(steer_meta),
    )
    .await;
    let allow_steer =
        move |sid: Uuid| -> CheckFuture { Box::pin(async move { Ok(sid == steer_session) }) };
    let readable = svc
        .is_readable_by(collab, false, &row_of(&db, steer_id).await, &allow_steer)
        .await
        .unwrap_or_else(|e| panic!("is_readable_by 出错: {e}"));
    assert!(readable, "STEER USER 行锚命中 → 会话可读者放行（G2-b）");

    // 非 USER 的 STEER 行（role=ASSISTANT）→ 不命中
    let steer_att2 = svc
        .store(
            tenant,
            owner,
            None,
            "steer2.pdf",
            b"%PDF-1.7 steer2".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let steer_id2 = Uuid::parse_str(&steer_att2.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let steer_meta2 = serde_json::json!({
        "parts": [{
            "mime_type": "application/pdf",
            "data": "JVBERi0=",
            "annotations": { "fileId": steer_id2.to_string(), "mime": "application/pdf", "size": 14 }
        }]
    });
    seed_event_row(
        &db,
        tenant,
        steer_session,
        2,
        transcript::EventKind::STEER,
        transcript::EventRole::ASSISTANT,
        &format!("[附件 file {steer_id2}: application/pdf]"),
        Some(steer_meta2),
    )
    .await;
    let readable = svc
        .is_readable_by(collab, false, &row_of(&db, steer_id2).await, &allow_steer)
        .await
        .unwrap_or_else(|e| panic!("is_readable_by 出错: {e}"));
    assert!(!readable, "非 USER 的 STEER 行不命中");

    // 绑定短路：绑定到不可读 bound_session，锚写在可读 readable_session
    let bound_att = svc
        .store(
            tenant,
            owner,
            Some(bound_session),
            "bound.pdf",
            b"%PDF-1.7 bound".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let bound_id = Uuid::parse_str(&bound_att.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    let bound_meta = serde_json::json!({
        "parts": [{
            "mime_type": "application/pdf",
            "data": "JVBERi0=",
            "annotations": { "fileId": bound_id.to_string(), "mime": "application/pdf", "size": 13 }
        }]
    });
    seed_event_row(
        &db,
        tenant,
        readable_session,
        1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        &format!("[附件 file {bound_id}: application/pdf]"),
        Some(bound_meta),
    )
    .await;
    let allow_readable_only =
        move |sid: Uuid| -> CheckFuture { Box::pin(async move { Ok(sid == readable_session) }) };
    let readable = svc
        .is_readable_by(
            collab,
            false,
            &row_of(&db, bound_id).await,
            &allow_readable_only,
        )
        .await
        .unwrap_or_else(|e| panic!("is_readable_by 出错: {e}"));
    assert!(
        !readable,
        "绑定短路：session_id 非空只返回绑定会话，不叠加锚（读路径 403 同口径）"
    );
    let err = svc
        .read_with_filename_for_session_reader(collab, false, bound_id, &allow_readable_only)
        .await;
    assert!(
        matches!(&err, Err(util::AppError::Forbidden)),
        "绑定不可读会话 + 锚在可读会话 → 读路径 403：{err:?}"
    );
}

/// 夹具：任意 kind/role 的 session_events 行。
#[allow(clippy::too_many_arguments)]
async fn seed_event_row(
    db: &db_core::Database,
    tenant: Uuid,
    session_id: Uuid,
    ordinal: i64,
    kind: i16,
    role: i16,
    text: &str,
    meta: Option<serde_json::Value>,
) {
    use sea_orm::ActiveModelTrait;
    db_entities::session_events::ActiveModel {
        session_id: sea_orm::Set(session_id),
        tenant_id: sea_orm::Set(tenant),
        ordinal: sea_orm::Set(ordinal),
        kind: sea_orm::Set(kind),
        role: sea_orm::Set(Some(role)),
        agent_path: sea_orm::Set(String::new()),
        text: sea_orm::Set(Some(text.to_string())),
        content_ref: sea_orm::Set(None),
        content_digest: sea_orm::Set(None),
        meta: sea_orm::Set(meta),
        input_tokens: sea_orm::Set(None),
        output_tokens: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 session_events 行失败: {e}"));
}

/// T-1：`is_associated_with_readable_session`（CollabArm 关联判定）——属主行须
/// 命中可读归属会话才 true（**不含属主直通短路**）；孤儿/不可读会话 → false。
#[tokio::test]
async fn associated_with_readable_session_requires_readable_anchor() {
    let (svc, tenant, owner, db, team) = setup_full().await;
    let session_id = seed_session(&db, tenant, owner, team).await;
    let anchored = svc
        .store(
            tenant,
            owner,
            None,
            "assoc.png",
            b"\x89PNG\r\n\x1a\nassoc".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let anchored_id = Uuid::parse_str(&anchored.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    seed_user_message_row(
        &db,
        tenant,
        session_id,
        1,
        &format!("[附件 file {anchored_id}: image/png]"),
        Some(anchor_meta(anchored_id)),
    )
    .await;
    let allow = move |sid: Uuid| -> CheckFuture { Box::pin(async move { Ok(sid == session_id) }) };
    let deny = |_sid: Uuid| -> CheckFuture { Box::pin(async { Ok(false) }) };
    let row = row_of(&db, anchored_id).await;
    assert!(
        svc.is_associated_with_readable_session(&row, &allow)
            .await
            .unwrap_or_else(|e| panic!("判定出错: {e}")),
        "锚定于可读会话 → CollabArm 成立"
    );
    assert!(
        !svc.is_associated_with_readable_session(&row, &deny)
            .await
            .unwrap_or_else(|e| panic!("判定出错: {e}")),
        "归属会话不可读 → CollabArm 不成立（属主直通不参与本判定）"
    );
    // 孤儿（无锚无绑定）→ 无归属会话 → false
    let orphan = svc
        .store(
            tenant,
            owner,
            None,
            "orphan-assoc.png",
            b"\x89PNG\r\n\x1a\norphan".to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("上传失败: {e}"));
    let orphan_id = Uuid::parse_str(&orphan.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
    assert!(
        !svc.is_associated_with_readable_session(&row_of(&db, orphan_id).await, &allow)
            .await
            .unwrap_or_else(|e| panic!("判定出错: {e}")),
        "孤儿无归属会话 → false"
    );
}
