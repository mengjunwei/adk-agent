//! item 186 期A「真链」验证（owner 验收增补：视觉只走远程供应商——本测试以
//! install_default 的 mock 充当 OpenAICompatible 远端视觉型号（如 glm 系），链路
//! 其余全部为真）：上传图（真 HTTP multipart）→ 会话绑定供应商（真 DB 三级解析：
//! settings.providerId → provider → capabilities.vision 三态 → ResolvedModel →
//! NativeModelSpec）→ POST /run（真 SSE 全中间件链）→ 模型请求含图片 InlineData。
//! 对照面：vision=false 建档模型 + 图片附件 → 入口门 4301 精确拒绝、模型零调用。
//!
//! 夹具 = minimal_org + 原生内核运行时注入（native_approval_route_test 同款）+
//! **真 DbModelSource**（区别于该夹具的 MockSource——vision 位经 capabilities JSON
//! 全链解析，这正是本验证的对象；ProviderFactory::build 命中全局 mock 不出网）。

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, LlmResponse, Part, RunFilter, RunState};
use agent::native_kernel::{
    NativeAdmissionGate, NativeControlPlane, NativeExecutor, NativeKernelConfig,
    NativeModelProvider, NativeModelSpec, NativeRuntime, NativeStores, NativeWorker,
    SessionFrameBus, SliceRunStore,
};
use agent::{AgentDeps, StaticToolset, SubagentSlot};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::{ActiveModelTrait, Set};
use tower::ServiceExt;
use util::AppResult;
use uuid::Uuid;

struct FrameBus(bus::EventBus);

impl std::fmt::Debug for FrameBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameBus").finish()
    }
}

impl SessionFrameBus for FrameBus {
    fn publish_frame<'a>(
        &'a self,
        session_id: Uuid,
        event: wire::SseEvent,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move { self.0.publish_session_event(session_id, event).await })
    }
    fn subscribe_session<'a>(
        &'a self,
        session_id: Uuid,
    ) -> futures::future::BoxFuture<'a, AppResult<tokio::sync::mpsc::Receiver<wire::SseEvent>>>
    {
        Box::pin(async move { self.0.subscribe_session(session_id).await })
    }
}

struct KProvider;
impl util::crypto::KeyProvider for KProvider {
    fn master_key(&self) -> AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

/// vision 投影可配的模型解析桥：模型实例经 ProviderFactory::build 命中全局 mock
///（install_default——不出网），vision 位由测试用例给定（模拟「远端视觉型号建档」
/// 与「纯文本型号建档」两种解析产物）。
struct VisionModelProvider {
    vision: bool,
}

impl std::fmt::Debug for VisionModelProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VisionModelProvider")
            .field("vision", &self.vision)
            .finish()
    }
}

#[async_trait::async_trait]
impl NativeModelProvider for VisionModelProvider {
    async fn resolve_model(
        &self,
        _t: Uuid,
        _s: Uuid,
        _o: Option<Uuid>,
    ) -> AppResult<NativeModelSpec> {
        let resolved = llm::ResolvedModel {
            model_id: Uuid::nil(),
            model_key: "glm-vision-mock".into(),
            protocol: llm::ProviderProtocol::OpenAiCompatible,
            base_url: "http://127.0.0.1:1".into(),
            api_key: String::new(),
            context_window: 128_000,
            thinking: llm::ThinkingCapability::Disabled,
            vision: if self.vision {
                llm::VisionCapability::Enabled
            } else {
                llm::VisionCapability::Disabled
            },
            max_output: 4096,
        };
        Ok(NativeModelSpec {
            model: llm::ProviderFactory::build(&resolved)
                .unwrap_or_else(|e| panic!("ProviderFactory 构造失败: {e}")),
            model_id: resolved.model_id,
            context_window: resolved.context_window,
            thinking_effort: None,
            vision: self.vision,
            pre_model_guard: None,
            provider_digest: format!("vision-http-{}", self.vision),
        })
    }
}

struct Rig {
    app: axum::Router,
    token: String,
    team: Uuid,
    stores: Arc<NativeStores>,
    queue: String,
    dir: std::path::PathBuf,
    worker: Arc<NativeWorker>,
}

