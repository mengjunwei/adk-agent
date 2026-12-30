//! 视觉四工具 run 级端到端（视觉四工具可用性修复——QA 三轮真机 blocked 面的
//! 离线复刻）：贴图 run → 模型**不带 fileId** 调 vision_describe（缺陷原始形态）
//! → 缺省解析会话最近一张图（codec 行锚）→ 描述成功回灌 → 终答收口。
//!
//! 全真链面：真 DbModelSource 三级解析（vision 建档）+ 真归一化/注锚/codec 落库
//! （user_content_of 主链）+ 真工具装配（register_vision_tools → deps.tools）+
//! 全局 mock LLM（install_default，不出网——ProviderFactory test-support 分支）。
//! 断言四件：修法 ②（模型请求携带 [附件 file …] 元数据行）、缺省解析（描述
//! 请求带图 = 描述成功的前置）、工具结果回灌（FR answer 在第三轮请求历史中）、
//! 零 RunError。feature 门控：`cargo test -p server-core --features vision`。
#![cfg(feature = "vision")]

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Content, Part};
use agent::{AgentDeps, RunInput, StaticToolset};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct KProvider;
impl util::crypto::KeyProvider for KProvider {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

fn png_bytes(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(w, h, image::Rgba(rgba))
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap_or_else(|e| panic!("png 编码: {e}"));
    buf.into_inner()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vision_describe_without_file_id_resolves_latest_pasted_image_in_run() {
    let dir = std::env::temp_dir().join(format!("adk-vision-e2e-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let dsn = format!(
        "sqlite://{}?mode=rwc",
        dir.join("t.db").display().to_string().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("db: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("migrate: {e}"));

    // ── 组织基座 + 会话 + 视觉建档（provider + vision:true 模型，会话挂 provider）──
    let org = db_entities::fixtures::seed_org_new(db.conn(), false).await;
    let tenant = org.tenant;
    let user = org.owner;
    let project =
        db_entities::fixtures::seed_project(db.conn(), org.tenant, org.team, org.owner).await;
    let provider_row =
        db_entities::fixtures::seed_provider(db.conn(), org.tenant, org.team, org.owner).await;
    let session = Uuid::now_v7();
    let now = chrono::Utc::now();
    db_entities::sessions::ActiveModel {
        id: Set(session),
        tenant_id: Set(tenant),
        owner_user_id: Set(user),
        team_id: Set(org.team),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        project_id: Set(project),
        provider_id: Set(provider_row),
        title: Set(Some("vision-e2e".into())),
        model_id: Set(None),
        settings: Set(Some(serde_json::json!({"approvalPolicy": "auto_approve"}))),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("session 行: {e}"));
    let provider_id = Uuid::now_v7();
    let sealed = util::crypto::envelope::seal(
        &[7u8; 32],
        b"sk-vision-e2e",
        &llm::api_key_aad(tenant, provider_id),
    )
    .unwrap_or_else(|e| panic!("seal: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(provider_id),
        tenant_id: Set(tenant),
        name: Set("vision-e2e-prov".into()),
        protocol: Set(1),
        base_url: Set("https://vision-e2e.example.test/v1".into()),
        api_key_enc: Set(Some(sealed)),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(org.team),
        visibility: Set(1),
        owner_user_id: Set(user),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("prov: {e}"));
    let model_id = Uuid::now_v7();
    db_entities::llm_models::ActiveModel {
        id: Set(model_id),
        tenant_id: Set(tenant),
        provider_id: Set(provider_id),
        model_key: Set("vision-e2e-mock".into()),
        display_name: Set("视觉 e2e mock".into()),
        capabilities: Set(Some(serde_json::json!({
            "context_window": 64_000u64,
            "vision": true,
            "thinking": true,
        }))),
        default_chat_model_id: Set(Some(model_id)),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("model: {e}"));

    // ── deps.tools = 真视觉工具集（域装配同款 register_vision_tools）──
    let artifacts = Arc::new(attachments::artifact::ArtifactService::new(
        transcript::storage::ObjectStorage::new(&config::StorageSection {
            backend: "local".into(),
            endpoint: dir.join("obj").display().to_string(),
            bucket: String::new(),
            ..Default::default()
        })
        .unwrap_or_else(|e| panic!("storage: {e}")),
        db.clone(),
    ));
    let resolver = Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
        db.clone(),
        Arc::new(KProvider),
    ))));
    let vision_deps = Arc::new(server_core::vision_tools::VisionToolDeps::new(
        Arc::clone(&artifacts),
        resolver,
        db.clone(),
    ));
    let mut reg = tools::ToolRegistry::new().with_name("vision-e2e-tools");
    server_core::vision_tools::register_vision_tools(&mut reg, Arc::clone(&vision_deps));

    let scfg = config::StorageSection {
        backend: "local".into(),
        endpoint: dir.join("obj2").display().to_string(),
        bucket: String::new(),
        ..Default::default()
    };
    let s1 = transcript::storage::ObjectStorage::new(&scfg).unwrap_or_else(|e| panic!("s1: {e}"));
    let s2 = transcript::storage::ObjectStorage::new(&scfg).unwrap_or_else(|e| panic!("s2: {e}"));
    let source = llm::DbModelSource::new(db.clone(), Arc::new(KProvider));
    let deps = Arc::new(AgentDeps {
        db: db.clone(),
        transcript: Arc::new(transcript::TranscriptStore::new(db.clone(), s1)),
        sessions: Arc::new(session::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), s2),
        )),
        resolver: Arc::new(llm::ModelResolver::new(Arc::new(source))),
        tools: Arc::new(StaticToolset::new(Arc::new(reg))),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            2048,
            util::redact::Redactor::new(),
        )),
        approvals: None,
        lease_store: Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
        approval_timeout: Duration::from_secs(30),
        window_slot: None,
        board: None,
        subagent: Arc::new(agent::SubagentSlot::empty()),
        durable_runs: None,
        memory: None,
        audit: None,
        workspace: None,
    });

    // ── mock 三轮脚本：① FC vision_describe（无 fileId——缺陷形态）②描述回答
    //（工具内 describer 消费）③ 终答收口 ──
    let fc_turn = {
        let mut c = Content::new("model");
        c.parts.push(Part::FunctionCall {
            name: "vision_describe".into(),
            args: serde_json::json!({ "prompt": "图里是什么？" }),
            id: Some("call-vision-e2e".into()),
            thought_signature: None,
        });
        let mut r = adk_core::LlmResponse::new(c);
        r.turn_complete = true;
        r
    };
    let describe_turn = {
        let mut r =
            adk_core::LlmResponse::new(Content::new("model").with_text("图中是一个纯色方块"));
        r.turn_complete = true;
        r
    };
    let final_turn = {
        let mut r = adk_core::LlmResponse::new(
            Content::new("model").with_text("已描述：图中是一个纯色方块"),
        );
        r.turn_complete = true;
        r
    };
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "vision-e2e-llm",
        vec![vec![fc_turn], vec![describe_turn], vec![final_turn]],
    ));
    llm::test_support::install_default(mock.clone() as Arc<dyn adk_core::Llm>);

    // ── 原生内核装配（[vision].enabled 开——防线工厂 + 能力位同款双层）──
    let mut cfg = config::AppConfig::default();
    cfg.vision.enabled = true;
    let bus = bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(1024)));
    let run_file = dir.join("e2e-runs.db");
    let url = format!(
        "sqlite://{}?mode=rwc",
        run_file.display().to_string().replace('\\', "/")
    );
    let shutdown = CancellationToken::new();
    let rt = server_core::native_setup::assemble_native_kernel(
        &cfg,
        &bus,
        deps,
        Some(&url),
        shutdown.clone(),
    )
    .await
    .unwrap_or_else(|e| panic!("assemble: {e}"))
    .unwrap_or_else(|| panic!("装配必须返回 Some(NativeRuntime)"));

    let mut rx = bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    // ── 贴图 run（owner 主流程：先上传入库 → run 引用附件 id——归一化/注锚/
    // codec 落库全真链）──
    let png = png_bytes(4, 4, [10, 20, 30, 255]);
    let ack = artifacts
        .store(tenant, user, None, "pasted.png", png.clone())
        .await
        .unwrap_or_else(|e| panic!("上传: {e}"));
    let attachment_id = Uuid::parse_str(&ack.id).unwrap_or_else(|e| panic!("ack id: {e}"));
    let input = RunInput {
        run_id: Uuid::now_v7().to_string(),
        trace_id: "t-vision-e2e".into(),
        messages: vec![wire::dto::RunMessage {
            role: "user".into(),
            text: "看这张图".into(),
        }],
        attachments: vec![attachments::AttachmentInput {
            id: attachment_id,
            filename: String::new(),
            mime_type: "image/png".into(),
            bytes: png,
        }],
        model_override: None,
        thinking: false,
    };
    rt.control
        .submit(
            tenant,
            org.team,
            user,
            session,
            &input,
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    let mut finished = false;
    let mut saw_error = None;
    let _ = tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(ev) = rx.recv().await {
            match ev {
                wire::SseEvent::RunFinished { .. } => {
                    finished = true;
                    break;
                }
                wire::SseEvent::RunError { envelope, .. } => {
                    saw_error = Some(envelope.message);
                    break;
                }
                _ => {}
            }
        }
    })
    .await;
    assert!(saw_error.is_none(), "run 零 RunError：{saw_error:?}");
    assert!(finished, "run 收口 RunFinished");

    // ── 断言面 ──
    let reqs = mock.recorded();
    assert_eq!(
        reqs.len(),
        3,
        "恰三轮模型调用（主 FC / 工具内 describer / 终答）：{}",
        reqs.len()
    );
    // 修法 ②：第一轮请求携带 [附件 file …] 元数据行（模型可见 fileId 面）+ 图
    let note = reqs[0]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .find_map(|p| match p {
            Part::Text { text } if text.starts_with("[附件 file ") => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("第一轮请求应携带附件元数据行"));
    assert!(
        note.contains(&attachment_id.to_string()),
        "元数据行携带贴图 fileId：{note}"
    );
    assert!(
        reqs[0].contents.iter().any(|c| c.parts.iter().any(
            |p| matches!(p, Part::InlineData { mime_type, .. } if mime_type.starts_with("image/"))
        )),
        "第一轮请求携带图片 InlineData"
    );
    // 缺省解析成功的前置证据：第二轮（工具内 describer）请求带图
    assert!(
        reqs[1].contents.iter().any(|c| c.parts.iter().any(
            |p| matches!(p, Part::InlineData { mime_type, .. } if mime_type.starts_with("image/"))
        )),
        "describer 请求携带图像（缺省解析已取到贴图字节）"
    );
    // 工具结果回灌：第三轮请求历史含 vision_describe FR 且 answer 在场
    let fr_ok = reqs[2].contents.iter().any(|c| {
        c.parts.iter().any(|p| match p {
            Part::FunctionResponse {
                function_response, ..
            } => {
                function_response.name == "vision_describe"
                    && function_response
                        .response
                        .to_string()
                        .contains("图中是一个纯色方块")
            }
            _ => false,
        })
    });
    assert!(fr_ok, "终答轮历史应含 describe 工具成功结果");
    // codec 行锚在库（缺省解析的数据源面自证——贴图 run 真落了锚）
    let anchored = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("events: {e}"))
        .into_iter()
        .any(|r| {
            r.meta
                .and_then(|m| m.get("parts").cloned())
                .map(|p| p.to_string().contains(&attachment_id.to_string()))
                .unwrap_or(false)
        });
    assert!(
        anchored,
        "贴图 user 轮 codec 行带 fileId 锚（缺省解析数据源）"
    );

    llm::test_support::reset_default();
    shutdown.cancel();
    drop(rx);
    drop(rt);
    db.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}