impl Rig {
    /// `vision_caps`：llm_models.capabilities JSON（建档面——vision:true/false 是
    /// 本测试的输入变量）；`vision_projection`：NativeModelSpec.vision 投影。
    async fn new(vision_caps: serde_json::Value, vision_projection: bool) -> Self {
        let org = http_api::test_support::minimal_org().await;
        let dir = std::env::temp_dir().join(format!("adk-http-vision-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let run_url = format!(
            "sqlite://{}?mode=rwc",
            dir.join("native-runs.db")
                .display()
                .to_string()
                .replace('\\', "/")
        );
        let stores = Arc::new(
            NativeStores::connect_sqlite(&run_url)
                .await
                .unwrap_or_else(|e| panic!("stores: {e}")),
        );
        let cfg = NativeKernelConfig {
            queue: format!("attended-vision-http-{}", Uuid::now_v7().simple()),
            lease_ttl: Duration::from_secs(6),
            poll_interval: Duration::from_millis(25),
            max_concurrent_runs: 2,
            max_attempts: 2,
            run_timeout: Duration::from_secs(30),
            ..NativeKernelConfig::default()
        };

        let mut state = org.state;
        let db = state.db.clone();

        // ── 建档面（真 DB）：供应商（真信封密钥）+ 视觉模型（capabilities.vision）──
        let provider_id = Uuid::now_v7();
        let sealed = util::crypto::envelope::seal(
            &[7u8; 32],
            b"sk-vision-test",
            &llm::api_key_aad(org.tenant, provider_id),
        )
        .unwrap_or_else(|e| panic!("seal: {e}"));
        db_entities::llm_providers::ActiveModel {
            id: Set(provider_id),
            tenant_id: Set(org.tenant),
            name: Set("vision-prov".into()),
            protocol: Set(1),
            base_url: Set("http://127.0.0.1:1".into()),
            api_key_enc: Set(Some(sealed)),
            key_suffix: Set(None),
            enabled: Set(true),
            team_id: Set(org.team),
            visibility: Set(1),
            owner_user_id: Set(org.user),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("prov: {e}"));
        db_entities::llm_models::ActiveModel {
            id: Set(Uuid::now_v7()),
            tenant_id: Set(org.tenant),
            provider_id: Set(provider_id),
            model_key: Set("glm-vision-mock".into()),
            display_name: Set("视觉型号（mock）".into()),
            capabilities: Set(Some(vision_caps)),
            default_chat_model_id: Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("model: {e}"));

        // ── 原生内核装配（真 DbModelSource：建档面与解析链全真）──
        let deps = Arc::new(AgentDeps {
            db: db.clone(),
            transcript: Arc::new(transcript::TranscriptStore::new(
                db.clone(),
                state
                    .test_storage
                    .clone()
                    .unwrap_or_else(|| panic!("storage")),
            )),
            sessions: Arc::new(session::DbSessionService::new(
                db.clone(),
                transcript::TranscriptStore::new(
                    db.clone(),
                    state
                        .test_storage
                        .clone()
                        .unwrap_or_else(|| panic!("storage")),
                ),
            )),
            resolver: Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
                db.clone(),
                Arc::new(KProvider),
            )))),
            tools: Arc::new(StaticToolset::new(Arc::new(
                tools::ToolRegistry::new().with_name("vision-http-tools"),
            ))),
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
            subagent: Arc::new(SubagentSlot::empty()),
            durable_runs: None,
            memory: None,
            audit: None,
            workspace: None,
        });

        let queue = cfg.queue.clone();
        let gate = Arc::new(
            NativeAdmissionGate::new(&cfg, db.clone(), stores.inner_runs.clone())
                .with_steer_store(stores.steer.clone()),
        );
        let slice = Arc::new(SliceRunStore::new(stores.inner_runs.clone()));
        let frames = Arc::new(FrameBus(state.bus.clone()));
        let executor = Arc::new(NativeExecutor::new(
            cfg.clone(),
            deps.clone(),
            Arc::new(VisionModelProvider {
                vision: vision_projection,
            }),
            stores.clone(),
            slice.clone(),
            frames.clone(),
        ));
        let worker = Arc::new(NativeWorker::spawn(&executor));
        let control = Arc::new(
            NativeControlPlane::new(cfg.clone(), deps, slice.clone(), stores.clone(), frames)
                .with_local_worker(&worker)
                .with_admission_gate(gate.clone()),
        );
        let rt = Arc::new(NativeRuntime {
            control,
            gate,
            worker: Some(worker.clone()),
            slice_runs: slice,
        });
        assert!(
            state.inject_native_kernel(rt),
            "native 运行时必须在 AppState 共享前注入"
        );

        let app = http_api::build_router(state.clone());
        let token = format!(
            "Bearer {}",
            http_api::test_support::sign_access_token(org.user)
        );
        Self {
            app,
            token,
            team: org.team,
            stores,
            queue,
            dir,
            worker,
        }
    }

    async fn send(&self, req: Request<Body>) -> axum::response::Response {
        self.app
            .clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|e| panic!("oneshot: {e}"))
    }

    fn req(&self, method: Method, uri: String, body: String) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", &self.token)
            .body(Body::from(body))
            .unwrap_or_else(|e| panic!("req 构造失败: {e}"))
    }

    async fn body_json(resp: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// 建项目 + 建会话（经 HTTP 读供应商列表取 providerId 绑定）→ session id。
    async fn new_session(&self) -> Uuid {
        let resp = self
            .send(self.req(
                Method::POST,
                format!("/api/teams/{}/projects", self.team),
                serde_json::json!({"name": format!("p-{}", Uuid::now_v7().simple())}).to_string(),
            ))
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "建项目 200");
        let v = Self::body_json(resp).await;
        let project = v["data"]["id"].as_str().unwrap_or_default().to_string();

        let resp = self
            .send(self.req(
                Method::GET,
                format!("/api/teams/{}/providers", self.team),
                String::new(),
            ))
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "供应商列表 200");
        let v = Self::body_json(resp).await;
        let provider_id = v["data"][0]["id"].as_str().unwrap_or_default().to_string();
        assert!(!provider_id.is_empty(), "供应商列表非空");

        let resp = self
            .send(
                self.req(
                    Method::POST,
                    format!("/api/teams/{}/sessions", self.team),
                    serde_json::json!({
                        "title": "vision-flow",
                        "projectId": project,
                        "providerId": provider_id,
                    })
                    .to_string(),
                ),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "建会话 200");
        let v = Self::body_json(resp).await;
        Uuid::parse_str(v["data"]["id"].as_str().unwrap_or_default())
            .unwrap_or_else(|e| panic!("session id: {e}"))
    }

    /// 上传真 PNG（multipart）→ UploadAck.id。
    async fn upload_png(&self) -> String {
        let boundary = "----visiontest";
        let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0aIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82";
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"shot.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(png);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/teams/{}/uploads", self.team))
            .header("authorization", &self.token)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap_or_else(|e| panic!("上传请求构造失败: {e}"));
        let resp = self.send(req).await;
        assert_eq!(resp.status(), StatusCode::OK, "上传 200");
        let v = Self::body_json(resp).await;
        assert_eq!(v["data"]["kind"], 1, "sniff 判图片类");
        v["data"]["id"].as_str().unwrap_or_default().to_string()
    }

    /// 上传真 PDF（multipart）→ (UploadAck.id, 字节数)。item 316 G2 非图锚用例。
    async fn upload_pdf(&self) -> (String, usize) {
        let boundary = "----visionpdf";
        let pdf: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"report.pdf\"\r\ncontent-type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(pdf);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/teams/{}/uploads", self.team))
            .header("authorization", &self.token)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap_or_else(|e| panic!("上传请求构造失败: {e}"));
        let resp = self.send(req).await;
        assert_eq!(resp.status(), StatusCode::OK, "上传 200");
        let v = Self::body_json(resp).await;
        assert_eq!(v["data"]["kind"], 2, "sniff 判文档类");
        assert_eq!(v["data"]["mime"], "application/pdf");
        (
            v["data"]["id"].as_str().unwrap_or_default().to_string(),
            pdf.len(),
        )
    }

    /// POST /run（带附件）→ SSE 帧列表（终态帧在内）。
    async fn run_with_attachments(
        &self,
        session: Uuid,
        attachment_ids: &[String],
    ) -> Vec<(String, serde_json::Value)> {
        let body = serde_json::json!({
            "messages": [{"role": "user", "text": "看这张图"}],
            "attachments": attachment_ids,
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/sessions/{session}/run"))
            .header("content-type", "application/json")
            .header("authorization", &self.token)
            .body(Body::from(body.to_string()))
            .unwrap_or_else(|e| panic!("run 请求构造失败: {e}"));
        let resp = self.send(req).await;
        assert_eq!(resp.status(), StatusCode::OK, "POST /run 200 SSE");
        read_sse_frames(resp).await
    }

    /// 该会话 native run 行。
    async fn run_rows(&self, session: Uuid) -> Vec<adk_core::RunRecord> {
        self.stores
            .inner_runs
            .list(
                RunFilter::default()
                    .queue(self.queue.clone())
                    .session_id(session.to_string()),
            )
            .await
            .unwrap_or_else(|e| panic!("list runs: {e}"))
    }

    async fn cleanup(self) {
        self.worker.shutdown(Duration::from_secs(10)).await;
        for _ in 0..40 {
            if std::fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

async fn read_sse_frames(resp: axum::response::Response) -> Vec<(String, serde_json::Value)> {
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    let mut ev_name = String::new();
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("event: ") {
            ev_name = name.trim().to_string();
        } else if let Some(data) = line.strip_prefix("data: ")
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(data.trim())
        {
            out.push((ev_name.clone(), v));
        }
    }
    out
}

/// 上传图 → 会话（vision=true 建档模型）→ run → 模型请求含图片 InlineData；
/// 对照 vision=false 建档 → 入口门精确拒绝。两段共用一个 test fn 串行执行——
/// install_default 全局 mock 跨用例互斥（并行装各自 mock 会竞态覆盖）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vision_run_flow_full_chain_and_gate() {
    vision_positive_leg().await;
    non_vision_gate_leg().await;
    non_image_anchor_leg().await;
}

async fn vision_positive_leg() {
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "vision-http-llm",
        vec![vec![LlmResponse::new(
            adk_core::Content::new("model").with_text("图里是一枚像素"),
        )]],
    ));
    llm::test_support::install_default(mock.clone() as Arc<dyn Llm>);

    let rig = Rig::new(
        serde_json::json!({
            "context_window": 128_000u64,
            "vision": true,
            "thinking": true,
        }),
        true,
    )
    .await;

    let session = rig.new_session().await;
    let file_id = rig.upload_png().await;
    let frames = rig.run_with_attachments(session, &[file_id]).await;
    let terminal = frames
        .iter()
        .filter(|(n, _)| n == "run_finished" || n == "run_error" || n == "run_interrupted")
        .count();
    assert_eq!(terminal, 1, "恰一个终态帧：{frames:?}");
    let rows = rig.run_rows(session).await;
    assert!(
        rows.iter().all(|r| r.state == RunState::Completed),
        "vision=true 带图 run 全部 Completed：{rows:?}"
    );
    let reqs = mock.recorded();
    assert_eq!(reqs.len(), 1, "恰一次模型调用");
    let has_image = reqs[0].contents.iter().any(|c| {
        c.parts.iter().any(
            |p| matches!(p, Part::InlineData { mime_type, .. } if mime_type.starts_with("image/")),
        )
    });
    assert!(
        has_image,
        "图片 InlineData 进入模型请求（OpenAICompatible data URI 通道的上游）"
    );
    // 期C1 ImageRef 锚点形态：uri 承载 attachments 定位器 + annotations 携带
    // fileId 轻引用（前端回放惰性加载）与 adkVision {digest, release} 键（出站
    // 防线已放行状态锚——镜像 ImageRef::to_part 同构）
    for c in &reqs[0].contents {
        for part in &c.parts {
            if let Part::InlineData {
                mime_type,
                uri,
                annotations,
                ..
            } = part
            {
                if !mime_type.starts_with("image/") {
                    continue;
                }
                assert!(
                    uri.as_deref()
                        .is_some_and(|u| u.starts_with("adk-attachment://")),
                    "uri 锚：{uri:?}"
                );
                let ann = annotations.as_ref().unwrap_or_else(|| panic!("应带注锚"));
                assert!(ann.get("fileId").is_some(), "fileId 轻引用：{ann}");
                let av = ann
                    .get("adkVision")
                    .unwrap_or_else(|| panic!("adkVision 键：{ann}"));
                let digest = av
                    .get("digest")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                assert!(
                    digest.starts_with("sha256:") && digest.len() == 71,
                    "digest 形态 sha256:<64hex>：{digest}"
                );
                assert!(
                    av.get("release").is_some_and(|v| v.is_null()),
                    "release 初始 null（未出站）"
                );
            }
        }
    }

    llm::test_support::reset_default();
    rig.cleanup().await;
}

/// vision=false 建档模型 + 图片附件 → 入口门精确拒绝（run_error 文案指路），
/// 模型零调用（D1：非视觉模型不再直发 provider 吃 400）。
async fn non_vision_gate_leg() {
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "novision-http-llm",
        vec![vec![LlmResponse::new(
            adk_core::Content::new("model").with_text("never"),
        )]],
    ));
    llm::test_support::install_default(mock.clone() as Arc<dyn Llm>);

    let rig = Rig::new(
        serde_json::json!({
            "context_window": 128_000u64,
            "vision": false,
            "thinking": true,
        }),
        false,
    )
    .await;

    let session = rig.new_session().await;
    let file_id = rig.upload_png().await;
    let frames = rig.run_with_attachments(session, &[file_id]).await;
    let err_frame = frames.iter().find(|(n, _)| n == "run_error");
    let msg = err_frame
        .and_then(|(_, v)| v["envelope"]["message"].as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        msg.contains("不支持图片输入"),
        "run_error 文案指路换视觉模型：{frames:?}"
    );
    let envelope = err_frame
        .and_then(|(_, v)| v["envelope"]["code"].as_i64())
        .unwrap_or_default();
    assert_eq!(
        envelope, 4301,
        "错误码归模型域 4301（ModelUnavailable 分段）"
    );
    let rows = rig.run_rows(session).await;
    assert!(
        rows.iter().all(|r| r.state == RunState::Failed),
        "入口门拒绝 → Failed 终态：{rows:?}"
    );
    assert_eq!(
        mock.recorded().len(),
        0,
        "入口门在模型调用前拒绝，零 provider 流量"
    );

    llm::test_support::reset_default();
    rig.cleanup().await;
}

/// item 316 G2 非图注锚（T-2 / 验收 12）：上传 PDF → run（vision 模型，非图不触
/// D1 图门）→ 模型请求的 PDF InlineData 带 annotations{fileId,mime,size,digest}、
/// **uri=None**（OpenAI convert PDF 文件名红线）、无 adkVision 键；与落库
/// session_events USER 行 meta.parts 同形（G6 反向锚判据可命中）。
async fn non_image_anchor_leg() {
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "g2-pdf-http-llm",
        vec![vec![LlmResponse::new(
            adk_core::Content::new("model").with_text("收到 PDF"),
        )]],
    ));
    llm::test_support::install_default(mock.clone() as Arc<dyn Llm>);

    let rig = Rig::new(
        serde_json::json!({
            "context_window": 128_000u64,
            "vision": true,
            "thinking": true,
        }),
        true,
    )
    .await;

    let session = rig.new_session().await;
    let (file_id, pdf_len) = rig.upload_pdf().await;
    let frames = rig
        .run_with_attachments(session, std::slice::from_ref(&file_id))
        .await;
    let terminal = frames
        .iter()
        .filter(|(n, _)| n == "run_finished" || n == "run_error" || n == "run_interrupted")
        .count();
    assert_eq!(terminal, 1, "恰一个终态帧：{frames:?}");
    let rows = rig.run_rows(session).await;
    assert!(
        rows.iter().all(|r| r.state == RunState::Completed),
        "PDF 附件 run 全部 Completed：{rows:?}"
    );
    let reqs = mock.recorded();
    assert_eq!(reqs.len(), 1, "恰一次模型调用");
    let mut saw_pdf = false;
    for c in &reqs[0].contents {
        for part in &c.parts {
            if let Part::InlineData {
                mime_type,
                uri,
                annotations,
                data,
            } = part
                && mime_type == "application/pdf"
            {
                saw_pdf = true;
                assert!(
                    uri.is_none(),
                    "G2 红线：非图 InlineData 不得设 uri（OpenAI PDF 文件名取 uri 末段）：{uri:?}"
                );
                assert_eq!(data.len(), pdf_len, "PDF 字节原样内联");
                let ann = annotations.as_ref().unwrap_or_else(|| panic!("非图应注锚"));
                assert_eq!(ann["fileId"], file_id);
                assert_eq!(ann["mime"], "application/pdf");
                assert_eq!(ann["size"], pdf_len);
                assert_eq!(
                    ann["digest"].as_str().unwrap_or_default().len(),
                    64,
                    "digest 为 sha256 hex：{ann}"
                );
                assert!(
                    ann.get("adkVision").is_none(),
                    "非图锚不得带 adkVision 键：{ann}"
                );
            }
        }
    }
    assert!(saw_pdf, "模型请求应含 PDF InlineData part");

    // 落库面：USER 行 meta.parts 同形锚（G6 session_ids_of_row 反向判据可命中）
    let resp = rig
        .send(rig.req(
            Method::GET,
            format!("/api/sessions/{session}/events"),
            String::new(),
        ))
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "events 200");
    let v = Rig::body_json(resp).await;
    let items = v["data"]["items"].as_array().cloned().unwrap_or_default();
    let anchored = items.iter().any(|it| {
        it["meta"]["parts"]
            .as_array()
            .map(|parts| {
                parts.iter().any(|p| {
                    p["mime_type"] == "application/pdf"
                        && p.get("uri").is_none()
                        && p["annotations"]["fileId"] == file_id
                })
            })
            .unwrap_or(false)
    });
    assert!(
        anchored,
        "USER 行 meta.parts 应落非图锚（uri 缺省 + annotations.fileId）：{items:?}"
    );

    llm::test_support::reset_default();
    rig.cleanup().await;
}
